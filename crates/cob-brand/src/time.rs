//! Shared display timestamps.
//!
//! CobDeck's logs and timestamp gutters always use Beijing time (UTC+08:00),
//! independent of the operating system's configured timezone. China has no
//! daylight-saving transitions, so a fixed offset is exact.

use std::time::{SystemTime, UNIX_EPOCH};

/// Beijing is UTC+8 with no daylight-saving time.
pub const BEIJING_OFFSET_SECONDS: i64 = 8 * 60 * 60;

/// RFC 3339 timestamp in Beijing time, e.g. `2026-12-16T04:24:01+08:00`.
pub fn beijing_log_timestamp(time: SystemTime) -> String {
    let (seconds, _) = unix_seconds_and_millis(time);
    let (year, month, day, hour, minute, second) = beijing_parts(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+08:00")
}

/// Wall-clock time in Beijing time with millisecond precision, e.g.
/// `04:24:01.123`. Used by the terminal line-timestamp gutter.
pub fn beijing_clock_time(time: SystemTime) -> String {
    let (seconds, millis) = unix_seconds_and_millis(time);
    let (_, _, _, hour, minute, second) = beijing_parts(seconds);
    format!("{hour:02}:{minute:02}:{second:02}.{millis:03}")
}

fn unix_seconds_and_millis(time: SystemTime) -> (i64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => (duration.as_secs() as i64, duration.subsec_millis()),
        Err(error) => {
            let duration = error.duration();
            let mut seconds = -(duration.as_secs() as i64);
            let nanos = duration.subsec_nanos();
            if nanos == 0 {
                (seconds, 0)
            } else {
                seconds -= 1;
                (seconds, (1_000_000_000 - nanos) / 1_000_000)
            }
        }
    }
}

fn beijing_parts(unix_seconds: i64) -> (i64, u32, u32, u32, u32, u32) {
    let local = unix_seconds.saturating_add(BEIJING_OFFSET_SECONDS);
    let days = local.div_euclid(86_400);
    let seconds_of_day = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = (seconds_of_day / 3_600) as u32;
    let minute = ((seconds_of_day % 3_600) / 60) as u32;
    let second = (seconds_of_day % 60) as u32;
    (year, month, day, hour, minute, second)
}

/// Convert days since 1970-01-01 to a proleptic Gregorian date (Howard
/// Hinnant's `civil_from_days` algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn unix_epoch_is_eight_in_the_morning_in_beijing() {
        assert_eq!(
            beijing_log_timestamp(UNIX_EPOCH),
            "1970-01-01T08:00:00+08:00"
        );
        assert_eq!(beijing_clock_time(UNIX_EPOCH), "08:00:00.000");
    }

    #[test]
    fn known_utc_timestamp_crosses_the_beijing_day_boundary() {
        let time = UNIX_EPOCH + Duration::from_secs(1_797_366_241);
        assert_eq!(
            beijing_log_timestamp(time),
            "2026-12-16T04:24:01+08:00"
        );
        assert_eq!(beijing_clock_time(time), "04:24:01.000");
    }

    #[test]
    fn clock_time_keeps_milliseconds() {
        let time = UNIX_EPOCH + Duration::from_millis(1_700_000_000_789);
        assert_eq!(
            beijing_log_timestamp(time),
            "2023-11-15T06:13:20+08:00"
        );
        assert_eq!(beijing_clock_time(time), "06:13:20.789");
    }

    #[test]
    fn leap_day_is_preserved() {
        // 2024-02-29T23:30:00+08:00 == 2024-02-29T15:30:00Z
        let time = UNIX_EPOCH + Duration::from_secs(1_709_220_600);
        assert_eq!(
            beijing_log_timestamp(time),
            "2024-02-29T23:30:00+08:00"
        );
    }
}
