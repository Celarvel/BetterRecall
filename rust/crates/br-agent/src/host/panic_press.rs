//! Panic hotkey presses (0.4.2 plan section 8): the first press locks at once, the delete of the
//! last `privacy.panicPurgeMinutes` minutes waits for a second press within [`PanicPresses::WINDOW`].

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressAction {
    LockAndArm,
    LockOnly,
    Purge,
    Ignore,
}

#[derive(Debug, Default)]
pub struct PanicPresses {
    armed_at: Option<Instant>,
    purging: bool,
}

impl PanicPresses {
    pub const WINDOW: Duration = Duration::from_secs(10);

    // PRIVACY: First press locks at once; purging recent data requires a second press within WINDOW while purge_minutes > 0.
    pub fn press(&mut self, now: Instant, purge_minutes: i32) -> PressAction {
        if self.purging {
            return PressAction::Ignore;
        }
        if let Some(at) = self.armed_at.take()
            && now.saturating_duration_since(at) <= Self::WINDOW
            && purge_minutes > 0
        {
            self.purging = true;
            return PressAction::Purge;
        }
        if purge_minutes > 0 {
            self.armed_at = Some(now);
            PressAction::LockAndArm
        } else {
            PressAction::LockOnly
        }
    }

    pub fn purge_done(&mut self) {
        self.purging = false;
    }

    pub fn expire(&mut self, armed: Instant) -> bool {
        if self.armed_at == Some(armed) {
            self.armed_at = None;
            true
        } else {
            false
        }
    }

    pub fn disarm(&mut self) {
        self.armed_at = None;
    }

    pub fn armed_at(&self) -> Option<Instant> {
        self.armed_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn second_press_in_window_purges() {
        let _why = br_testwhy::why!("PRIVACY: panic hotkey locks on 1st press and purges recent minutes only on a 2nd press within 10 s (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        assert_eq!(p.press(t0, 5), PressAction::LockAndArm);
        assert_eq!(p.press(t0 + ms(9_900), 5), PressAction::Purge);
    }

    #[test]
    fn late_second_press_locks_again_and_rearms() {
        let _why = br_testwhy::why!("PRIVACY: a panic press after the 10 s window expires must lock and re-arm instead of deleting data (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        assert_eq!(p.press(t0, 5), PressAction::LockAndArm);
        let late = t0 + ms(10_100);
        assert_eq!(p.press(late, 5), PressAction::LockAndArm);
        assert_eq!(p.armed_at(), Some(late));
        assert_eq!(p.press(late + ms(500), 5), PressAction::Purge);
    }

    #[test]
    fn press_during_purge_is_ignored_until_done() {
        let _why = br_testwhy::why!("PRIVACY: panic presses while a purge is running must be ignored until purge_done completes (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        p.press(t0, 5);
        assert_eq!(p.press(t0 + ms(100), 5), PressAction::Purge);
        assert_eq!(p.press(t0 + ms(200), 5), PressAction::Ignore);
        p.purge_done();
        assert_eq!(p.press(t0 + ms(300), 5), PressAction::LockAndArm);
    }

    #[test]
    fn zero_minutes_is_one_press() {
        let _why = br_testwhy::why!("PRIVACY: when panicPurgeMinutes is 0, panic hotkey must lock only and never arm a purge window (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        assert_eq!(p.press(t0, 0), PressAction::LockOnly);
        assert_eq!(p.armed_at(), None);
        assert_eq!(p.press(t0 + ms(100), 0), PressAction::LockOnly);
    }

    #[test]
    fn minutes_set_to_zero_between_presses_does_not_purge() {
        let _why = br_testwhy::why!("PRIVACY: setting panicPurgeMinutes to 0 between panic presses must prevent the 2nd press from purging (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        p.press(t0, 5);
        assert_eq!(p.press(t0 + ms(100), 0), PressAction::LockOnly);
    }

    #[test]
    fn expire_only_matches_its_own_press() {
        let _why = br_testwhy::why!("PRIVACY: expiry timer from an earlier panic press must not clear a newly re-armed panic window (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        p.press(t0, 5);
        let t1 = t0 + ms(10_500);
        p.press(t1, 5);
        assert!(!p.expire(t0));
        assert!(p.expire(t1));
        assert_eq!(p.armed_at(), None);
    }

    #[test]
    fn expired_press_then_new_press_rearms() {
        let _why = br_testwhy::why!("PRIVACY: after the 10 s panic window expires, the next press must lock and re-arm rather than purge (8f275ae, agents.md 3.2)");
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        p.press(t0, 5);
        assert!(p.expire(t0));
        assert_eq!(p.press(t0 + ms(11_000), 5), PressAction::LockAndArm);
    }
}
