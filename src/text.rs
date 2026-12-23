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
            c if c.is_control() || is_invisible(c) => {
                shown.push_str(&format!("\\u{{{:x}}}", c as u32))
            }
            c => shown.push(c),
        }
    }
    shown.push('"');
    shown
}

/// Characters that print as nothing, or that change the order in which the
/// text around them is displayed. A program under test chooses what it
/// prints, so these are always shown as codes: otherwise its output could
/// make a report read differently from what it says.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{61c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// One line of a report, with anything that could move the cursor, clear
/// the screen or reorder the text shown as a code.
pub(crate) fn one_safe_line(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || is_invisible(c) {
            safe.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            safe.push(c);
        }
    }
    safe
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
