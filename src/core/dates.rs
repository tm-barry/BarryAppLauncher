//! Port of `StringUtil`: date parsing/formatting for release dates, and byte formatting.
//!
//! Qt keeps a parsed `QDateTime` in the time spec it was written in (local, UTC or a fixed
//! offset), and `toString()` formats it *in that spec*: `2025-02-06T13:18:18Z` shows as
//! `2025-02-06 13:18`, not converted to local time. [`DateTime`] keeps the same split:
//! the wall-clock time for display, plus the offset for comparing instants.

use std::cmp::Ordering;

use chrono::{
    DateTime as ChronoDateTime, Datelike, Duration, FixedOffset, Local, NaiveDate, NaiveDateTime,
    NaiveTime, TimeZone, Utc,
};

#[derive(Debug, Clone, Copy)]
pub struct DateTime {
    wall: NaiveDateTime,
    /// `None` means local time (`Qt::LocalTime`).
    offset: Option<FixedOffset>,
}

impl DateTime {
    /// The instant, for comparisons.
    pub fn to_utc(self) -> ChronoDateTime<Utc> {
        match self.offset {
            Some(off) => (self.wall - Duration::seconds(off.local_minus_utc().into())).and_utc(),
            // Ambiguous/skipped local times (DST changes) fall back to reading the time as UTC.
            None => Local
                .from_local_datetime(&self.wall)
                .earliest()
                .map_or_else(|| self.wall.and_utc(), |d| d.with_timezone(&Utc)),
        }
    }

    /// `QDateTime::toString("yyyy-MM-dd HH:mm")`.
    pub fn format(&self) -> String {
        self.wall.format("%Y-%m-%d %H:%M").to_string()
    }
}

impl PartialEq for DateTime {
    fn eq(&self, other: &Self) -> bool {
        self.to_utc() == other.to_utc()
    }
}
impl Eq for DateTime {}
impl PartialOrd for DateTime {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for DateTime {
    fn cmp(&self, other: &Self) -> Ordering {
        self.to_utc().cmp(&other.to_utc())
    }
}

/// `StringUtil::parseDateTime`: ISO 8601, then RFC 2822, then a few fixed formats.
pub fn parse_date_time(input: &str) -> Option<DateTime> {
    if let Some(dt) = parse_iso(input) {
        return Some(dt);
    }
    if let Ok(dt) = ChronoDateTime::parse_from_rfc2822(input) {
        return Some(DateTime {
            wall: dt.naive_local(),
            offset: Some(*dt.offset()),
        });
    }

    const DATE_TIME_FORMATS: [&str; 4] = [
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
        "%d/%m/%Y %H:%M:%S",
        "%m/%d/%Y %H:%M:%S",
    ];
    const DATE_FORMATS: [&str; 3] = ["%Y-%m-%d", "%d/%m/%Y", "%m/%d/%Y"];

    // QDate has no year 0.
    let local = |wall: NaiveDateTime| (wall.year() != 0).then_some(DateTime { wall, offset: None });
    for fmt in DATE_TIME_FORMATS {
        if let Some(dt) = NaiveDateTime::parse_from_str(input, fmt)
            .ok()
            .and_then(local)
        {
            return Some(dt);
        }
    }
    for fmt in DATE_FORMATS {
        if let Some(dt) = NaiveDate::parse_from_str(input, fmt)
            .ok()
            .and_then(|d| local(d.and_time(NaiveTime::MIN)))
        {
            return Some(dt);
        }
    }
    None
}

/// `StringUtil::formatDateTime`: `yyyy-MM-dd HH:mm`, or the input unchanged if unparseable.
pub fn format_date_time(raw: &str) -> String {
    parse_date_time(raw).map_or_else(|| raw.to_string(), |dt| dt.format())
}

/// `StringUtil::formatBytes`.
pub fn format_bytes(bytes: i64) -> String {
    const KB: i64 = 1024;
    const MB: i64 = KB * 1024;
    const GB: i64 = MB * 1024;

    if bytes < 0 {
        String::new()
    } else if bytes >= GB {
        format!("{} GB", fixed(bytes, GB, 2))
    } else if bytes >= MB {
        format!("{} MB", fixed(bytes, MB, 1))
    } else if bytes >= KB {
        format!("{} KB", fixed(bytes, KB, 0))
    } else {
        format!("{bytes} B")
    }
}

/// `StringUtil::getUpdateDownloadText`: `"12.3 MB / 45.6 MB"`, in the unit that suits `total`.
pub fn update_download_text(received: i64, total: i64) -> String {
    if total <= 0 {
        return format_bytes(received);
    }
    const KB: i64 = 1024;
    const MB: i64 = KB * 1024;
    const GB: i64 = MB * 1024;

    let (unit, divisor, precision) = if total >= GB {
        ("GB", GB, 2)
    } else if total >= MB {
        ("MB", MB, 1)
    } else if total >= KB {
        ("KB", KB, 0)
    } else {
        ("B", 1, 0)
    };
    format!(
        "{} {unit} / {} {unit}",
        fixed(received, divisor, precision),
        fixed(total, divisor, precision)
    )
}

/// `value / divisor` with `precision` decimals, rounding halves away from zero like
/// `QString::number(x, 'f', precision)`. (Rust's `{:.N}` rounds exact ties to even, and with
/// power-of-two divisors ties are common: 2560 B is exactly 2.5 KB, which Qt shows as "3 KB".)
fn fixed(value: i64, divisor: i64, precision: usize) -> String {
    let scale = 10i128.pow(precision as u32);
    let (v, d) = (i128::from(value), i128::from(divisor));
    let scaled = (v.abs() * scale * 2 + d) / (d * 2);
    let sign = if v < 0 && scaled != 0 { "-" } else { "" };
    let (int, frac) = (scaled / scale, scaled % scale);
    if precision == 0 {
        format!("{sign}{int}")
    } else {
        format!("{sign}{int}.{frac:0precision$}")
    }
}

// ----------------- ISO 8601 (Qt::ISODate) -----------------

/// Qt 6's `QDateTime::fromString(s, Qt::ISODate)`: `yyyy-MM-dd`, optionally followed by
/// `T` (or a space), `HH:mm[:ss[.fff]]` and `Z` / `±HH[[:]mm]`. `24:00` is the next day.
fn parse_iso(s: &str) -> Option<DateTime> {
    let date = parse_iso_date(s.get(..10)?)?;
    let rest = &s[10..];
    if rest.is_empty() {
        return Some(DateTime {
            wall: date.and_time(NaiveTime::MIN),
            offset: None,
        });
    }

    let mut time_str = rest.strip_prefix(['T', 't', ' '])?;
    if time_str.is_empty() {
        return None;
    }

    let mut offset = None;
    if let Some(stripped) = time_str.strip_suffix(['Z', 'z']) {
        offset = Some(FixedOffset::east_opt(0)?);
        time_str = stripped;
    } else if let Some(sign_index) = time_str.rfind(['+', '-']) {
        offset = Some(parse_offset(&time_str[sign_index..])?);
        time_str = &time_str[..sign_index];
    }

    let (time, next_day) = parse_iso_time(time_str)?;
    let date = if next_day { date.succ_opt()? } else { date };
    Some(DateTime {
        wall: date.and_time(time),
        offset,
    })
}

fn parse_iso_date(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year = parse_digits(&s[0..4])? as i32;
    if year == 0 {
        return None; // QDate has no year 0
    }
    NaiveDate::from_ymd_opt(year, parse_digits(&s[5..7])?, parse_digits(&s[8..10])?)
}

/// Returns the time and whether it was `24:00` (start of the next day).
fn parse_iso_time(s: &str) -> Option<(NaiveTime, bool)> {
    let (hms, fraction) = match s.find(['.', ',']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 || parts.iter().any(|p| p.len() != 2) {
        return None;
    }
    let hour = parse_digits(parts[0])?;
    let minute = parse_digits(parts[1])?;
    let second = parts.get(2).map_or(Some(0), |p| parse_digits(p))?;
    // A fraction is only allowed after seconds; round it to milliseconds.
    let milli = match fraction {
        None => 0,
        Some(f) if parts.len() == 3 && !f.is_empty() && f.bytes().all(|c| c.is_ascii_digit()) => {
            let digits: String = f.chars().chain("000".chars()).take(4).collect();
            (parse_digits(&digits)? + 5) / 10
        }
        Some(_) => return None,
    };

    if hour == 24 && minute == 0 && second == 0 && milli == 0 {
        return Some((NaiveTime::MIN, true));
    }
    if milli >= 1000 {
        // e.g. 59.9996 rounds up: carry into the next second.
        let t = NaiveTime::from_hms_opt(hour, minute, second)?;
        return Some((t + Duration::seconds(1), false));
    }
    Some((
        NaiveTime::from_hms_milli_opt(hour, minute, second, milli)?,
        false,
    ))
}

/// `±HH`, `±HHmm` or `±HH:mm`.
fn parse_offset(s: &str) -> Option<FixedOffset> {
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let digits = s[1..].replacen(':', "", 1);
    let (h, m) = match digits.len() {
        2 => (parse_digits(&digits)?, 0),
        4 => (parse_digits(&digits[..2])?, parse_digits(&digits[2..])?),
        _ => return None,
    };
    if h > 23 || m > 59 {
        return None;
    }
    FixedOffset::east_opt(sign * (h * 3600 + m * 60) as i32)
}

fn parse_digits(s: &str) -> Option<u32> {
    (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse().ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(s: &str) -> String {
        format_date_time(s)
    }

    #[test]
    fn iso_utc_keeps_its_own_time() {
        // GitHub's published_at: shown in UTC, not converted to local time (Qt behaviour).
        assert_eq!(fmt("2025-02-06T13:18:18Z"), "2025-02-06 13:18");
        assert_eq!(fmt("2026-12-14T16:32:30Z"), "2026-12-14 16:32");
    }

    #[test]
    fn iso_variants() {
        assert_eq!(fmt("2025-02-06"), "2025-02-06 00:00");
        assert_eq!(fmt("2025-02-06T13:18"), "2025-02-06 13:18");
        assert_eq!(fmt("2025-02-06 13:18:18"), "2025-02-06 13:18");
        assert_eq!(fmt("2025-02-06T13:18:18.123Z"), "2025-02-06 13:18");
        assert_eq!(fmt("2025-02-06T13:18:18+02:00"), "2025-02-06 13:18");
        assert_eq!(fmt("2025-02-06T13:18:18-0530"), "2025-02-06 13:18");
        assert_eq!(fmt("2025-02-06T24:00:00Z"), "2025-02-07 00:00");
        assert_eq!(fmt("2025-02-06t13:18:18z"), "2025-02-06 13:18");
    }

    #[test]
    fn rfc2822() {
        // HTTP Last-Modified (static updater).
        assert_eq!(fmt("Thu, 06 Feb 2025 13:18:18 GMT"), "2025-02-06 13:18");
        assert_eq!(fmt("Thu, 06 Feb 2025 13:18:18 +0100"), "2025-02-06 13:18");
        assert_eq!(fmt("06 Feb 2025 13:18:18 +0000"), "2025-02-06 13:18");
    }

    #[test]
    fn custom_formats() {
        assert_eq!(fmt("2025/02/06 13:18:18"), "2025-02-06 13:18");
        assert_eq!(fmt("06/02/2025 13:18:18"), "2025-02-06 13:18"); // dd/MM tried first
        assert_eq!(fmt("02/13/2025 13:18:18"), "2025-02-13 13:18"); // falls back to MM/dd
        assert_eq!(fmt("06/02/2025"), "2025-02-06 00:00");
        assert_eq!(fmt("02/13/2025"), "2025-02-13 00:00");
    }

    #[test]
    fn invalid_returns_raw() {
        for s in [
            "",
            "latest",
            "2025-13-01",
            "2025-02-30",
            "0000-01-01",
            "2025-02-06X13:18",
            "v1.2.3",
        ] {
            assert_eq!(fmt(s), s);
            assert!(parse_date_time(s).is_none(), "{s:?} should not parse");
        }
    }

    #[test]
    fn comparison_uses_instants() {
        let a = parse_date_time("2025-02-06T13:00:00Z").unwrap();
        let b = parse_date_time("2025-02-06T14:30:00+02:00").unwrap(); // 12:30 UTC
        assert!(b < a);
        let c = parse_date_time("Thu, 06 Feb 2025 13:00:00 GMT").unwrap();
        assert_eq!(a, c);
    }

    #[test]
    fn bytes() {
        assert_eq!(format_bytes(-1), "");
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "2 KB");
        assert_eq!(format_bytes(2560), "3 KB"); // exact tie rounds up, as in Qt
        assert_eq!(format_bytes(1024 * 1024 + 52429), "1.1 MB");
        assert_eq!(format_bytes(1024 * 1024 * 1024 / 8 * 9), "1.13 GB"); // 1.125 exactly
        assert_eq!(format_bytes(5 * 1024 * 1024 + 300_000), "5.3 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn download_text() {
        assert_eq!(update_download_text(500, 0), "500 B");
        assert_eq!(
            update_download_text(1024 * 1024, 100 * 1024 * 1024),
            "1.0 MB / 100.0 MB"
        );
        assert_eq!(update_download_text(512, 2048), "1 KB / 2 KB"); // 0.5 rounds up
        assert_eq!(update_download_text(0, 2048), "0 KB / 2 KB");
        assert_eq!(update_download_text(10, 100), "10 B / 100 B");
    }
}
