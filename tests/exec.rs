use snaglist::exec::{Exit, Launch, Outcome, launch};
use std::time::Duration;

fn spec(program: &str, args: &[&str]) -> Launch {
    Launch {
        program: program.to_string(),
        args: args.iter().map(|a| a.to_string()).collect(),
        stdin: Vec::new(),
        env: vec![("PATH".to_string(), std::env::var("PATH").unwrap())],
        cwd: std::env::temp_dir(),
        timeout: Duration::from_secs(20),
    }
}

fn sh(script: &str) -> Launch {
    spec("/bin/sh", &["-c", script])
}

fn run(spec: &Launch) -> Outcome {
    launch(spec).expect("the program should start")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn captures_stdout_stderr_and_the_exit_code() {
    let outcome = run(&sh("echo out; echo err >&2; exit 3"));
    assert_eq!(text(&outcome.stdout), "out\n");
    assert_eq!(text(&outcome.stderr), "err\n");
    assert_eq!(outcome.exit, Exit::Code(3));
    assert!(!outcome.truncated);
}

#[test]
fn feeds_stdin_to_the_program() {
    let mut cat = spec("/bin/cat", &[]);
    cat.stdin = b"hello\nworld".to_vec();
    assert_eq!(text(&run(&cat).stdout), "hello\nworld");
}

#[test]
fn the_environment_is_exactly_what_was_given() {
    let mut env = spec("/usr/bin/env", &[]);
    env.env = vec![("ONLY".to_string(), "1".to_string())];
    assert_eq!(text(&run(&env).stdout), "ONLY=1\n");
}

#[test]
fn runs_in_the_given_folder() {
    let folder = std::env::temp_dir().canonicalize().unwrap();
    let mut pwd = spec("/bin/pwd", &["-P"]);
    pwd.cwd = folder.clone();
    assert_eq!(text(&run(&pwd).stdout).trim_end(), folder.to_str().unwrap());
}

#[test]
fn death_by_signal_is_reported_as_a_signal() {
    let outcome = run(&sh("kill -SEGV $$"));
    assert_eq!(outcome.exit, Exit::Signal(11));
}

#[test]
fn a_timeout_stops_the_program_and_its_children() {
    let mut slow = sh("sleep 30 & sleep 30");
    slow.timeout = Duration::from_millis(300);
    let outcome = run(&slow);
    assert_eq!(outcome.exit, Exit::TimedOut);
    assert!(
        outcome.wall < Duration::from_secs(5),
        "took {:?}",
        outcome.wall
    );
}

#[test]
fn a_child_left_running_does_not_hold_the_run_open() {
    let started = std::time::Instant::now();
    let outcome = run(&sh("sleep 30 & echo done"));
    assert_eq!(outcome.exit, Exit::Code(0));
    assert_eq!(text(&outcome.stdout), "done\n");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn wall_time_covers_the_whole_run() {
    let outcome = run(&spec("/bin/sleep", &["0.3"]));
    assert!(
        outcome.wall >= Duration::from_millis(290),
        "took {:?}",
        outcome.wall
    );
    assert!(
        outcome.wall < Duration::from_secs(3),
        "took {:?}",
        outcome.wall
    );
}

#[test]
fn peak_memory_follows_what_the_program_allocates() {
    const MB: u64 = 1024 * 1024;
    let small = run(&spec("/bin/sleep", &["0"]));
    assert!(
        small.peak_memory_bytes > 100 * 1024,
        "sleep used {} bytes",
        small.peak_memory_bytes
    );
    assert!(
        small.peak_memory_bytes < 50 * MB,
        "sleep used {} bytes",
        small.peak_memory_bytes
    );

    // 200 MB of written memory, so the pages are really held.
    let big = run(&spec(
        "python3",
        &[
            "-c",
            "b = bytearray(b'x') * (200 * 1024 * 1024); print(len(b))",
        ],
    ));
    assert_eq!(big.exit, Exit::Code(0), "{}", text(&big.stderr));
    assert!(
        big.peak_memory_bytes >= 200 * MB,
        "python used {} bytes",
        big.peak_memory_bytes
    );
    assert!(
        big.peak_memory_bytes < 400 * MB,
        "python used {} bytes",
        big.peak_memory_bytes
    );
}

#[test]
fn a_program_that_does_not_exist_is_an_error_not_a_crash() {
    let problem = launch(&spec("/no/such/program", &[])).unwrap_err();
    assert!(problem.contains("/no/such/program"), "{problem}");
}

#[test]
fn large_output_is_read_without_stalling() {
    let outcome = run(&sh("head -c 2000000 /dev/zero"));
    assert_eq!(outcome.stdout.len(), 2_000_000);
    assert_eq!(outcome.exit, Exit::Code(0));
}

#[test]
fn input_the_program_never_reads_does_not_stall_the_run() {
    let mut ignore = spec("/bin/sleep", &["0"]);
    ignore.stdin = vec![b'x'; 2_000_000];
    assert_eq!(run(&ignore).exit, Exit::Code(0));
}

#[test]
fn output_past_the_limit_is_cut_and_flagged() {
    let over = snaglist::exec::OUTPUT_LIMIT + 1000;
    let outcome = run(&sh(&format!("head -c {over} /dev/zero")));
    assert!(outcome.truncated);
    assert_eq!(outcome.stdout.len(), snaglist::exec::OUTPUT_LIMIT);
    assert_eq!(outcome.exit, Exit::Code(0));
}
