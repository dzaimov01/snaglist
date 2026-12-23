//! Running inputs side by side, and what a planted secret is recognised as.

use snaglist::parse;
use snaglist::runner::{CheckResult, Options, Pool, run_check, run_check_with, runs_alone};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Folder(PathBuf);

impl Folder {
    fn new(files: &[(&str, &str)]) -> Folder {
        let path = std::env::temp_dir().join(format!(
            "snaglist-parallel-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).unwrap();
        for (name, body) in files {
            std::fs::write(path.join(name), body).unwrap();
        }
        Folder(path.canonicalize().unwrap())
    }

    fn options(&self) -> Options {
        Options {
            root: self.0.clone(),
            seed: 7,
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn one(source: &str, folder: &Folder, jobs: usize) -> CheckResult {
    let suite = parse(source).unwrap();
    run_check_with(&suite.checks[0], &folder.options(), &Pool::new(jobs))
}

#[test]
fn side_by_side_finds_what_one_at_a_time_finds() {
    let folder = Folder::new(&[]);
    let source = "check \"small\"\n given n: int 0..100\n cases 30\n repeat 2\n run `test {n} -lt 50`\n expect exit 0\n";
    let suite = parse(source).unwrap();
    let alone = run_check(&suite.checks[0], &folder.options());
    let together = one(source, &folder, 4);

    assert!(!alone.passed);
    assert_eq!(together.runs, 60);
    assert_eq!(together.runs, alone.runs);
    assert_eq!(together.failures, alone.failures);
    assert_eq!(together.notes, alone.notes);
}

#[test]
fn inputs_really_run_at_the_same_time() {
    let folder = Folder::new(&[]);
    let source = "check \"slow\"\n given n: int 1..9\n cases 8\n run `sleep 0.4`\n expect exit 0\n";
    let started = Instant::now();
    let result = one(source, &folder, 4);
    let took = started.elapsed();

    assert!(result.passed, "{:?}", result.failures);
    assert_eq!(result.runs, 8);
    // One at a time, eight runs of 0.4 s take 3.2 s.
    assert!(took < Duration::from_millis(2400), "took {took:?}");
}

#[test]
fn a_budget_keeps_a_check_to_itself() {
    let folder = Folder::new(&[]);
    let source =
        "check \"timed\"\n given n: int 1..9\n cases 4\n run `sleep 0.3`\n budget time under 5 s\n";
    let suite = parse(source).unwrap();
    assert!(runs_alone(&suite.checks[0]));

    let started = Instant::now();
    let result = one(source, &folder, 4);
    assert!(result.passed, "{:?}", result.failures);
    assert!(
        started.elapsed() >= Duration::from_millis(1200),
        "the runs overlapped"
    );

    let in_project = parse("check \"p\"\n in project\n run `true`\n expect exit 0\n").unwrap();
    assert!(runs_alone(&in_project.checks[0]));
    let sized = parse("check \"p\"\n run `true`\n budget memory under 1 GB\n").unwrap();
    assert!(runs_alone(&sized.checks[0]));
    let plain = parse("check \"p\"\n run `true`\n expect exit 0\n").unwrap();
    assert!(!runs_alone(&plain.checks[0]));
}

const LEAK: &str = r#"import base64, os, sys
key = os.environ["API_KEY"].encode()
how = sys.argv[1]
if how == "base64":
    print("Authorization: Basic " + base64.b64encode(b"user:" + key).decode())
elif how == "urlsafe":
    print(base64.urlsafe_b64encode(bytes([255, 254]) + key + bytes([251, 255])).decode())
elif how == "hex":
    print("debug " + key.hex().upper())
elif how == "reversed":
    print(key[::-1].decode())
elif how == "part":
    print(key[:20].decode())
"#;

fn leak(how: &str) -> CheckResult {
    let folder = Folder::new(&[("leak.py", LEAK)]);
    let source = format!(
        "check \"leak\"\n secret API_KEY\n run `python3 {{root}}/leak.py {how}`\n expect exit 0\n"
    );
    one(&source, &folder, 1)
}

#[test]
fn a_secret_printed_in_another_form_is_still_a_leak() {
    for (how, said) in [
        (
            "base64",
            "the secret API_KEY appeared in stdout, base64-encoded",
        ),
        (
            "urlsafe",
            "the secret API_KEY appeared in stdout, base64-encoded",
        ),
        ("hex", "the secret API_KEY appeared in stdout, hex-encoded"),
        (
            "reversed",
            "the secret API_KEY appeared in stdout, reversed",
        ),
    ] {
        let result = leak(how);
        assert_eq!(result.failures.len(), 1, "{how}: {:?}", result.failures);
        assert_eq!(result.failures[0].message, said, "{how}");
    }
}

#[test]
fn part_of_a_secret_is_not_reported() {
    let result = leak("part");
    assert!(result.passed, "{:?}", result.failures);
}
