// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Local wall-clock times to UTC on daylight saving days: skipped times move to the first valid minute, repeated times pick the wider side of a range.

use chrono::{DateTime, Duration, Local, NaiveDateTime, TimeZone, Utc};

pub fn first_valid_local(
    t: NaiveDateTime,
    resolve: impl Fn(NaiveDateTime) -> Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    (0..=24 * 60).find_map(|m| resolve(t.checked_add_signed(Duration::minutes(m))?))
}

pub fn local_range_start(t: NaiveDateTime) -> DateTime<Utc> {
    first_valid_local(t, |t| Local.from_local_datetime(&t).earliest().map(|d| d.with_timezone(&Utc)))
        .unwrap_or_else(|| t.and_utc())
}

pub fn local_range_end(t: NaiveDateTime) -> DateTime<Utc> {
    first_valid_local(t, |t| Local.from_local_datetime(&t).latest().map(|d| d.with_timezone(&Utc)))
        .unwrap_or_else(|| t.and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn a_skipped_local_time_becomes_the_first_valid_minute_s20_d20() {
        let _why = br_testwhy::why!("s20 D20: a Danger zone time inside the skipped daylight saving hour became now, so a range delete covered more than chosen; it moves to the first valid minute after the gap");
        let at = |h, m| NaiveDate::from_ymd_opt(2026, 3, 29).unwrap().and_hms_opt(h, m, 0).unwrap();
        let berlin = |t: NaiveDateTime| (t < at(2, 0) || t >= at(3, 0)).then(|| t.and_utc());
        assert_eq!(first_valid_local(at(2, 30), berlin), Some(at(3, 0).and_utc()));
        assert_eq!(first_valid_local(at(1, 59), berlin), Some(at(1, 59).and_utc()));
        assert_eq!(first_valid_local(at(3, 0), berlin), Some(at(3, 0).and_utc()));
        let day_skipped = |t: NaiveDateTime| (t.date() != at(0, 0).date()).then(|| t.and_utc());
        assert_eq!(
            first_valid_local(at(0, 0), day_skipped),
            Some(NaiveDate::from_ymd_opt(2026, 3, 30).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc())
        );
        assert!(local_range_start(at(12, 0)) <= local_range_end(at(12, 0)));
    }
}
