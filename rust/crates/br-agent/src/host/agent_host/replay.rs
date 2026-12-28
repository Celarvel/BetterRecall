// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Search frames, clips and blackout of replays.

use super::*;

impl AgentHost {
    pub fn replay_index_samples(
        sampler: &ReplaySampler,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        s: &Settings,
    ) -> Vec<crate::replay::Sample> {
        let sample_seconds = s.replay.sample_seconds.clamp(2, 60);
        ReplaySampler::drop_stale_masks(
            sampler.take(start, end, sample_seconds),
            sample_seconds,
            CaptureService::text_masks_needed(s),
        )
    }

    pub const REPLAY_STORE_RETRIES: u32 = 3;

    pub fn add_replay_frame_retrying(
        store: &EncryptedStore,
        f: &br_contracts::NewReplayFrame,
        retries: &mut u32,
    ) -> Result<String, StoreError> {
        loop {
            match store.add_replay_frame(f) {
                Err(e)
                    if *retries > 0 && e.is_temporary() && !matches!(e, StoreError::Disposed) =>
                {
                    *retries -= 1;
                    AgentLog::debug(&format!("replay frames: {e}, tried again"));
                    std::thread::sleep(Duration::from_secs(1));
                }
                r => return r,
            }
        }
    }

    pub(super) fn index_replay_frames(&self, id: &str, end: DateTime<Utc>, duration_ms: i32) {
        let s = self.settings();
        if !s.replay.searchable {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        let start = end - ChronoDuration::milliseconds(duration_ms as i64);
        let samples = Self::replay_index_samples(&self.sampler, start, end, &s);
        let mut n = 0usize;
        let mut retries = Self::REPLAY_STORE_RETRIES;
        for mut f in ReplaySampler::to_frames(id, start, duration_ms, &samples) {
            match Self::add_replay_frame_retrying(&store, &f, &mut retries) {
                Ok(_) => n += 1,
                Err(StoreError::PurgedWindow(_)) => {}
                Err(e) => AgentLog::warn_err("replay frames", &e.to_string()),
            }
            f.image.zeroize();
        }
        if n > 0
            && let Some(sc) = self.scheduler()
        {
            sc.signal();
        }
        AgentLog::info(&format!("replay {id}: {n} frames queued for search"));
    }

    pub const EMBEDDING_PAUSE_REASONS: [&'static str; 7] =
        ["consent", "keylocked", "keylost", "storeerror", PAUSE_HISTORY_NEWER, "panic", "bench"];

    pub fn embedding_paused(pause: &PauseController) -> bool {
        Self::EMBEDDING_PAUSE_REASONS.iter().any(|r| pause.has(r))
    }

    pub fn reindex_paused(pause: &PauseController) -> bool {
        Self::embedding_paused(pause) || pause.paused_by_request()
    }

    pub fn guard_probes_paused(st: &Settings, pause: &PauseController, store_open: bool) -> bool {
        let screens_off =
            pause.keyframes_paused() || !st.capture.enabled || !st.capture.consented;
        let replay_off = !st.replay.enabled
            || Self::should_pause_replay(
                pause,
                st.replay.during_fullscreen,
                store_open,
                st.capture.consented,
            );
        let audio_on = (st.audio.system || st.audio.mic) && !pause.transcripts_paused();
        screens_off && replay_off && !audio_on
    }

    pub fn should_pause_replay(
        pause: &PauseController,
        during_fullscreen: bool,
        store_open: bool,
        consented: bool,
    ) -> bool {
        pause.continuous_paused(during_fullscreen) || !store_open || !consented
    }

    pub fn audio_needs_sync(
        want_system: bool,
        system_open: bool,
        want_mic: bool,
        mic_open: bool,
        mic_lost: bool,
    ) -> bool {
        mic_lost || (want_mic && !mic_open) || (want_system && !system_open)
    }

    pub fn text_detection_turned_on(old: &Settings, s: &Settings) -> bool {
        let any_text = |p: &PrivacySettings| {
            p.redact_passwords
                || p.redact_cards
                || p.redact_ids
                || p.redact_birth_dates
                || p.redact_emails
                || p.redact_phones
                || p.redact_names
                || p.redact_addresses
        };
        if !s.ocr.enabled || !any_text(&s.privacy) {
            return false;
        }
        let a = &old.privacy;
        let b = &s.privacy;
        !old.ocr.enabled
            || (b.redact_passwords && !a.redact_passwords)
            || (b.redact_cards && !a.redact_cards)
            || (b.redact_ids && !a.redact_ids)
            || (b.redact_birth_dates && !a.redact_birth_dates)
            || (b.redact_emails && !a.redact_emails)
            || (b.redact_phones && !a.redact_phones)
            || (b.redact_names && !a.redact_names)
            || (b.redact_addresses && !a.redact_addresses)
            || (b.require_text_recognition && !a.require_text_recognition)
    }

    pub(super) fn text_reader_changed(old: &Settings, s: &Settings) -> bool {
        s.ocr.enabled
            && (old.ocr.engine != s.ocr.engine
                || old.ocr.device != s.ocr.device
                || old.ocr.languages != s.ocr.languages
                || old.inference.laptop_mode != s.inference.laptop_mode)
    }

    // PRIVACY: password fields are blacked out in the replay without text recognition too.
    pub(super) fn replay_got_stricter(old: &Settings, s: &Settings) -> bool {
        Self::text_detection_turned_on(old, s)
            || (s.privacy.redact_passwords && !old.privacy.redact_passwords)
    }

    // PRIVACY: a clip that was started before the older video turned black is thrown away and saved again.
    pub(super) fn write_replay_clip(
        &self,
        save: impl Fn(&mut dyn std::io::Write) -> Result<i32, String>,
        ct: &CancelToken,
    ) -> Result<(DateTime<Utc>, String, PathBuf, bool, i32), AgentError> {
        let replays = self.replays();
        let mut tries = 0;
        loop {
            let ts = Utc::now();
            let id = replays.unique_id(ts);
            let (path, encrypted) = replays.target_for(&id);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let seen = self.replay_blackouts.load(Ordering::SeqCst);
            let stale = || {
                self.replay_blackout_due() || self.replay_blackouts.load(Ordering::SeqCst) != seen
            };
            let moved = || "The replay moved on while saving; try again.".to_string();
            let res = replays.write_clip(
                &path,
                encrypted,
                |out| {
                    if stale() {
                        return Err(moved());
                    }
                    let ms = save(out)?;
                    if stale() { Err(moved()) } else { Ok(ms) }
                },
                ct,
            );
            if !stale() {
                return res.map(|ms| (ts, id, path, encrypted, ms));
            }
            if res.is_ok() {
                std::fs::remove_file(&path).map_err(|e| AgentError::Other(e.to_string()))?;
            }
            tries += 1;
            if ct.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            if tries >= 100 {
                return Err(AgentError::InvalidOperation(moved()));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // PRIVACY: true from the moment a stricter setting is saved until the video recorded before it is black.
    pub(super) fn replay_blackout_due(&self) -> bool {
        Self::replay_got_stricter(&self.settings(), &self.core.settings().effective())
            || self.replay_blackouts_open.load(Ordering::SeqCst) > 0
    }
}
