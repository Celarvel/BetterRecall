// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The built-in speech clip helpers.

use br_worker::audio::test_clip::{clip_len, fit_clip, resample, wav_to_16k_mono};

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
    let _why = br_testwhy::why!("documented: O2d (94a6e18) Whisper test clip loader mixes stereo WAV to mono, resamples to 16 kHz, rejects non-WAV, and pads to clip_len");
    let stereo = wav(32_000, 2, &[16_384, 16_384, -16_384, -16_384, 0, 0, 0, 0]);
    let pcm = wav_to_16k_mono(&stereo).expect("wav");
    assert_eq!(2, pcm.len());
    assert!((pcm[0] - 0.5).abs() < 1e-3, "{pcm:?}");
    assert!(wav_to_16k_mono(b"not a wav").is_none());
    assert_eq!(4, resample(&[0.0, 1.0], 8_000, 16_000).len());
    assert_eq!(clip_len(), fit_clip(vec![0.5; 10]).len());
    assert_eq!(clip_len() + 5, fit_clip(vec![0.5; clip_len() + 5]).len());
}
