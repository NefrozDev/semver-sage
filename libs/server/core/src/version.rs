use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::js::{JsRegex, js_regex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

// One optional run of whitespace on each side of the prefix: adjacent `\s*[v=]?\s*` backtracks
// quadratically on long whitespace (and this parses request input).
static VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| js_regex(r"^\s*(?:[v=]\s*)?(\d+)(?:\.(\d+|x|\*))?(?:\.(\d+|x|\*))?", "i"));
static RANGE_RE: LazyLock<Regex> = LazyLock::new(|| js_regex(r"(\d+)(?:\.(\d+))?(?:\.(\d+))?", ""));

/// Parses "3", "v18.2", "2.7.14", "14.x" into numeric parts (missing parts are 0).
pub fn parse_version(input: &str) -> Option<ParsedVersion> {
    let captures = VERSION_RE.exec(input)?;
    let part = |i: usize| captures.get(i).and_then(|m| number(m.as_str())).unwrap_or(0);
    Some(ParsedVersion { major: number(captures.get(1)?.as_str())?, minor: part(2), patch: part(3) })
}

/// Digits too long for a `u64` are clamped rather than rejected: they are just very high versions.
fn number(digits: &str) -> Option<u64> {
    digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().unwrap_or(u64::MAX))
}

impl ParsedVersion {
    /// Encodes a version as a sortable integer: major * 1e6 + minor * 1e3 + patch. Stored in the
    /// database so range filters (`first <= v <= last`) are plain integer compares. Majors past
    /// what the column holds are clamped.
    pub fn to_num(self) -> i32 {
        let num = self.major.min(2_146) * 1_000_000 + self.minor.min(999) * 1_000 + self.patch.min(999);
        i32::try_from(num).unwrap_or(i32::MAX)
    }
}

pub fn version_to_num(version: &str) -> Option<i32> {
    parse_version(version).map(ParsedVersion::to_num)
}

pub fn num_to_version(num: i32) -> String {
    let (major, minor, patch) = (num / 1_000_000, num % 1_000_000 / 1_000, num % 1_000);
    match (minor, patch) {
        (0, 0) => major.to_string(),
        (_, 0) => format!("{major}.{minor}"),
        _ => format!("{major}.{minor}.{patch}"),
    }
}

/// Turns an npm range ("^2.6.14", "~14.1.0", ">=18", "workspace:*") into the lowest version it
/// allows, or `None` when no concrete version can be derived.
pub fn min_version_from_range(range: &str) -> Option<String> {
    let captures = RANGE_RE.exec(range)?;
    let parts: Vec<&str> = (1..=3).filter_map(|i| captures.get(i)).map(|m| m.as_str()).collect();
    Some(parts.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(version: &str) -> i32 {
        version_to_num(version).unwrap()
    }

    #[test]
    fn orders_versions_numerically_not_lexically() {
        assert!(num("10") > num("9.99.99"));
        assert!(num("2.7") > num("2.6.14"));
    }

    #[test]
    fn round_trips() {
        for v in ["3", "2.7", "18.19.1", "14.0.1"] {
            assert_eq!(num_to_version(num(v)), v);
        }
    }

    #[test]
    fn parses_loose_inputs() {
        assert_eq!(parse_version("v18.x"), Some(ParsedVersion { major: 18, minor: 0, patch: 0 }));
        assert_eq!(parse_version(" v 2.7"), Some(ParsedVersion { major: 2, minor: 7, patch: 0 }));
        assert_eq!(parse_version("nope"), None);
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        assert_eq!(num("99999999999999999999999"), 2_146_000_000);
    }

    #[test]
    fn rejects_long_garbage_in_linear_time() {
        let started = std::time::Instant::now();
        assert_eq!(parse_version(&(" ".repeat(100_000) + "x")), None);
        assert!(started.elapsed().as_millis() < 500);
    }

    #[test]
    fn derives_the_lowest_version_of_an_npm_range() {
        assert_eq!(min_version_from_range("^2.6.14").as_deref(), Some("2.6.14"));
        assert_eq!(min_version_from_range(">=18").as_deref(), Some("18"));
        assert_eq!(min_version_from_range("workspace:*"), None);
    }
}
