use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

const GOOD: &str = "check \"prints five\"\n run `echo 5`\n expect stdout is \"5\"\n";
const BAD: &str = "check \"prints five\"\n run `echo 4`\n expect stdout is \"5\"\n";

struct Project {
    root: PathBuf,
}

struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        let root = std::env::temp_dir().join(format!(
            "snaglist-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let project = Project {
            root: root.canonicalize().unwrap(),
        };
        for (name, body) in files {
            project.write(name, body);
        }
        project
    }

    fn write(&self, name: &str, body: &str) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }

    fn snaglist(&self, args: &[&str]) -> Run {
        snaglist_in(&self.root, args)
    }

    fn json(&self, name: &str) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join(name)).unwrap()).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn snaglist_in(folder: &Path, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_snaglist"))
        .args(args)
        .current_dir(folder)
        .output()
        .unwrap();
    Run {
        code: output
            .status
            .code()
            .expect("snaglist should exit, not be killed"),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn fingerprint_in(text: &str) -> String {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .find(|word| word.len() == 64)
        .unwrap_or_else(|| panic!("no fingerprint in: {text}"))
        .to_string()
}

// ---- run ----

#[test]
fn checks_that_hold_exit_zero_and_say_pass() {
    let project = Project::new(&[("checks/a.snag", GOOD)]);
    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(
        run.out.contains("PASS  prints five  (1 run, "),
        "{}",
        run.out
    );
    assert!(run.out.contains("1 check passed"), "{}", run.out);
}

#[test]
fn a_broken_check_exits_one_and_says_which_line_and_why() {
    let project = Project::new(&[("checks/a.snag", GOOD), ("checks/b.snag", BAD)]);
    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 1, "{}{}", run.out, run.err);
    assert!(run.out.contains("FAIL  prints five"), "{}", run.out);
    assert!(run.out.contains("checks/b.snag"), "{}", run.out);
    assert!(
        run.out.contains("line 3: stdout was \"4\", expected \"5\""),
        "{}",
        run.out
    );
    assert!(run.out.contains("1 of 2 checks failed"), "{}", run.out);
}

#[test]
fn a_failure_shows_the_input_that_caused_it_and_how_to_replay_it() {
    let source =
        "check \"small\"\n given n: int 5..9\n cases 3\n run `echo {n}`\n expect stdout is \"0\"\n";
    let project = Project::new(&[("checks/a.snag", source)]);
    let run = project.snaglist(&["run", "checks", "--seed", "42"]);
    assert_eq!(run.code, 1);
    assert!(run.out.contains("with n=5"), "{}", run.out);
    assert!(run.out.contains("3 of 3 runs"), "{}", run.out);
    assert!(run.out.contains("--seed 42"), "{}", run.out);
}

#[test]
fn with_no_path_the_checks_folder_is_used() {
    let project = Project::new(&[("checks/a.snag", GOOD)]);
    let run = project.snaglist(&["run"]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(run.out.contains("PASS  prints five"), "{}", run.out);
}

#[test]
fn a_mistake_in_a_check_file_exits_two_and_points_at_it() {
    let project = Project::new(&[(
        "checks/a.snag",
        "check \"x\"\n run `echo 5`\n expcet exit 0\n",
    )]);
    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 2, "{}{}", run.out, run.err);
    assert!(run.err.contains("checks/a.snag:3:2: "), "{}", run.err);
    assert!(run.err.contains("did you mean \"expect\""), "{}", run.err);
    assert!(!run.out.contains("PASS"), "nothing should run: {}", run.out);
}

#[test]
fn checks_kept_outside_the_project_run_against_it() {
    let project = Project::new(&[("prog.sh", "#!/bin/sh\necho from-project\n")]);
    let holdout = Project::new(&[(
        "api.snag",
        "check \"x\"\n run `./prog.sh`\n expect stdout is \"from-project\"\n",
    )]);
    let run = snaglist_in(
        &holdout.root,
        &[
            "run",
            &holdout.path("api.snag"),
            "--root",
            &project.path(""),
        ],
    );
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    // Outside the project, a file is named from where the command was run.
    assert!(run.out.contains("\napi.snag\n"), "{}", run.out);
}

#[test]
fn a_broken_budget_is_not_counted_in_runs() {
    let source = "check \"quick\"\n repeat 3\n run `sleep 0.2`\n budget time under 50 ms\n";
    let project = Project::new(&[("checks/a.snag", source)]);
    let run = project.snaglist(&["run", "checks", "--json", "report.json"]);
    assert_eq!(run.code, 1);
    assert!(run.out.contains("the budget is under 50 ms"), "{}", run.out);
    assert!(!run.out.contains("(1 of 3 runs)"), "{}", run.out);
    assert!(project.json("report.json")["files"][0]["checks"][0]["failures"][0]["runs"].is_null());
}

#[test]
fn the_json_report_records_the_verdict() {
    let project = Project::new(&[("checks/a.snag", GOOD), ("checks/b.snag", BAD)]);
    let run = project.snaglist(&["run", "checks", "--seed", "9", "--json", "report.json"]);
    assert_eq!(run.code, 1);
    let report = project.json("report.json");
    assert_eq!(report["tool"], "snaglist");
    assert_eq!(report["seed"], "9");
    assert_eq!(report["passed"], false);
    assert_eq!(report["summary"]["checks"], 2);
    assert_eq!(report["summary"]["failed"], 1);
    assert_eq!(report["seal"]["status"], "none");
    let failed = &report["files"][1]["checks"][0];
    assert_eq!(report["files"][1]["path"], "checks/b.snag");
    assert_eq!(failed["name"], "prints five");
    assert_eq!(failed["passed"], false);
    assert_eq!(failed["runs"], 1);
    assert_eq!(failed["failures"][0]["line"], 3);
    assert_eq!(
        failed["failures"][0]["message"],
        "stdout was \"4\", expected \"5\""
    );
    assert_eq!(failed["failures"][0]["runs"], 1);
    assert!(failed["time_ms"]["max"].as_f64().unwrap() > 0.0);
    assert!(failed["peak_memory_bytes"].as_u64().unwrap() > 0);
}

#[test]
fn the_same_seed_replays_the_same_inputs() {
    let source = concat!(
        "check \"x\"\n",
        " given n: int 0..1000000000\n",
        " cases 4\n",
        " run `echo {n}`\n",
        " expect stdout not matches /^[1-9]\\d{0,8}$/\n",
    );
    let project = Project::new(&[("checks/a.snag", source)]);
    project.snaglist(&["run", "checks", "--seed", "5", "--json", "one.json"]);
    project.snaglist(&["run", "checks", "--seed", "5", "--json", "two.json"]);
    project.snaglist(&["run", "checks", "--json", "fresh.json"]);
    let input = |name: &str| {
        project.json(name)["files"][0]["checks"][0]["failures"][0]["inputs"]["n"].clone()
    };
    assert!(input("one.json").is_string());
    assert_eq!(input("one.json"), input("two.json"));
    assert_ne!(input("one.json"), input("fresh.json"));
}

// ---- seal ----

#[test]
fn sealing_writes_a_lock_and_a_later_run_reports_it_intact() {
    let project = Project::new(&[("checks/a.snag", GOOD)]);
    let unsealed = project.snaglist(&["run", "checks"]);
    assert!(unsealed.out.contains("seal: none"), "{}", unsealed.out);

    let seal = project.snaglist(&["seal", "checks"]);
    assert_eq!(seal.code, 0, "{}{}", seal.out, seal.err);
    assert!(seal.out.contains("Sealed 1 file"), "{}", seal.out);
    let fingerprint = fingerprint_in(&seal.out);
    assert!(project.root.join("snaglist.lock").exists());

    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(
        run.out
            .contains(&format!("seal: intact, fingerprint {fingerprint}")),
        "{}",
        run.out
    );
}

#[test]
fn a_check_edited_after_sealing_stops_the_run() {
    let project = Project::new(&[("checks/a.snag", BAD)]);
    project.snaglist(&["seal", "checks"]);
    // The easy way to make a failing check pass: weaken the check.
    project.write(
        "checks/a.snag",
        "check \"prints five\"\n run `echo 4`\n expect stdout is \"4\"\n",
    );
    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 3, "{}{}", run.out, run.err);
    assert!(
        run.err
            .contains("checks/a.snag changed after it was sealed"),
        "{}",
        run.err
    );
    assert!(!run.out.contains("PASS"), "nothing should run: {}", run.out);
}

#[test]
fn a_check_added_or_deleted_after_sealing_stops_the_run() {
    let project = Project::new(&[("checks/a.snag", GOOD), ("checks/b.snag", BAD)]);
    project.snaglist(&["seal", "checks"]);

    std::fs::remove_file(project.root.join("checks/b.snag")).unwrap();
    let deleted = project.snaglist(&["run", "checks"]);
    assert_eq!(deleted.code, 3, "{}{}", deleted.out, deleted.err);
    assert!(
        deleted
            .err
            .contains("checks/b.snag was sealed but is now missing"),
        "{}",
        deleted.err
    );

    project.write("checks/b.snag", BAD);
    project.write("checks/c.snag", GOOD);
    let added = project.snaglist(&["run", "checks"]);
    assert_eq!(added.code, 3);
    assert!(
        added
            .err
            .contains("checks/c.snag is not covered by the seal"),
        "{}",
        added.err
    );
}

#[test]
fn a_reference_program_named_in_a_seal_line_is_sealed_too() {
    let source = "seal \"ref.sh\"\ncheck \"x\"\n run `echo 5`\n expect stdout is same as `sh {root}/ref.sh`\n";
    let project = Project::new(&[("checks/a.snag", source), ("ref.sh", "echo 5\n")]);
    let seal = project.snaglist(&["seal", "checks"]);
    assert!(seal.out.contains("Sealed 2 files"), "{}", seal.out);
    assert_eq!(project.snaglist(&["run", "checks"]).code, 0);

    project.write("ref.sh", "echo 4\n");
    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 3);
    assert!(
        run.err.contains("ref.sh changed after it was sealed"),
        "{}",
        run.err
    );
}

#[test]
fn resealing_gets_past_the_lock_but_not_past_a_pinned_fingerprint() {
    let project = Project::new(&[("checks/a.snag", BAD)]);
    let pinned = fingerprint_in(&project.snaglist(&["seal", "checks"]).out);
    assert_eq!(
        project
            .snaglist(&["run", "checks", "--expect-seal", &pinned])
            .code,
        1
    );

    // Weaken the check, then seal again to hide it.
    project.write(
        "checks/a.snag",
        "check \"prints five\"\n run `echo 4`\n expect stdout is \"4\"\n",
    );
    project.snaglist(&["seal", "checks"]);
    assert_eq!(project.snaglist(&["run", "checks"]).code, 0);

    let run = project.snaglist(&["run", "checks", "--expect-seal", &pinned]);
    assert_eq!(run.code, 3, "{}{}", run.out, run.err);
    assert!(run.err.contains("--expect-seal"), "{}", run.err);
    assert!(!run.out.contains("PASS"), "nothing should run: {}", run.out);
}

#[test]
fn require_seal_refuses_to_run_unsealed_checks() {
    let project = Project::new(&[("checks/a.snag", GOOD)]);
    let run = project.snaglist(&["run", "checks", "--require-seal"]);
    assert_eq!(run.code, 3, "{}{}", run.out, run.err);
    assert!(run.err.contains("no seal"), "{}", run.err);
}

#[test]
fn sealing_refuses_a_check_file_with_a_mistake_in_it() {
    let project = Project::new(&[("checks/a.snag", "check \"x\"\n")]);
    let seal = project.snaglist(&["seal", "checks"]);
    assert_eq!(seal.code, 2, "{}{}", seal.out, seal.err);
    assert!(!project.root.join("snaglist.lock").exists());
}

#[test]
fn a_seal_of_checks_beside_the_project_holds_no_machine_specific_paths() {
    // The layout of examples/discount: the checks sit next to the project folder.
    let outer = Project::new(&[("checks.snag", GOOD), ("app/keep.txt", "")]);
    let seal = outer.snaglist(&["seal", "checks.snag", "--root", "app"]);
    assert_eq!(seal.code, 0, "{}{}", seal.out, seal.err);
    assert!(
        seal.out.contains("Sealed 1 file in snaglist.lock"),
        "{}",
        seal.out
    );

    let lock = std::fs::read_to_string(outer.root.join("app/snaglist.lock")).unwrap();
    assert!(lock.contains("\"../checks.snag\""), "{lock}");
    assert!(!lock.contains(outer.root.to_str().unwrap()), "{lock}");

    let pinned = fingerprint_in(&seal.out);
    let run = outer.snaglist(&[
        "run",
        "checks.snag",
        "--root",
        "app",
        "--expect-seal",
        &pinned,
    ]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
}

#[test]
fn deleting_the_lock_switches_the_seal_off_unless_one_is_demanded() {
    let project = Project::new(&[("checks/a.snag", GOOD)]);
    let pinned = fingerprint_in(&project.snaglist(&["seal", "checks"]).out);
    std::fs::remove_file(project.root.join("snaglist.lock")).unwrap();

    let plain = project.snaglist(&["run", "checks"]);
    assert_eq!(plain.code, 0, "{}{}", plain.out, plain.err);
    assert!(plain.out.contains("seal: none"), "{}", plain.out);

    assert_eq!(
        project.snaglist(&["run", "checks", "--require-seal"]).code,
        3
    );
    assert_eq!(
        project
            .snaglist(&["run", "checks", "--expect-seal", &pinned])
            .code,
        3
    );
}

// ---- validate and the rest ----

#[test]
fn validate_reads_the_checks_without_running_anything() {
    let marker = "check \"x\"\n in project\n run `touch ran.txt`\n expect exit 0\n";
    let project = Project::new(&[("checks/a.snag", marker), ("checks/b.snag", GOOD)]);
    let run = project.snaglist(&["validate", "checks"]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(run.out.contains("2 files, 2 checks"), "{}", run.out);
    assert!(!project.root.join("ran.txt").exists());

    project.write("checks/c.snag", "check \"y\"\n run `echo`\n");
    let bad = project.snaglist(&["validate", "checks"]);
    assert_eq!(bad.code, 2);
    assert!(bad.err.contains("checks/c.snag:1:1: "), "{}", bad.err);
}

#[test]
fn version_help_and_mistakes_on_the_command_line() {
    let project = Project::new(&[]);
    let version = project.snaglist(&["--version"]);
    assert_eq!(version.code, 0);
    assert_eq!(
        version.out.trim(),
        format!("snaglist {}", env!("CARGO_PKG_VERSION"))
    );

    let help = project.snaglist(&["--help"]);
    assert_eq!(help.code, 0);
    assert!(help.out.contains("snaglist run"), "{}", help.out);

    let nothing = project.snaglist(&[]);
    assert_eq!(nothing.code, 2);
    assert!(nothing.err.contains("snaglist run"), "{}", nothing.err);

    let unknown = project.snaglist(&["run", "--frobnicate"]);
    assert_eq!(unknown.code, 2);
    assert!(unknown.err.contains("--frobnicate"), "{}", unknown.err);

    let no_checks = project.snaglist(&["run"]);
    assert_eq!(no_checks.code, 2);
    assert!(no_checks.err.contains("checks"), "{}", no_checks.err);

    let bad_seed = project.snaglist(&["run", "x.snag", "--seed", "soon"]);
    assert_eq!(bad_seed.code, 2);
    assert!(bad_seed.err.contains("--seed"), "{}", bad_seed.err);
}

// ---- services ----

/// A small service. It writes its process id to the file named second, and
/// makes a file ending in ".busy" when a request for /hang arrives.
const SERVICE: &str = r#"import http.server, os, sys, time
with open(sys.argv[2], "w") as f:
    f.write(str(os.getpid()))
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/hang":
            open(sys.argv[2] + ".busy", "w").close()
            time.sleep(60)
        body = b'{"ok": true}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
"#;

const SERVE: &str = "serve `python3 {root}/svc.py {port} {root}/pid`\n\n";

#[test]
fn a_file_with_a_service_runs_from_the_command_line() {
    let checks = format!(
        "{SERVE}check \"answers\"\n request GET \"/\"\n expect status 200\n expect body json \"ok\" is true\n\
         \ncheck \"is missing\"\n request GET \"/\"\n expect status 404\n"
    );
    let project = Project::new(&[("svc.py", SERVICE), ("checks/api.snag", &checks)]);
    let run = project.snaglist(&["run", "checks", "--json", "report.json"]);
    assert_eq!(run.code, 1, "{}{}", run.out, run.err);
    assert!(run.out.contains("PASS  answers  (1 run, "), "{}", run.out);
    assert!(run.out.contains("FAIL  is missing"), "{}", run.out);
    assert!(
        run.out
            .contains("status was 200, expected 404; body: \"{\\\"ok\\\": true}\""),
        "{}",
        run.out
    );
    let report = project.json("report.json");
    let checks = &report["files"][0]["checks"];
    assert_eq!(checks[0]["passed"], true);
    assert_eq!(checks[1]["passed"], false);

    // Nothing the run started is still there.
    let pid: i32 = std::fs::read_to_string(project.path("pid"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(gone(pid), "the service is still running");
}

#[test]
fn a_service_that_cannot_start_fails_its_checks_and_says_why() {
    let checks = "serve `python3 {root}/missing.py {port}`\n\ncheck \"answers\"\n request GET \"/\"\n expect status 200\n";
    let project = Project::new(&[("checks/api.snag", checks)]);
    let run = project.snaglist(&["run", "checks"]);
    assert_eq!(run.code, 1, "{}{}", run.out, run.err);
    assert!(run.out.contains("FAIL  answers"), "{}", run.out);
    assert!(run.out.contains("the service did not start"), "{}", run.out);
    assert!(run.out.contains("missing.py"), "{}", run.out);
}

// ---- stopping part-way ----

fn gone(pid: i32) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        // SAFETY: signal 0 sends nothing; it only asks whether the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn wait_for_file(path: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        // An empty file may be one that is still being written.
        match std::fs::read_to_string(path) {
            Ok(text) if !text.is_empty() || path.ends_with(".busy") => return text,
            _ if std::time::Instant::now() >= deadline => panic!("{path} never appeared"),
            _ => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
}

/// Starts a run, waits for the file that shows it is in the middle of its
/// work, sends it the signal and returns how it ended.
fn stopped_part_way(project: &Project, signal: i32, busy: &str) -> Run {
    stopped_and_timed(project, signal, busy).0
}

/// Like [`stopped_part_way`], and also says how long the run took to end
/// once it had the signal.
fn stopped_and_timed(project: &Project, signal: i32, busy: &str) -> (Run, std::time::Duration) {
    std::fs::create_dir_all(project.root.join("tmp")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_snaglist"))
        .args(["run", "checks"])
        .current_dir(&project.root)
        .env("TMPDIR", project.root.join("tmp"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&project.path(busy));
    // SAFETY: a plain system call on a process this test started.
    unsafe {
        libc::kill(child.id() as i32, signal);
    }
    let signalled = std::time::Instant::now();
    let deadline = signalled + std::time::Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("snaglist was still running 60 s after the signal");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let took = signalled.elapsed();
    let output = child.wait_with_output().unwrap();
    let run = Run {
        code: output
            .status
            .code()
            .expect("snaglist should exit, not be killed"),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    (run, took)
}

fn work_folders_left(project: &Project) -> Vec<String> {
    std::fs::read_dir(project.root.join("tmp"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

const HANGING_REQUEST: &str = "check \"hangs\"\n timeout 50 s\n request GET \"/hang\"\n expect status 200\n\
     \ncheck \"is never reached\"\n request GET \"/\"\n expect status 200\n";

#[test]
fn ctrl_c_stops_the_service_and_leaves_nothing_behind() {
    let checks = format!("{SERVE}{HANGING_REQUEST}");
    let project = Project::new(&[("svc.py", SERVICE), ("checks/api.snag", &checks)]);
    let run = stopped_part_way(&project, libc::SIGINT, "pid.busy");
    assert_eq!(run.code, 130, "{}{}", run.out, run.err);
    assert!(run.err.contains("interrupted"), "{}", run.err);
    assert!(!run.out.contains("is never reached"), "{}", run.out);

    let pid: i32 = wait_for_file(&project.path("pid")).parse().unwrap();
    assert!(gone(pid), "the service is still running");
    assert_eq!(work_folders_left(&project), Vec::<String>::new());
}

#[test]
fn a_request_to_end_stops_the_service_too() {
    let checks = format!("{SERVE}{HANGING_REQUEST}");
    let project = Project::new(&[("svc.py", SERVICE), ("checks/api.snag", &checks)]);
    let run = stopped_part_way(&project, libc::SIGTERM, "pid.busy");
    assert_eq!(run.code, 143, "{}{}", run.out, run.err);

    let pid: i32 = wait_for_file(&project.path("pid")).parse().unwrap();
    assert!(gone(pid), "the service is still running");
}

#[test]
fn ctrl_c_stops_a_program_and_what_it_started() {
    let slow =
        "#!/bin/sh\nsleep 60 &\necho $! > \"$1.child\"\necho $$ > \"$1\"\n: > \"$1.busy\"\nwait\n";
    let checks = "check \"is slow\"\n timeout 50 s\n run `./slow {root}/pid`\n expect exit 0\n\
                  \ncheck \"is never reached\"\n run `echo hello`\n expect exit 0\n";
    let project = Project::new(&[("slow", slow), ("checks/a.snag", checks)]);
    let run = stopped_part_way(&project, libc::SIGINT, "pid.busy");
    assert_eq!(run.code, 130, "{}{}", run.out, run.err);
    assert!(run.err.contains("interrupted"), "{}", run.err);
    assert!(!run.out.contains("is never reached"), "{}", run.out);

    for file in ["pid", "pid.child"] {
        let pid: i32 = wait_for_file(&project.path(file)).trim().parse().unwrap();
        assert!(gone(pid), "the process in {file} is still running");
    }
    assert_eq!(work_folders_left(&project), Vec::<String>::new());
}

#[test]
fn after_ctrl_c_the_runs_still_to_come_are_not_started() {
    // The first of 20,000 runs hangs. Were the others still started after
    // the signal, only to be stopped at once, ending would take far longer.
    let slow = "#!/bin/sh\n: > \"$1.busy\"\nsleep 60\n";
    let checks = "check \"is slow\"\n given n: int 1..1000000\n cases 20000\n timeout 50 s\n \
                  run `./slow {root}/pid {n}`\n expect exit 0\n";
    let project = Project::new(&[("slow", slow), ("checks/a.snag", checks)]);
    let (run, took) = stopped_and_timed(&project, libc::SIGINT, "pid.busy");
    assert_eq!(run.code, 130, "{}{}", run.out, run.err);
    assert!(
        took < std::time::Duration::from_secs(3),
        "took {took:?} to end after the signal"
    );
}

// ---- choosing checks, sharing the work, containing the programs ----

const THREE: &str = "check \"alpha one\"\n run `echo 1`\n expect stdout is \"1\"\n\
check \"beta two\"\n run `echo 2`\n expect stdout is \"3\"\n\
check \"Alpha three\"\n run `echo 3`\n expect stdout is \"3\"\n";

#[test]
fn only_runs_the_checks_it_names() {
    let project = Project::new(&[("checks.snag", THREE)]);
    let run = project.snaglist(&[
        "run",
        "checks.snag",
        "--only",
        "ALPHA",
        "--json",
        "out.json",
    ]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(
        run.out.contains("only: 2 of 3 checks chosen"),
        "{}",
        run.out
    );
    assert!(run.out.contains("alpha one"), "{}", run.out);
    assert!(run.out.contains("Alpha three"), "{}", run.out);
    assert!(!run.out.contains("beta two"), "{}", run.out);
    assert!(run.out.contains("2 checks passed"), "{}", run.out);
    assert!(
        run.out.contains("1 check was left out by --only"),
        "{}",
        run.out
    );
    let json = project.json("out.json");
    assert_eq!(json["summary"]["checks"], 2);
    assert_eq!(json["summary"]["left_out"], 1);
    assert_eq!(json["contained"], false);

    let both = project.snaglist(&["run", "checks.snag", "--only", "one", "--only", "two"]);
    assert_eq!(both.code, 1, "{}{}", both.out, both.err);
    assert!(both.out.contains("1 of 2 checks failed"), "{}", both.out);
}

#[test]
fn only_that_matches_nothing_is_a_mistake() {
    let project = Project::new(&[("checks.snag", THREE)]);
    let run = project.snaglist(&["run", "checks.snag", "--only", "gamma"]);
    assert_eq!(run.code, 2, "{}{}", run.out, run.err);
    assert!(
        run.err.contains("--only matched none of the 3 checks"),
        "{}",
        run.err
    );
    assert!(run.out.is_empty(), "{}", run.out);
}

#[test]
fn jobs_must_be_a_sensible_number() {
    let project = Project::new(&[("checks.snag", GOOD)]);
    for bad in ["0", "many", "33"] {
        let run = project.snaglist(&["run", "checks.snag", "--jobs", bad]);
        assert_eq!(run.code, 2, "{bad}: {}{}", run.out, run.err);
        assert!(
            run.err.contains("--jobs needs a number from 1 to 32"),
            "{}",
            run.err
        );
    }
}

#[test]
fn the_report_reads_the_same_however_many_jobs() {
    let mut checks = String::new();
    for number in 0..12 {
        // Later checks finish first, so order of finishing is not order of writing.
        let nap = 0.24 - 0.02 * f64::from(number);
        checks.push_str(&format!(
            "check \"number {number}\"\n run `sh {{root}}/nap.sh {nap} {number}`\n expect stdout is \"{}\"\n",
            number - number % 3
        ));
    }
    let project = Project::new(&[
        ("checks.snag", &checks),
        ("nap.sh", "sleep \"$1\"\necho \"$2\"\n"),
    ]);
    // Times and sizes differ from run to run; everything else must not.
    let steady = |text: &str| -> String {
        text.lines()
            .map(|line| {
                line.split("  (1 run")
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let alone = project.snaglist(&["run", "checks.snag", "--seed", "5", "--jobs", "1"]);
    let together = project.snaglist(&["run", "checks.snag", "--seed", "5", "--jobs", "6"]);
    assert_eq!(alone.code, 1, "{}{}", alone.out, alone.err);
    assert_eq!(together.code, 1, "{}{}", together.out, together.err);
    assert!(alone.out.contains("8 of 12 checks failed"), "{}", alone.out);
    assert_eq!(steady(&together.out), steady(&alone.out));
}

#[test]
fn text_that_would_reorder_a_report_is_shown_as_codes() {
    let project = Project::new(&[
        (
            "checks.snag",
            "check \"plain\"\n run `python3 {root}/odd.py`\n expect stdout is \"ok\"\n",
        ),
        (
            "odd.py",
            "print(chr(0x202e) + 'desrever' + chr(0x2066) + ' ' + chr(27) + '[2Jok')\n",
        ),
    ]);
    let run = project.snaglist(&["run", "checks.snag"]);
    assert_eq!(run.code, 1, "{}{}", run.out, run.err);
    assert!(
        run.out.contains(r"\u{202e}desrever\u{2066} \u{1b}[2Jok"),
        "{}",
        run.out
    );
    for hidden in [
        char::from_u32(0x202e).unwrap(),
        char::from_u32(0x2066).unwrap(),
        char::from(27),
    ] {
        assert!(!run.out.contains(hidden), "{:?} got through", hidden);
    }
}

#[cfg(target_os = "linux")]
const ESCAPES: &str = "check \"writes in its own folder\"\n run `sh {root}/write.sh made.txt`\n expect exit 0\n expect file \"made.txt\" exists\n\
check \"writes in the project\"\n run `sh {root}/write.sh {root}/planted.txt`\n expect exit 0\n\
check \"deletes from the project\"\n run `rm {root}/keep.txt`\n expect exit 0\n\
check \"can still read the project\"\n run `cat {root}/keep.txt`\n expect stdout is \"kept\"\n";

#[cfg(target_os = "linux")]
#[test]
fn contained_programs_cannot_write_outside_their_own_folder() {
    if !snaglist::cage::supported() {
        // A kernel without Landlock: there is nothing to test here.
        return;
    }
    let files = [
        ("checks.snag", ESCAPES),
        ("write.sh", "echo written > \"$1\"\n"),
        ("keep.txt", "kept\n"),
    ];
    let project = Project::new(&files);
    let run = project.snaglist(&["run", "checks.snag", "--contain", "--jobs", "1"]);
    assert_eq!(run.code, 1, "{}{}", run.out, run.err);
    assert!(run.out.contains("contained:"), "{}", run.out);
    assert!(
        run.out.contains("PASS  writes in its own folder"),
        "{}",
        run.out
    );
    assert!(
        run.out.contains("FAIL  writes in the project"),
        "{}",
        run.out
    );
    assert!(
        run.out.contains("FAIL  deletes from the project"),
        "{}",
        run.out
    );
    assert!(
        run.out.contains("PASS  can still read the project"),
        "{}",
        run.out
    );
    assert!(!project.root.join("planted.txt").exists());
    assert!(project.root.join("keep.txt").exists());

    // Without it, the same checks do what they say.
    let free = Project::new(&files);
    let run = free.snaglist(&["run", "checks.snag", "--jobs", "1"]);
    assert!(
        run.out.contains("PASS  writes in the project"),
        "{}",
        run.out
    );
    assert!(free.root.join("planted.txt").exists());
    assert!(!free.root.join("keep.txt").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_contained_service_cannot_write_outside_its_own_folder() {
    if !snaglist::cage::supported() {
        // A kernel without Landlock: there is nothing to test here.
        return;
    }
    const SERVICE: &str = r#"import http.server, sys
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        try:
            open(sys.argv[2] + "/planted.txt", "w").write("x")
            body = b"wrote"
        except OSError:
            body = b"refused"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
"#;
    let project = Project::new(&[
        (
            "checks.snag",
            "serve `python3 {root}/service.py {port} {root}`\ncheck \"asks\"\n request GET \"/\"\n expect body is \"refused\"\n",
        ),
        ("service.py", SERVICE),
    ]);
    let run = project.snaglist(&["run", "checks.snag", "--contain"]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(!project.root.join("planted.txt").exists());
}

#[test]
fn a_memory_budget_is_not_spoiled_by_the_output_of_the_checks_beside_it() {
    let project = Project::new(&[
        (
            "checks.snag",
            "check \"prints a lot\"\n given n: int 1..9\n cases 8\n run `python3 {root}/big.py {n}`\n expect stdout contains \"xxx\"\n\
check \"small\"\n given n: int 1..9\n cases 20\n run `sleep 0`\n budget memory under 8 MB\n",
        ),
        ("big.py", "import sys\nsys.stdout.write('x' * 12000000)\n"),
    ]);
    let run = project.snaglist(&["run", "checks.snag", "--jobs", "4"]);
    assert_eq!(run.code, 0, "{}{}", run.out, run.err);
    assert!(run.out.contains("2 checks passed"), "{}", run.out);
}
