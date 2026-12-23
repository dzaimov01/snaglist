//! The examples are the project's own proof. `examples/discount` is a
//! command-line program and `examples/shop-api` is a service; of each there
//! is one copy that carries planted faults and one that has them fixed.

use std::process::Command;

struct Run {
    code: i32,
    out: String,
}

fn run_example(example: &str, copy: &str) -> Run {
    let root = format!("examples/{example}/{copy}");
    let checks = format!("examples/{example}/checks.snag");
    let output = Command::new(env!("CARGO_BIN_EXE_snaglist"))
        .args(["run", &checks, "--root", &root])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    Run {
        code: output.status.code().unwrap(),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
    }
}

/// The lines of the report that belong to one check.
fn section<'a>(out: &'a str, name: &str) -> &'a str {
    let start = out
        .find(name)
        .unwrap_or_else(|| panic!("no check named {name:?} in:\n{out}"));
    let rest = &out[start..];
    let end = rest[1..]
        .find("\n  PASS")
        .or_else(|| rest[1..].find("\n  FAIL"))
        .map(|at| at + 1)
        .unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn every_planted_fault_is_caught() {
    let run = run_example("discount", "as-written");
    assert_eq!(run.code, 1, "{}", run.out);
    let out = &run.out;

    // The case a person would try by hand passes, faults and all.
    assert!(out.contains("PASS  the example from the ticket"), "{out}");

    let wrong = section(out, "FAIL  agrees with exact arithmetic");
    assert!(wrong.contains("but the reference printed"), "{wrong}");
    assert!(wrong.contains("with price="), "{wrong}");

    let slow = section(out, "FAIL  no percentage is slow");
    assert!(slow.contains("the budget is under 500 ms"), "{slow}");
    assert!(slow.contains("with percent=0"), "{slow}");

    let hungry = section(out, "FAIL  a large price does not need more memory");
    assert!(hungry.contains("the budget is under 64 MB"), "{hungry}");

    let unstable = section(out, "FAIL  says the same thing every time");
    assert!(
        unstable.contains("stderr changed between runs of the same input"),
        "{unstable}"
    );

    let crash = section(out, "FAIL  bad input is refused cleanly");
    assert!(crash.contains("with junk=1e309"), "{crash}");
    assert!(crash.contains("stderr contains \"Traceback\""), "{crash}");

    let leak = section(out, "FAIL  an error never prints the payment key");
    assert!(
        leak.contains("the secret PAYMENT_API_KEY appeared in stderr"),
        "{leak}"
    );

    assert!(out.contains("6 of 7 checks failed"), "{out}");
}

#[test]
fn the_corrected_program_passes_every_check() {
    let run = run_example("discount", "corrected");
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(run.out.contains("7 checks passed"), "{}", run.out);
    assert!(!run.out.contains("FAIL"), "{}", run.out);
}

#[test]
fn every_fault_planted_in_the_service_is_caught() {
    let run = run_example("shop-api", "as-written");
    assert_eq!(run.code, 1, "{}", run.out);
    let out = &run.out;

    // The cases a person would try by hand pass, faults and all.
    assert!(out.contains("PASS  the example from the ticket"), "{out}");
    assert!(out.contains("PASS  a quote can be posted as JSON"), "{out}");

    let wrong = section(out, "FAIL  agrees with exact arithmetic");
    assert!(wrong.contains("body at total was"), "{wrong}");
    assert!(wrong.contains("but the reference printed"), "{wrong}");
    assert!(wrong.contains("with price="), "{wrong}");

    let slow = section(out, "FAIL  no percentage is slow");
    assert!(slow.contains("the budget is under 300 ms"), "{slow}");
    assert!(slow.contains("with percent=100"), "{slow}");

    let hungry = section(out, "FAIL  a run of quotes does not make it grow");
    assert!(hungry.contains("the budget is under 64 MB"), "{hungry}");

    let unstable = section(out, "FAIL  looking at a voucher does not change it");
    assert!(
        unstable.contains("body changed between runs of the same input"),
        "{unstable}"
    );

    let crash = section(out, "FAIL  bad input is refused cleanly");
    assert!(
        crash.contains("status was 500, which it must not be"),
        "{crash}"
    );
    assert!(crash.contains("body contains \"Traceback\""), "{crash}");
    assert!(crash.contains("with junk=1e309"), "{crash}");

    let leak = section(out, "FAIL  a failed lookup gives nothing away");
    assert!(
        leak.contains("the secret SHOP_KEY appeared in what the service printed"),
        "{leak}"
    );

    let open = section(out, "FAIL  a voucher cannot be read without the key");
    assert!(open.contains("status was 200, expected 401"), "{open}");

    assert!(out.contains("7 of 9 checks failed"), "{out}");
}

#[test]
fn the_corrected_service_passes_every_check() {
    let run = run_example("shop-api", "corrected");
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(run.out.contains("9 checks passed"), "{}", run.out);
    assert!(!run.out.contains("FAIL"), "{}", run.out);
}
