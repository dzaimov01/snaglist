//! A program's memory must not be charged with what this process held for
//! the output of the program before it. On Linux it once was: after a run
//! that printed a lot, every later program read tens of megabytes too high.
//! This test sits in a file of its own so that nothing else is running in
//! its process while it measures.

use snaglist::parse;
use snaglist::runner::{Options, run_check};

#[test]
fn a_small_program_is_not_charged_for_the_output_of_the_one_before() {
    let root = std::env::temp_dir().join(format!("snaglist-after-output-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(
        root.join("big.py"),
        "import sys\nsys.stdout.write('x' * 12000000)\n",
    )
    .unwrap();
    let suite = parse(
        "check \"prints a lot\"\n given n: int 1..9\n cases 6\n run `python3 {root}/big.py {n}`\n expect stdout contains \"xxx\"\n\
         check \"small\"\n given n: int 1..9\n cases 10\n run `sleep 0`\n budget memory under 8 MB\n",
    )
    .unwrap();
    let options = Options {
        root: root.clone(),
        seed: 1,
    };

    let loud = run_check(&suite.checks[0], &options);
    assert!(loud.passed, "{:?}", loud.failures);
    let small = run_check(&suite.checks[1], &options);
    let _ = std::fs::remove_dir_all(&root);
    assert!(small.passed, "{:?}", small.failures);
}
