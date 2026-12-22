// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Duration, time-window, interval, clock-time and 5-field local cron scheduling.

use chrono::{DateTime, Datelike, Days, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Weekday};

const ALL_HOURS: u32 = (1 << 24) - 1;
const LONGEST_REPEAT: Duration = Duration::hours(3);
const LONGEST_GAP_MIN: i64 = 24 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockWindow {
    pub start_min: u16,
    pub end_min: u16,
}

impl ClockWindow {
    pub fn parse(start: &str, end: &str) -> Result<Self, String> {
        let (sh, sm) = parse_clock_hm(start)?;
        let (eh, em) = parse_clock_hm(end)?;
        Ok(Self {
            start_min: u16::from(sh) * 60 + u16::from(sm),
            end_min: u16::from(eh) * 60 + u16::from(em),
        })
    }

    pub fn contains_now(&self) -> bool {
        let now = Local::now();
        let cur = (now.hour() * 60 + now.minute()) as u16;
        if self.start_min <= self.end_min {
            cur >= self.start_min && cur <= self.end_min
        } else {
            cur >= self.start_min || cur <= self.end_min
        }
    }
}

pub fn parse_clock_hm(s: &str) -> Result<(u8, u8), String> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 2 {
        return Err(format!("invalid time '{s}', expected HH:MM"));
    }
    let h = parts[0]
        .parse::<u8>()
        .map_err(|_| format!("invalid hour in '{s}'"))?;
    let m = parts[1]
        .parse::<u8>()
        .map_err(|_| format!("invalid minute in '{s}'"))?;
    if h > 23 || m > 59 {
        return Err(format!("time out of range '{s}'"));
    }
    Ok((h, m))
}

pub fn parse_duration_ms(s: &str) -> Result<u64, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("empty duration".to_string());
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut total: u64 = 0;
    let mut any = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            return Err(format!("invalid duration '{s}'"));
        }
        let val = trimmed[num_start..i]
            .parse::<u64>()
            .map_err(|_| format!("duration overflow '{s}'"))?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &trimmed[unit_start..i];
        let mult: u64 = match unit.to_ascii_lowercase().as_str() {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => return Err(format!("unknown duration unit '{unit}' in '{s}'")),
        };
        let part = val
            .checked_mul(mult)
            .ok_or_else(|| format!("duration overflow '{s}'"))?;
        total = total
            .checked_add(part)
            .ok_or_else(|| format!("duration overflow '{s}'"))?;
        any = true;
    }
    if !any {
        return Err(format!("invalid duration '{s}'"));
    }
    Ok(total)
}

pub fn parse_weekday(s: &str) -> Result<Weekday, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "mon" | "monday" => Ok(Weekday::Mon),
        "tue" | "tues" | "tuesday" => Ok(Weekday::Tue),
        "wed" | "wednesday" => Ok(Weekday::Wed),
        "thu" | "thur" | "thurs" | "thursday" => Ok(Weekday::Thu),
        "fri" | "friday" => Ok(Weekday::Fri),
        "sat" | "saturday" => Ok(Weekday::Sat),
        "sun" | "sunday" => Ok(Weekday::Sun),
        _ => Err(format!("invalid weekday '{s}'")),
    }
}

#[derive(Debug, Clone)]
pub struct CronExpr {
    raw: String,
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_any: bool,
    dow_any: bool,
}

impl CronExpr {
    pub fn parse(src: &str) -> Result<Self, String> {
        let fields: Vec<&str> = src.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!(
                "cron expression must have 5 fields, got {}",
                fields.len()
            ));
        }
        let minutes = parse_cron_field(fields[0], 0, 59, false)?;
        let hours = parse_cron_field(fields[1], 0, 23, false)? as u32;
        let dom_any = fields[2] == "*";
        let dom = parse_cron_field(fields[2], 1, 31, false)? as u32;
        let months = parse_cron_field(fields[3], 1, 12, false)? as u16;
        let dow_any = fields[4] == "*";
        let dow = parse_cron_field(fields[4], 0, 7, true)? as u8;
        if minutes == 0 || hours == 0 || dom == 0 || months == 0 || dow == 0 {
            return Err(format!("cron expression matches no time: '{src}'"));
        }
        Ok(Self {
            raw: src.trim().to_string(),
            minutes,
            hours,
            dom,
            months,
            dow,
            dom_any,
            dow_any,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn next_after_ms(&self, after_ms: i64) -> Option<i64> {
        self.next_after_in(&Local, after_ms)
    }

    fn next_after_in<T: TimeZone>(&self, tz: &T, after_ms: i64) -> Option<i64> {
        let local = tz.timestamp_millis_opt(after_ms).single()?.naive_local();
        let next_min = local.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
        if self.hours != ALL_HOURS {
            return self.next_match(after_ms, next_min, |t| first_valid(tz, t));
        }
        let first = self.next_match(after_ms, next_min, |t| tz.from_local_datetime(t).earliest());
        let repeated = self.next_match(after_ms, next_min - LONGEST_REPEAT, |t| tz.from_local_datetime(t).latest());
        [first, repeated].into_iter().flatten().min()
    }

    fn next_match<T: TimeZone>(
        &self,
        after_ms: i64,
        next_min: NaiveDateTime,
        at: impl Fn(&NaiveDateTime) -> Option<DateTime<T>>,
    ) -> Option<i64> {
        let mut year = next_min.year();
        let max_year = year + 4;
        let mut month = next_min.month();
        let mut day = next_min.day();
        let mut hour = next_min.hour();
        let mut minute = next_min.minute();

        while year <= max_year {
            if (self.months & (1u16 << month)) == 0 {
                if month == 12 {
                    year += 1;
                    month = 1;
                } else {
                    month += 1;
                }
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            }
            let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
                if month == 12 {
                    year += 1;
                    month = 1;
                } else {
                    month += 1;
                }
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            };
            let dom_ok = (self.dom & (1u32 << day)) != 0;
            let dow_bit = date.weekday().num_days_from_sunday();
            let dow_ok = (self.dow & (1u8 << dow_bit)) != 0;
            let day_ok = match (self.dom_any, self.dow_any) {
                (true, true) => true,
                (false, true) => dom_ok,
                (true, false) => dow_ok,
                (false, false) => dom_ok || dow_ok,
            };
            if !day_ok {
                let next_date = date.checked_add_days(Days::new(1))?;
                year = next_date.year();
                month = next_date.month();
                day = next_date.day();
                hour = 0;
                minute = 0;
                continue;
            }
            if (self.hours & (1u32 << hour)) == 0 {
                hour += 1;
                minute = 0;
                if hour >= 24 {
                    let next_date = date.checked_add_days(Days::new(1))?;
                    year = next_date.year();
                    month = next_date.month();
                    day = next_date.day();
                    hour = 0;
                }
                continue;
            }
            if (self.minutes & (1u64 << minute)) == 0 {
                minute += 1;
                if minute >= 60 {
                    minute = 0;
                    hour += 1;
                    if hour >= 24 {
                        let next_date = date.checked_add_days(Days::new(1))?;
                        year = next_date.year();
                        month = next_date.month();
                        day = next_date.day();
                        hour = 0;
                    }
                }
                continue;
            }
            let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
            if let Some(local_dt) = at(&NaiveDateTime::new(date, time)) {
                let ts = local_dt.timestamp_millis();
                if ts > after_ms {
                    return Some(ts);
                }
            }
            minute += 1;
            if minute >= 60 {
                minute = 0;
                hour += 1;
                if hour >= 24 {
                    let next_date = date.checked_add_days(Days::new(1))?;
                    year = next_date.year();
                    month = next_date.month();
                    day = next_date.day();
                    hour = 0;
                }
            }
        }
        None
    }
}

fn first_valid<T: TimeZone>(tz: &T, t: &NaiveDateTime) -> Option<DateTime<T>> {
    (0..=LONGEST_GAP_MIN).find_map(|m| tz.from_local_datetime(&(*t + Duration::minutes(m))).earliest())
}

fn parse_cron_field(field: &str, min: u32, max: u32, is_dow: bool) -> Result<u64, String> {
    let mut mask = 0u64;
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("empty item in cron field '{field}'"));
        }
        let (range_part, step) = if let Some((l, r)) = part.split_once('/') {
            let s = r
                .parse::<u32>()
                .map_err(|_| format!("invalid cron step '{r}'"))?;
            if s == 0 {
                return Err("cron step cannot be 0".to_string());
            }
            (l, s)
        } else {
            (part, 1u32)
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let sa = parse_cron_atom(a, min, max, is_dow)?;
            let sb = parse_cron_atom(b, min, max, is_dow)?;
            if sa > sb {
                return Err(format!("invalid cron range '{range_part}'"));
            }
            (sa, sb)
        } else {
            let v = parse_cron_atom(range_part, min, max, is_dow)?;
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        let mut cur = start;
        while cur <= end {
            let bit = if is_dow && cur == 7 { 0 } else { cur };
            mask |= 1u64 << bit;
            cur = cur.saturating_add(step);
        }
    }
    Ok(mask)
}

fn parse_cron_atom(atom: &str, min: u32, max: u32, is_dow: bool) -> Result<u32, String> {
    if is_dow {
        match atom.to_ascii_lowercase().as_str() {
            "sun" => return Ok(0),
            "mon" => return Ok(1),
            "tue" => return Ok(2),
            "wed" => return Ok(3),
            "thu" => return Ok(4),
            "fri" => return Ok(5),
            "sat" => return Ok(6),
            _ => {}
        }
    }
    let v = atom
        .parse::<u32>()
        .map_err(|_| format!("invalid cron value '{atom}'"))?;
    if v < min || v > max {
        return Err(format!("cron value {v} out of range {min}..={max}"));
    }
    Ok(v)
}

#[derive(Debug, Clone)]
pub enum ScheduleSpec {
    Every {
        raw: String,
        interval_ms: u64,
    },
    At {
        hour: u8,
        minute: u8,
        days: Option<Vec<Weekday>>,
    },
    Cron(CronExpr),
}

impl ScheduleSpec {
    pub fn next_due_ms(&self, after_ms: i64) -> Option<i64> {
        self.next_due_in(&Local, after_ms)
    }

    fn next_due_in<T: TimeZone>(&self, tz: &T, after_ms: i64) -> Option<i64> {
        match self {
            ScheduleSpec::Every { interval_ms, .. } => {
                let delta = i64::try_from(*interval_ms).ok()?;
                if delta <= 0 {
                    return None;
                }
                after_ms.checked_add(delta)
            }
            ScheduleSpec::At { hour, minute, days } => {
                let today = tz.timestamp_millis_opt(after_ms).single()?.date_naive();
                let target_time = NaiveTime::from_hms_opt(u32::from(*hour), u32::from(*minute), 0)?;
                for offset in 0..=14u64 {
                    let date = today.checked_add_days(Days::new(offset))?;
                    if let Some(allowed) = days
                        && !allowed.contains(&date.weekday())
                    {
                        continue;
                    }
                    let ndt = NaiveDateTime::new(date, target_time);
                    if let Some(local_dt) = first_valid(tz, &ndt) {
                        let ts = local_dt.timestamp_millis();
                        if ts > after_ms {
                            return Some(ts);
                        }
                    }
                }
                None
            }
            ScheduleSpec::Cron(cron) => cron.next_after_in(tz, after_ms),
        }
    }

    pub fn summary(&self) -> String {
        match self {
            ScheduleSpec::Every { raw, .. } => format!("schedule every={raw}"),
            ScheduleSpec::At { hour, minute, days } => match days {
                Some(d) if !d.is_empty() => format!("schedule at={hour:02}:{minute:02} ({}d)", d.len()),
                _ => format!("schedule at={hour:02}:{minute:02}"),
            },
            ScheduleSpec::Cron(c) => format!("schedule cron={}", c.raw()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, MappedLocalTime};

    #[derive(Clone)]
    struct Eastern2027;

    fn edt() -> FixedOffset {
        FixedOffset::west_opt(4 * 3600).unwrap()
    }

    fn est() -> FixedOffset {
        FixedOffset::west_opt(5 * 3600).unwrap()
    }

    fn naive(m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2027, m, d).unwrap().and_hms_opt(h, min, 0).unwrap()
    }

    impl TimeZone for Eastern2027 {
        type Offset = FixedOffset;

        fn from_offset(_: &FixedOffset) -> Self {
            Eastern2027
        }

        fn offset_from_local_date(&self, d: &NaiveDate) -> MappedLocalTime<FixedOffset> {
            self.offset_from_local_datetime(&d.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_local_datetime(&self, t: &NaiveDateTime) -> MappedLocalTime<FixedOffset> {
            if *t >= naive(3, 14, 2, 0) && *t < naive(3, 14, 3, 0) {
                MappedLocalTime::None
            } else if *t >= naive(11, 7, 1, 0) && *t < naive(11, 7, 2, 0) {
                MappedLocalTime::Ambiguous(edt(), est())
            } else if *t >= naive(3, 14, 3, 0) && *t < naive(11, 7, 1, 0) {
                MappedLocalTime::Single(edt())
            } else {
                MappedLocalTime::Single(est())
            }
        }

        fn offset_from_utc_date(&self, d: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&d.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_utc_datetime(&self, t: &NaiveDateTime) -> FixedOffset {
            if *t >= naive(3, 14, 7, 0) && *t < naive(11, 7, 6, 0) { edt() } else { est() }
        }
    }

    fn runs(spec: &ScheduleSpec, from: DateTime<FixedOffset>, n: usize) -> Vec<String> {
        let mut t = from.timestamp_millis();
        (0..n)
            .map(|_| {
                t = spec.next_due_in(&Eastern2027, t).unwrap();
                Eastern2027.timestamp_millis_opt(t).unwrap().format("%m-%d %H:%M %z").to_string()
            })
            .collect()
    }

    #[test]
    fn schedules_keep_running_over_a_clock_change() {
        let _why = br_testwhy::why!("s20 A15: a rule at 02:30 did not run on the day the clock skips that hour, and */5 * * * * was silent for the repeated autumn hour; a skipped time runs right after the gap and every-hour cron runs in both passes");
        let on = |t: NaiveDateTime, o: FixedOffset| o.from_local_datetime(&t).unwrap();
        let cron = |s: &str| ScheduleSpec::Cron(CronExpr::parse(s).unwrap());
        let at = ScheduleSpec::At { hour: 2, minute: 30, days: None };
        assert_eq!(runs(&at, on(naive(3, 13, 12, 0), est()), 2), ["03-14 03:00 -0400", "03-15 02:30 -0400"]);
        assert_eq!(runs(&cron("30 2 * * *"), on(naive(3, 13, 12, 0), est()), 2), ["03-14 03:00 -0400", "03-15 02:30 -0400"]);
        assert_eq!(runs(&cron("7 * * * *"), on(naive(3, 14, 1, 0), est()), 2), ["03-14 01:07 -0500", "03-14 03:07 -0400"]);
        assert_eq!(
            runs(&cron("*/30 * * * *"), on(naive(11, 7, 0, 45), edt()), 5),
            ["11-07 01:00 -0400", "11-07 01:30 -0400", "11-07 01:00 -0500", "11-07 01:30 -0500", "11-07 02:00 -0500"]
        );
        assert_eq!(runs(&cron("30 1 * * *"), on(naive(11, 7, 0, 45), edt()), 2), ["11-07 01:30 -0400", "11-08 01:30 -0500"]);
        let once = ScheduleSpec::At { hour: 1, minute: 30, days: None };
        assert_eq!(runs(&once, on(naive(11, 7, 0, 45), edt()), 2), ["11-07 01:30 -0400", "11-08 01:30 -0500"]);
        assert_eq!(runs(&cron("*/5 * * * *"), on(naive(6, 1, 10, 2), edt()), 2), ["06-01 10:05 -0400", "06-01 10:10 -0400"]);
    }
}
