// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.3 relock trade-off: tells the agent whether a BetterRecall window (main or search) is in
//! front, and that the user is working in it, so the history relocks after
//! `security.foregroundRelockMin` idle minutes in front or `security.backgroundRelockMin` minutes
//! after leaving (`presence` verb). The agent keeps the deadlines; this only reports.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, Global, Window};

use crate::mock::AgentApi;

/// Input is reported at most this often while a window stays in front.
const ACTIVITY_EVERY: Duration = Duration::from_secs(30);
/// Moving between the main and the search window deactivates one before the other activates;
/// "background" waits this long so that hop is not reported.
const BACKGROUND_DELAY: Duration = Duration::from_millis(400);

/// Which BetterRecall window an activation change is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Main = 0,
    Search = 1,
}

struct Presence {
    agent: Arc<dyn AgentApi>,
    active: [bool; 2],
    /// What the agent was last told: Some(true) foreground, Some(false) background.
    reported_front: Option<bool>,
    last_activity: Option<Instant>,
    generation: u64,
}

impl Global for Presence {}

pub fn init(agent: Arc<dyn AgentApi>, cx: &mut App) {
    cx.set_global(Presence {
        agent,
        active: [false; 2],
        reported_front: None,
        last_activity: None,
        generation: 0,
    });
    cx.observe_keystrokes(|_, _, cx| input(cx)).detach();
}

fn send(cx: &mut App, what: &'static str) {
    let Some(p) = cx.try_global::<Presence>() else {
        return;
    };
    let agent = p.agent.clone();
    cx.background_executor()
        .spawn(async move { agent.ui_presence(what) })
        .detach();
}

/// Watches `window`'s activation for `slot` (call once per window, from its root view).
pub fn watch<V: 'static>(slot: Slot, window: &mut Window, cx: &mut gpui::Context<V>) {
    cx.observe_window_activation(window, move |_, window, cx| {
        window_active(slot, window.is_window_active(), cx);
    })
    .detach();
}

/// A window became active or inactive.
pub fn window_active(slot: Slot, active: bool, cx: &mut App) {
    let Some(p) = cx.try_global::<Presence>() else {
        return;
    };
    let mut next = p.active;
    next[slot as usize] = active;
    let any = next.iter().any(|a| *a);
    let reported = p.reported_front;
    let generation = p.generation + 1;
    {
        let p = cx.global_mut::<Presence>();
        p.active = next;
        p.generation = generation;
    }
    if any {
        if reported != Some(true) {
            cx.global_mut::<Presence>().reported_front = Some(true);
            cx.global_mut::<Presence>().last_activity = Some(Instant::now());
            send(cx, "foreground");
        }
        return;
    }
    if reported == Some(false) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(BACKGROUND_DELAY).await;
        cx.update(|cx| {
            let Some(p) = cx.try_global::<Presence>() else {
                return;
            };
            if p.generation != generation || p.active.iter().any(|a| *a) {
                return;
            }
            cx.global_mut::<Presence>().reported_front = Some(false);
            send(cx, "background");
        });
    })
    .detach();
}

/// Mouse or key input in a BetterRecall window.
pub fn input(cx: &mut App) {
    let Some(p) = cx.try_global::<Presence>() else {
        return;
    };
    let now = Instant::now();
    if p.reported_front != Some(true) {
        // Input means a window is in front even if its activation was missed.
        if p.active.iter().any(|a| *a) {
            cx.global_mut::<Presence>().reported_front = Some(true);
            cx.global_mut::<Presence>().last_activity = Some(now);
            send(cx, "foreground");
        }
        return;
    }
    if p.last_activity.is_some_and(|t| now.duration_since(t) < ACTIVITY_EVERY) {
        return;
    }
    cx.global_mut::<Presence>().last_activity = Some(now);
    send(cx, "activity");
}
