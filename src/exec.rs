//! Runs one program and measures it from the outside.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Everything needed to start a program. Nothing is inherited from the
/// caller: the environment is exactly `env`.
#[derive(Debug, Clone)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Vec<u8>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    /// Killed by this signal number, for example 11 for a segmentation fault.
    Signal(i32),
    TimedOut,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub exit: Exit,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// True when a stream was longer than [`OUTPUT_LIMIT`] and was cut.
    pub truncated: bool,
    /// From just before the program starts to the moment it ends.
    pub wall: Duration,
    /// The most memory the program held at once.
    pub peak_memory_bytes: u64,
}

/// The most that is kept of stdout or of stderr.
pub const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

/// Runs the program to its end or its timeout. `Err` means it never started.
///
/// The program gets its own process group, so that a timeout, or children it
/// leaves running, can be cleaned up together.
pub fn launch(spec: &Launch) -> Result<Outcome, String> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|problem| format!("could not start {}: {problem}", spec.program))?;
    let pid = child.id() as libc::pid_t;
    let _started = Started::note(pid);

    let mut stdin = child.stdin.take().expect("stdin was piped");
    let input = spec.stdin.clone();
    // A program may exit without reading its input; the failed write is fine.
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let stdout = thread::spawn(read_capped(child.stdout.take().expect("stdout was piped")));
    let stderr = thread::spawn(read_capped(child.stderr.take().expect("stderr was piped")));

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(wait_for(pid));
    });

    let (waited, timed_out) = match receiver.recv_timeout(spec.timeout) {
        Ok(waited) => (waited, false),
        Err(_) => {
            kill_group(pid);
            (
                receiver
                    .recv()
                    .map_err(|_| "lost track of the program".to_string())?,
                true,
            )
        }
    };
    let waited = waited?;
    // Anything the program left running would keep its output pipes open.
    kill_group(pid);

    let _ = writer.join();
    let (stdout, stdout_cut) = stdout
        .join()
        .map_err(|_| "could not read stdout".to_string())?;
    let (stderr, stderr_cut) = stderr
        .join()
        .map_err(|_| "could not read stderr".to_string())?;

    let exit = if timed_out {
        Exit::TimedOut
    } else {
        waited.exit()
    };

    Ok(Outcome {
        exit,
        stdout,
        stderr,
        truncated: stdout_cut || stderr_cut,
        wall: waited.ended.duration_since(started),
        peak_memory_bytes: waited.peak_memory_bytes,
    })
}

/// What the system reported when a program ended.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Waited {
    status: libc::c_int,
    pub(crate) ended: Instant,
    pub(crate) peak_memory_bytes: u64,
}

impl Waited {
    /// How the program ended by itself.
    pub(crate) fn exit(&self) -> Exit {
        if libc::WIFSIGNALED(self.status) {
            Exit::Signal(libc::WTERMSIG(self.status))
        } else {
            Exit::Code(libc::WEXITSTATUS(self.status))
        }
    }
}

/// Waits for the program and collects what the system measured about it.
pub(crate) fn wait_for(pid: libc::pid_t) -> Result<Waited, String> {
    wait(pid, 0)?.ok_or_else(|| "lost track of the program".to_string())
}

/// Like [`wait_for`], but returns `None` at once if the program is still
/// running.
pub(crate) fn poll(pid: libc::pid_t) -> Result<Option<Waited>, String> {
    wait(pid, libc::WNOHANG)
}

fn wait(pid: libc::pid_t, options: libc::c_int) -> Result<Option<Waited>, String> {
    let mut status: libc::c_int = 0;
    // SAFETY: `rusage` is plain data, so all zeroes is a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: both pointers are valid for the length of the call.
        let result = unsafe { libc::wait4(pid, &mut status, options, &mut usage) };
        let ended = Instant::now();
        if result == pid {
            return Ok(Some(Waited {
                status,
                ended,
                peak_memory_bytes: peak_memory_bytes(&usage),
            }));
        }
        if result == 0 {
            return Ok(None);
        }
        let problem = std::io::Error::last_os_error();
        if problem.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("could not wait for the program: {problem}"));
        }
    }
}

/// How a program ended, in words: `exit code 3`, `killed by signal 11
/// (segmentation fault)`.
pub fn describe(exit: Exit) -> String {
    match exit {
        Exit::Code(code) => format!("exit code {code}"),
        Exit::Signal(signal) => format!(
            "killed by signal {signal}{}",
            crate::text::signal_name(signal)
        ),
        Exit::TimedOut => "timed out".to_string(),
    }
}

/// `ru_maxrss` is in bytes on macOS and in kilobytes on Linux.
fn peak_memory_bytes(usage: &libc::rusage) -> u64 {
    let reported = usage.ru_maxrss.max(0) as u64;
    if cfg!(target_os = "macos") {
        reported
    } else {
        reported * 1024
    }
}

// ------------------------------------------------------- stopping part-way

/// The process groups this process has started and not yet seen end. A
/// signal handler reads it, so it is a fixed table of plain numbers.
static STARTED: [AtomicI32; 64] = [const { AtomicI32::new(0) }; 64];
/// The signal that asked this process to stop, or 0.
static ASKED_TO_STOP: AtomicI32 = AtomicI32::new(0);

/// Keeps a started program in [`STARTED`] for as long as it lives.
pub(crate) struct Started(libc::pid_t);

impl Started {
    pub(crate) fn note(pid: libc::pid_t) -> Started {
        for slot in &STARTED {
            if slot
                .compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
        // The signal may have arrived between the start and the line above.
        if ASKED_TO_STOP.load(Ordering::SeqCst) != 0 {
            kill_group(pid);
        }
        Started(pid)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        for slot in &STARTED {
            if slot
                .compare_exchange(self.0, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
    }
}

/// The signal that asked this process to stop, if one has arrived since
/// [`stop_on_signals`] was called.
pub fn interrupted() -> Option<i32> {
    match ASKED_TO_STOP.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}

/// From now on, Ctrl-C or a request to end kills everything this process
/// has started and makes [`interrupted`] say so. The work in progress then
/// ends by itself, since what it was waiting for is gone. A second signal
/// ends this process at once.
pub fn stop_on_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only touches atomics and calls kill and _exit,
        // all of which are safe inside a signal handler.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

extern "C" fn on_signal(signal: libc::c_int) {
    let asked_before = ASKED_TO_STOP.swap(signal, Ordering::SeqCst) != 0;
    for slot in &STARTED {
        let pid = slot.load(Ordering::SeqCst);
        if pid > 0 {
            // SAFETY: a plain system call; the group may already be gone.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    if asked_before {
        // SAFETY: ends the process without running anything else.
        unsafe { libc::_exit(128 + signal) }
    }
}

pub(crate) fn kill_group(pid: libc::pid_t) {
    // SAFETY: a plain system call. The group may already be gone, which is fine.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
}

/// Reads a stream to its end, keeping at most [`OUTPUT_LIMIT`] bytes.
pub(crate) fn read_capped(
    mut stream: impl Read + Send + 'static,
) -> impl FnOnce() -> (Vec<u8>, bool) + Send + 'static {
    move || {
        let mut kept = Vec::new();
        let mut cut = false;
        let mut chunk = [0u8; 64 * 1024];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    let room = OUTPUT_LIMIT - kept.len();
                    kept.extend_from_slice(&chunk[..count.min(room)]);
                    cut |= count > room;
                }
                Err(problem) if problem.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        (kept, cut)
    }
}
