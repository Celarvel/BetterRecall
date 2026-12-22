// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Decides whether the PC clock can be trusted for deleting old captures.

use serde::{Deserialize, Serialize};

use crate::util::AgentLog;

pub const RETENTION_CLOCK_META_KEY: &str = "retention_clock";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    trusted_ms: Option<i64>,
    held_ms: Option<i64>,
}

#[derive(Default)]
pub struct RetentionClock {
    saved: Saved,
    last: Option<(i64, i64)>,
}

impl RetentionClock {
    pub fn load(&mut self, json: Option<&str>) {
        self.saved = json
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.saved).unwrap_or_default()
    }

    // PRIVACY: Weeks powered off and a clock set ahead look alike, so after a jump against the uptime clock, or a gap over half the retention time (3 to 7 days), nothing is deleted until the date has held for 24 h of run time.
    pub fn allow(
        &mut self,
        wall_ms: i64,
        uptime_ms: i64,
        retention_days: i32,
        newest_ms: Option<i64>,
    ) -> bool {
        let run = self.last.map_or(0, |(_, up)| (uptime_ms - up).max(0));
        let first = self.last.is_none();
        let trusted = self.saved.trusted_ms.or(newest_ms).unwrap_or(wall_ms);
        let gap = wall_ms - trusted;
        let jumped = gap > DAY_MS && self.last.is_some_and(|(w, _)| wall_ms - w - run > DAY_MS);
        self.last = Some((wall_ms, uptime_ms));
        let limit = i64::from((retention_days / 2).clamp(3, 7)) * DAY_MS;

        let ok = match self.saved.held_ms {
            None => !jumped && gap <= limit,
            Some(_) if jumped => false,
            Some(held) => gap <= DAY_MS + held + run || held + run >= DAY_MS,
        };
        if ok {
            if self.saved.held_ms.take().is_some() {
                AgentLog::info("maintenance: the date is trusted again; old captures are deleted as usual");
            }
            // PRIVACY: A PC with an empty clock battery starts years in the past until Windows sets the time; keeping the newer date at the first run lets retention go on once the time is right.
            self.saved.trusted_ms = Some(if first { wall_ms.max(trusted) } else { wall_ms });
            return true;
        }
        self.saved.trusted_ms = Some(trusted);
        self.saved.held_ms = match self.saved.held_ms {
            Some(held) if !jumped => Some(held + run),
            was => {
                if was.is_none() {
                    AgentLog::warn(&format!(
                        "maintenance: the date is {} days ahead of the last run; nothing old is deleted until it has held for 24 h of run time",
                        gap / DAY_MS
                    ));
                }
                Some(0)
            }
        };
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000_000;

    fn hourly(c: &mut RetentionClock, wall: &mut i64, up: &mut i64, hours: i64) -> Vec<bool> {
        (0..hours)
            .map(|_| {
                *wall += HOUR_MS;
                *up += HOUR_MS;
                c.allow(*wall, *up, 30, None)
            })
            .collect()
    }

    fn restarted(c: &RetentionClock) -> RetentionClock {
        let mut n = RetentionClock::default();
        n.load(Some(&c.to_json()));
        n
    }

    #[test]
    fn a_clock_set_ahead_deletes_nothing_and_setting_it_back_recovers() {
        let _why = br_testwhy::why!("s20 G14: a date set ahead past the retention time deleted the whole history at the next maintenance run; deletion waits until the date has held for 24 h of run time");
        let (mut wall, mut up) = (T0, 5 * HOUR_MS);
        let mut c = RetentionClock::default();
        assert!(c.allow(wall, up, 30, Some(T0 - HOUR_MS)));
        assert!(hourly(&mut c, &mut wall, &mut up, 5).iter().all(|a| *a));

        let mut off = restarted(&c);
        let mut ahead = wall + 40 * DAY_MS;
        let mut boot = 0;
        assert!(!off.allow(ahead, boot, 30, None), "date moved while the agent was off");
        assert!(hourly(&mut off, &mut ahead, &mut boot, 23).iter().all(|a| !*a));
        let mut back = wall + 24 * HOUR_MS;
        boot += HOUR_MS;
        assert!(off.allow(back, boot, 30, None), "date set back");
        assert!(hourly(&mut off, &mut back, &mut boot, 3).iter().all(|a| *a));

        wall += 5 * DAY_MS;
        assert!(!c.allow(wall, up, 30, None), "a jump against the uptime clock counts below the limit too");
        assert!(!restarted(&c).allow(wall, 0, 30, None), "a restart does not forget it");
    }

    #[test]
    fn a_clock_that_starts_in_the_past_does_not_stop_retention() {
        let _why = br_testwhy::why!("s20 G14 review: with an empty clock battery every start took the date of the past as trusted, the time sync then looked like a jump, and nothing old was ever deleted; the newer trusted date is kept at the first run");
        let mut c = RetentionClock::default();
        assert!(c.allow(T0, 0, 30, None));
        for day in 1..4 {
            c = restarted(&c);
            assert!(c.allow(T0 - 3000 * DAY_MS, 0, 30, None));
            let (mut wall, mut up) = (T0 + day * DAY_MS, HOUR_MS);
            assert!(c.allow(wall, up, 30, None), "the time sync is not a jump ahead");
            assert!(hourly(&mut c, &mut wall, &mut up, 3).iter().all(|a| *a));
        }
    }

    #[test]
    fn weeks_powered_off_still_clean_up_after_a_day_of_run_time() {
        let _why = br_testwhy::why!("s20 G14: the clock check must not stop retention for good; after weeks off the new date is trusted once it held for 24 h of run time, also over several runs, and short breaks do not wait at all");
        let (mut wall, mut up) = (T0, 0);
        let mut c = RetentionClock::default();
        assert!(c.allow(wall, up, 30, None));
        for _ in 0..3 {
            wall += 5 * DAY_MS;
            c = restarted(&c);
            assert!(c.allow(wall, 0, 30, None), "days off below the limit");
        }
        wall += 30 * DAY_MS;
        let mut allowed = 0;
        for _ in 0..4 {
            c = restarted(&c);
            up = 0;
            allowed += usize::from(c.allow(wall, up, 30, None));
            allowed += hourly(&mut c, &mut wall, &mut up, 8).iter().filter(|a| **a).count();
            wall += 16 * HOUR_MS;
        }
        assert_eq!(allowed, 1 + 1 + 8, "trusted after three 8 h days, then as usual");
        assert!(!RetentionClock::default().allow(wall, 0, 30, Some(wall - 40 * DAY_MS)), "first run compares with the newest capture");
    }
}
