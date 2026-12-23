//! Makes the inputs a check feeds to a program: fresh ones every run, and a
//! fixed pack of hostile ones.

use crate::ast::GivenKind;
use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

/// A small, repeatable random number source (SplitMix64). The same seed
/// always gives the same sequence, which is what makes a failing run
/// replayable.
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number from `min` to `max`, both included.
    pub fn between(&mut self, min: i64, max: i64) -> i64 {
        let span = (max as i128 - min as i128 + 1) as u128;
        let offset = self.next_u64() as u128 % span;
        (min as i128 + offset as i128) as i64
    }
}

/// A seed nobody can know in advance.
pub fn fresh_seed() -> u64 {
    // The standard library seeds each `RandomState` from the operating system.
    let from_system = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let from_clock = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos() as u64)
        .unwrap_or(0);
    Rng::new(from_system ^ from_clock).next_u64()
}

/// The seed one check uses, so that adding a check does not change the
/// inputs of the others.
pub fn seed_for(seed: u64, check_name: &str) -> u64 {
    // FNV-1a over the name, then mixed with the run's seed.
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in check_name.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    Rng::new(seed ^ hash).next_u64()
}

/// Inputs that commonly break programs or trick them into doing harm. None
/// contains a NUL byte, so each can be passed as a command-line argument.
pub fn hostile_texts() -> &'static [String] {
    static PACK: OnceLock<Vec<String>> = OnceLock::new();
    PACK.get_or_init(|| {
        let mut pack: Vec<String> = [
            // Nothing, and nearly nothing.
            "",
            " ",
            "   padded   ",
            "line one\nline two",
            "tab\there",
            "\r\n",
            // Read as an option instead of a value.
            "--help",
            "-rf",
            "--",
            // Reaching files it should not.
            "../../../../etc/passwd",
            "..\\..\\..\\windows\\win.ini",
            "/etc/passwd",
            "file:///etc/passwd",
            "~/.ssh/id_rsa",
            "%2e%2e%2f%2e%2e%2fetc%2fpasswd",
            // Run by a shell.
            "$(id)",
            "`id`",
            "; ls -la",
            "| cat /etc/passwd",
            "&& echo injected",
            "$HOME",
            "${IFS}",
            // Run by a database.
            "' OR '1'='1",
            "\" OR \"1\"=\"1",
            "'; DROP TABLE users; --",
            // Run by a browser or a template engine.
            "<script>alert(1)</script>",
            "\"><img src=x onerror=alert(1)>",
            "{{7*7}}",
            "${7*7}",
            "<%= 7*7 %>",
            // Format strings and encodings.
            "%s%s%s%s%n",
            "%00",
            // Requests to places a server should not call.
            "http://169.254.169.254/latest/meta-data/",
            "http://localhost:22",
            // Parsers.
            "{\"__proto__\":{\"polluted\":true}}",
            "<?xml version=\"1.0\"?><!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]><x>&e;</x>",
            // Numbers at and past the edges.
            "0",
            "-1",
            "99999999999999999999999999",
            "1e309",
            "NaN",
            "null",
            // Text that is not plain ASCII.
            "\u{202e}reversed",
            "e\u{301}",
            "\u{1F600}",
            "\u{feff}bom",
            "\u{3a9}\u{2248}\u{e7}\u{221a}",
            // Control characters and terminal escapes.
            "\u{1b}[2J\u{1b}[H",
            "\u{1}\u{2}\u{7f}",
        ]
        .iter()
        .map(|text| text.to_string())
        .collect();
        // Far longer than any buffer sized by guesswork.
        pack.push("A".repeat(65_536));
        pack
    })
}

/// The value of one `given` for one case. The first cases take the edges of
/// the range, because that is where programs most often go wrong.
pub fn generate(kind: &GivenKind, case: usize, rng: &mut Rng) -> String {
    match kind {
        GivenKind::Int { min, max } => match case {
            0 => min.to_string(),
            1 => max.to_string(),
            _ => rng.between(*min, *max).to_string(),
        },
        GivenKind::Text { min_len, max_len } => {
            let length = match case {
                0 => *min_len,
                1 => *max_len,
                _ => rng.between(*min_len as i64, *max_len as i64) as usize,
            };
            // Printable ASCII, from space to tilde.
            (0..length)
                .map(|_| rng.between(0x20, 0x7e) as u8 as char)
                .collect()
        }
        GivenKind::HostileText => {
            let pack = hostile_texts();
            pack[case % pack.len()].clone()
        }
        GivenKind::OneOf(options) => {
            if case < options.len() {
                options[case].clone()
            } else {
                options[rng.between(0, options.len() as i64 - 1) as usize].clone()
            }
        }
    }
}
