//! Time formatting and UTC calendar helpers shared across browser stores and UI shells.

/// Formats a Unix timestamp (seconds) as a short human-readable relative label.
pub fn format_relative_timestamp(unix_secs: u64, now: u64) -> String {
    if now >= unix_secs {
        let diff = now - unix_secs;
        if diff < 60 {
            return "Just now".to_string();
        } else if diff < 3600 {
            return format!("{}m ago", diff / 60);
        } else if diff < 86400 {
            return format!("{}h ago", diff / 3600);
        } else if diff < 86400 * 7 {
            return format!("{}d ago", diff / 86400);
        }
    }
    let days = unix_secs / 86400;
    format!("{days}d after 1970")
}

/// Decomposes a Unix timestamp (seconds) into `(year, month, day, hour, minute, second)` in UTC.
pub fn decompose_utc(unix_secs: u64) -> (i64, u32, u32, u64, u64, u64) {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, second)
}

/// Formats a Unix timestamp (seconds) as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_iso8601_utc(unix_secs: u64) -> String {
    let (year, month, day, hour, minute, second) = decompose_utc(unix_secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Formats `unix_secs` as a compact human-readable UTC date/time (`YYYY-MM-DD HH:MM`).
pub fn format_display_date(unix_secs: u64) -> String {
    if unix_secs == 0 {
        return String::new();
    }
    let (year, month, day, hour, minute, _) = decompose_utc(unix_secs);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) back to Unix seconds.
pub fn parse_iso8601_utc(text: &str) -> Option<u64> {
    let bytes = text.trim().as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    let trimmed = text.trim();
    let year: i64 = trimmed[0..4].parse().ok()?;
    let month: u32 = trimmed[5..7].parse().ok()?;
    let day: u32 = trimmed[8..10].parse().ok()?;
    let hour: u64 = trimmed[11..13].parse().ok()?;
    let minute: u64 = trimmed[14..16].parse().ok()?;
    let second: u64 = trimmed[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Converts days since 1970-01-01 to `(year, month, day)` using Howard Hinnant's algorithm.
pub fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Converts `(year, month, day)` to days since 1970-01-01 using Howard Hinnant's algorithm.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_timestamp_buckets() {
        assert_eq!(format_relative_timestamp(1000, 1030), "Just now");
        assert_eq!(format_relative_timestamp(1000, 1180), "3m ago");
        assert_eq!(format_relative_timestamp(1000, 8200), "2h ago");
        assert_eq!(format_relative_timestamp(0, 86400 * 3), "3d ago");
        assert_eq!(format_relative_timestamp(86400 * 10, 86400 * 20), "10d after 1970");
    }

    #[test]
    fn iso8601_utc_epoch_and_leap_day() {
        assert_eq!(format_iso8601_utc(0), "1970-01-01T00:00:00Z");
        // 2024-02-29T12:34:56Z
        assert_eq!(format_iso8601_utc(1_709_210_096), "2024-02-29T12:34:56Z");
        assert_eq!(parse_iso8601_utc("2024-02-29T12:34:56Z"), Some(1_709_210_096));
    }
}
