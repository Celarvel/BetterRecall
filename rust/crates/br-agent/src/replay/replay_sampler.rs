// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! RAM-only ring of encoded replay frame samples for searchable replays.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use br_contracts::NewReplayFrame;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use zeroize::Zeroize;

use crate::capture::keyframe_pipeline::{KeyframePipeline, ReplaySample, ReplaySampleSink};

#[derive(Debug, Clone)]
pub struct Sample {
    pub ts: DateTime<Utc>,
    pub monitor: i32,
    pub app: String,
    pub title: String,
    pub site: String,
    pub width: i32,
    pub height: i32,
    pub bytes: Vec<u8>,
    pub mime: String,
    pub grabbed: Option<DateTime<Utc>>,
    pub masks_age_ms: Option<i64>,
}

struct SamplerInner {
    ring: Vec<Sample>,
    last: HashMap<i32, DateTime<Utc>>,
    changes: HashMap<i32, VecDeque<DateTime<Utc>>>,
    cleared_at: Option<DateTime<Utc>>,
}

type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct ReplaySampler {
    inner: Mutex<SamplerInner>,
    now: ClockFn,
}

impl Default for ReplaySampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplaySampler {
    pub const IN_FLIGHT_SECONDS: i64 = KeyframePipeline::HOLD_MAX_AGE_MS / 1000
        + 2 * KeyframePipeline::OCR_TIMEOUT.as_secs() as i64
            * KeyframePipeline::MAX_OCR_TIMEOUT_FACTOR as i64
        + 60;

    pub const CHANGES_KEPT_SECONDS: i64 = 700 + Self::IN_FLIGHT_SECONDS;

    pub fn new() -> Self {
        Self::with_clock(Arc::new(Utc::now))
    }

    pub fn with_clock(now: ClockFn) -> Self {
        Self {
            inner: Mutex::new(SamplerInner {
                ring: Vec::new(),
                last: HashMap::new(),
                changes: HashMap::new(),
                cleared_at: None,
            }),
            now,
        }
    }

    pub fn count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ring
            .len()
    }

    pub fn bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ring
            .iter()
            .map(|s| s.bytes.len())
            .sum()
    }

    pub fn oldest_time(&self) -> Option<DateTime<Utc>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ring
            .iter()
            .map(|s| s.ts)
            .min()
    }

    pub fn trim(&self, keep_seconds: i32) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.trim_locked(&mut g, keep_seconds);
    }

    #[doc(hidden)]
    pub fn push_for_test(&self, s: Sample) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.last.insert(s.monitor, s.ts);
        g.ring.push(s);
    }

    pub fn due(&self, monitor: i32, sample_seconds: i32) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(&t) = g.last.get(&monitor) else {
            return true;
        };
        let threshold =
            ChronoDuration::seconds(sample_seconds as i64) - ChronoDuration::milliseconds(400);
        (self.now)() - t >= threshold
    }

    pub fn add(&self, mut s: Sample, keep_seconds: i32) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // PRIVACY: a sample grabbed before the last clear was still being read then, so it is dropped; the limit keeps samples coming after the clock was set back.
        if g.cleared_at.is_some_and(|at| {
            s.ts <= at && at - s.ts < ChronoDuration::seconds(Self::IN_FLIGHT_SECONDS)
        }) {
            s.bytes.zeroize();
            return;
        }
        let mon = s.monitor;
        let ts = s.ts;
        g.ring.push(s);
        g.last.insert(mon, ts);
        self.trim_locked(&mut g, keep_seconds);
    }

    // PRIVACY: `grabbed` is the time of the sample that took the change; without it the screen changed now and no sample shows that yet.
    pub fn screen_changed(&self, monitor: i32, grabbed: Option<DateTime<Utc>>) {
        let now = (self.now)();
        let at = grabbed.unwrap_or(now);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let list = g.changes.entry(monitor).or_default();
        while list.back().is_some_and(|&t| t >= at) {
            list.pop_back();
        }
        list.push_back(at);
        let oldest = now - ChronoDuration::seconds(Self::CHANGES_KEPT_SECONDS);
        while list.front().is_some_and(|&t| t < oldest) {
            list.pop_front();
        }
    }

    fn trim_locked(&self, g: &mut SamplerInner, keep_seconds: i32) {
        let cutoff = (self.now)() - ChronoDuration::seconds(keep_seconds.max(15) as i64);
        let stale_cutoff = cutoff - ChronoDuration::seconds(60);
        for i in (0..g.ring.len()).rev() {
            if g.ring[i].ts >= cutoff {
                continue;
            }
            let stale = g.ring[i].ts < stale_cutoff;
            let mon = g.ring[i].monitor;
            let newer_old_exists = g.ring[i + 1..]
                .iter()
                .any(|x| x.monitor == mon && x.ts < cutoff);
            if !stale && !newer_old_exists {
                continue;
            }
            g.ring[i].bytes.zeroize();
            g.ring.remove(i);
        }
    }

    pub fn take(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        sample_seconds: i32,
    ) -> Vec<Sample> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<Sample> = g
            .ring
            .iter()
            .filter(|s| s.ts >= start && s.ts <= end)
            .cloned()
            .collect();
        let monitors: HashSet<i32> = g.ring.iter().map(|s| s.monitor).collect();
        let early_limit = start + ChronoDuration::seconds(sample_seconds as i64);
        for mon in monitors {
            let early = list
                .iter()
                .any(|s| s.monitor == mon && s.ts < early_limit);
            if early {
                continue;
            }
            if let Some(before) = g
                .ring
                .iter()
                .filter(|s| s.monitor == mon && s.ts < start)
                .max_by_key(|s| s.ts)
                && !g
                    .changes
                    .get(&mon)
                    .is_some_and(|c| c.iter().any(|&t| t > before.ts && t <= start))
            {
                let mut carried = before.clone();
                carried.grabbed = Some(before.grabbed.unwrap_or(before.ts));
                carried.ts = start;
                list.push(carried);
            }
        }
        list.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.monitor.cmp(&b.monitor)));
        list
    }

    pub fn masks_fresh(s: &Sample, sample_seconds: i32, text_redaction: bool) -> bool {
        if !text_redaction {
            return true;
        }
        s.masks_age_ms
            .is_some_and(|age| age <= i64::from(sample_seconds.max(0)) * 1000)
    }

    // PRIVACY: Fail closed by dropping and zeroizing samples whose redaction masks are missing or older than one sample interval when text redaction is on.
    pub fn drop_stale_masks(
        samples: Vec<Sample>,
        sample_seconds: i32,
        text_redaction: bool,
    ) -> Vec<Sample> {
        let mut out = Vec::with_capacity(samples.len());
        for mut s in samples {
            if Self::masks_fresh(&s, sample_seconds, text_redaction) {
                out.push(s);
            } else {
                s.bytes.zeroize();
            }
        }
        out
    }

    pub fn clear(&self) {
        let _ = self.clear_for_test();
    }

    // PRIVACY: Zeroize all cached replay sample image buffers on clear or purge so frames do not remain in RAM.
    pub fn clear_for_test(&self) -> Vec<(Vec<u8>, usize)> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(g.ring.len());
        for mut s in g.ring.drain(..) {
            let orig_len = s.bytes.len();
            s.bytes.zeroize();
            out.push((s.bytes, orig_len));
        }
        g.last.clear();
        g.cleared_at = Some((self.now)());
        out
    }

    pub fn to_frames(
        replay_id: &str,
        start: DateTime<Utc>,
        duration_ms: i32,
        samples: &[Sample],
    ) -> Vec<NewReplayFrame> {
        let max_ms = duration_ms.max(0) as i64;
        samples
            .iter()
            .map(|s| {
                let offset = (s.ts - start).num_milliseconds().clamp(0, max_ms) as i32;
                NewReplayFrame {
                    ts: s.ts,
                    replay_id: replay_id.to_string(),
                    offset_ms: offset,
                    app: s.app.clone(),
                    title: s.title.clone(),
                    monitor: s.monitor,
                    width: s.width,
                    height: s.height,
                    image: s.bytes.clone(),
                    image_mime: s.mime.clone(),
                    site: s.site.clone(),
                    captured_at: s.grabbed,
                }
            })
            .collect()
    }
}

impl ReplaySampleSink for ReplaySampler {
    fn add(&self, sample: ReplaySample, keep_seconds: i32) {
        ReplaySampler::add(
            self,
            Sample {
                ts: sample.ts,
                monitor: sample.monitor,
                app: sample.app,
                title: sample.title,
                site: sample.site,
                width: sample.width,
                height: sample.height,
                bytes: sample.bytes,
                mime: sample.mime,
                grabbed: None,
                masks_age_ms: sample.masks_age_ms,
            },
            keep_seconds,
        );
    }

    fn screen_changed(&self, monitor: i32, grabbed: Option<DateTime<Utc>>) {
        ReplaySampler::screen_changed(self, monitor, grabbed);
    }
}
