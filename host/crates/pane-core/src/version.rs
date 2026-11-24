//! Port of `src/core/version.js`: "this app needs Pane >= x".
//! Specs: "1.2.3" and ">=1.2.3" (at least), "^1.2.3" (same major; for 0.x, same
//! minor), "=1.2.3" (exactly). Missing parts count as 0, so ">=0.1" works.

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    AtLeast,
    Caret,
    Exact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionSpec {
    pub op: Op,
    pub want: Version,
}

/// `^(\d+)(?:\.(\d+))?(?:\.(\d+))?$` after trimming.
pub fn parse(text: &str) -> Option<Version> {
    let mut parts = [0u64; 3];
    let mut count = 0;
    for piece in text.trim().split('.') {
        if count == 3 || piece.is_empty() || !piece.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts[count] = piece.parse().ok()?;
        count += 1;
    }
    Some(Version { major: parts[0], minor: parts[1], patch: parts[2] })
}

pub fn compare(a: &Version, b: &Version) -> Ordering {
    a.cmp(b)
}

pub fn parse_spec(spec: &str) -> Option<VersionSpec> {
    let s = spec.trim();
    let (op, rest) = if let Some(r) = s.strip_prefix(">=") {
        (Op::AtLeast, r)
    } else if let Some(r) = s.strip_prefix('^') {
        (Op::Caret, r)
    } else if let Some(r) = s.strip_prefix('=') {
        (Op::Exact, r)
    } else {
        (Op::AtLeast, s)
    };
    parse(rest).map(|want| VersionSpec { op, want })
}

pub fn is_valid_spec(spec: &str) -> bool {
    parse_spec(spec).is_some()
}

impl VersionSpec {
    pub fn matches(&self, have: &Version) -> bool {
        let want = &self.want;
        match self.op {
            Op::Exact => have == want,
            Op::Caret => {
                if have.major != want.major || (want.major == 0 && have.minor != want.minor) {
                    return false;
                }
                have >= want
            }
            Op::AtLeast => have >= want,
        }
    }
}

/// Mirrors JS `satisfies`: an empty spec is satisfied; an unparsable one is not.
pub fn satisfies(version: &str, spec: &str) -> bool {
    if spec.is_empty() {
        return true;
    }
    match (parse(version), parse_spec(spec)) {
        (Some(have), Some(spec)) => spec.matches(&have),
        _ => false,
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_partial_versions() {
        assert_eq!(parse("1.2.3"), Some(Version { major: 1, minor: 2, patch: 3 }));
        assert_eq!(parse(" 0.1 "), Some(Version { major: 0, minor: 1, patch: 0 }));
        assert_eq!(parse("7"), Some(Version { major: 7, minor: 0, patch: 0 }));
        for bad in ["", "1.2.3.4", "1..2", "v1", "1.x", "-1"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn spec_forms() {
        for ok in ["1.2.3", ">=1.2.3", "^1.2.3", "=1.2.3", ">= 0.1", "^ 1"] {
            assert!(is_valid_spec(ok), "{ok}");
        }
        for bad in ["", "~1.2", ">1.0.0", "latest", ">=", "^x"] {
            assert!(!is_valid_spec(bad), "{bad}");
        }
    }

    #[test]
    fn satisfies_matches_js() {
        assert!(satisfies("0.2.0", ">=0.1.0"));
        assert!(!satisfies("0.0.9", ">=0.1.0"));
        assert!(satisfies("1.9.0", "^1.2.0"));
        assert!(!satisfies("2.0.0", "^1.2.0"));
        assert!(satisfies("0.1.5", "^0.1.2"));
        assert!(!satisfies("0.2.0", "^0.1.2"));
        assert!(satisfies("1.2.3", "=1.2.3"));
        assert!(!satisfies("1.2.4", "=1.2.3"));
        assert!(satisfies("1.0.0", ""));
        assert!(!satisfies("x", ">=1"));
    }
}
