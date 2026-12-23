//! DVR local times. They carry no time zone from end to end, because the DVR
//! does not say which one it uses and converting would shift recordings.

use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

/// Years outside this range are corrupt data, not recordings.
const YEARS: std::ops::RangeInclusive<i32> = 2000..=2099;

/// Builds a time, or `None` if there is no such date or time of day.
pub fn local_time(date: (i32, u8, u8), time: (u8, u8, u8)) -> Option<PrimitiveDateTime> {
    let time = Time::from_hms(time.0, time.1, time.2).ok()?;
    Some(PrimitiveDateTime::new(
        local_date(date.0, date.1, date.2)?,
        time,
    ))
}

fn local_date(year: i32, month: u8, day: u8) -> Option<Date> {
    let month = Month::try_from(month).ok()?;
    YEARS
        .contains(&year)
        .then(|| Date::from_calendar_date(year, month, day).ok())?
}

/// Frame timestamps are local time encoded as if it were UTC.
pub fn from_micros(micros: u64) -> Option<PrimitiveDateTime> {
    let t = OffsetDateTime::from_unix_timestamp_nanos(i128::from(micros) * 1000).ok()?;
    YEARS
        .contains(&t.year())
        .then(|| PrimitiveDateTime::new(t.date(), t.time()))
}

/// Matches `text` against `pattern`, where `0` stands for a digit, and returns
/// the runs of digits. Stricter than `str::parse`, which accepts `+1`.
fn numbers<const N: usize>(text: &str, pattern: &str) -> Option<[u16; N]> {
    let mut out = [0u16; N];
    let mut field = 0;
    if text.len() != pattern.len() {
        return None;
    }
    for (c, p) in text.bytes().zip(pattern.bytes()) {
        if p == b'0' && c.is_ascii_digit() {
            let n = out.get_mut(field)?;
            *n = *n * 10 + u16::from(c - b'0');
        } else if p != b'0' && c == p {
            field += 1;
        } else {
            return None;
        }
    }
    Some(out)
}

fn small(n: u16) -> u8 {
    u8::try_from(n).unwrap_or(u8::MAX)
}

/// Parses `YYYY-MM` as the first day of that month.
pub fn parse_month(text: &str) -> Option<Date> {
    let [y, m] = numbers(text, "0000-00")?;
    local_date(y.into(), small(m), 1)
}

/// Parses `YYYY-MM-DD`.
pub fn parse_date(text: &str) -> Option<Date> {
    let [y, m, d] = numbers(text, "0000-00-00")?;
    local_date(y.into(), small(m), small(d))
}

/// Parses `YYYY-MM-DDTHH:MM:SS`. A zone or offset is an error.
pub fn parse_time(text: &str) -> Option<PrimitiveDateTime> {
    let [y, mo, d, h, mi, s] = numbers(text, "0000-00-00T00:00:00")?;
    local_time(
        (y.into(), small(mo), small(d)),
        (small(h), small(mi), small(s)),
    )
}

pub fn format_month(date: Date) -> String {
    format!("{:04}-{:02}", date.year(), u8::from(date.month()))
}

pub fn format_date(date: Date) -> String {
    format!("{}-{:02}", format_month(date), date.day())
}

pub fn format_time(t: PrimitiveDateTime) -> String {
    format!(
        "{}T{:02}:{:02}:{:02}",
        format_date(t.date()),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Keeps a time as text in JSON.
pub mod text {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};
    use time::PrimitiveDateTime;

    pub fn serialize<S: Serializer>(t: &PrimitiveDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::format_time(*t))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PrimitiveDateTime, D::Error> {
        super::parse_time(&String::deserialize(d)?).ok_or_else(|| D::Error::custom("not a time"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips() {
        for text in ["2026-01-02T03:04:05", "2024-02-29T23:59:59"] {
            assert_eq!(format_time(parse_time(text).unwrap()), text);
        }
        assert_eq!(format_date(parse_date("2026-12-31").unwrap()), "2026-12-31");
        assert_eq!(format_month(parse_month("2026-02").unwrap()), "2026-02");
    }

    #[test]
    fn impossible_or_loosely_written_values_are_refused() {
        for text in [
            "2026-02-29T00:00:00",
            "2026-13-01T00:00:00",
            "2026-00-01T00:00:00",
            "2026-01-01T24:00:00",
            "2026-01-01T00:60:00",
            "2026-01-01T00:00:60",
            "1999-01-01T00:00:00",
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:00+01:00",
            "2026-01-01 00:00:00",
            "2026-1-01T00:00:00",
            "+026-01-01T00:00:00",
            "２026-01-01T00:00",
            "",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
        assert_eq!(parse_date("2026-12-32"), None);
        assert_eq!(parse_month("2026-12-01"), None);
    }

    /// 02:30 does not exist on the day clocks go forward in much of the world, and
    /// happens twice when they go back. With no zone, both are ordinary times.
    #[test]
    fn clock_changes_do_not_shift_times() {
        for text in [
            "2026-03-29T01:30:00",
            "2026-03-08T02:30:00",
            "2026-11-01T01:30:00",
        ] {
            assert_eq!(format_time(parse_time(text).unwrap()), text);
        }
        let gap =
            parse_time("2026-03-08T03:00:00").unwrap() - parse_time("2026-03-08T01:59:59").unwrap();
        assert_eq!(gap.whole_seconds(), 3601);
    }

    #[test]
    fn frame_timestamps() {
        // 2026-12-23 08:00:00.5
        let t = from_micros(1_798_012_800_500_000).unwrap();
        assert_eq!(format_time(t), "2026-12-23T08:00:00");
        assert_eq!(t.millisecond(), 500);
        assert_eq!(from_micros(0), None);
        assert_eq!(from_micros(u64::MAX), None);
    }
}
