// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! PCM zeroization helpers, 16 kHz mono resampler, and energy-gated speech segmenter (`Audio\SpeechSegmenter.cs`).

use std::collections::VecDeque;
use std::sync::Arc;

use zeroize::Zeroize;

use crate::audio::wasapi::PcmFormat;

pub struct Pcm;

impl Pcm {
    pub fn wipe(v: &mut Vec<f32>) {
        // PRIVACY: zeroize the full Vec capacity, not just len, so spoken audio cannot linger in spare heap memory.
        v.zeroize();
        let cap = v.capacity();
        if cap > 0 {
            // SAFETY: `v` owns an aligned allocation of `cap` `f32` elements; zero bytes are a valid `f32`.
            unsafe {
                std::ptr::write_bytes(v.as_mut_ptr(), 0, cap);
            }
        }
        v.clear();
    }

    pub fn remove_head(v: &mut Vec<f32>, n: usize) {
        if n == 0 {
            return;
        }
        let n = n.min(v.len());
        let old = v.len();
        v.drain(..n);
        let now = v.len();
        if old > now {
            // PRIVACY: zeroize the vacated tail slots after draining so consumed PCM does not remain in heap memory.
            // SAFETY: `old <= v.capacity()` and `now < old`, so `as_mut_ptr().add(now)` is in bounds for `old - now` `f32` elements.
            unsafe {
                std::ptr::write_bytes(v.as_mut_ptr().add(now), 0, old - now);
            }
        }
    }

    pub fn append(v: &mut Vec<f32>, data: &[f32]) {
        if v.len() + data.len() > v.capacity() {
            let new_cap = (v.capacity() * 2).max(v.len() + data.len());
            let mut next = Vec::with_capacity(new_cap);
            next.extend_from_slice(v);
            // PRIVACY: wipe the old backing buffer before dropping it on reallocation so PCM does not linger on the heap.
            Self::wipe(v);
            *v = next;
        }
        v.extend_from_slice(data);
    }
}

pub struct Resampler {
    in_rate: i32,
    channels: i32,
    is_float: bool,
    bits: i32,
    pos: f64,
    mono: Vec<f32>,
}

impl Resampler {
    pub const OUT_RATE: i32 = 16_000;

    pub fn new(fmt: PcmFormat) -> Self {
        Self {
            in_rate: fmt.sample_rate,
            channels: fmt.channels,
            is_float: fmt.is_float,
            bits: fmt.bits_per_sample,
            pos: 0.0,
            mono: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.pos = 0.0;
        Pcm::wipe(&mut self.mono);
    }

    pub fn process(&mut self, data: &[u8], frames: usize, silent: bool, output: &mut Vec<f32>) {
        let ch = self.channels.max(1) as usize;
        for f in 0..frames {
            let mut sum = 0.0f32;
            if !silent {
                for c in 0..ch {
                    let i = f * ch + c;
                    let sample = if self.is_float {
                        let off = i * 4;
                        f32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
                    } else if self.bits == 16 {
                        let off = i * 2;
                        i16::from_le_bytes([data[off], data[off + 1]]) as f32 / 32768.0
                    } else {
                        let off = i * 4;
                        (i32::from_le_bytes([
                            data[off],
                            data[off + 1],
                            data[off + 2],
                            data[off + 3],
                        ]) >> 8) as f32
                            / 8_388_608.0
                    };
                    sum += sample;
                }
            }
            self.mono.push(sum / ch as f32);
        }
        if self.in_rate == Self::OUT_RATE {
            output.extend_from_slice(&self.mono);
            Pcm::wipe(&mut self.mono);
            return;
        }
        let step = self.in_rate as f64 / Self::OUT_RATE as f64;
        let ratio = step.round() as usize;
        let integer = (step - ratio as f64).abs() < 1e-9 && ratio >= 1;
        loop {
            let i0 = self.pos.floor() as usize;
            if integer {
                if i0 + ratio > self.mono.len() {
                    break;
                }
                let mut s = 0.0f32;
                for k in 0..ratio {
                    s += self.mono[i0 + k];
                }
                output.push(s / ratio as f32);
            } else {
                if i0 + 1 >= self.mono.len() {
                    break;
                }
                let frac = self.pos - i0 as f64;
                let a = self.mono[i0];
                let b = self.mono[i0 + 1];
                output.push((a as f64 + (b - a) as f64 * frac) as f32);
            }
            self.pos += step;
        }
        let consumed = self.mono.len().min(self.pos.floor() as usize);
        Pcm::remove_head(&mut self.mono, consumed);
        self.pos -= consumed as f64;
    }
}

#[derive(Debug, Clone)]
pub struct SpeechSegment {
    pub samples: Vec<f32>,
    pub start_qpc_100ns: i64,
    pub duration_ms: i32,
    pub app: String,
}

impl SpeechSegment {
    pub fn zeroize_samples(&mut self) {
        self.samples.zeroize();
    }
}

type MaxSegmentFn = Arc<dyn Fn() -> i32 + Send + Sync>;

pub struct SpeechSegmenter {
    max_segment_s: MaxSegmentFn,
    pending: Vec<f32>,
    pre_roll: VecDeque<Vec<f32>>,
    seg: Option<Vec<f32>>,
    seg_start: i64,
    speech_frames: i32,
    silence_run: i32,
    last_quiet_frame_end: isize,
    noise_db: f64,
    stream_pos: i64,
    stream_start_qpc: i64,
    threshold_db: f64,
}

impl SpeechSegmenter {
    pub const RATE: i32 = 16_000;
    pub const FRAME_SAMPLES: usize = (Self::RATE / 50) as usize;
    const PRE_ROLL_FRAMES: usize = 10;
    const END_SILENCE_FRAMES: i32 = 100;
    const MIN_SPEECH_FRAMES: i32 = 15;

    pub fn new(max_segment_s: MaxSegmentFn) -> Self {
        Self {
            max_segment_s,
            pending: Vec::new(),
            pre_roll: VecDeque::new(),
            seg: None,
            seg_start: 0,
            speech_frames: 0,
            silence_run: 0,
            last_quiet_frame_end: -1,
            noise_db: -60.0,
            stream_pos: 0,
            stream_start_qpc: i64::MIN,
            threshold_db: -45.0,
        }
    }

    pub fn threshold_db(&self) -> f64 {
        self.threshold_db
    }

    pub fn active(&self) -> bool {
        self.seg.is_some()
    }

    pub fn open_start_qpc(&self) -> Option<i64> {
        if self.seg.is_none() || self.speech_frames < Self::MIN_SPEECH_FRAMES {
            None
        } else {
            Some(self.qpc_at(self.seg_start))
        }
    }

    pub fn reanchor(&mut self) {
        self.stream_start_qpc = i64::MIN;
        Pcm::wipe(&mut self.pending);
    }

    pub fn push(&mut self, samples: &[f32], qpc_100ns: i64, output: &mut Vec<SpeechSegment>) {
        if self.stream_start_qpc == i64::MIN {
            self.stream_start_qpc = qpc_100ns - self.stream_pos * 10_000_000 / Self::RATE as i64;
        }
        let expected = self.stream_start_qpc
            + (self.stream_pos + self.pending.len() as i64) * 10_000_000 / Self::RATE as i64;
        if (qpc_100ns - expected).abs() > 5_000_000 {
            self.flush(output);
            Pcm::wipe(&mut self.pending);
            self.stream_start_qpc = qpc_100ns - self.stream_pos * 10_000_000 / Self::RATE as i64;
        }
        Pcm::append(&mut self.pending, samples);
        let mut offset = 0usize;
        let mut frame = [0.0f32; Self::FRAME_SAMPLES];
        while self.pending.len() - offset >= Self::FRAME_SAMPLES {
            frame.copy_from_slice(&self.pending[offset..offset + Self::FRAME_SAMPLES]);
            offset += Self::FRAME_SAMPLES;
            self.process_frame(&frame, output);
            self.stream_pos += Self::FRAME_SAMPLES as i64;
        }
        Pcm::remove_head(&mut self.pending, offset);
        // PRIVACY: wipe the stack frame buffer before returning so spoken PCM does not linger on the stack.
        frame.zeroize();
    }

    fn qpc_at(&self, stream_sample: i64) -> i64 {
        self.stream_start_qpc + stream_sample * 10_000_000 / Self::RATE as i64
    }

    fn process_frame(&mut self, frame: &[f32], output: &mut Vec<SpeechSegment>) {
        let sum: f64 = frame.iter().map(|&v| (v as f64) * (v as f64)).sum();
        let rms = (sum / frame.len() as f64).sqrt();
        let db = 20.0 * rms.max(1e-9).log10();
        let speech = db > (-50.0f64).max(self.noise_db + 12.0);
        self.noise_db = if db < self.noise_db {
            self.noise_db * 0.9 + db * 0.1
        } else {
            self.noise_db * 0.999 + db * 0.001
        };
        self.threshold_db = (-50.0f64).max(self.noise_db + 12.0);

        if self.seg.is_none() {
            self.pre_roll.push_back(frame.to_vec());
            if self.pre_roll.len() > Self::PRE_ROLL_FRAMES
                && let Some(mut old) = self.pre_roll.pop_front()
            {
                Pcm::wipe(&mut old);
            }
            if !speech {
                return;
            }
            let cap = ((self.max_segment_s)().clamp(5, 30) * Self::RATE) as usize;
            let mut seg = Vec::with_capacity(cap);
            self.seg_start =
                self.stream_pos - (self.pre_roll.len() as i64 - 1) * Self::FRAME_SAMPLES as i64;
            for f in &self.pre_roll {
                Pcm::append(&mut seg, f);
            }
            self.clear_pre_roll();
            self.seg = Some(seg);
            self.speech_frames = 1;
            self.silence_run = 0;
            self.last_quiet_frame_end = -1;
            return;
        }

        let seg_len = {
            let seg = self.seg.as_mut().unwrap();
            Pcm::append(seg, frame);
            seg.len()
        };
        if speech {
            self.speech_frames += 1;
            self.silence_run = 0;
        } else {
            self.silence_run += 1;
            self.last_quiet_frame_end = seg_len as isize;
        }

        if self.silence_run >= Self::END_SILENCE_FRAMES {
            let drop_frames = (self.silence_run - Self::PRE_ROLL_FRAMES as i32) as usize;
            let keep = seg_len
                .saturating_sub(drop_frames * Self::FRAME_SAMPLES)
                .max(Self::FRAME_SAMPLES)
                .min(seg_len);
            if let Some(seg) = self.seg.as_mut() {
                seg[keep..].fill(0.0);
                seg.truncate(keep);
            }
            self.emit(keep, output);
            return;
        }

        let max = ((self.max_segment_s)().clamp(5, 30) * Self::RATE) as usize;
        if seg_len >= max {
            let cut = if self.last_quiet_frame_end > (max * 2 / 3) as isize {
                self.last_quiet_frame_end as usize
            } else {
                seg_len
            };
            self.emit(cut, output);
        }
    }

    fn emit(&mut self, length: usize, output: &mut Vec<SpeechSegment>) {
        let Some(mut seg) = self.seg.take() else {
            return;
        };
        let length = length.min(seg.len());
        if self.speech_frames >= Self::MIN_SPEECH_FRAMES {
            let samples = seg[..length].to_vec();
            output.push(SpeechSegment {
                samples,
                start_qpc_100ns: self.qpc_at(self.seg_start),
                duration_ms: (length as i64 * 1000 / Self::RATE as i64) as i32,
                app: String::new(),
            });
        }
        if length < seg.len() {
            let mut rest = Vec::with_capacity(seg.capacity());
            rest.extend_from_slice(&seg[length..]);
            self.seg_start += length as i64;
            self.seg = Some(rest);
            self.speech_frames = 1;
            self.silence_run = 0;
            self.last_quiet_frame_end = -1;
        } else {
            self.clear_pre_roll();
        }
        Pcm::wipe(&mut seg);
    }

    fn clear_pre_roll(&mut self) {
        while let Some(mut f) = self.pre_roll.pop_front() {
            Pcm::wipe(&mut f);
        }
    }

    pub fn flush(&mut self, output: &mut Vec<SpeechSegment>) {
        if let Some(ref seg) = self.seg {
            let len = seg.len();
            self.emit(len, output);
        }
    }

    pub fn clear(&mut self) {
        if let Some(mut seg) = self.seg.take() {
            Pcm::wipe(&mut seg);
        }
        Pcm::wipe(&mut self.pending);
        self.clear_pre_roll();
    }

    pub fn buffered_pcm_zeroed_for_test(&mut self) -> bool {
        self.clear();
        if self.seg.is_some() || !self.pending.is_empty() || !self.pre_roll.is_empty() {
            return false;
        }
        let cap = self.pending.capacity();
        if cap == 0 {
            return true;
        }
        // SAFETY: `self.clear()` just wiped all `cap` elements with zero bytes, so the allocation is non-null, aligned, and initialized for `cap` `f32` values.
        unsafe { std::slice::from_raw_parts(self.pending.as_ptr(), cap) }
            .iter()
            .all(|&x| x == 0.0)
    }
}
