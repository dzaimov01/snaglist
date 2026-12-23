//! Starting a service, knowing when it is ready, noticing when it dies, and
//! stopping it together with anything it started.

use snaglist::exec::Exit;
use snaglist::http;
use snaglist::service::{self, Service, Start};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A small server: answers "ok", exits with code 7 on GET /die, and says a
/// line on each output stream when it starts.
const SERVER: &str = r#"
import http.server, os, sys

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/die":
            os._exit(7)
        body = b"ok"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass

with open("server.pid", "w") as f:
    f.write(str(os.getpid()))
print("hello from stdout", flush=True)
print("warning: careful", file=sys.stderr, flush=True)
for name in sorted(os.environ):
    print("ENV " + name + "=" + os.environ[name], flush=True)
ballast = bytearray(b"x") * int(os.environ.get("BALLAST_MB", "0")) * 1024 * 1024
http.server.HTTPServer((sys.argv[2] if len(sys.argv) > 2 else "127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
"#;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        let path = std::env::temp_dir().join(format!(
            "snaglist-service-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).unwrap();
        let folder = Folder(path.canonicalize().unwrap());
        std::fs::write(folder.0.join("server.py"), SERVER).unwrap();
        folder
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// A process id that a script wrote into this folder.
    fn pid(&self, name: &str) -> String {
        let file = self.0.join(name);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(&file)
                && !text.trim().is_empty()
            {
                return text.trim().to_string();
            }
            assert!(Instant::now() < deadline, "{name} was never written");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start(&self, program: &str, args: &[&str]) -> Start {
        Start {
            program: program.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env: vec![("PATH".to_string(), std::env::var("PATH").unwrap())],
            cwd: self.0.clone(),
            port: service::free_port().unwrap(),
            ready_within: Duration::from_secs(10),
        }
    }

    /// The small server, told its port as its first argument.
    fn server(&self) -> Start {
        let mut start = self.start("python3", &["server.py"]);
        start.args.push(start.port.to_string());
        start
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn is_running(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// True once the process is gone, waiting a little for the system to notice.
fn is_gone(pid: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !is_running(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn get(addr: SocketAddr, target: &str) -> Result<http::Response, http::Failure> {
    http::send(&http::Request {
        addr,
        method: "GET".to_string(),
        target: target.to_string(),
        headers: Vec::new(),
        body: None,
        timeout: Duration::from_secs(5),
    })
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_free_port_has_nothing_listening_on_it() {
    let port = service::free_port().unwrap();
    assert!(port > 0);
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err());
}

#[test]
fn free_ports_are_not_handed_out_twice_and_avoid_the_ports_the_system_gives_away() {
    // The system hands out ports from 32768 up to programs that ask for
    // "any port". Staying below that keeps strangers off a port between the
    // moment it is picked and the moment the service takes it.
    let ports: Vec<u16> = (0..300).map(|_| service::free_port().unwrap()).collect();
    let distinct: std::collections::HashSet<u16> = ports.iter().copied().collect();
    assert_eq!(distinct.len(), ports.len(), "a port was handed out twice");
    assert!(
        ports.iter().all(|port| (20_000..32_768).contains(port)),
        "{ports:?}"
    );
}

#[test]
fn a_port_just_picked_still_refuses_connections_while_other_programs_start() {
    // Runs in one process may pick ports and start programs at the same
    // moment. A program started by one of them must never end up holding a
    // listener on a port another has just picked: the port would then look
    // ready before its service has started, and the service could not take it.
    use std::os::unix::process::CommandExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let done = Arc::new(AtomicBool::new(false));
    let starters: Vec<_> = (0..6)
        .map(|_| {
            let done = Arc::clone(&done);
            std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    let child = std::process::Command::new("sleep")
                        .arg("0.05")
                        .current_dir(std::env::temp_dir())
                        .stdin(std::process::Stdio::null())
                        .process_group(0)
                        .spawn();
                    if let Ok(mut child) = child {
                        let _ = child.wait();
                    }
                }
            })
        })
        .collect();
    let pickers: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let mut answered = Vec::new();
                for _ in 0..200 {
                    let port = service::free_port().unwrap();
                    let addr = SocketAddr::from(([127, 0, 0, 1], port));
                    if TcpStream::connect(addr).is_ok() {
                        answered.push(port);
                    }
                }
                answered
            })
        })
        .collect();
    let answered: Vec<u16> = pickers
        .into_iter()
        .flat_map(|picker| picker.join().unwrap())
        .collect();
    done.store(true, Ordering::Relaxed);
    for starter in starters {
        starter.join().unwrap();
    }
    assert!(
        answered.is_empty(),
        "something answered on ports that had just been picked: {answered:?}"
    );
}

#[test]
fn a_service_is_ready_once_it_accepts_a_connection() {
    let folder = Folder::new();
    let start = folder.server();
    let service = Service::start(&start).unwrap();
    assert_eq!(
        service.addr(),
        format!("127.0.0.1:{}", start.port).parse().unwrap()
    );
    let response = get(service.addr(), "/").unwrap();
    assert_eq!(
        (response.status, response.body.as_slice()),
        (200, b"ok".as_slice())
    );
    service.stop();
}

#[test]
fn a_service_that_listens_on_the_other_loopback_address_is_found() {
    if TcpListener::bind("[::1]:0").is_err() {
        return; // This machine has no IPv6 loopback.
    }
    let folder = Folder::new();
    let mut start = folder.server();
    start.args.push("::1".to_string());
    // Python picks the address family from the class, so tell it.
    std::fs::write(
        folder.path().join("server.py"),
        SERVER.replace(
            "http.server.HTTPServer((",
            "http.server.HTTPServer.address_family = __import__('socket').AF_INET6\nhttp.server.HTTPServer((",
        ),
    )
    .unwrap();
    let service = Service::start(&start).unwrap();
    assert_eq!(
        service.addr(),
        format!("[::1]:{}", start.port).parse().unwrap()
    );
    assert_eq!(get(service.addr(), "/").unwrap().status, 200);
    service.stop();
}

#[test]
fn a_service_that_stops_before_it_is_ready_says_why() {
    let folder = Folder::new();
    let start = folder.start("sh", &["-c", "echo 'config missing' >&2; exit 3"]);
    let started = Instant::now();
    let problem = Service::start(&start).err().expect("it never listened");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "did not give up at once"
    );
    assert!(problem.contains("exit code 3"), "{problem}");
    assert!(problem.contains("config missing"), "{problem}");
    assert!(problem.contains(&start.port.to_string()), "{problem}");
}

#[test]
fn a_service_that_never_listens_is_given_up_on_and_stopped() {
    let folder = Folder::new();
    let mut start = folder.start("sh", &["-c", "echo $$ > self.pid; exec sleep 30"]);
    start.ready_within = Duration::from_millis(400);
    let started = Instant::now();
    let problem = Service::start(&start).err().expect("it never listened");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(400) && took < Duration::from_secs(5),
        "{took:?}"
    );
    assert!(problem.contains("did not accept a connection"), "{problem}");
    assert!(problem.contains(&start.port.to_string()), "{problem}");
    assert!(problem.contains("400 ms"), "{problem}");
    assert!(
        is_gone(&folder.pid("self.pid")),
        "the service was left running"
    );
}

#[test]
fn a_program_that_cannot_be_started_says_so() {
    let folder = Folder::new();
    let start = folder.start("/no/such/program", &[]);
    let problem = Service::start(&start)
        .err()
        .expect("there is no such program");
    assert!(
        problem.contains("could not start /no/such/program"),
        "{problem}"
    );
}

#[test]
fn stopping_ends_the_service_and_everything_it_started() {
    let folder = Folder::new();
    let mut start = folder.start(
        "sh",
        &[
            "-c",
            "sleep 30 & echo $! > child.pid; exec python3 server.py \"$0\"",
        ],
    );
    start.args.push(start.port.to_string());
    let service = Service::start(&start).unwrap();
    let (server, child) = (folder.pid("server.pid"), folder.pid("child.pid"));
    assert!(is_running(&server) && is_running(&child));

    let stopped = service.stop();
    assert_eq!(stopped.exit, None, "it was running until it was stopped");
    assert!(is_gone(&server), "the service was left running");
    assert!(is_gone(&child), "a child of the service was left running");
}

#[test]
fn dropping_a_service_stops_it() {
    let folder = Folder::new();
    let service = Service::start(&folder.server()).unwrap();
    let pid = folder.pid("server.pid");
    assert!(is_running(&pid));
    drop(service);
    assert!(is_gone(&pid), "the service was left running");
}

#[test]
fn a_service_that_dies_is_noticed() {
    let folder = Folder::new();
    let mut service = Service::start(&folder.server()).unwrap();
    assert_eq!(service.exited(), None);

    let answer = get(service.addr(), "/die");
    assert!(answer.is_err(), "{answer:?}");
    assert_eq!(
        service.exited_within(Duration::from_secs(3)),
        Some(Exit::Code(7))
    );
    // Asking again gives the same answer.
    assert_eq!(service.exited(), Some(Exit::Code(7)));
    assert_eq!(service.stop().exit, Some(Exit::Code(7)));
}

#[test]
fn what_the_service_printed_is_kept() {
    let folder = Folder::new();
    let service = Service::start(&folder.server()).unwrap();
    assert!(
        service.last_words().contains("warning: careful"),
        "{}",
        service.last_words()
    );
    let stopped = service.stop();
    assert!(text(&stopped.stdout).contains("hello from stdout"));
    assert!(text(&stopped.stderr).contains("warning: careful"));
}

#[test]
fn the_service_sees_only_the_environment_it_was_given() {
    let folder = Folder::new();
    let mut start = folder.server();
    start.env.push(("ONLY".to_string(), "this".to_string()));
    let stopped = Service::start(&start).unwrap().stop();
    let printed = text(&stopped.stdout);
    assert!(printed.contains("ENV ONLY=this"), "{printed}");
    assert!(printed.contains("ENV PATH="), "{printed}");
    assert!(!printed.contains("ENV HOME="), "{printed}");
    assert!(!printed.contains("ENV USER="), "{printed}");
}

#[test]
fn the_most_memory_the_service_held_is_measured() {
    let folder = Folder::new();
    let mut start = folder.server();
    start
        .env
        .push(("BALLAST_MB".to_string(), "150".to_string()));
    let heavy = Service::start(&start).unwrap().stop().peak_memory_bytes;
    let light = Service::start(&folder.server())
        .unwrap()
        .stop()
        .peak_memory_bytes;

    const MB: u64 = 1024 * 1024;
    assert!(
        heavy > 150 * MB && heavy < 400 * MB,
        "heavy was {} MB",
        heavy / MB
    );
    assert!(
        light > MB && light < 100 * MB,
        "light was {} MB",
        light / MB
    );
}
