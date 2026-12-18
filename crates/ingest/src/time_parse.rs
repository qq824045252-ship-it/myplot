use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Timelike};

/// Parse a timestamp cell (Excel serial number, ISO-8601, slash/dash datetime, time-only, or epoch)
/// into absolute Unix epoch milliseconds (`_t_ms: Int64`).
pub fn parse_timestamp_ms(raw: &str, fallback_date: NaiveDate) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    // 1. Numeric value: Excel serial date OR Unix epoch seconds / milliseconds.
    if let Ok(num) = s.parse::<f64>() {
        if !num.is_finite() {
            return None;
        }
        // Excel serial date (typical years 1970..2100 => 25569..73050)
        if (20_000.0..100_000.0).contains(&num) {
            return Some(excel_serial_to_ms(num));
        }
        // Fraction of day (0.0..1.0) -> Excel time-only on fallback_date
        if (0.0..1.0).contains(&num) {
            let base = fallback_date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
            return Some(base + (num * 86_400_000.0).round() as i64);
        }
        // Unix epoch milliseconds (1e12..1e14)
        if (1_000_000_000_000.0..100_000_000_000_000.0).contains(&num) {
            return Some(num.round() as i64);
        }
        // Unix epoch seconds (1e9..1e11)
        if (1_000_000_000.0..100_000_000_000.0).contains(&num) {
            return Some((num * 1000.0).round() as i64);
        }
        // Relative elapsed seconds (0..86400*30) -> anchor to fallback_date
        if (0.0..2_592_000.0).contains(&num) {
            let base = fallback_date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
            return Some(base + (num * 1000.0).round() as i64);
        }
        return None;
    }

    // 2. RFC3339 / ISO-8601 with timezone
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }

    // Normalize common CJK or dot date separators
    let normalized = s
        .replace('年', "-")
        .replace('月', "-")
        .replace('日', " ")
        .replace('T', " ");
    let s = normalized.trim();

    // 3. Common NaiveDateTime formats
    const DT_FORMATS: &[&str] = &[
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y/%m/%d %H:%M:%S%.f",
        "%Y.%m.%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
        "%Y.%m.%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M",
        "%m/%d/%Y %H:%M:%S%.f",
        "%m/%d/%Y %H:%M:%S",
        "%d/%m/%Y %H:%M:%S",
        "%Y%m%d %H:%M:%S%.f",
        "%Y%m%d_%H%M%S",
    ];
    for fmt in DT_FORMATS {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(ndt.and_utc().timestamp_millis());
        }
    }

    // 4. Time-only strings (HH:MM:SS.fff or HH:MM:SS) anchored to fallback_date
    const TIME_FORMATS: &[&str] = &["%H:%M:%S%.f", "%H:%M:%S", "%H:%M"];
    for fmt in TIME_FORMATS {
        if let Ok(nt) = NaiveTime::parse_from_str(s, fmt) {
            let base = fallback_date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
            let ms = (nt.num_seconds_from_midnight() as i64) * 1000
                + (nt.nanosecond() as i64) / 1_000_000;
            return Some(base + ms);
        }
    }

    // 5. Date-only strings
    for fmt in ["%Y-%m-%d", "%Y/%m/%d", "%Y.%m.%d"] {
        if let Ok(nd) = NaiveDate::parse_from_str(s, fmt) {
            return Some(nd.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
        }
    }

    None
}

/// Convert Excel 1900-system serial date (with Lotus 1-2-3 leap-year bug, epoch 1899-12-30) to Unix ms.
pub fn excel_serial_to_ms(serial: f64) -> i64 {
    // 1899-12-30 to 1970-01-01 is 25,569 days.
    let days_since_unix = serial - 25_569.0;
    (days_since_unix * 86_400_000.0).round() as i64
}

/// Quick predicate used by header-row auto-detection to check whether a cell looks like a timestamp or number.
pub fn looks_like_time_or_number(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if s.parse::<f64>().is_ok() {
        return true;
    }
    let fallback = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    parse_timestamp_ms(s, fallback).is_some()
}

/// Check if a cell looks like a clean header label (non-empty text, not purely numeric/date).
pub fn looks_like_header_text(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if s.parse::<f64>().is_ok() {
        return false;
    }
    let fallback = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    if parse_timestamp_ms(s, fallback).is_some() {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_various_timestamps() {
        let fb = NaiveDate::from_ymd_opt(2026, 12, 17).unwrap();
        let ms_iso = parse_timestamp_ms("2026-12-17 08:14:02.500", fb).unwrap();
        assert_eq!(ms_iso % 1000, 500);
        assert!(parse_timestamp_ms("2026/12/17 08:14:02", fb).is_some());
        assert!(parse_timestamp_ms("08:14:02.125", fb).is_some());
        // Excel serial for 2026-12-17 00:00:00 (25569 + days from 1970-01-01 to 2026-12-17)
        let ms_xl = parse_timestamp_ms("46373.5", fb).unwrap();
        assert!(ms_xl > 1_700_000_000_000);
    }
}
