// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Strict RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) parsing to [`SystemTime`].

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::TrustError;

pub fn parse_rfc3339_utc(s: &str) -> Result<SystemTime, TrustError> {
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return Err(TrustError::BadFormat(format!(
            "expires must be RFC 3339 UTC 'YYYY-MM-DDTHH:MM:SSZ', got '{s}'"
        )));
    }

    let year = parse_digits(&b[0..4], s)?;
    let month = parse_digits(&b[5..7], s)?;
    let day = parse_digits(&b[8..10], s)?;
    let hour = parse_digits(&b[11..13], s)?;
    let minute = parse_digits(&b[14..16], s)?;
    let second = parse_digits(&b[17..19], s)?;

    if year < 1970 {
        return Err(TrustError::BadFormat(format!(
            "expires year must be >= 1970, got '{s}'"
        )));
    }
    if !(1..=12).contains(&month) {
        return Err(TrustError::BadFormat(format!(
            "expires month out of range in '{s}'"
        )));
    }
    let max_day = days_in_month(year, month);
    if !(1..=max_day).contains(&day) {
        return Err(TrustError::BadFormat(format!(
            "expires day out of range in '{s}'"
        )));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(TrustError::BadFormat(format!(
            "expires time out of range in '{s}'"
        )));
    }

    let days = days_from_civil(year as i64, month, day);
    let secs = (days as u64)
        .checked_mul(86_400)
        .and_then(|d| d.checked_add((hour as u64) * 3_600 + (minute as u64) * 60 + (second as u64)))
        .ok_or_else(|| TrustError::BadFormat(format!("expires timestamp overflow: '{s}'")))?;

    UNIX_EPOCH
        .checked_add(Duration::from_secs(secs))
        .ok_or_else(|| TrustError::BadFormat(format!("expires out of SystemTime range: '{s}'")))
}

fn parse_digits(slice: &[u8], full: &str) -> Result<u32, TrustError> {
    let mut acc: u32 = 0;
    for &c in slice {
        if !c.is_ascii_digit() {
            return Err(TrustError::BadFormat(format!(
                "invalid digit in RFC 3339 timestamp '{full}'"
            )));
        }
        acc = acc * 10 + (c - b'0') as u32;
    }
    Ok(acc)
}

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_utc_timestamps() {
        let _why = br_testwhy::why!("documented: trust expires field parses exact RFC 3339 UTC timestamps via Hinnant civil-date math (agents.md 3.14)");
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z").unwrap(), UNIX_EPOCH);
        assert_eq!(
            parse_rfc3339_utc("2000-02-29T00:00:00Z").unwrap(),
            UNIX_EPOCH + Duration::from_secs(11_016 * 86_400)
        );
        assert_eq!(
            parse_rfc3339_utc("2026-11-30T12:34:56Z").unwrap(),
            UNIX_EPOCH + Duration::from_secs(20_787 * 86_400 + 12 * 3_600 + 34 * 60 + 56)
        );
    }

    #[test]
    fn rejects_invalid_timestamps() {
        let _why = br_testwhy::why!("documented: trust expires rejects offsets, subseconds, pre-1970 dates, and invalid calendar dates (agents.md 3.14)");
        for bad in [
            "",
            "2027-01-01",
            "2027-01-01 00:00:00Z",
            "2027-01-01T00:00:00+00:00",
            "2027-01-01T00:00:00.000Z",
            "2027-02-29T00:00:00Z",
            "2027-13-01T00:00:00Z",
            "2027-00-01T00:00:00Z",
            "2027-01-32T00:00:00Z",
            "2027-01-01T24:00:00Z",
            "2027-01-01T00:60:00Z",
            "2027-01-01T00:00:60Z",
            "1969-12-31T23:59:59Z",
        ] {
            assert!(
                parse_rfc3339_utc(bad).is_err(),
                "expected error for timestamp '{bad}'"
            );
        }
    }
}
