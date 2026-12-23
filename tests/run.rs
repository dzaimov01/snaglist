use snaglist::parse;
use snaglist::runner::{CheckResult, Options, run_check, time_stats};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A throwaway project folder holding the programs under test.
struct Project {
    root: PathBuf,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        let root = std::env::temp_dir().join(format!(
            "snaglist-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).unwrap();
        for (name, body) in files {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Project {
            root: root.canonicalize().unwrap(),
        }
    }

    fn empty() -> Project {
        Project::new(&[])
    }

    fn check(&self, source: &str) -> CheckResult {
        self.check_seeded(source, 7)
    }

    fn check_seeded(&self, source: &str, seed: u64) -> CheckResult {
        let suite = parse(source).unwrap_or_else(|e| panic!("the check should parse: {e}"));
        run_check(
            &suite.checks[0],
            &Options {
                root: self.root.clone(),
                seed,
            },
        )
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn messages(result: &CheckResult) -> String {
    result
        .failures
        .iter()
        .map(|f| f.message.clone())
        .collect::<Vec<_>>()
        .join(" | ")
}

fn assert_passes(result: &CheckResult) {
    assert!(
        result.passed,
        "should pass, but: {} {:?}",
        messages(result),
        result.notes
    );
    assert!(result.failures.is_empty());
}

fn assert_fails_with(result: &CheckResult, wanted: &str) {
    assert!(!result.passed, "should fail");
    assert!(
        messages(result).contains(wanted),
        "wanted {wanted:?} in: {}",
        messages(result)
    );
}

const CALC: &str = "import sys\nprint(int(sys.argv[2]) + int(sys.argv[3]))\n";
const TABLE: &str = "import sys\nknown = {('2', '3'): 5, ('10', '20'): 30}\nprint(known.get((sys.argv[2], sys.argv[3]), 0))\n";
const COUNTER: &str =
    "n=$(cat \"$1\" 2>/dev/null || echo 0)\nn=$((n + 1))\necho $n > \"$1\"\necho \"run $n\"\n";
const FLAKY: &str =
    "n=$(cat \"$1\" 2>/dev/null || echo 0)\nn=$((n + 1))\necho $n > \"$1\"\nexit $((n % 2))\n";
const ENV: &str = concat!(
    "echo \"user=${USER:-unset}\"\n",
    "echo \"mode=${MODE:-unset}\"\n",
    "echo \"files=$(ls -A | wc -l | tr -d ' ')\"\n",
    "if [ \"$HOME\" = \"$(pwd -P)\" ]; then echo home=work; else echo home=other; fi\n",
);

// ---- correctness ----

#[test]
fn a_check_whose_expectations_hold_passes() {
    let result = Project::empty()
        .check("check \"five\"\n run `echo 5`\n expect exit 0\n expect stdout is \"5\"\n");
    assert_passes(&result);
    assert_eq!(result.name, "five");
    assert_eq!(result.runs, 1);
}

#[test]
fn wrong_output_fails_and_says_what_was_printed() {
    let result = Project::empty().check("check \"five\"\n run `echo 4`\n expect stdout is \"5\"\n");
    assert_fails_with(&result, "stdout was \"4\", expected \"5\"");
    assert_eq!(result.failures[0].line, 3);
    assert_eq!(result.failures[0].count, Some(1));
}

#[test]
fn a_wrong_exit_code_fails() {
    let result = Project::empty().check("check \"x\"\n run `sh -c \"exit 3\"`\n expect exit 0\n");
    assert_fails_with(&result, "exit code was 3, expected 0");
}

#[test]
fn being_killed_by_a_signal_is_not_a_clean_exit() {
    let result =
        Project::empty().check("check \"x\"\n run `sh -c \"kill -TERM $$\"`\n expect exit 0\n");
    assert_fails_with(&result, "signal 15");
}

#[test]
fn expect_exit_not_zero_holds_for_a_failing_program() {
    let project = Project::empty();
    assert_passes(&project.check("check \"x\"\n run `sh -c \"exit 2\"`\n expect exit not 0\n"));
    let result = project.check("check \"x\"\n run `sh -c \"exit 0\"`\n expect exit not 0\n");
    assert_fails_with(&result, "exit code was 0, which it must not be");
}

#[test]
fn contains_matches_and_empty_are_checked() {
    let project = Project::empty();
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " run `echo order 42 shipped`\n",
        " expect stdout contains \"42\"\n",
        " expect stdout matches /^order \\d+ shipped$/\n",
        " expect stdout not contains \"error\"\n",
        " expect stderr is empty\n",
        " expect output contains \"shipped\"\n",
    )));
    assert_fails_with(
        &project.check("check \"x\"\n run `echo order 42`\n expect stdout contains \"shipped\"\n"),
        "stdout does not contain \"shipped\"",
    );
    assert_fails_with(
        &project.check(
            "check \"x\"\n run `echo Traceback`\n expect stdout not contains \"Traceback\"\n",
        ),
        "stdout contains \"Traceback\"",
    );
    assert_fails_with(
        &project.check("check \"x\"\n run `echo abc`\n expect stdout matches /^\\d+$/\n"),
        "does not match",
    );
    assert_fails_with(
        &project.check("check \"x\"\n run `echo abc`\n expect stdout is empty\n"),
        "stdout is not empty",
    );
}

#[test]
fn json_values_are_checked_by_path() {
    let project = Project::new(&[(
        "json.sh",
        "echo '{\"items\":[{\"id\":7}],\"name\":\"ada\",\"ok\":true,\"gone\":null}'\n",
    )]);
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " run `sh {root}/json.sh`\n",
        " expect stdout json \"items[0].id\" is 7\n",
        " expect stdout json \"name\" is \"ada\"\n",
        " expect stdout json \"ok\" is true\n",
        " expect stdout json \"gone\" is null\n",
        " expect stdout json \"name\" is not \"bob\"\n",
    )));
    assert_fails_with(
        &project.check(
            "check \"x\"\n run `sh {root}/json.sh`\n expect stdout json \"name\" is \"bob\"\n",
        ),
        "\"ada\"",
    );
    assert_fails_with(
        &project.check(
            "check \"x\"\n run `sh {root}/json.sh`\n expect stdout json \"items[3].id\" is 7\n",
        ),
        "no value at items[3].id",
    );
    assert_fails_with(
        &project.check("check \"x\"\n run `echo hello`\n expect stdout json \"name\" is \"ada\"\n"),
        "not valid JSON",
    );
}

#[test]
fn files_the_program_writes_are_checked_in_its_own_folder() {
    let project = Project::new(&[("writer.sh", "echo done > out.txt\n")]);
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " run `sh {root}/writer.sh`\n",
        " expect file \"out.txt\" exists\n",
        " expect file \"out.txt\" contains \"done\"\n",
        " expect file \"out.txt\" is \"done\"\n",
        " expect file \"other.txt\" not exists\n",
    )));
    assert!(
        !project.root.join("out.txt").exists(),
        "the program wrote into the project folder"
    );
    assert_fails_with(
        &project.check("check \"x\"\n run `sh {root}/writer.sh`\n expect file \"missing.txt\" contains \"x\"\n"),
        "missing.txt does not exist",
    );
}

#[test]
fn same_as_compares_with_a_reference_program() {
    let project = Project::new(&[("calc.py", CALC), ("table.py", TABLE)]);
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " run `python3 {root}/table.py add 2 3`\n",
        " expect stdout is same as `python3 {root}/calc.py add 2 3`\n",
    )));
    assert_fails_with(
        &project.check(concat!(
            "check \"x\"\n",
            " run `python3 {root}/table.py add 4 4`\n",
            " expect stdout is same as `python3 {root}/calc.py add 4 4`\n",
        )),
        "stdout was \"0\", but the reference printed \"8\"",
    );
}

#[test]
fn a_reference_that_cannot_run_is_blamed_not_the_program() {
    let result = Project::empty()
        .check("check \"x\"\n run `echo 1`\n expect stdout is same as `./no-such-reference`\n");
    assert_fails_with(&result, "the reference");
}

#[test]
fn a_program_that_cannot_start_fails_with_a_clear_message() {
    let result = Project::empty().check("check \"x\"\n run `./nope`\n expect exit 0\n");
    assert_fails_with(&result, "could not start");
    assert_eq!(result.time_ms, None);
}

// ---- where and how the program runs ----

#[test]
fn the_program_runs_in_an_empty_folder_with_a_stripped_environment() {
    let project = Project::new(&[("env.sh", ENV)]);
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " run `sh {root}/env.sh`\n",
        " expect stdout contains \"user=unset\"\n",
        " expect stdout contains \"files=0\"\n",
        " expect stdout contains \"home=work\"\n",
    )));
}

#[test]
fn pass_env_lets_one_variable_through() {
    let project = Project::new(&[("env.sh", ENV)]);
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " pass env HOME\n",
        " run `sh {root}/env.sh`\n",
        " expect stdout contains \"home=other\"\n",
    )));
}

#[test]
fn env_lines_set_variables() {
    let project = Project::new(&[("env.sh", ENV)]);
    assert_passes(&project.check(concat!(
        "check \"x\"\n",
        " env MODE = \"fast\"\n",
        " run `sh {root}/env.sh`\n",
        " expect stdout contains \"mode=fast\"\n",
    )));
}

#[test]
fn in_project_runs_in_the_project_folder() {
    let project = Project::empty();
    assert_passes(
        &project.check("check \"x\"\n in project\n run `pwd -P`\n expect stdout is \"{root}\"\n"),
    );
}

#[test]
fn by_default_the_program_runs_in_its_work_folder() {
    let result = Project::empty().check("check \"x\"\n run `pwd -P`\n expect stdout is \"{work}\"\n expect stdout not is \"{root}\"\n");
    assert_passes(&result);
}

#[test]
fn a_relative_program_path_points_into_the_project() {
    let project = Project::new(&[("prog.sh", "#!/bin/sh\necho ran\n")]);
    assert_passes(&project.check("check \"x\"\n run `./prog.sh`\n expect stdout is \"ran\"\n"));
}

#[test]
fn stdin_reaches_the_program() {
    let result = Project::empty().check(
        "check \"x\"\n stdin \"a\\nb\\n\"\n run `wc -l`\n expect stdout matches /^\\s*2$/\n",
    );
    assert_passes(&result);
}

// ---- fresh inputs ----

#[test]
fn fresh_inputs_catch_answers_that_were_hard_coded() {
    let project = Project::new(&[("calc.py", CALC), ("table.py", TABLE)]);
    assert_passes(&project.check(
        "check \"fixed\"\n run `python3 {root}/table.py add 2 3`\n expect stdout is \"5\"\n",
    ));

    let result = project.check(concat!(
        "check \"fresh\"\n",
        " given a: int 0..1000\n",
        " given b: int 0..1000\n",
        " cases 8\n",
        " run `python3 {root}/table.py add {a} {b}`\n",
        " expect stdout is same as `python3 {root}/calc.py add {a} {b}`\n",
    ));
    assert_fails_with(&result, "the reference printed");
    let failure = &result.failures[0];
    assert_eq!(
        failure
            .inputs
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    assert!(
        failure.count.unwrap() >= 6,
        "only {:?} of 8 cases failed",
        failure.count
    );
}

#[test]
fn cases_and_repeat_decide_how_often_the_program_runs() {
    let project = Project::empty();
    let twelve = project.check(
        "check \"x\"\n given n: int 1..5\n cases 4\n repeat 3\n run `echo {n}`\n expect exit 0\n",
    );
    assert_eq!(twelve.runs, 12);
    let default =
        project.check("check \"x\"\n given n: int 1..5\n run `echo {n}`\n expect exit 0\n");
    assert_eq!(default.runs, 20);
}

#[test]
fn the_seed_decides_the_inputs() {
    // The edges 0 and 1000000000 pass, so the first failure is a random case.
    let source = concat!(
        "check \"x\"\n",
        " given n: int 0..1000000000\n",
        " cases 4\n",
        " run `echo {n}`\n",
        " expect stdout not matches /^[1-9]\\d{0,8}$/\n",
    );
    let project = Project::empty();
    let first = project.check_seeded(source, 11);
    let again = project.check_seeded(source, 11);
    let other = project.check_seeded(source, 12);
    assert!(!first.passed);
    assert_eq!(first.failures[0].inputs, again.failures[0].inputs);
    assert_ne!(first.failures[0].inputs, other.failures[0].inputs);
}

// ---- security ----

#[test]
fn hostile_text_arrives_as_one_argument_and_never_through_a_shell() {
    let project = Project::new(&[("argc.py", "import sys\nprint(len(sys.argv) - 1)\n")]);
    let result = project.check(concat!(
        "check \"x\"\n",
        " given s: hostile text\n",
        " run `python3 {root}/argc.py {s}`\n",
        " expect stdout is \"1\"\n",
    ));
    assert_passes(&result);
    assert_eq!(result.runs, snaglist::inputs::hostile_texts().len());
}

#[test]
fn hostile_text_finds_the_input_that_kills_the_program() {
    let crashy =
        "import os, sys\nif '../' in sys.argv[1]:\n    os.kill(os.getpid(), 15)\nprint('ok')\n";
    let project = Project::new(&[("crashy.py", crashy)]);
    let result = project.check(concat!(
        "check \"x\"\n",
        " given s: hostile text\n",
        " run `python3 {root}/crashy.py {s}`\n",
        " expect no crash\n",
    ));
    assert_fails_with(&result, "signal 15");
    assert_eq!(result.failures[0].inputs[0].0, "s");
    assert!(
        result.failures[0].inputs[0].1.contains("../"),
        "{:?}",
        result.failures[0].inputs
    );
}

#[test]
fn a_planted_secret_that_shows_up_in_the_output_fails_the_check() {
    let project = Project::new(&[
        ("leak.sh", "echo \"debug: key is $API_KEY\"\n"),
        (
            "careful.sh",
            "if [ -n \"$API_KEY\" ]; then echo has-key; fi\n",
        ),
    ]);
    let leaky =
        project.check("check \"x\"\n secret API_KEY\n run `sh {root}/leak.sh`\n expect exit 0\n");
    assert_fails_with(&leaky, "the secret API_KEY appeared in stdout");

    let careful = project.check("check \"x\"\n secret API_KEY\n run `sh {root}/careful.sh`\n expect stdout is \"has-key\"\n");
    assert_passes(&careful);
}

#[test]
fn a_secret_leaked_to_stderr_is_caught_too() {
    let project = Project::new(&[("leak.sh", "echo \"$API_KEY\" >&2\n")]);
    let result = project.check("check \"x\"\n secret API_KEY\n run `sh {root}/leak.sh`\n");
    assert_fails_with(&result, "the secret API_KEY appeared in stderr");
}

// ---- speed and memory ----

#[test]
fn a_time_budget_fails_when_the_program_is_slower() {
    let project = Project::empty();
    let slow = project.check("check \"x\"\n run `sleep 0.2`\n budget time under 50 ms\n");
    assert_fails_with(&slow, "the budget is under 50 ms");
    assert_eq!(slow.failures[0].line, 3);
    assert!(slow.time_ms.unwrap().max >= 190.0, "{:?}", slow.time_ms);

    assert_passes(&project.check("check \"x\"\n run `sleep 0.2`\n budget time under 5 s\n"));
}

#[test]
fn a_broken_time_budget_names_the_slowest_input() {
    let script = "if [ \"$1\" = 3 ]; then sleep 0.3; fi\n";
    let project = Project::new(&[("slow3.sh", script)]);
    let result = project.check(concat!(
        "check \"x\"\n",
        " given n: int 1..5\n",
        " cases 5\n",
        " run `sh {root}/slow3.sh {n}`\n",
        " budget time under 150 ms\n",
    ));
    // Cases 0 and 1 are the edges 1 and 5; with five cases 3 may not come up,
    // so only judge the input when the budget did break.
    if !result.passed {
        assert_eq!(
            result.failures[0].inputs,
            vec![("n".to_string(), "3".to_string())]
        );
    }
    let forced = project.check("check \"x\"\n given n: one of \"1\", \"3\", \"5\"\n cases 3\n run `sh {root}/slow3.sh {n}`\n budget time under 150 ms\n");
    assert_fails_with(&forced, "the budget is under 150 ms");
    assert_eq!(
        forced.failures[0].inputs,
        vec![("n".to_string(), "3".to_string())]
    );
    assert_eq!(
        forced.failures[0].count, None,
        "a budget is about the whole check, not one run"
    );
}

#[test]
fn a_broken_memory_budget_names_the_hungriest_input() {
    let project = Project::new(&[(
        "hog.py",
        "import sys\nb = bytearray(b'x') * (int(sys.argv[1]) * 1024 * 1024)\n",
    )]);
    let result = project.check(concat!(
        "check \"x\"\n",
        " given mb: one of \"1\", \"120\", \"2\"\n",
        " cases 3\n",
        " run `python3 {root}/hog.py {mb}`\n",
        " budget memory under 60 MB\n",
    ));
    assert_fails_with(&result, "the budget is under 60 MB");
    assert_eq!(
        result.failures[0].inputs,
        vec![("mb".to_string(), "120".to_string())]
    );
    assert_eq!(result.failures[0].count, None);
}

#[test]
fn a_memory_budget_fails_when_the_program_holds_more() {
    let project = Project::empty();
    let hog = "check \"x\"\n run `python3 -c \"b = bytearray(b'x') * (100 * 1024 * 1024)\"`\n";
    let over = project.check(&format!("{hog} budget memory under 50 MB\n"));
    assert_fails_with(&over, "the budget is under 50 MB");
    assert!(
        over.peak_memory_bytes.unwrap() >= 100 * 1024 * 1024,
        "{:?}",
        over.peak_memory_bytes
    );

    assert_passes(&project.check(&format!("{hog} budget memory under 500 MB\n")));
}

#[test]
fn a_timeout_fails_the_check() {
    let result =
        Project::empty().check("check \"x\"\n timeout 200 ms\n run `sleep 5`\n expect exit 0\n");
    assert_fails_with(&result, "timed out after 200 ms");
}

#[test]
fn time_stats_use_nearest_rank_percentiles() {
    let times: Vec<f64> = (1..=100).map(f64::from).rev().collect();
    let stats = time_stats(&times).unwrap();
    assert_eq!(stats.median, 50.0);
    assert_eq!(stats.p95, 95.0);
    assert_eq!(stats.p99, 99.0);
    assert_eq!(stats.max, 100.0);

    let single = time_stats(&[7.0]).unwrap();
    assert_eq!(
        (single.median, single.p95, single.p99, single.max),
        (7.0, 7.0, 7.0, 7.0)
    );
    assert_eq!(time_stats(&[]), None);
}

#[test]
fn a_p95_budget_ignores_the_rare_slow_run() {
    // Run 1 of 20 sleeps; the other 19 are quick.
    let script = concat!(
        "n=$(cat \"$1\" 2>/dev/null || echo 0)\n",
        "n=$((n + 1))\n",
        "echo $n > \"$1\"\n",
        "if [ $n -eq 1 ]; then sleep 0.4; fi\n",
    );
    let project = Project::new(&[("spiky.sh", script)]);
    let p95 = project.check("check \"x\"\n repeat 20\n run `sh {root}/spiky.sh {root}/n1`\n budget time p95 under 300 ms\n");
    assert_passes(&p95);
    let max = project.check(
        "check \"x\"\n repeat 20\n run `sh {root}/spiky.sh {root}/n2`\n budget time under 300 ms\n",
    );
    assert_fails_with(&max, "the budget is under 300 ms");
}

// ---- stability ----

#[test]
fn output_that_changes_between_runs_of_the_same_input_is_not_stable() {
    let project = Project::new(&[("counter.sh", COUNTER)]);
    let result = project.check(concat!(
        "check \"x\"\n",
        " repeat 3\n",
        " run `sh {root}/counter.sh {root}/count`\n",
        " expect stdout is stable\n",
    ));
    assert_fails_with(&result, "changed between runs");

    assert_passes(
        &project.check("check \"x\"\n repeat 3\n run `echo same`\n expect stdout is stable\n"),
    );
}

#[test]
fn a_program_that_only_sometimes_passes_is_called_unstable() {
    let project = Project::new(&[("flaky.sh", FLAKY)]);
    let result = project
        .check("check \"x\"\n repeat 4\n run `sh {root}/flaky.sh {root}/count`\n expect exit 0\n");
    assert!(!result.passed);
    assert_eq!(result.failures[0].count, Some(2));
    assert!(
        result.notes.iter().any(|n| n.contains("passed 2 of 4")),
        "{:?}",
        result.notes
    );
}

// ---- one value inside JSON

#[test]
fn a_json_value_in_output_takes_the_other_matchers() {
    let project = Project::new(&[("app", "#!/bin/sh\necho '{\"id\": 7, \"name\": \"ada\"}'\n")]);
    assert_passes(&project.check(concat!(
        "check \"c\"\n",
        " given who: one of \"ada\"\n",
        " given n: int 7..7\n",
        " cases 1\n",
        " run `./app`\n",
        " expect stdout json \"id\" exists\n",
        " expect stdout json \"zip\" not exists\n",
        " expect stdout json \"name\" contains \"ad\"\n",
        " expect stdout json \"name\" is \"{who}\"\n",
        " expect stdout json \"id\" is {n}\n",
        " expect stdout json \"id\" is same as `echo 7`\n",
    )));

    let result = project.check("check \"c\"\n run `./app`\n expect stdout json \"zip\" exists\n");
    assert_eq!(messages(&result), "stdout has no value at zip");

    let result = project.check(
        "check \"c\"\n given n: int 8..8\n cases 1\n run `./app`\n expect stdout json \"id\" is {n}\n",
    );
    assert_eq!(messages(&result), "stdout has 7 at id, expected 8");
}
