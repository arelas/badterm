//! Dates as the user's clock has them, from the Unix seconds that are kept.

use std::fmt::Display;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

/// `2026-12-17`, where the user is.
pub fn date(ts: u64) -> String {
    shown(ts, &Local, "%Y-%m-%d")
}

/// `201530`, for the names of files.
pub fn time(ts: u64) -> String {
    shown(ts, &Local, "%H%M%S")
}

/// `2026-12-17-201530`, for the names of files.
pub fn stamp(ts: u64) -> String {
    shown(ts, &Local, "%Y-%m-%d-%H%M%S")
}

fn shown<Z: TimeZone>(ts: u64, zone: &Z, how: &str) -> String
where
    Z::Offset: Display,
{
    let utc = i64::try_from(ts).ok().and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0));
    utc.map(|t| t.with_timezone(zone).format(how).to_string()).unwrap_or_default()
}

/// A date as SyncTERM writes it in its lists: `Jan  5 2026 12:34:56`, the
/// C library's way, in local time; `Never` for none.
pub fn to_syncterm(ts: Option<u64>) -> String {
    ts.map_or_else(|| "Never".into(), |ts| shown(ts, &Local, "%b %e %Y %H:%M:%S"))
}

/// Read one: with or without the time, or as the seconds (BadTerm before
/// 1.0 wrote those). None for `Never`, 0, and what is no date.
pub fn from_syncterm(text: &str) -> Option<u64> {
    from_syncterm_in(text, &Local)
}

fn from_syncterm_in<Z: TimeZone>(text: &str, zone: &Z) -> Option<u64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if let [seconds] = words.as_slice() {
        return seconds.parse().ok().filter(|&s| s != 0);
    }
    let at = match words.get(3) {
        Some(time) => {
            NaiveDateTime::parse_from_str(&format!("{} {time}", words[..3].join(" ")), "%b %d %Y %H:%M:%S").ok()?
        }
        None => NaiveDate::parse_from_str(&words.join(" "), "%b %d %Y").ok()?.and_hms_opt(0, 0, 0)?,
    };
    // An hour the clocks jumped over was never on them: the one after it.
    let there = |t: NaiveDateTime| zone.from_local_datetime(&t).earliest();
    let t = there(at).or_else(|| there(at + chrono::TimeDelta::hours(1)))?;
    u64::try_from(t.timestamp()).ok().filter(|&s| s != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn dates_are_where_the_caller_is() {
        // New York, at eight in the evening: London has tomorrow already.
        let york = FixedOffset::west_opt(5 * 3600).unwrap();
        let at = 1_797_555_600; // 2026-12-18 01:00 UTC
        assert_eq!(shown(at, &Utc, "%Y-%m-%d-%H%M%S"), "2026-12-18-010000");
        assert_eq!(shown(at, &york, "%Y-%m-%d-%H%M%S"), "2026-12-17-200000");
        // What the program shows is in the clock's zone, whatever that is.
        assert_eq!(stamp(at), format!("{}-{}", date(at), time(at)));
        assert_eq!(shown(u64::MAX, &Utc, "%Y"), "");
    }

    #[test]
    fn syncterms_dates() {
        let utc = |s| from_syncterm_in(s, &Utc);
        assert_eq!(utc("Jan 05 2026 12:34:56"), Some(1_767_616_496));
        assert_eq!(utc("Jan  5 2026 12:34:56"), Some(1_767_616_496));
        assert_eq!(utc("Jan 5 2026"), Some(1_767_571_200));
        assert_eq!(utc("1760000000"), Some(1_760_000_000));
        for none in ["Never", "", "0", "never ever", "Foo 12 2026 00:00:00"] {
            assert_eq!(utc(none), None, "{none}");
        }
        assert_eq!(to_syncterm(None), "Never");
        // As the C library writes it: the day takes two places.
        assert_eq!(shown(1_767_616_496, &Utc, "%b %e %Y %H:%M:%S"), "Jan  5 2026 12:34:56");
        // There and back, in the user's zone.
        for ts in [1, 1_767_616_496, 1_782_000_000, 1_797_555_600] {
            assert_eq!(from_syncterm(&to_syncterm(Some(ts))), Some(ts), "{}", to_syncterm(Some(ts)));
        }
    }
}
