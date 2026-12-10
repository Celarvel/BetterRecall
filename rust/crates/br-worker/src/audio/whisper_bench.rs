// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Whisper benchmark row: load, transcript check, real-time factor and memory (0.4.6 O2d).

use std::time::Instant;

use br_contracts::WhisperBenchRow;
use br_contracts::whisper_models::{MAX_WORD_ERROR, transcript_error};

use crate::audio::bench_clip::SAMPLE_RATE;

pub const WHISPER_BENCH_RUNS: usize = 3;

pub trait WhisperBenchTarget {
    fn load(&mut self) -> Result<(), String>;
    fn transcribe(&mut self, pcm: &[f32]) -> Result<String, String>;
}

pub struct WhisperBenchInput<'a> {
    pub pcm: &'a [f32],
    pub expected: Option<&'a str>,
    pub private_mb: &'a dyn Fn() -> i64,
    pub headroom_ok: &'a dyn Fn() -> bool,
}

fn elapsed_ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

pub fn measure(
    model: &str,
    device: &str,
    target: &mut dyn WhisperBenchTarget,
    input: &WhisperBenchInput<'_>,
) -> WhisperBenchRow {
    let mut row = WhisperBenchRow {
        model: model.to_string(),
        device: device.to_string(),
        ..Default::default()
    };
    let clip_s = (input.pcm.len() as f64 / f64::from(SAMPLE_RATE)).max(0.001);
    let before = crate::memory::bench_before((input.private_mb)());
    if let Err(e) = target.load() {
        row.error = Some(e);
        return row;
    }
    row.mem_mb = Some(((input.private_mb)() - before).max(0) as f64);
    if !(input.headroom_ok)() {
        row.error = Some("not enough free memory".to_string());
        return row;
    }
    let t = Instant::now();
    let text = match target.transcribe(input.pcm) {
        Ok(t) => t,
        Err(e) => {
            row.error = Some(e);
            return row;
        }
    };
    let warm_ms = elapsed_ms(t);
    if let Some(expected) = input.expected {
        let err = transcript_error(expected, &text);
        if err > MAX_WORD_ERROR {
            row.error = Some(format!("transcript check failed: {:.0} % error", err * 100.0));
            return row;
        }
        row.checked = true;
    }
    let ms = if warm_ms / 1000.0 / clip_s > 1.0 {
        warm_ms
    } else {
        let mut times = Vec::with_capacity(WHISPER_BENCH_RUNS);
        for _ in 0..WHISPER_BENCH_RUNS {
            let t = Instant::now();
            if let Err(e) = target.transcribe(input.pcm) {
                row.error = Some(e);
                return row;
            }
            times.push(elapsed_ms(t));
        }
        times.sort_by(f64::total_cmp);
        times[times.len() / 2]
    };
    row.ms = ms.round();
    row.rtf = (ms / 1000.0 / clip_s * 1000.0).round() / 1000.0;
    let after_runs = ((input.private_mb)() - before).max(0) as f64;
    row.mem_mb = Some(row.mem_mb.map_or(after_runs, |m| m.max(after_runs)));
    row.ok = true;
    row
}
