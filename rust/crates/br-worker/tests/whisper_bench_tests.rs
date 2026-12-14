// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Whisper benchmark rows from fake transcribers, and the bench clip helpers.

use br_worker::audio::bench_clip::{BENCH_TEXT, clip_len, fit_clip, resample, wav_to_16k_mono};
use br_worker::audio::whisper_bench::{WhisperBenchInput, WhisperBenchTarget, measure};

struct Fake {
    fail_load: bool,
    text: String,
    sleep_ms: u64,
    calls: usize,
}

impl Fake {
    fn new(sleep_ms: u64) -> Self {
        Self {
            fail_load: false,
            text: BENCH_TEXT.to_string(),
            sleep_ms,
            calls: 0,
        }
    }
}

impl WhisperBenchTarget for Fake {
    fn load(&mut self) -> Result<(), String> {
        if self.fail_load {
            Err("load failed".to_string())
        } else {
            Ok(())
        }
    }

    fn transcribe(&mut self, _pcm: &[f32]) -> Result<String, String> {
        self.calls += 1;
        std::thread::sleep(std::time::Duration::from_millis(self.sleep_ms));
        Ok(self.text.clone())
    }
}

fn input<'a>(
    pcm: &'a [f32],
    expected: Option<&'a str>,
    private: &'a dyn Fn() -> i64,
    headroom: &'a dyn Fn() -> bool,
) -> WhisperBenchInput<'a> {
    WhisperBenchInput {
        pcm,
        expected,
        private_mb: private,
        headroom_ok: headroom,
    }
}

#[test]
fn fast_model_runs_warm_up_plus_three_and_reports_rtf() {
    let _why = br_testwhy::why!("a32852b: Whisper bench measured memory before runs; fast model runs warm-up + 3 timed runs, checks transcript, reports RTF, and reads memory after runs");
    let pcm = vec![0.0f32; 1_600];
    let mem = std::cell::Cell::new(100i64);
    let private = || {
        let v = mem.get();
        mem.set(v + 300);
        v
    };
    let yes = || true;
    let mut fake = Fake::new(5);
    let row = measure("small", "CPU", &mut fake, &input(&pcm, Some(BENCH_TEXT), &private, &yes));
    assert!(row.ok && row.checked, "{row:?}");
    assert_eq!(4, fake.calls);
    assert_eq!(Some(600.0), row.mem_mb, "memory is read after the runs, not just after the load");
    assert!(row.rtf > 0.0 && row.rtf < 1.0, "{row:?}");
    assert_eq!(("small", "CPU"), (row.model.as_str(), row.device.as_str()));
}

#[test]
fn slow_model_keeps_the_warm_up_time() {
    let _why = br_testwhy::why!("documented: O2d (94a6e18) Whisper bench stops after warm-up when RTF > 1.0 instead of repeating slow runs (agents.md 3.3)");
    let pcm = vec![0.0f32; 16];
    let private = || 0i64;
    let yes = || true;
    let mut fake = Fake::new(20);
    let row = measure("large-v3-turbo", "CPU", &mut fake, &input(&pcm, None, &private, &yes));
    assert!(row.ok && !row.checked);
    assert_eq!(1, fake.calls);
    assert!(row.rtf > 1.0, "{row:?}");
}

#[test]
fn failed_load_wrong_transcript_and_low_memory_fail_the_row() {
    let _why = br_testwhy::why!("documented: O2d (94a6e18) Whisper bench fails rows on load error, transcript mismatch, or insufficient free memory headroom (agents.md 3.3)");
    let pcm = vec![0.0f32; 1_600];
    let private = || 0i64;
    let yes = || true;
    let no = || false;
    let mut broken = Fake::new(1);
    broken.fail_load = true;
    let r = measure("base", "GPU.0", &mut broken, &input(&pcm, Some(BENCH_TEXT), &private, &yes));
    assert_eq!((false, Some("load failed")), (r.ok, r.error.as_deref()));
    let mut wrong = Fake::new(1);
    wrong.text = "thank you for watching".to_string();
    let r = measure("base", "CPU", &mut wrong, &input(&pcm, Some(BENCH_TEXT), &private, &yes));
    assert!(!r.ok && r.error.as_deref().is_some_and(|e| e.starts_with("transcript check failed")));
    let mut tight = Fake::new(1);
    let r = measure("base", "CPU", &mut tight, &input(&pcm, Some(BENCH_TEXT), &private, &no));
    assert_eq!(Some("not enough free memory"), r.error.as_deref());
    assert_eq!(0, tight.calls);
}

fn wav(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

#[test]
fn wav_is_mixed_to_mono_and_resampled_to_16k() {
    let _why = br_testwhy::why!("documented: O2d (94a6e18) Whisper bench clip loader mixes stereo WAV to mono, resamples to 16 kHz, rejects non-WAV, and pads to clip_len");
    let stereo = wav(32_000, 2, &[16_384, 16_384, -16_384, -16_384, 0, 0, 0, 0]);
    let pcm = wav_to_16k_mono(&stereo).expect("wav");
    assert_eq!(2, pcm.len());
    assert!((pcm[0] - 0.5).abs() < 1e-3, "{pcm:?}");
    assert!(wav_to_16k_mono(b"not a wav").is_none());
    assert_eq!(4, resample(&[0.0, 1.0], 8_000, 16_000).len());
    assert_eq!(clip_len(), fit_clip(vec![0.5; 10]).len());
    assert_eq!(clip_len() + 5, fit_clip(vec![0.5; clip_len() + 5]).len());
}
