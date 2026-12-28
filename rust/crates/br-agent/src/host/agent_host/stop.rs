// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The end of the session and the end of background work.

use super::*;

impl AgentHost {
    pub fn clear_for_resume(pause: &PauseController, reason: &str) {
        match reason {
            "mcp" => {}
            "ipc" => pause.clear("ipc"),
            _ => {
                pause.clear("user");
                pause.clear("ipc");
            }
        }
        pause.clear("mcp");
    }

    pub fn stop_session_writers(&self) {
        let should_run = {
            let mut st = self.stop_writers.lock().unwrap_or_else(|e| e.into_inner());
            if st.started {
                while !st.done {
                    st = self
                        .stop_writers_cv
                        .wait(st)
                        .unwrap_or_else(|e| e.into_inner());
                }
                return;
            }
            st.started = true;
            true
        };
        if should_run {
            let core = self.core.clone();
            let stop_hook = self
                .on_stop_pipes_for_test
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let cap = self.capture();
            let kf = self.keyframes();
            let sched = self.scheduler();
            let rx = self.reindex();
            let sup = self.supervisor.clone();

            let t1 = thread::spawn(move || {
                core.stop_pipes();
                if let Some(h) = stop_hook {
                    h();
                }
            });
            let t2 = thread::spawn(move || {
                if let Some(c) = cap {
                    c.stop();
                }
            });
            let t3 = thread::spawn(move || {
                if let Some(k) = kf {
                    k.stop();
                }
            });
            let t4 = thread::spawn(move || {
                if let Some(s) = sched {
                    s.stop();
                }
            });
            let t5 = thread::spawn(move || {
                if let Some(r) = rx {
                    let lid = r.take_hello_listener_id();
                    if lid != 0 {
                        sup.remove_hello_listener(lid);
                    }
                    r.shutdown();
                }
            });
            let _ = t1.join();
            let _ = t2.join();
            let _ = t3.join();
            let _ = t4.join();
            let _ = t5.join();

            let mut st = self.stop_writers.lock().unwrap_or_else(|e| e.into_inner());
            st.done = true;
            self.stop_writers_cv.notify_all();
        }
    }

    pub(super) fn stop_background_work(&self) {
        self.cts.cancel();
        {
            let (lock, cv) = &*self.timer_stop;
            let mut stop = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stop = true;
            cv.notify_all();
        }
        if let Some(st) = self.store() {
            st.cancel_maintenance();
        }
    }

    pub fn end_session_shutdown(self: &Arc<Self>) {
        self.core.backup().cancel();
        self.stop_background_work();
        let store = self.store();
        let me = self.clone();
        let writer_budget = Duration::from_millis(
            self.end_session_writer_budget_ms_for_test
                .load(Ordering::Acquire),
        );
        run_bounded("end session: stop writers", writer_budget, move || {
            me.stop_session_writers()
        });
        let me = self.clone();
        run_bounded(
            "end session: held transcripts",
            Duration::from_millis(500),
            move || me.flush_held_transcripts(),
        );
        if let Some(ref st) = store
            && let Err(e) = st.checkpoint_timeout(Duration::from_millis(1500))
        {
            AgentLog::warn_err("end session: checkpoint", &e.to_string());
        }
    }

    pub(super) fn on_end_session(self: &Arc<Self>) {
        AgentLog::info("session ending: stopping pipes and writers, checkpointing the store");
        self.end_session_shutdown();
        AgentLog::flush();
        self.request_quit_with_source("end_session");
    }
}
