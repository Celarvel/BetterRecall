// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Audio sources, held transcripts and the audio state.

use super::*;

impl AgentHost {
    pub(super) fn sync_audio_sources_async(self: &Arc<Self>) {
        let me = self.clone();
        let _ = thread::Builder::new()
            .name("BetterRecall.AudioSync".to_string())
            .spawn(move || me.sync_audio_sources());
    }

    pub(super) fn shared_session_meter(self: &Arc<Self>) -> Arc<SessionMeter> {
        let mut slot = self.session_meter.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = slot.upgrade() {
            return m;
        }
        let me_p = Arc::downgrade(self);
        let own = crate::native::current_process_id();
        let me_d = me_p.clone();
        let m = SessionMeter::start(
            Arc::new(move |pid| {
                pid == own
                    || me_p
                        .upgrade()
                        .and_then(|h| h.memory_report_worker_pid())
                        == Some(pid)
            }),
            Arc::new(move |exe, name, host| {
                me_d.upgrade().is_some_and(|h| {
                    crate::guardrails::GuardrailPolicy::is_denied_sound(
                        exe,
                        name,
                        host,
                        &h.settings().privacy,
                    )
                })
            }),
        );
        *slot = Arc::downgrade(&m);
        m
    }

    pub const AUDIO_PAUSE_CLOSE_MS: i64 = 10_000;

    pub fn audio_pause_state(paused_at: &AtomicI64, paused: bool, now_ms: i64) -> (bool, bool) {
        if !paused {
            paused_at.store(0, Ordering::Release);
            return (false, false);
        }
        let now = now_ms.max(1);
        let since = match paused_at.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => now,
            Err(at) => at,
        };
        (true, now - since >= Self::AUDIO_PAUSE_CLOSE_MS)
    }

    pub(super) fn audio_pause(&self, now_ms: i64) -> (bool, bool) {
        Self::audio_pause_state(&self.audio_paused_at, self.pause.transcripts_paused(), now_ms)
    }

    // PRIVACY: a pause or lock that lasts closes the microphone and loopback streams and rests the session meter; the meter wakes before any stream opens again.
    pub(super) fn sync_audio_pause(&self, paused: bool, close: bool, now_ms: i64) {
        let meter = self
            .session_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        if close {
            self.loopback.set_suspended(true, now_ms);
            if let Some(m) = meter {
                m.set_idle(true);
            }
        } else if !paused {
            if let Some(m) = meter {
                m.set_idle(false);
            }
            self.loopback.set_suspended(false, now_ms);
        }
    }

    pub(super) fn drop_finished_audio(&self) {
        let done: Vec<Arc<TranscriptSource>> = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            let (done, busy) = std::mem::take(&mut st.finishing)
                .into_iter()
                .partition(|s| Arc::strong_count(s) == 1);
            st.finishing = busy;
            done
        };
        drop(done);
    }

    pub(super) fn sync_audio_sources(self: &Arc<Self>) {
        if !self.capture_started.load(Ordering::Acquire) {
            return;
        }
        let _sync = self.audio_sync.lock().unwrap_or_else(|e| e.into_inner());
        let Some(guard) = self.guard() else {
            return;
        };
        let Some(transcriber) = self
            .transcriber
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let s = self.settings();
        let want_system = s.audio.system && s.capture.consented;
        let want_mic = s.audio.mic && s.capture.consented;
        let now = tick_count64();
        let (paused, close) = self.audio_pause(now);
        let hub_paused = self.pause.continuous_paused(true);
        self.sync_audio_pause(hub_paused, close && hub_paused, now);

        let mut to_stop = Vec::new();
        let mut to_finish = Vec::new();
        let (open_system, open_mic) = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            if st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()) {
                AgentLog::info("microphone lost, reopening");
                to_stop.extend(st.mic_audio.take());
            }
            to_stop.extend(st.take_unwanted(want_system, want_mic));
            if close {
                to_finish.extend(st.system_audio.take());
                to_finish.extend(st.mic_audio.take());
                st.finishing.extend(to_finish.iter().cloned());
                st.system_retry.succeeded();
                st.mic_retry.succeeded();
                st.system_no_device = false;
                st.mic_no_device = false;
            }
            (
                want_system && !paused && st.system_audio.is_none() && st.system_retry.due(now),
                want_mic && !paused && st.mic_audio.is_none() && st.mic_retry.due(now),
            )
        };
        for old in to_stop {
            old.stop();
        }
        if !to_finish.is_empty() {
            AgentLog::info("audio streams closed while paused");
        }
        for old in to_finish {
            old.finish();
        }

        let open = |name: &str, loopback: Option<Arc<LoopbackHub>>| {
            let me_s = Arc::downgrade(self);
            let pause_c = self.pause.clone();
            let g_c = guard.clone();
            TranscriptSource::new(
                name,
                loopback,
                Arc::new(move || me_s.upgrade().map(|h| h.settings()).unwrap_or_default()),
                Arc::new(move || pause_c.transcripts_paused()),
                Arc::new(move || g_c.audio_now()),
            )
        };
        let start = |src: &Arc<TranscriptSource>, thread_name: &str| {
            let tr = transcriber.clone();
            let src_bg = src.clone();
            let ct = self.cts.token();
            let _ = thread::Builder::new()
                .name(thread_name.to_string())
                .spawn(move || tr.run(src_bg, &ct));
        };

        if open_system {
            let res = open("system", Some(self.loopback.clone()));
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                Ok(src) => {
                    src.set_session_meter(self.shared_session_meter());
                    start(&src, "BetterRecall.TranscribeSystem");
                    st.system_audio = Some(src);
                    st.system_retry.succeeded();
                }
                Err(e) => {
                    let next_s = st.system_retry.failed(now) / 1000;
                    AgentLog::warn_err(&format!("system audio (retry in {next_s} s)"), &e);
                }
            }
        }

        if open_mic {
            let res = open("mic", None);
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                Ok(src) => {
                    start(&src, "BetterRecall.TranscribeMic");
                    st.mic_audio = Some(src);
                    st.mic_retry.succeeded();
                    if let Some(msg) = device_log_due(DeviceSource::Mic, st.mic_no_device, false) {
                        AgentLog::info(msg);
                    }
                    st.mic_no_device = false;
                }
                Err(e) => {
                    let next_s = st.mic_retry.failed(now) / 1000;
                    if e == NO_AUDIO_DEVICE {
                        if let Some(msg) =
                            device_log_due(DeviceSource::Mic, st.mic_no_device, true)
                        {
                            AgentLog::info(msg);
                        }
                        st.mic_no_device = true;
                    } else {
                        AgentLog::warn_err(&format!("microphone (retry in {next_s} s)"), &e);
                    }
                }
            }
        }
    }

    pub(super) fn audio_needs_sync_now(&self, s: &Settings) -> bool {
        let (paused, close) = self.audio_pause(tick_count64());
        let hub_paused = self.pause.continuous_paused(true);
        let suspended = self.loopback.suspended();
        let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
        if paused {
            return (suspended && !hub_paused)
                || close && ((hub_paused && !suspended) || st.system_audio.is_some() || st.mic_audio.is_some());
        }
        if suspended {
            return true;
        }
        Self::audio_needs_sync(
            s.audio.system && s.capture.consented,
            st.system_audio.is_some(),
            s.audio.mic && s.capture.consented,
            st.mic_audio.is_some(),
            st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()),
        )
    }

    pub(super) fn audio_state(&self) -> AudioState {
        let (system_src, mic_src, mic_lost, no_output, no_mic) = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            if st.system_audio.is_some() {
                let devices = render_devices();
                if devices == RenderDevices::Unavailable && !st.device_list_note_logged {
                    st.device_list_note_logged = true;
                    AgentLog::info(DEVICE_LIST_UNAVAILABLE);
                }
                let none = devices.count() == Some(0);
                if let Some(msg) = device_log_due(DeviceSource::System, st.system_no_device, none)
                {
                    AgentLog::info(msg);
                }
                st.system_no_device = none;
            } else {
                st.system_no_device = false;
            }
            (
                st.system_audio.is_some(),
                st.mic_audio.is_some(),
                st.mic_audio.as_ref().is_some_and(|m| m.mic_lost()),
                st.system_no_device,
                st.mic_no_device,
            )
        };
        let mut a = Self::audio_state_with_devices(
            system_src,
            self.loopback.running(),
            mic_src,
            mic_lost,
            no_output,
            no_mic,
        );
        a.dropping = self.open_audio_sources().iter().any(|s| s.dropping());
        a.models_missing = !self.audio_models_ready_cached();
        a
    }

    pub(super) fn audio_models_ready_cached(&self) -> bool {
        let now = tick_count64();
        let at = self.audio_models_checked_at.load(Ordering::Acquire);
        if at != i64::MIN && now.saturating_sub(at) < 60_000 {
            return self.audio_models_ok.load(Ordering::Acquire);
        }
        self.audio_models_ready()
    }

    pub fn audio_state_with_devices(
        system_src: bool,
        loopback_running: bool,
        mic_src: bool,
        mic_lost: bool,
        no_output_device: bool,
        no_mic_device: bool,
    ) -> AudioState {
        let base = Self::audio_state_of(system_src, loopback_running, mic_src, mic_lost);
        AudioState {
            system: base.system && !no_output_device,
            mic: base.mic && !no_mic_device,
            no_output_device,
            no_mic_device,
            ..AudioState::default()
        }
    }

    pub fn audio_state_of(
        system_src: bool,
        loopback_running: bool,
        mic_src: bool,
        mic_lost: bool,
    ) -> AudioState {
        AudioState {
            system: system_src && loopback_running,
            mic: mic_src && !mic_lost,
            ..AudioState::default()
        }
    }

    pub(super) fn flush_audio(&self) {
        let (sys, mic) = {
            let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            (st.system_audio.clone(), st.mic_audio.clone())
        };
        if let Some(s) = sys {
            s.flush();
        }
        if let Some(m) = mic {
            m.flush();
        }
    }

    pub(super) fn clear_audio(&self) {
        crate::host::gate_signals::clear();
        let sources: Vec<Arc<TranscriptSource>> = {
            let st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            let open = st.system_audio.iter().chain(st.mic_audio.iter());
            open.chain(st.finishing.iter()).cloned().collect()
        };
        for s in sources {
            s.clear();
        }
    }

    pub(super) fn flush_held_transcripts(&self) {
        if let Some(tr) = self
            .transcriber
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            tr.flush_held();
        }
    }

    pub(super) fn stop_audio(&self) {
        let sources = {
            let mut st = self.audio_sources.lock().unwrap_or_else(|e| e.into_inner());
            let mut list = std::mem::take(&mut st.finishing);
            list.extend(st.system_audio.take());
            list.extend(st.mic_audio.take());
            list
        };
        for s in sources {
            s.stop();
        }
        self.loopback.stop();
    }
}
