// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Spoken bench clip for the Whisper benchmark: Windows speech synthesis, 16 kHz mono.

use windows::Media::SpeechSynthesis::SpeechSynthesizer;
use windows::Storage::Streams::DataReader;
use windows::core::HSTRING;

pub const BENCH_TEXT: &str = "Please send the quarterly report to the finance team before Friday. \
The review meeting moves to room four at ten in the morning.";
pub const SAMPLE_RATE: u32 = 16_000;

pub fn clip_len() -> usize {
    (br_contracts::whisper_models::BENCH_CLIP_S * f64::from(SAMPLE_RATE)) as usize
}

pub fn bench_clip() -> (Vec<f32>, Option<&'static str>) {
    match synthesize(BENCH_TEXT) {
        Some(pcm) => (fit_clip(pcm), Some(BENCH_TEXT)),
        None => (vec![0.0; clip_len()], None),
    }
}

pub fn fit_clip(mut pcm: Vec<f32>) -> Vec<f32> {
    if pcm.len() < clip_len() {
        pcm.resize(clip_len(), 0.0);
    }
    pcm
}

fn synthesize(text: &str) -> Option<Vec<f32>> {
    crate::models::ocr::windows_ocr::init_winrt_for_worker();
    let synth = SpeechSynthesizer::new().ok()?;
    let voice = SpeechSynthesizer::AllVoices()
        .ok()?
        .into_iter()
        .find(|v| {
            v.Language()
                .is_ok_and(|l| l.to_string_lossy().to_ascii_lowercase().starts_with("en"))
        })?;
    synth.SetVoice(&voice).ok()?;
    let stream = synth
        .SynthesizeTextToStreamAsync(&HSTRING::from(text))
        .ok()?
        .join()
        .ok()?;
    let size = u32::try_from(stream.Size().ok()?).ok()?;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let loaded = reader.LoadAsync(size).ok()?.join().ok()?;
    let mut buf = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut buf).ok()?;
    wav_to_16k_mono(&buf)
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub fn wav_to_16k_mono(b: &[u8]) -> Option<Vec<f32>> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let mut i = 12;
    let (mut format, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = le32(&b[i + 4..i + 8]) as usize;
        let body = &b[i + 8..(i + 8 + len).min(b.len())];
        if id == b"fmt " && body.len() >= 16 {
            format = le16(&body[0..2]);
            channels = le16(&body[2..4]);
            rate = le32(&body[4..8]);
            bits = le16(&body[14..16]);
        } else if id == b"data" {
            if !(format == 1 || format == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                return None;
            }
            let ch = usize::from(channels);
            let mono: Vec<f32> = body
                .chunks_exact(2 * ch)
                .map(|frame| {
                    let sum: i32 = frame
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|s| i32::from(i16::from_le_bytes(*s)))
                        .sum();
                    sum as f32 / (ch as f32 * 32768.0)
                })
                .collect();
            return Some(resample(&mono, rate, SAMPLE_RATE));
        }
        i += 8 + len + (len & 1);
    }
    None
}

pub fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || x.is_empty() {
        return x.to_vec();
    }
    let n = (x.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    (0..n)
        .map(|k| {
            let pos = k as f64 * step;
            let i = pos as usize;
            let f = (pos - i as f64) as f32;
            let a = x[i.min(x.len() - 1)];
            let b = x[(i + 1).min(x.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}
