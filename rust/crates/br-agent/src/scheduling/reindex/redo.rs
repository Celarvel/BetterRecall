// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Reads screens again whose text was read, or whose private text was looked for, on a device that answered wrong. The saved picture is masked again too.

use br_core::store::encrypted_store::redo::{REDO_READ, RedoRow};

use super::*;

enum Redone {
    Done,
    Failed,
    Later(Duration),
}

impl ReindexRunner {
    pub const REDO_BATCH: usize = 4;
    pub const RECHECK_EVERY_MS: i64 = 10 * 60 * 1000;

    pub fn hold_redo(&self, hold: bool) {
        self.inner.redo_held.store(hold, Ordering::Release);
        if !hold {
            self.inner.recheck_due.store(i64::MIN, Ordering::Release);
            self.signal();
        }
    }

    pub(super) fn step_redo(&self, store: &Arc<dyn ReindexStore>, s: &Settings, ct: &CancelToken) -> Option<Duration> {
        if store.redo_waiting() == 0 || self.inner.redo_held.load(Ordering::Acquire) || (self.inner.paused)() {
            return None;
        }
        let now = (self.inner.clock)();
        if now >= self.inner.recheck_due.load(Ordering::Acquire) {
            self.inner.recheck_due.store(now + Self::RECHECK_EVERY_MS, Ordering::Release);
            match store.queue_rechecks() {
                Ok(0) => {}
                Ok(n) => {
                    AgentLog::info(&format!("{n} screens get their sensitive-image check again"));
                    (self.inner.on_queue_embeddings)();
                }
                Err(e) => AgentLog::warn_err("screens to check again", &e),
            }
        }
        let cur = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).ocr_model.clone()?;
        let reader = self.inner.reader.as_ref().filter(|_| s.ocr.enabled)?;
        if !Governance::decide((self.inner.probe)(), &s.governance, &s.capture, &s.budget).run {
            return None;
        }
        let rows = store.redo_read_batch(Self::REDO_BATCH).map_err(|e| AgentLog::warn_err("screens to read again", &e)).ok()?;
        if rows.is_empty() {
            return None;
        }
        let mut done = 0;
        let mut wait = Duration::ZERO;
        for row in &rows {
            if ct.is_cancelled() || self.inner.redo_held.load(Ordering::Acquire) {
                break;
            }
            if reader.keyframe_waiting() {
                wait = Self::KEYFRAME_FIRST_RETRY;
                break;
            }
            match self.read_again(store, reader, row, s, &cur, ct) {
                Redone::Done => done += 1,
                Redone::Failed => {
                    if let Err(e) = store.redo_failed(row.rid) {
                        AgentLog::warn_err("screens to read again", &e);
                        wait = Self::TRANSIENT_BACKOFF;
                        break;
                    }
                }
                Redone::Later(w) => {
                    wait = w;
                    break;
                }
            }
        }
        if done > 0 {
            AgentLog::info(&format!("{done} screens read and masked again, {} still wait", store.redo_waiting()));
        }
        Some(wait)
    }

    fn read_again(
        &self,
        store: &Arc<dyn ReindexStore>,
        reader: &Arc<dyn KeyframeReader>,
        row: &RedoRow,
        s: &Settings,
        cur: &str,
        ct: &CancelToken,
    ) -> Redone {
        let mut thumb = match store.get_keyframe(&row.id) {
            Ok(Some(t)) => t,
            Ok(None) => return Redone::Failed,
            Err(e) => {
                AgentLog::warn_err("a screen to read again", &e);
                return Redone::Failed;
            }
        };
        let decoded = self.inner.decoder.decode_bgra(&thumb.bytes, &thumb.mime);
        // PRIVACY: Zeroize decrypted keyframe bytes immediately after decoding to BGRA.
        thumb.bytes.zeroize();
        let (mut bgra, w, h) = match decoded {
            Ok((b, w, h)) => (Zeroizing::new(b), w, h),
            Err(e) => {
                AgentLog::warn_err("a screen to read again", &e);
                return Redone::Failed;
            }
        };
        let red = RedactionOptions::from_privacy(&s.privacy);
        let res = match reader.read_in(&bgra, w, h, w * 4, red.ner_wanted(), WorkerLane::Backlog, ct) {
            Ok(res) => res,
            Err(WorkerError::Cancelled) => return Redone::Later(Duration::ZERO),
            Err(ref e) if e.model_missing() || is_transient_ocr_error(e) => return Redone::Later(Self::TRANSIENT_BACKOFF),
            Err(e) => {
                AgentLog::warn_err("a screen to read again", e.message());
                return Redone::Failed;
            }
        };
        // PRIVACY: without the private-text detector the screen keeps waiting.
        if res.engine != "onnx" || (red.entities() && res.entities_missing) {
            return Redone::Later(Self::TRANSIENT_BACKOFF);
        }
        let redacted = Redactor::apply(&res.lines, &[], red, &row.title);
        if !self.redaction_is_still(red) {
            return Redone::Later(Duration::ZERO);
        }
        let picture = if red.any_text() && !redacted.boxes.is_empty() {
            match redact_picture(&mut bgra, w, h, &redacted.boxes, s) {
                Ok(p) => Some(p),
                Err(e) => {
                    AgentLog::warn_err("a screen to read again: its picture could not be encoded", &e);
                    return Redone::Failed;
                }
            }
        } else {
            None
        };
        bgra.zeroize();
        if picture.is_some() || (red.any_text() && redacted.title != row.title) {
            let p = picture.as_ref().map(|(bytes, mime, width, height)| RedactedPicture {
                bytes,
                mime,
                width: *width,
                height: *height,
            });
            // PRIVACY: a queued embedding job still holds the old picture.
            if p.is_some() && let Some((before, _)) = self.picture_hooks() {
                before(&row.id);
            }
            match store.redact_unread_capture(row.rid, &row.id, &redacted.title, p.as_ref()) {
                Ok(PictureWrite::Stored) => {}
                Ok(PictureWrite::Gone | PictureWrite::Damaged) => return Redone::Failed,
                Err(e) => {
                    AgentLog::warn_err("a screen to read again", &e);
                    return Redone::Later(Self::TRANSIENT_BACKOFF);
                }
            }
            if p.is_some() && let Some((_, after)) = self.picture_hooks() {
                after();
            }
        }
        let image_embedding = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).image_embedding;
        let requeue = !embeds_screen_images(s, image_embedding);
        let saved = store
            .replace_capture_text(row.rid, &row.id, &redacted.text, cur, requeue)
            .and_then(|()| store.set_text_places(row.rid, &row.id, &redacted.text, &redacted.places_on(w, h)))
            .and_then(|()| store.redo_done(&row.id, REDO_READ));
        if let Err(e) = saved {
            AgentLog::warn_err("a screen to read again", &e);
            return Redone::Later(Self::TRANSIENT_BACKOFF);
        }
        if requeue || picture.is_some() {
            (self.inner.on_queue_embeddings)();
        }
        Redone::Done
    }
}
