//! Relative dates for the list and absolute dates for the reader, in a caller-chosen time zone.

use chrono::{DateTime, Datelike, TimeZone};

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn at<Tz: TimeZone>(ms: i64, tz: &Tz) -> Option<DateTime<Tz>> {
    DateTime::from_timestamp_millis(ms).map(|d| d.with_timezone(tz))
}

/// "14:05" today, "Yesterday", a weekday within the last week, "4 Mar" this year, else "4 Mar 2023".
pub fn relative<Tz: TimeZone>(ts_ms: i64, now_ms: i64, tz: &Tz) -> String {
    let (Some(t), Some(now)) = (at(ts_ms, tz), at(now_ms, tz)) else {
        return String::new();
    };
    let days = now
        .date_naive()
        .signed_duration_since(t.date_naive())
        .num_days();
    match days {
        ..=-1 | 0 => t.naive_local().format("%H:%M").to_string(),
        1 => "Yesterday".into(),
        2..=6 => DAYS[t.weekday().num_days_from_monday() as usize].into(),
        _ if t.year() == now.year() => format!("{} {}", t.day(), MONTHS[t.month0() as usize]),
        _ => format!("{} {} {}", t.day(), MONTHS[t.month0() as usize], t.year()),
    }
}

/// "Tue 4 Mar 2025, 14:05".
pub fn full<Tz: TimeZone>(ts_ms: i64, tz: &Tz) -> String {
    let Some(t) = at(ts_ms, tz) else {
        return String::new();
    };
    format!(
        "{} {} {} {}, {}",
        DAYS[t.weekday().num_days_from_monday() as usize],
        t.day(),
        MONTHS[t.month0() as usize],
        t.year(),
        t.naive_local().format("%H:%M")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn ms(y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
        chrono::Utc
            .with_ymd_and_hms(y, m, d, h, mi, 0)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn buckets() {
        let tz = FixedOffset::east_opt(0).unwrap();
        let now = ms(2025, 3, 12, 15, 0);
        assert_eq!(relative(ms(2025, 3, 12, 9, 5), now, &tz), "09:05");
        assert_eq!(relative(ms(2025, 3, 11, 23, 59), now, &tz), "Yesterday");
        assert_eq!(relative(ms(2025, 3, 8, 10, 0), now, &tz), "Sat");
        assert_eq!(relative(ms(2025, 3, 4, 10, 0), now, &tz), "4 Mar");
        assert_eq!(relative(ms(2024, 12, 24, 10, 0), now, &tz), "24 Dec 2024");
        assert_eq!(full(ms(2025, 3, 4, 14, 5), &tz), "Tue 4 Mar 2025, 14:05");
    }

    #[test]
    fn uses_the_given_time_zone_for_the_day_boundary() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let paris = FixedOffset::east_opt(3600).unwrap();
        let now = ms(2025, 3, 12, 0, 30);
        let ts = ms(2025, 3, 11, 23, 30);
        assert_eq!(relative(ts, now, &utc), "Yesterday");
        assert_eq!(relative(ts, now, &paris), "00:30");
    }
}
