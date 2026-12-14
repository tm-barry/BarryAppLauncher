//! Port of `VersionUtil`: compares the loose version strings found in release feeds
//! (`v1.2.3`, `1.0.0-beta.1`, `2026-12-12-588d2e3`, commit hashes, ...).
//!
//! The comparison is deliberately *not* a strict ordering, to match the Qt version:
//! when two versions can't be ordered but differ, the result is `Greater` either way.

use std::cmp::Ordering;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;

#[derive(Debug, Clone, PartialEq)]
struct SemVer {
    /// Numeric segments, as `QVersionNumber` holds them (never empty).
    segments: Vec<u32>,
    prerelease: String,
    /// Parsed for completeness; ignored when comparing.
    #[allow(dead_code)]
    build_metadata: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Version {
    semver: Option<SemVer>,
    date: Option<NaiveDate>,
    commit_hash: Option<String>,
    raw: String,
}

pub fn parse_version(input: &str) -> Version {
    static DATE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([0-9]{4})-([0-9]{2})-([0-9]{2})").unwrap());

    let cleaned = input.trim();

    // Only the first date-shaped match is tried, as in Qt.
    let date = DATE_RE.captures(cleaned).and_then(|c| {
        let year: i32 = c[1].parse().ok()?;
        let month: u32 = c[2].parse().ok()?;
        let day: u32 = c[3].parse().ok()?;
        // QDate has no year 0.
        if year == 0 {
            None
        } else {
            NaiveDate::from_ymd_opt(year, month, day)
        }
    });

    Version {
        semver: parse_semver(cleaned),
        date,
        commit_hash: contains_hex_word(cleaned).then(|| cleaned.to_string()),
        raw: cleaned.to_string(),
    }
}

/// `< 0`, `0`, `> 0` in the Qt code become `Less`, `Equal`, `Greater`.
pub fn compare_versions(v1: &str, v2: &str) -> Ordering {
    let a = parse_version(v1);
    let b = parse_version(v2);

    if let (Some(sa), Some(sb)) = (&a.semver, &b.semver) {
        let result = compare_semver(sa, sb);
        if result != Ordering::Equal {
            return result;
        }
    }
    if let (Some(da), Some(db)) = (a.date, b.date) {
        let result = da.cmp(&db);
        if result != Ordering::Equal {
            return result;
        }
    }
    if let (Some(ca), Some(cb)) = (&a.commit_hash, &b.commit_hash)
        && !eq_ignore_case(ca, cb)
    {
        return Ordering::Greater;
    }
    if eq_ignore_case(&a.raw, &b.raw) {
        Ordering::Equal
    } else {
        Ordering::Greater
    }
}

fn parse_semver(input: &str) -> Option<SemVer> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]+(?:\.[0-9]+)*)(?:-([0-9A-Za-z\.-]+))?(?:\+([0-9A-Za-z\.-]+))?$")
            .unwrap()
    });

    // Strip leading non-digits (e.g. "v1.2.3").
    let cleaned = input
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit());
    let m = RE.captures(cleaned)?;

    Some(SemVer {
        segments: qversion_segments(&m[1])?,
        prerelease: m.get(2).map_or("", |g| g.as_str()).to_string(),
        build_metadata: m.get(3).map_or("", |g| g.as_str()).to_string(),
    })
}

/// `QVersionNumber::fromString` on an already-validated `1.2.3` string: parsing stops at the
/// first segment above `INT_MAX`, and a version with no segments is null (invalid).
fn qversion_segments(s: &str) -> Option<Vec<u32>> {
    let segments: Vec<u32> = s
        .split('.')
        .map_while(|seg| seg.parse::<u32>().ok().filter(|&v| v <= i32::MAX as u32))
        .collect();
    (!segments.is_empty()).then_some(segments)
}

fn compare_semver(a: &SemVer, b: &SemVer) -> Ordering {
    let cmp = compare_qversion(&a.segments, &b.segments);
    if cmp != Ordering::Equal {
        return cmp;
    }
    match (a.prerelease.is_empty(), b.prerelease.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater, // release > pre-release
        (false, true) => Ordering::Less,
        (false, false) => compare_prerelease(&a.prerelease, &b.prerelease),
    }
}

/// `QVersionNumber::compare`: segment by segment; if one is a prefix of the other, the longer
/// one is greater even when its extra segment is 0 (so `1.2 < 1.2.0`).
fn compare_qversion(a: &[u32], b: &[u32]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        if x != y {
            return x.cmp(y);
        }
    }
    a.len().cmp(&b.len())
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    match (a.parse::<i32>(), b.parse::<i32>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        _ => a.to_lowercase().cmp(&b.to_lowercase()),
    }
}

fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Equivalent of Qt's `\b[0-9a-fA-F]{7,}\b` (ASCII word boundaries): some whole word of
/// `[A-Za-z0-9_]` characters is all hex digits and at least 7 long.
fn contains_hex_word(s: &str) -> bool {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| word.len() >= 7 && word.chars().all(|c| c.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;

    #[test]
    fn semver_basics() {
        assert_eq!(compare_versions("1.2.3", "1.2.4"), Less);
        assert_eq!(compare_versions("v1.10.0", "v1.9.9"), Greater);
        assert_eq!(compare_versions("v2.6", "v2.6"), Equal);
        assert_eq!(compare_versions("v2.6", "2.6"), Greater); // same semver, raw differs
        assert_eq!(compare_versions(" 1.0 ", "1.0"), Equal);
    }

    #[test]
    fn qversion_prefix_rule() {
        assert_eq!(compare_versions("1.2", "1.2.0"), Less);
        assert_eq!(compare_versions("1.2.0", "1.2"), Greater);
    }

    #[test]
    fn prerelease_ordering() {
        assert_eq!(compare_versions("1.0.0-beta.1", "1.0.0"), Less);
        assert_eq!(compare_versions("1.0.0", "1.0.0-rc1"), Greater);
        assert_eq!(compare_versions("1.0.0-beta", "1.0.0-alpha"), Greater);
        assert_eq!(compare_versions("1.0.0-BETA", "1.0.0-beta"), Equal); // all case-insensitive
        assert_eq!(compare_versions("1.0.0-9", "1.0.0-10"), Less); // numeric
        assert_eq!(compare_versions("v1.0.0-beta.1", "v1.0.0-beta.2"), Less);
    }

    #[test]
    fn build_metadata_ignored_for_semver() {
        let a = parse_version("1.0.0+abc").semver.unwrap();
        let b = parse_version("1.0.0+def").semver.unwrap();
        assert_eq!(compare_semver(&a, &b), Equal);
    }

    #[test]
    fn dates() {
        assert_eq!(
            compare_versions("2026-12-12-588d2e3", "2026-12-11-aaaaaaa"),
            Greater
        );
        assert_eq!(
            compare_versions("nightly-2025-01-02", "nightly-2025-01-03"),
            Less
        );
        assert_eq!(parse_version("2025-02-30").date, None); // invalid date
        assert_eq!(parse_version("0000-01-01").date, None); // QDate has no year 0
    }

    #[test]
    fn date_versions_parse_as_semver_first() {
        // "2026-12-12-588d2e3" → semver 2026 with prerelease "12-12-588d2e3", as in Qt.
        let v = parse_version("2026-12-12-588d2e3");
        let sv = v.semver.unwrap();
        assert_eq!(sv.segments, vec![2026]);
        assert_eq!(sv.prerelease, "12-12-588d2e3");
        assert_eq!(v.date, NaiveDate::from_ymd_opt(2026, 12, 12));
        assert!(v.commit_hash.is_some());
    }

    #[test]
    fn commit_hashes() {
        assert!(parse_version("a6fb0a4").commit_hash.is_some());
        assert!(parse_version("build-a6fb0a4").commit_hash.is_some());
        assert!(parse_version("a6fb0a").commit_hash.is_none()); // too short
        assert!(parse_version("a6fb0a4g").commit_hash.is_none()); // word isn't all hex
        assert!(parse_version("x_a6fb0a4").commit_hash.is_none()); // '_' is a word char
        assert_eq!(compare_versions("a6fb0a4", "A6FB0A4"), Equal);
        assert_eq!(compare_versions("a6fb0a4", "b6fb0a4"), Greater);
        assert_eq!(compare_versions("b6fb0a4", "a6fb0a4"), Greater); // not antisymmetric, as in Qt
    }

    #[test]
    fn huge_segments_stop_parsing() {
        assert_eq!(parse_version("3000000000").semver, None);
        assert_eq!(
            parse_version("1.3000000000").semver.unwrap().segments,
            vec![1]
        );
        assert_eq!(parse_version("99999999999999999999999").semver, None);
    }

    #[test]
    fn non_semver_strings() {
        assert_eq!(parse_version("latest").semver, None);
        assert_eq!(parse_version("1.2.3 beta").semver, None);
        assert_eq!(compare_versions("latest", "LATEST"), Equal);
        assert_eq!(compare_versions("latest", "nightly"), Greater);
        assert_eq!(compare_versions("", ""), Equal);
    }
}
