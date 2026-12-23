//! How values are worded for a person: quoted text, times, sizes, signals.

pub(crate) fn without_final_line_breaks(text: &str) -> &str {
    text.trim_end_matches(['\n', '\r'])
}

/// Shows text inside quotes, on one line, cut if it is long.
pub fn quote(text: &str) -> String {
    const LONGEST: usize = 120;
    let text = without_final_line_breaks(text);
    let mut shown = String::from("\"");
    for (count, c) in text.chars().enumerate() {
        if count == LONGEST {
            shown.push_str("\u{2026}\"");
            return format!("{shown} ({} characters)", text.chars().count());
        }
        match c {
            '\n' => shown.push_str("\\n"),
            '\r' => shown.push_str("\\r"),
            '\t' => shown.push_str("\\t"),
            '"' => shown.push_str("\\\""),
            '\\' => shown.push_str("\\\\"),
            c if c.is_control() => shown.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => shown.push(c),
        }
    }
    shown.push('"');
    shown
}

pub(crate) fn signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGSEGV => " (segmentation fault)",
        libc::SIGABRT => " (aborted)",
        libc::SIGBUS => " (bus error)",
        libc::SIGFPE => " (arithmetic error)",
        libc::SIGILL => " (illegal instruction)",
        libc::SIGKILL => " (killed)",
        libc::SIGTERM => " (terminated)",
        libc::SIGPIPE => " (broken pipe)",
        _ => "",
    }
}

/// A time in the unit a person would use: `3.4 ms`, `204 ms`, `1.5 s`.
pub fn time_text(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{} s", trim_number(ms / 1000.0, 2))
    } else if ms >= 10.0 {
        format!("{} ms", trim_number(ms, 0))
    } else {
        format!("{} ms", trim_number(ms, 1))
    }
}

/// A memory size in the unit a person would use: `512 KB`, `104 MB`, `1.2 GB`.
pub fn bytes_text(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let bytes = bytes as f64;
    if bytes >= KB * KB * KB {
        format!("{} GB", trim_number(bytes / (KB * KB * KB), 1))
    } else if bytes >= KB * KB {
        format!(
            "{} MB",
            trim_number(
                bytes / (KB * KB),
                if bytes >= 10.0 * KB * KB { 0 } else { 1 }
            )
        )
    } else {
        format!("{} KB", trim_number(bytes / KB, 0))
    }
}

/// Formats with up to `places` decimals and drops zeroes that say nothing.
fn trim_number(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}
