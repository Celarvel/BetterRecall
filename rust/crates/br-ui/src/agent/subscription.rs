// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Second connection that sends `"subscribe"` and streams status and removed events,
//! reconnecting with exponential backoff (`StatusSubscription.cs`).

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use br_contracts as c;
use br_core::{CancelSource, CancelToken};
use serde_json::Value;

use crate::agent::client::{PipeTrust, RawAgentResult};
use crate::agent::convert;
use crate::mock::{AgentErrorKind, types as ui};

// 0.4.5: the status variant grew with the re-index fields; events are rare, so no boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum SubscriptionEvent {
    Connected { server_pid: i32 },
    Status(ui::AgentStatus),
    Removed(c::RemovedEvent),
    Disconnected(AgentErrorKind),
}

pub type SubscriptionHandler = Arc<dyn Fn(SubscriptionEvent) + Send + Sync>;

struct SleepState {
    stopped: bool,
}

/// Background subscription loop over a dedicated `PipeClient` (`StatusSubscription.cs`).
pub struct StatusSubscription {
    pipe_name: String,
    trust: PipeTrust,
    min_backoff: Duration,
    max_backoff: Duration,
    cancel: Mutex<Option<CancelSource>>,
    sleep_gate: Arc<(Mutex<SleepState>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl StatusSubscription {
    pub fn new(pipe_name: impl Into<String>, trust: PipeTrust) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            trust,
            min_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(5),
            cancel: Mutex::new(None),
            sleep_gate: Arc::new((Mutex::new(SleepState { stopped: false }), Condvar::new())),
            thread: Mutex::new(None),
        }
    }

    pub fn with_backoff(mut self, min_backoff: Duration, max_backoff: Duration) -> Self {
        self.min_backoff = min_backoff;
        self.max_backoff = max_backoff;
        self
    }

    pub fn min_backoff(&self) -> Duration {
        self.min_backoff
    }

    pub fn max_backoff(&self) -> Duration {
        self.max_backoff
    }

    pub fn start(&self, on_event: SubscriptionHandler) {
        let mut t_guard = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if t_guard.is_some() {
            return;
        }
        {
            let (lock, _) = &*self.sleep_gate;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.stopped = false;
        }
        let cs = CancelSource::new();
        let ct = cs.token();
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(cs);

        let pipe_name = self.pipe_name.clone();
        let trust = self.trust.clone();
        let min_backoff = self.min_backoff;
        let max_backoff = self.max_backoff;
        let sleep_gate = self.sleep_gate.clone();

        let handle = thread::Builder::new()
            .name("br-ui-status-sub".into())
            .spawn(move || {
                run_loop(
                    &pipe_name,
                    &trust,
                    min_backoff,
                    max_backoff,
                    &ct,
                    &sleep_gate,
                    &*on_event,
                );
            })
            .ok();
        *t_guard = handle;
    }

    pub fn stop(&self) {
        if let Some(cs) = self
            .cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            cs.cancel();
        }
        {
            let (lock, cv) = &*self.sleep_gate;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.stopped = true;
            cv.notify_all();
        }
        if let Some(handle) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for StatusSubscription {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_loop(
    pipe_name: &str,
    trust: &PipeTrust,
    min_backoff: Duration,
    max_backoff: Duration,
    ct: &CancelToken,
    sleep_gate: &(Mutex<SleepState>, Condvar),
    on_event: &dyn Fn(SubscriptionEvent),
) {
    let mut backoff = min_backoff;
    while !ct.is_cancelled() {
        let mut reason = AgentErrorKind::NotRunning;
        match trust.connect(pipe_name, 1000, ct) {
            Err(err) => {
                reason = err;
            }
            Ok(mut conn) => {
                let server_pid = conn.server_pid();
                if conn.write_line("subscribe", ct).is_ok()
                    && let Ok(Some(ack)) = conn.read_line(ct)
                    && RawAgentResult::parse_line(&ack).ok
                {
                    backoff = min_backoff;
                    on_event(SubscriptionEvent::Connected { server_pid });
                    while !ct.is_cancelled() {
                        match conn.read_line(ct) {
                            Ok(Some(line)) => {
                                let r = RawAgentResult::parse_line(&line);
                                if !r.ok {
                                    continue;
                                }
                                if r.data.get("event").and_then(Value::as_str) == Some("removed") {
                                    if let Ok(ev) =
                                        serde_json::from_value::<c::RemovedEvent>(r.data)
                                    {
                                        on_event(SubscriptionEvent::Removed(ev));
                                    }
                                    continue;
                                }
                                if let Ok(st) = serde_json::from_value::<c::AgentStatus>(r.data) {
                                    on_event(SubscriptionEvent::Status(convert::to_ui_status(st)));
                                }
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
                conn.close();
            }
        }

        if ct.is_cancelled() {
            return;
        }
        on_event(SubscriptionEvent::Disconnected(reason));

        let (lock, cv) = sleep_gate;
        let st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.stopped || ct.is_cancelled() {
            return;
        }
        let (guard, _) = cv
            .wait_timeout_while(st, backoff, |s| !s.stopped && !ct.is_cancelled())
            .unwrap_or_else(|e| e.into_inner());
        if guard.stopped || ct.is_cancelled() {
            return;
        }
        drop(guard);

        let doubled = backoff.saturating_mul(2);
        backoff = if doubled > max_backoff {
            max_backoff
        } else {
            doubled
        };
    }
}
