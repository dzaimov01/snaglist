//! On Linux a program's peak memory starts from the peak of whoever started
//! it. This test sits in a file of its own because it makes its own process
//! large, which would disturb any measurement made beside it.
#![cfg(target_os = "linux")]

use snaglist::exec::{Launch, launch};
use std::time::Duration;

#[test]
fn a_small_program_is_not_charged_for_memory_this_process_once_held() {
    const MB: usize = 1024 * 1024;
    {
        // Written to, so that the pages are really held, then let go.
        let mut ballast = vec![0u8; 300 * MB];
        for at in (0..ballast.len()).step_by(4096) {
            ballast[at] = 1;
        }
        std::hint::black_box(&ballast);
    }

    let outcome = launch(&Launch {
        program: "/bin/sleep".to_string(),
        args: vec!["0".to_string()],
        stdin: Vec::new(),
        env: Vec::new(),
        cwd: std::env::temp_dir(),
        timeout: Duration::from_secs(10),
    })
    .unwrap();
    assert!(
        outcome.peak_memory_bytes < 50 * MB as u64,
        "sleep was charged {} MB",
        outcome.peak_memory_bytes / MB as u64
    );
}
