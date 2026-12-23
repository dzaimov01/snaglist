//! Turns results into text for a person and JSON for a machine.

use crate::runner::{CheckResult, bytes_text, quote, time_text};
use crate::text::one_safe_line;

pub struct FileReport {
    /// As shown to the user: relative to the project when inside it.
    pub path: String,
    pub suite: Option<String>,
    pub checks: Vec<CheckResult>,
}

pub enum SealState {
    None,
    Intact { fingerprint: String },
}

pub struct Report {
    pub seed: u64,
    pub root: String,
    pub seal: SealState,
    /// How many checks in these files `--only` left out.
    pub left_out: usize,
    /// True when the programs could not write outside their own folders.
    pub contained: bool,
    pub files: Vec<FileReport>,
}

impl Report {
    pub fn checks(&self) -> impl Iterator<Item = &CheckResult> {
        self.files.iter().flat_map(|file| file.checks.iter())
    }

    pub fn failed(&self) -> usize {
        self.checks().filter(|check| !check.passed).count()
    }

    pub fn passed(&self) -> bool {
        self.failed() == 0
    }
}

/// `1 run`, `3 runs`.
pub fn count(noun: &str, number: usize) -> String {
    if number == 1 {
        format!("1 {noun}")
    } else {
        format!("{number} {noun}s")
    }
}

pub fn seal_line(seal: &SealState) -> String {
    match seal {
        SealState::Intact { fingerprint } => format!("seal: intact, fingerprint {fingerprint}"),
        SealState::None => {
            "seal: none (a change to these checks would go unnoticed; run \"snaglist seal\")"
                .to_string()
        }
    }
}

/// The lines for one check: its verdict, what was measured, and each line of
/// the check that did not hold.
pub fn check_lines(result: &CheckResult, color: bool) -> String {
    let verdict = match (result.passed, color) {
        (true, false) => "PASS".to_string(),
        (false, false) => "FAIL".to_string(),
        (true, true) => "\u{1b}[32mPASS\u{1b}[0m".to_string(),
        (false, true) => "\u{1b}[31mFAIL\u{1b}[0m".to_string(),
    };

    let mut measured = vec![count("run", result.runs)];
    if let Some(time) = result.time_ms {
        measured.push(if result.runs > 1 {
            format!(
                "median {}, slowest {}",
                time_text(time.median),
                time_text(time.max)
            )
        } else {
            time_text(time.max)
        });
    }
    if let Some(peak) = result.peak_memory_bytes {
        measured.push(bytes_text(peak));
    }

    let mut text = format!("  {verdict}  {}  ({})\n", result.name, measured.join(", "));
    for failure in &result.failures {
        text.push_str(&format!(
            "        line {}: {}\n",
            failure.line,
            one_safe_line(&failure.message)
        ));
        let mut detail = Vec::new();
        if !failure.inputs.is_empty() {
            let inputs: Vec<String> = failure
                .inputs
                .iter()
                .map(|(name, value)| format!("{name}={}", input_text(value)))
                .collect();
            detail.push(format!("with {}", inputs.join(", ")));
        }
        if let Some(broken) = failure.count
            && result.runs > 1
        {
            detail.push(format!("({broken} of {})", count("run", result.runs)));
        }
        if !detail.is_empty() {
            text.push_str(&format!("                {}\n", detail.join("  ")));
        }
    }
    for note in &result.notes {
        text.push_str(&format!("        note: {}\n", one_safe_line(note)));
    }
    text
}

/// Plain when the value is simple, quoted when it could be misread.
fn input_text(value: &str) -> String {
    let simple = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/".contains(c));
    if simple {
        value.to_string()
    } else {
        quote(value)
    }
}

pub fn summary_lines(report: &Report) -> String {
    let total = report.checks().count();
    let failed = report.failed();
    let mut text = if failed == 0 {
        format!("{} passed\n", count("check", total))
    } else {
        format!(
            "{failed} of {} failed\nReplay the same inputs with --seed {}\n",
            count("check", total),
            report.seed
        )
    };
    // A pass of some of the checks must not read as a pass of all of them.
    if report.left_out > 0 {
        text.push_str(&format!(
            "{} {} left out by --only\n",
            count("check", report.left_out),
            if report.left_out == 1 { "was" } else { "were" }
        ));
    }
    text
}

pub fn to_json(report: &Report) -> String {
    let files: Vec<serde_json::Value> = report
        .files
        .iter()
        .map(|file| {
            let checks: Vec<serde_json::Value> = file.checks.iter().map(check_json).collect();
            serde_json::json!({ "path": file.path, "suite": file.suite, "checks": checks })
        })
        .collect();
    let seal = match &report.seal {
        SealState::None => serde_json::json!({ "status": "none" }),
        SealState::Intact { fingerprint } => {
            serde_json::json!({ "status": "intact", "fingerprint": fingerprint })
        }
    };
    let total = report.checks().count();
    let document = serde_json::json!({
        "tool": "snaglist",
        "version": env!("CARGO_PKG_VERSION"),
        // A string, because a 64-bit seed does not fit a JavaScript number.
        "seed": report.seed.to_string(),
        "root": report.root,
        "seal": seal,
        "passed": report.passed(),
        "contained": report.contained,
        "summary": {
            "checks": total,
            "passed": total - report.failed(),
            "failed": report.failed(),
            "left_out": report.left_out,
        },
        "files": files,
    });
    let mut text = serde_json::to_string_pretty(&document).expect("a report is always valid JSON");
    text.push('\n');
    text
}

fn check_json(result: &CheckResult) -> serde_json::Value {
    let failures: Vec<serde_json::Value> = result
        .failures
        .iter()
        .map(|failure| {
            let inputs: serde_json::Map<String, serde_json::Value> = failure
                .inputs
                .iter()
                .map(|(name, value)| (name.clone(), serde_json::Value::from(value.as_str())))
                .collect();
            serde_json::json!({
                "line": failure.line,
                "message": failure.message,
                "inputs": inputs,
                "runs": failure.count,
            })
        })
        .collect();
    let time = result.time_ms.map(|time| {
        serde_json::json!({ "median": time.median, "p95": time.p95, "p99": time.p99, "max": time.max })
    });
    serde_json::json!({
        "name": result.name,
        "line": result.line,
        "passed": result.passed,
        "runs": result.runs,
        "time_ms": time,
        "peak_memory_bytes": result.peak_memory_bytes,
        "failures": failures,
        "notes": result.notes,
    })
}
