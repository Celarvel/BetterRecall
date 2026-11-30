//! Panic hotkey presses (0.4.2 plan section 8): the first press locks at once, the delete of the
//! last `privacy.panicPurgeMinutes` minutes waits for a second press within [`PanicPresses::WINDOW`].

use std::time::{Duration, Instant};

/// What one panic hotkey press should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressAction {
    /// Lock now and wait for a second press to delete.
    LockAndArm,
    /// Lock now; there is nothing to delete (`panicPurgeMinutes` = 0).
    LockOnly,
    /// Second press in time: delete the last N minutes.
    Purge,
    /// A delete is already running.
    Ignore,
}

#[derive(Debug, Default)]
pub struct PanicPresses {
    armed_at: Option<Instant>,
    purging: bool,
}

impl PanicPresses {
    pub const WINDOW: Duration = Duration::from_secs(10);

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

    /// Called when the window of the press armed at `armed` ends; true when it ran out unused.
    pub fn expire(&mut self, armed: Instant) -> bool {
        if self.armed_at == Some(armed) {
            self.armed_at = None;
            true
        } else {
            false
        }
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
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        assert_eq!(p.press(t0, 5), PressAction::LockAndArm);
        assert_eq!(p.press(t0 + ms(9_900), 5), PressAction::Purge);
    }

    #[test]
    fn late_second_press_locks_again_and_rearms() {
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
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        assert_eq!(p.press(t0, 0), PressAction::LockOnly);
        assert_eq!(p.armed_at(), None);
        assert_eq!(p.press(t0 + ms(100), 0), PressAction::LockOnly);
    }

    #[test]
    fn minutes_set_to_zero_between_presses_does_not_purge() {
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        p.press(t0, 5);
        assert_eq!(p.press(t0 + ms(100), 0), PressAction::LockOnly);
    }

    #[test]
    fn expire_only_matches_its_own_press() {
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
        let t0 = Instant::now();
        let mut p = PanicPresses::default();
        p.press(t0, 5);
        assert!(p.expire(t0));
        assert_eq!(p.press(t0 + ms(11_000), 5), PressAction::LockAndArm);
    }
}
