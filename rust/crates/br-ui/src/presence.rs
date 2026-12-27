// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.3 relock trade-off: tells the agent whether a BetterRecall window (main, search or gate
//! editor) is in front, and that the user is working in it, so the history relocks after
//! `security.foregroundRelockMin` idle minutes in front or `security.backgroundRelockMin` minutes

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, Global, Window};

use crate::mock::AgentApi;

const ACTIVITY_EVERY: Duration = Duration::from_secs(30);
const BACKGROUND_DELAY: Duration = Duration::from_millis(400);

const STILL_SHOWN_RECHECK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundStep {
    Stop,
    Wait,
    Report,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Main = 0,
    Search = 1,
    Editor = 2,
}

const SLOTS: usize = 3;

struct Presence {
    agent: Arc<dyn AgentApi>,
    queue: async_channel::Sender<&'static str>,
    active: [bool; SLOTS],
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
        active: [false; SLOTS],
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

pub fn watch<V: 'static>(slot: Slot, window: &mut Window, cx: &mut gpui::Context<V>) {
    cx.observe_window_activation(window, move |_, window, cx| {
        window_active(slot, window.is_window_active(), cx);
    })
    .detach();
    if window.is_window_active() {
        window_active(slot, true, cx);
    }
}

fn with_slot(mut active: [bool; SLOTS], slot: Slot, on: bool) -> ([bool; SLOTS], bool) {
    active[slot as usize] = on;
    (active, active.iter().any(|a| *a))
}

pub fn window_active(slot: Slot, active: bool, cx: &mut App) {
    let Some(p) = cx.try_global::<Presence>() else {
        return;
    };
    let (next, any) = with_slot(p.active, slot, active);
    let reported = p.reported_front;
    // LOCK: generation counter cancels pending background-relock timers whenever window activation changes.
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
                        // PRIVACY: report background only after every BetterRecall window is hidden or minimized, driving the agent's background relock timer.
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

pub fn input(cx: &mut App) {
    let Some(p) = cx.try_global::<Presence>() else {
        return;
    };
    let now = Instant::now();
    if p.reported_front != Some(true) {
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
pub(crate) fn any_active(cx: &App) -> bool {
    cx.global::<Presence>().active.iter().any(|a| *a)
}

#[cfg(test)]
mod tests {
    use super::{BackgroundStep, SLOTS, Slot, background_step, with_slot};

    #[test]
    fn the_gate_editor_alone_counts_as_in_front_s20_e13() {
        let _why = br_testwhy::why!("s20 E13: typing in the Recall Gate Editor with the other windows minimized counted as background, so the relock closed it; the editor has its own slot");
        let (active, any) = with_slot([false; SLOTS], Slot::Editor, true);
        assert!(any);
        let (active, any) = with_slot(active, Slot::Main, false);
        assert!(any, "minimizing the main window keeps the editor in front");
        assert!(!with_slot(active, Slot::Editor, false).1);
    }

    #[test]
    fn own_dialog_in_front_is_not_leaving_betterrecall() {
        let _why = br_testwhy::why!("Dc2 (86e9aac): instant background relock locked the store while BetterRecall's own save dialog was open; in-process dialogs must wait (agents.md 3.12, 5)");
        assert_eq!(
            background_step(true, false, true, false),
            BackgroundStep::Wait
        );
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
        let _why = br_testwhy::why!("cc7929c: PRIVACY presence.rs reports background only when all BetterRecall windows are hidden or minimized so background relock fires accurately (agents.md 3.12)");
        assert_eq!(
            background_step(true, false, false, true),
            BackgroundStep::Wait
        );
        assert_eq!(
            background_step(true, false, false, false),
            BackgroundStep::Report
        );
    }
}
