//! Starts the service a request check talks to, watches it, and stops it.

use crate::exec::{self, Exit, Waited};
use crate::inputs::{self, Rng};
use crate::text::{quote, time_text};
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Everything needed to start a service. As with a program, nothing is
/// inherited from the caller: the environment is exactly `env`.
#[derive(Debug, Clone)]
pub struct Start {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    /// The port the service was told to listen on.
    pub port: u16,
    /// How long it may take to accept its first connection.
    pub ready_within: Duration,
}

/// A running service. Dropping it stops it.
pub struct Service {
    pid: libc::pid_t,
    /// Lets Ctrl-C find the service; dropped as soon as it has ended.
    started: Option<exec::Started>,
    addr: SocketAddr,
    stdout: Log,
    stderr: Log,
    /// Set once the service has ended, by itself or because it was stopped.
    ended: Option<Waited>,
    /// How it ended, if it ended by itself.
    exit: Option<Exit>,
}

/// What is known about a service once it has been stopped.
#[derive(Debug, Clone)]
pub struct Stopped {
    /// How the service ended by itself. `None` when it ran until stopped.
    pub exit: Option<Exit>,
    /// The most memory the service's own process held at once. Processes it
    /// started in turn are not counted.
    pub peak_memory_bytes: u64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// The ports a service may be given. The system hands out ports above this
/// range to any program that asks for "any port", so staying below keeps a
/// stranger from taking a port between the moment it is picked here and the
/// moment the service binds it.
const PORTS: std::ops::Range<u16> = 20_000..32_768;

/// A port on this machine that nothing is listening on right now, and that
/// this process has not handed out lately.
///
/// A port is tested by trying to connect to it, never by listening on it. A
/// listener opened here, even for an instant, can be inherited by a program
/// that another thread starts at that moment, and would then answer on the
/// port in place of the service it was picked for.
pub fn free_port() -> Result<u16, String> {
    static RECENT: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    let mut recent = RECENT.lock().unwrap_or_else(|poison| poison.into_inner());
    let mut rng = Rng::new(inputs::fresh_seed());
    for _ in 0..2000 {
        let port = rng.between(i64::from(PORTS.start), i64::from(PORTS.end) - 1) as u16;
        if recent.contains(&port) || answers(port) {
            continue;
        }
        if recent.len() == 4096 {
            recent.remove(0);
        }
        recent.push(port);
        return Ok(port);
    }
    Err(format!(
        "could not find a free port from {} to {}",
        PORTS.start,
        PORTS.end - 1
    ))
}

/// True if something on this machine accepts connections on the port.
fn answers(port: u16) -> bool {
    loopbacks(port)
        .iter()
        .any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(250)).is_ok())
}

/// The port on both of this machine's own addresses.
fn loopbacks(port: u16) -> [SocketAddr; 2] {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
}

impl Service {
    /// Starts the service and waits until it accepts a connection on its
    /// port, on either loopback address. `Err` says why it is not running;
    /// nothing is left behind in that case.
    pub fn start(spec: &Start) -> Result<Service, String> {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(spec.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let _prepared = exec::prepare(&mut command, &spec.cwd, &spec.env)?;
        let mut child = command
            .spawn()
            .map_err(|problem| format!("could not start {}: {problem}", spec.program))?;

        let pid = child.id() as libc::pid_t;
        let mut service = Service {
            pid,
            started: Some(exec::Started::note(pid)),
            addr: loopbacks(spec.port)[0],
            stdout: Log::follow(child.stdout.take().expect("stdout was piped")),
            stderr: Log::follow(child.stderr.take().expect("stderr was piped")),
            ended: None,
            exit: None,
        };

        let deadline = Instant::now() + spec.ready_within;
        loop {
            if let Some(exit) = service.exited() {
                service.stderr.settle(Duration::from_millis(200));
                return Err(format!(
                    "it stopped ({}) before it accepted a connection on port {}{}",
                    exec::describe(exit),
                    spec.port,
                    service.last_words_clause()
                ));
            }
            for addr in loopbacks(spec.port) {
                if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
                    service.addr = addr;
                    return Ok(service);
                }
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "it did not accept a connection on port {} within {}{}",
                    spec.port,
                    time_text(spec.ready_within.as_secs_f64() * 1000.0),
                    service.last_words_clause()
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Where the service answers.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// How the service ended, if it has ended by itself. Does not wait.
    pub fn exited(&mut self) -> Option<Exit> {
        if self.ended.is_none()
            && let Ok(Some(waited)) = exec::poll(self.pid)
        {
            // Whatever it started must not outlive it. This happens right
            // away, while its group cannot yet belong to anything else.
            exec::kill_group(self.pid);
            self.started = None;
            self.exit = Some(waited.exit());
            self.ended = Some(waited);
        }
        self.exit
    }

    /// Like [`Service::exited`], but gives a dying service a moment to end.
    pub fn exited_within(&mut self, wait: Duration) -> Option<Exit> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(exit) = self.exited() {
                return Some(exit);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The end of what the service has printed so far: its error stream if
    /// it wrote one, otherwise its ordinary output.
    pub fn last_words(&self) -> String {
        // Once it has ended, what it printed last may still be on its way.
        if self.ended.is_some() {
            for log in [&self.stderr, &self.stdout] {
                log.settle(Duration::from_millis(200));
            }
        }
        for log in [&self.stderr, &self.stdout] {
            let text = String::from_utf8_lossy(&log.so_far()).trim().to_string();
            if !text.is_empty() {
                let count = text.chars().count();
                return text.chars().skip(count.saturating_sub(110)).collect();
            }
        }
        String::new()
    }

    fn last_words_clause(&self) -> String {
        match self.last_words() {
            words if words.is_empty() => String::new(),
            words => format!("; its last output: {}", quote(&words)),
        }
    }

    /// Stops the service, along with anything it started, and reports what
    /// was measured.
    pub fn stop(mut self) -> Stopped {
        self.end();
        for log in [&self.stdout, &self.stderr] {
            log.settle(Duration::from_secs(1));
        }
        Stopped {
            exit: self.exit,
            peak_memory_bytes: self.ended.map(|w| w.peak_memory_bytes).unwrap_or(0),
            stdout: self.stdout.so_far(),
            stderr: self.stderr.so_far(),
        }
    }

    fn end(&mut self) {
        // Notice an exit of its own first, so that it is not taken for ours.
        self.exited();
        if self.ended.is_none() {
            exec::kill_group(self.pid);
            self.ended = exec::wait_for(self.pid).ok();
        }
        self.started = None;
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.end();
    }
}

/// What a service has written to one of its output streams.
struct Log {
    kept: Arc<Mutex<Vec<u8>>>,
    /// Behind a lock only so that a service can be looked at from any thread.
    done: Mutex<mpsc::Receiver<()>>,
}

impl Log {
    /// Reads the stream on a thread of its own until it closes, so that a
    /// talkative service never blocks on a full pipe.
    fn follow(mut stream: impl Read + Send + 'static) -> Log {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let (finished, done) = mpsc::channel();
        let into = Arc::clone(&kept);
        thread::spawn(move || {
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(count) => {
                        let mut kept = into.lock().unwrap_or_else(|poison| poison.into_inner());
                        let room = exec::OUTPUT_LIMIT - kept.len();
                        kept.extend_from_slice(&chunk[..count.min(room)]);
                    }
                    Err(problem) if problem.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = finished.send(());
        });
        Log {
            kept,
            done: Mutex::new(done),
        }
    }

    fn so_far(&self) -> Vec<u8> {
        self.kept
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Waits a little for the stream to be read to its end.
    fn settle(&self, wait: Duration) {
        let _ = self
            .done
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .recv_timeout(wait);
    }
}
