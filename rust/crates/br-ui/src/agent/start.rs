// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The "Start BetterRecall" action, shared by the main window and the search window.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Context};

use crate::agent::AgentStart;
use crate::mock::{AgentApi, AgentErrorKind};

const START_RETRY_AFTER: Duration = Duration::from_secs(20);

#[derive(Default)]
struct StartFlag {
    busy: Cell<bool>,
    run: Cell<u64>,
}

impl StartFlag {
    fn begin(&self) -> Option<u64> {
        if self.busy.replace(true) {
            return None;
        }
        self.run.set(self.run.get().wrapping_add(1));
        Some(self.run.get())
    }

    fn end(&self, run: u64) -> bool {
        self.run.get() == run && self.busy.replace(false)
    }

    fn finish(&self, run: u64, started: bool, now: AgentErrorKind) -> bool {
        self.end(run) && (!started || now == AgentErrorKind::NotRunning)
    }
}

thread_local! {
    static STARTING: StartFlag = StartFlag::default();
}

pub fn is_starting() -> bool {
    STARTING.with(|s| s.busy.get())
}

pub fn note_connected() {
    STARTING.with(|s| s.busy.set(false));
}

pub fn note_connection(kind: AgentErrorKind) {
    if !matches!(kind, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted) {
        note_connected();
    }
}

pub fn start<V: 'static>(
    agent: &Arc<dyn AgentApi>,
    exe_dir: PathBuf,
    on_failed: impl FnOnce(&mut V) + 'static,
    cx: &mut Context<V>,
) {
    let Some(run) = STARTING.with(StartFlag::begin) else {
        return;
    };
    let agent = agent.clone();
    cx.refresh_windows();
    cx.spawn(async move |weak, cx| {
        let ok = cx
            .background_spawn(async move { AgentStart::try_start(&exe_dir) })
            .await;
        if ok {
            cx.background_executor().timer(START_RETRY_AFTER).await;
        }
        if STARTING.with(|s| s.finish(run, ok, agent.connection_state())) {
            let _ = weak.update(cx, |this, _| on_failed(this));
        }
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::StartFlag;
    use crate::mock::AgentErrorKind::{None as Connected, NotRunning, NotTrusted};

    #[test]
    fn one_start_at_a_time_for_both_windows_h23() {
        let _why = br_testwhy::why!("H23: each window kept its own 'starting' flag, so the agent could be started twice; one flag is shared and an old run cannot clear a newer one");
        let flag = StartFlag::default();
        let first = flag.begin().expect("nothing is starting");
        assert_eq!(None, flag.begin());
        flag.end(first);
        let second = flag.begin().expect("the first run ended");
        flag.end(first);
        assert!(flag.busy.get());
        flag.end(second);
        assert!(!flag.busy.get());
    }

    #[test]
    fn every_start_ends_and_only_a_failed_one_says_so_s22_u2_u3() {
        let _why = br_testwhy::why!("s22 U2 U3 (s21 G12 lost in a merge): an agent that is not trusted kept the Start button away for good, and an agent that started and then ended was reported as not started; finish always ends its run and reports a failure only while that run is still starting");
        let flag = StartFlag::default();
        let run = flag.begin().unwrap();
        assert!(!flag.finish(run, true, NotTrusted));
        assert!(!flag.busy.get());

        let run = flag.begin().unwrap();
        flag.busy.set(false);
        assert!(!flag.finish(run, true, NotRunning));

        let newer = flag.begin().unwrap();
        assert!(!flag.finish(run, true, NotRunning));
        assert!(flag.busy.get());
        assert!(flag.finish(newer, true, NotRunning));

        let run = flag.begin().unwrap();
        assert!(flag.finish(run, false, Connected));
        assert!(!flag.busy.get());
    }
}
