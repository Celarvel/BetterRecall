// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Prompt windows of their own process: the answers that allow something wait until the user can have seen the window.

use std::time::{Duration, Instant};

use gpui::{Context, Window};

const ALLOW_DELAY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct AllowDelay {
    active_since: Option<Instant>,
}

impl AllowDelay {
    fn window_active(&mut self, active: bool, now: Instant) {
        self.active_since = active.then(|| self.active_since.unwrap_or(now));
    }

    fn over_at(&self, now: Instant) -> bool {
        self.active_since.is_some_and(|t| now.duration_since(t) >= ALLOW_DELAY)
    }

    // PRIVACY: a click or key already under way when the prompt opens, or one that brings it back to the front, never allows anything.
    pub fn over(&self) -> bool {
        self.over_at(Instant::now())
    }
}

pub fn watch<V: 'static>(field: fn(&mut V) -> &mut AllowDelay, view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    changed(field, view, window, cx);
    cx.observe_window_activation(window, move |view, window, cx| changed(field, view, window, cx))
        .detach();
}

fn changed<V: 'static>(field: fn(&mut V) -> &mut AllowDelay, view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let active = window.is_window_active();
    field(view).window_active(active, Instant::now());
    cx.notify();
    if active {
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(ALLOW_DELAY + Duration::from_millis(20)).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_waits_until_the_prompt_was_in_front_s20_h39() {
        let _why = br_testwhy::why!("s20 H39: a click already under way when a prompt opened allowed the request; allowing answers wait 500 ms after the window is active, again after it was in the back");
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut d = AllowDelay::default();
        assert!(!d.over_at(at(5000)), "never active, never allowed");
        d.window_active(true, at(0));
        assert!(!d.over_at(at(499)));
        d.window_active(true, at(400));
        assert!(d.over_at(at(500)), "a repeated notice does not start it again");
        d.window_active(false, at(900));
        assert!(!d.over_at(at(2000)));
        d.window_active(true, at(2000));
        assert!(!d.over_at(at(2100)));
        assert!(d.over_at(at(2500)));
    }
}
