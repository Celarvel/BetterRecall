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

/// While a BetterRecall window is still on screen (or one of its own dialogs holds the front),
/// "background" is checked again this often, so closing it to the tray or minimizing it later is
/// still reported.
const STILL_SHOWN_RECHECK: Duration = Duration::from_secs(1);

/// What the delayed "background" check does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundStep {
    /// A newer activation change or an active window: nothing to report.
    Stop,
    /// Dc2: the front window is BetterRecall's own (a file dialog), or 0.4.4: a BetterRecall
    /// window is still on screen behind another program; look again later.
    Wait,
    Report,
}

/// 0.4.4 (user): leaving BetterRecall means closing it to the tray or minimizing it. Switching to
/// another program while a BetterRecall window stays on screen is not leaving; the foreground
/// idle relock (`security.foregroundRelockMin`) covers that time.
fn background_step(
    current: bool,
    any_active: bool,
    foreground_own: bool,
    own_window_shown: bool,
) -> BackgroundStep {
    if !current || any_active {
        BackgroundStep::Stop
    } else if foreground_own || own_window_shown {
        BackgroundStep::Wait
    } else {
        BackgroundStep::Report
    }
}

/// Which BetterRecall window an activation change is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Main = 0,
    Search = 1,
}

struct Presence {
    agent: Arc<dyn AgentApi>,
    /// Sweep 13 N18: reports go out one at a time, in order, so a `background` queued before a
    /// newer `foreground` cannot reach the agent after it.
    queue: async_channel::Sender<&'static str>,
    active: [bool; 2],
    /// What the agent was last told: Some(true) foreground, Some(false) background.
    reported_front: Option<bool>,
    last_activity: Option<Instant>,
    generation: u64,
}

impl Global for Presence {}

pub fn init(agent: Arc<dyn AgentApi>, cx: &mut App) {
    let (queue, rx) = async_channel::unbounded::<&'static str>();
    let sender = agent.clone();
    cx.background_executor()
        .spawn(async move {
            while let Ok(what) = rx.recv().await {
                sender.ui_presence(what);
            }
        })
        .detach();
    cx.set_global(Presence {
        agent,
        queue,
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
    let _ = p.queue.try_send(what);
}

/// Sweep 12 Dc8: the status push carries no settings, so a change made through MCP or the CLI
/// while BetterRecall was in the background is fetched when the user comes back to it (the
/// `SettingsLoaded` event then refreshes the theme, Home, MCP and Chat; Settings keeps edits).
fn refresh_settings(cx: &mut App) {
    let Some(p) = cx.try_global::<Presence>() else {
        return;
    };
    if !p.agent.is_live() {
        return;
    }
    let agent = p.agent.clone();
    cx.background_executor()
        .spawn(async move {
            let _ = agent.refresh_settings();
        })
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
            refresh_settings(cx);
        }
        return;
    }
    if reported == Some(false) {
        return;
    }
    cx.spawn(async move |cx| {
        let mut wait = BACKGROUND_DELAY;
        loop {
            cx.background_executor().timer(wait).await;
            wait = STILL_SHOWN_RECHECK;
            let done = cx.update(|cx| {
                let Some(p) = cx.try_global::<Presence>() else {
                    return true;
                };
                let step = background_step(
                    p.generation == generation,
                    p.active.iter().any(|a| *a),
                    crate::platform::foreground_is_own_process(),
                    crate::platform::own_window_shown(),
                );
                match step {
                    BackgroundStep::Stop => true,
                    BackgroundStep::Wait => false,
                    BackgroundStep::Report => {
                        cx.global_mut::<Presence>().reported_front = Some(false);
                        send(cx, "background");
                        true
                    }
                }
            });
            if done {
                break;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::{BackgroundStep, background_step};

    #[test]
    fn own_dialog_in_front_is_not_leaving_betterrecall() {
        // Dc2: a save picker of BetterRecall in front: wait, do not report.
        assert_eq!(
            background_step(true, false, true, false),
            BackgroundStep::Wait
        );
        // A BetterRecall window active again, or a newer change: stop.
        assert_eq!(
            background_step(true, true, true, true),
            BackgroundStep::Stop
        );
        assert_eq!(
            background_step(false, false, false, false),
            BackgroundStep::Stop
        );
    }

    #[test]
    fn only_tray_or_minimize_is_leaving_betterrecall() {
        // 0.4.4: another program in front while BetterRecall stays on screen: wait, not leave.
        assert_eq!(
            background_step(true, false, false, true),
            BackgroundStep::Wait
        );
        // Closed to the tray or minimized (no BetterRecall window on screen): report.
        assert_eq!(
            background_step(true, false, false, false),
            BackgroundStep::Report
        );
    }
}
