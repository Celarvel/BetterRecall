// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ported replay tests: PacketRingTests, Fmp4WriterTests, ReplayLayoutTests, ReplaySamplerTests,
//! CanvasBlitTests, CursorPainterTests, and replay cases from Sweep2F, Sweep3J, Sweep4P, Sweep4U,
//! Sweep5U, and ReliabilitySweep2.

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_agent::capture::{AdapterInfo, GpuDevices, KeyframePipeline, OutputInfo};
use br_agent::host::{AgentHost, AgentOptions};
use br_agent::native::Rect;
use br_agent::replay::{
    AnnexB, Av1, CanvasBlit, CanvasLayout, CursorDrawParams, CursorPainter, CursorShape, CursorState,
    DirtyMapper, EncoderCandidate, EncoderPlan, EncoderWatchdog, Fmp4Writer, FramePacer, MonitorPlacement, MuxTrack,
    Nv12Mut, Nv12Ref, PacketRing, ReplayBlobCipher, ReplayBlobWriter, ReplayEngine, ReplayMux,
    ReplayEngineConfig, ReplayLibrary,
    ReplayRate, ReplaySampler, ReplayScaling, Sample, TrackKind, VideoCodec, VideoStream,
    PacketSource, dirty_to_dest, still_in_replay, stream_for,
};
use br_contracts::{CoreHostOptions, DataPaths, PurgeNotice, Settings};
use br_core::{AgentControl, AgentError, CancelSource, CancelToken, CoreHost, ExportJournal};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};

use common::{TempDir, until};

const SEC: i64 = 10_000_000;

fn packet(len: usize, fill: u8) -> Vec<u8> {
    vec![fill; len]
}

#[test]
fn hiding_the_cursor_changes_the_picture() {
    let _why = br_testwhy::why!("A-12 (403393c): hiding the cursor did not submit a new GPU replay frame; CursorState::changes_picture must treat visible/hidden toggles as picture changes");
    let shown = CursorState { visible: true, x: 10, y: 10, handle: 1 };
    let hidden = CursorState { visible: false, ..shown };
    assert!(CursorState::changes_picture(shown, hidden));
    assert!(CursorState::changes_picture(hidden, shown));
    assert!(!CursorState::changes_picture(shown, shown));
    assert!(!CursorState::changes_picture(CursorState::HIDDEN, hidden));
}

#[test]
fn cut_starts_at_last_keyframe_at_or_before_request() {
    let _why = br_testwhy::why!("documented: PacketRing snapshot starts on the last closed-GOP keyframe at or before the requested timestamp for clean cuts (agents.md 3.2, 6)");
    let ring = PacketRing::new(1 << 20, Duration::from_secs(60), false).unwrap();
    for i in 0..16i64 {
        ring.write(&packet(100, i as u8), i * SEC / 4, i % 4 == 0, 0);
    }
    let snap = ring.snapshot(2 * SEC + SEC / 2);
    assert_eq!(2 * SEC, snap.packets()[0].pts);
    assert!(snap.packets()[0].key);
    assert_eq!(8, snap.packets().len());
    assert_eq!(8u8, snap.data(snap.packets()[0])[0]);
    assert_eq!(15u8, snap.data(*snap.packets().last().unwrap())[0]);

    let snap2 = ring.snapshot(-5 * SEC);
    assert_eq!(0, snap2.packets()[0].pts);

    let snap3 = ring.snapshot(SEC);
    assert_eq!(SEC, snap3.packets()[0].pts);
}

#[test]
fn time_eviction_keeps_whole_gops() {
    let _why = br_testwhy::why!("documented: PacketRing time eviction drops whole GOPs so the oldest retained packet is always a keyframe (agents.md 3.2)");
    let ring = PacketRing::new(1 << 20, Duration::from_secs(2), false).unwrap();
    for i in 0..40i64 {
        ring.write(&packet(50, 1), i * SEC / 4, i % 4 == 0, 0);
    }
    assert_eq!(Some(7 * SEC), ring.oldest_pts());
    let snap = ring.snapshot(0);
    assert!(snap.packets()[0].key);
}

#[test]
fn wraps_and_evicts_by_space_without_corruption() {
    let _why = br_testwhy::why!("documented: PacketRing ring buffer wraps and evicts by byte capacity without corrupting packet payloads or exceeding capacity (agents.md 3.2)");
    let ring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    let mut seed: u64 = 3;
    let mut next_len = || -> usize {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        1000 + ((seed >> 33) as usize % 8000)
    };
    let mut pts = 0i64;
    for i in 0..2000i32 {
        let len = next_len();
        let mut p = vec![0u8; len];
        p[..4].copy_from_slice(&i.to_le_bytes());
        *p.last_mut().unwrap() = i as u8;
        assert!(ring.write(&p, pts, i % 15 == 0, 0));
        pts += SEC / 15;
    }
    assert!(ring.live_bytes() <= ring.capacity());
    let snap = ring.snapshot(0);
    let mut prev = -1i32;
    for &p in snap.packets() {
        let d = snap.data(p);
        let idx = i32::from_le_bytes([d[0], d[1], d[2], d[3]]);
        assert!(idx > prev);
        assert_eq!(idx as u8, *d.last().unwrap());
        prev = idx;
    }
    assert_eq!(1999, prev);
    assert!(ring.committed_bytes() <= ring.capacity());
}

#[test]
fn clear_zeroes_and_forgets() {
    let _why = br_testwhy::why!("PRIVACY: PacketRing::clear must zero all committed replay video memory in RAM on panic or purge (agents.md 3.2)");
    let ring = PacketRing::new(1 << 20, Duration::from_secs(10), false).unwrap();
    ring.write(&packet(500, 0xAB), 0, true, 0);
    assert!(!ring.committed_bytes_all_zero_for_test());
    ring.clear();
    assert_eq!(0, ring.count());
    assert!(ring.committed_bytes_all_zero_for_test());
    let snap = ring.snapshot(0);
    assert!(snap.packets().is_empty());
}

#[test]
fn commits_on_demand() {
    let _why = br_testwhy::why!("documented: PacketRing commits VirtualAlloc memory in 1 MiB chunks on demand rather than committing full capacity upfront (agents.md 3.2)");
    let ring = PacketRing::new(64 << 20, Duration::from_secs(120), false).unwrap();
    for i in 0..10i64 {
        ring.write(&packet(1000, 1), i * SEC, true, 0);
    }
    assert!(
        ring.committed_bytes() <= (1 << 20),
        "committed {}",
        ring.committed_bytes()
    );
}

#[test]
fn rejects_oversized_packet() {
    let _why = br_testwhy::why!("documented: PacketRing::write rejects any single packet exceeding ring capacity without panicking or corrupting buffer state (agents.md 3.2)");
    let ring = PacketRing::new(1 << 20, Duration::from_secs(10), false).unwrap();
    assert!(!ring.write(&vec![0u8; (1 << 20) + 1], 0, true, 0));
}

struct Mp4Box {
    ty: String,
    offset: usize,
    size: usize,
    children: Vec<Mp4Box>,
}

impl Mp4Box {
    fn parse(data: &[u8], start: usize, end: usize) -> Vec<Self> {
        const CONTAINERS: &[&str] = &[
            "moov", "trak", "mdia", "minf", "stbl", "dinf", "mvex", "moof", "traf",
        ];
        let mut list = Vec::new();
        let mut pos = start;
        while pos + 8 <= end {
            let size = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                as usize;
            let ty = std::str::from_utf8(&data[pos + 4..pos + 8])
                .unwrap()
                .to_string();
            assert!(size >= 8 && pos + size <= end, "Bad box {ty} at {pos} size {size}");
            let children = if CONTAINERS.contains(&ty.as_str()) {
                Self::parse(data, pos + 8, pos + size)
            } else {
                Vec::new()
            };
            list.push(Self {
                ty,
                offset: pos,
                size,
                children,
            });
            pos += size;
        }
        assert_eq!(pos, end, "Trailing bytes at {pos}");
        list
    }

    fn child(&self, ty: &str) -> &Self {
        let matches: Vec<&Self> = self.children.iter().filter(|c| c.ty == ty).collect();
        assert_eq!(1, matches.len(), "expected single child {ty}");
        matches[0]
    }
}

fn av1_seq_header_obu() -> Vec<u8> {
    let mut bits = Vec::new();
    let mut w = |v: i64, n: usize| {
        for i in (0..n).rev() {
            bits.push(((v >> i) & 1) as u8);
        }
    };
    w(0, 3);
    w(0, 1);
    w(0, 1);
    w(0, 1);
    w(0, 1);
    w(0, 5);
    w(0, 12);
    w(8, 5);
    w(0, 1);
    w(15, 4);
    w(15, 4);
    w(1279, 16);
    w(719, 16);
    w(0, 1);
    w(0, 1);
    w(1, 1);
    w(1, 1);
    w(0, 1);
    w(0, 1);
    w(0, 1);
    w(0, 1);
    w(1, 1);
    w(0, 1);
    w(0, 1);
    w(1, 1);
    w(1, 1);
    w(6, 3);
    w(0, 1);
    w(1, 1);
    w(1, 1);
    w(0, 1);
    w(0, 1);
    w(0, 1);
    w(0, 1);
    w(0, 2);
    w(0, 1);
    w(1, 1);
    while bits.len() % 8 != 0 {
        bits.push(0);
    }
    let mut payload = vec![0u8; bits.len() / 8];
    for (i, &b) in bits.iter().enumerate() {
        if b == 1 {
            payload[i / 8] |= 0x80 >> (i % 8);
        }
    }
    let mut obu = vec![(1 << 3) | 0x02, payload.len() as u8];
    obu.extend_from_slice(&payload);
    obu
}

const TEMPORAL_DELIMITER: [u8; 2] = [(2 << 3) | 0x02, 0];

fn make_av1_frame(seq: &[u8], key: bool, index: u8) -> Vec<u8> {
    let mut frame = TEMPORAL_DELIMITER.to_vec();
    if key {
        frame.extend_from_slice(seq);
    }
    frame.extend_from_slice(&[(6 << 3) | 0x02, 4, 1, 2, 3, index]);
    frame
}

#[test]
fn av1c_record_from_sequence_header() {
    let _why = br_testwhy::why!("documented: AV1 sequence header OBU parsing and av1C MP4 configuration record format for replay fMP4 muxing (agents.md 3.2)");
    let seq = av1_seq_header_obu();
    let info = Av1::parse_sequence_header(&seq).unwrap();
    assert_eq!(0, info.profile);
    assert_eq!(8, info.level);
    assert_eq!(1280, info.max_width);
    assert_eq!(720, info.max_height);
    assert_eq!(1, info.sub_x);
    assert_eq!(1, info.sub_y);
    let c = Av1::build_av1c(&seq).unwrap();
    assert_eq!(0x81, c[0]);
    assert_eq!(8, c[1]);
    assert_eq!(seq.as_slice(), &c[4..]);
}

#[test]
fn writes_parseable_fragmented_mp4_with_video_and_audio() {
    let _why = br_testwhy::why!("documented: Fmp4Writer muxes AV1 video and AAC audio packets into ISO-BMFF fMP4 (ftyp/moov/moof/mdat) with accurate trun offsets and mvhd duration (agents.md 3.2)");
    let seq = av1_seq_header_obu();
    let vring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    for i in 0..30i64 {
        let key = i % 10 == 0;
        vring.write(&make_av1_frame(&seq, key, i as u8), 1000 * SEC + i * SEC / 10, key, 0);
    }
    let aring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    for i in 0..(3 * 48_000 / 1024) as i64 {
        aring.write(
            &[0x21, 0x10, i as u8],
            1000 * SEC + i * 1024 * SEC / 48_000,
            true,
            0,
        );
    }
    let vs = vring.snapshot(0);
    let aus = aring.snapshot(0);
    let tracks = vec![
        MuxTrack {
            kind: TrackKind::Video,
            codec: "av01".to_string(),
            video_codec: Some(VideoCodec::Av1),
            width: 1280,
            height: 720,
            sample_rate: 0,
            channels: 0,
            config: Av1::build_av1c(&seq).unwrap(),
            default_duration_100ns: SEC / 10,
            samples: &vs,
            formats: None,
            fps: 0,
        },
        MuxTrack {
            kind: TrackKind::Audio,
            codec: "mp4a".to_string(),
            video_codec: None,
            width: 0,
            height: 0,
            sample_rate: 48_000,
            channels: 2,
            config: vec![0x11, 0x90],
            default_duration_100ns: 1024 * SEC / 48_000,
            samples: &aus,
            formats: None,
            fps: 0,
        },
    ];
    let mut data = Vec::new();
    let duration_ms = Fmp4Writer::write(&mut data, &tracks).unwrap();
    let boxes = Mp4Box::parse(&data, 0, data.len());

    assert_eq!("ftyp", boxes[0].ty);
    assert_eq!("moov", boxes[1].ty);
    let moov = &boxes[1];
    let traks: Vec<&Mp4Box> = moov.children.iter().filter(|b| b.ty == "trak").collect();
    assert_eq!(2, traks.len());
    assert_eq!(
        2,
        moov.child("mvex")
            .children
            .iter()
            .filter(|b| b.ty == "trex")
            .count()
    );
    let stsd = traks[0].child("mdia").child("minf").child("stbl").child("stsd");
    assert!(
        String::from_utf8_lossy(&data[stsd.offset..stsd.offset + stsd.size]).contains("av1C")
    );
    let audio_stsd = traks[1].child("mdia").child("minf").child("stbl").child("stsd");
    assert!(
        String::from_utf8_lossy(&data[audio_stsd.offset..audio_stsd.offset + audio_stsd.size])
            .contains("esds")
    );

    let moof_indices: Vec<usize> = boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| b.ty == "moof")
        .map(|(i, _)| i)
        .collect();
    let mdat_count = boxes.iter().filter(|b| b.ty == "mdat").count();
    assert_eq!(moof_indices.len(), mdat_count);
    assert!(moof_indices.len() >= 5);

    let mut video_samples = 0u32;
    for idx in moof_indices {
        let moof = &boxes[idx];
        let next = &boxes[idx + 1];
        assert_eq!("mdat", next.ty);
        let traf = moof.child("traf");
        let trun = traf.child("trun");
        let count = u32::from_be_bytes(
            data[trun.offset + 12..trun.offset + 16].try_into().unwrap(),
        );
        let data_offset = u32::from_be_bytes(
            data[trun.offset + 16..trun.offset + 20].try_into().unwrap(),
        ) as usize;
        assert_eq!(moof.size + 8, data_offset);
        let mut sum = 0usize;
        for i in 0..count as usize {
            let off = trun.offset + 20 + i * 12 + 4;
            sum += u32::from_be_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        }
        assert_eq!(next.size - 8, sum);
        let tfhd = traf.child("tfhd");
        let track_id = u32::from_be_bytes(
            data[tfhd.offset + 12..tfhd.offset + 16].try_into().unwrap(),
        );
        if track_id == 1 {
            video_samples += count;
            let flags = u32::from_be_bytes(
                data[trun.offset + 28..trun.offset + 32].try_into().unwrap(),
            );
            assert_eq!(0x0200_0000u32, flags);
            assert_ne!(2, (data[next.offset + 8] >> 3) & 0x0F);
        }
    }
    assert_eq!(30, video_samples);
    assert!((2900..=3100).contains(&duration_ms));
    assert_eq!(
        duration_ms,
        ReplayLibrary::read_mvhd_duration_ms(&mut Cursor::new(&data))
    );
}

#[test]
fn quiet_parts_of_a_replay_hold_silent_sound() {
    let _why = br_testwhy::why!("hand check 0.7.0, 2026-12-26: sound that started 105 s into a replay left the first 105 s without audio samples and players broke the picture there; the writer fills quiet parts with silent samples");
    let seq = av1_seq_header_obu();
    let vring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    for i in 0..100i64 {
        let key = i % 10 == 0;
        vring.write(&make_av1_frame(&seq, key, i as u8), 1000 * SEC + i * SEC / 10, key, 0);
    }
    let aring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    for from in [3 * SEC, 6 * SEC] {
        for i in 0..47i64 {
            aring.write(&[0x21, 0x10, i as u8], 1000 * SEC + from + i * 1024 * SEC / 48_000, true, 0);
        }
    }
    let vs = vring.snapshot(0);
    let aus = aring.snapshot(0);
    let tracks = vec![
        MuxTrack {
            kind: TrackKind::Video,
            codec: "av01".to_string(),
            video_codec: Some(VideoCodec::Av1),
            width: 1280,
            height: 720,
            sample_rate: 0,
            channels: 0,
            config: Av1::build_av1c(&seq).unwrap(),
            default_duration_100ns: SEC / 10,
            samples: &vs,
            formats: None,
            fps: 0,
        },
        MuxTrack {
            kind: TrackKind::Audio,
            codec: "mp4a".to_string(),
            video_codec: None,
            width: 0,
            height: 0,
            sample_rate: 48_000,
            channels: 2,
            config: vec![0x11, 0x90],
            default_duration_100ns: 1024 * SEC / 48_000,
            samples: &aus,
            formats: None,
            fps: 0,
        },
    ];
    let mut data = Vec::new();
    Fmp4Writer::write(&mut data, &tracks).unwrap();
    let u32_at = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
    let (mut next, mut real, mut silent, mut at) = (0u64, 0, 0, 0usize);
    while at < data.len() {
        let moof = at;
        let size = u32_at(at) as usize;
        at += size;
        if &data[moof + 4..moof + 8] != b"moof" {
            continue;
        }
        let find = |ty: &[u8; 4]| moof + data[moof..moof + size].windows(4).position(|w| w == ty).unwrap() + 4;
        if u32_at(find(b"tfhd") + 4) != 2 {
            continue;
        }
        let tfdt = find(b"tfdt") + 4;
        assert_eq!(next, u64::from_be_bytes(data[tfdt..tfdt + 8].try_into().unwrap()), "no hole between fragments");
        let trun = find(b"trun") + 4;
        let mut sample = moof + u32_at(trun + 4) as usize;
        for k in 0..u32_at(trun) as usize {
            let (duration, length) = (u32_at(trun + 8 + 12 * k), u32_at(trun + 12 + 12 * k) as usize);
            assert!((512..=1536).contains(&duration), "one sample lasts {duration}");
            if length == 3 {
                assert_eq!([0x21, 0x10], data[sample..sample + 2]);
                real += 1;
            } else {
                assert_eq!([0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80], data[sample..sample + length]);
                silent += 1;
            }
            sample += length;
            next += u64::from(duration);
        }
    }
    assert_eq!(94, real);
    assert!(silent > 300, "{silent}");
    assert!(next.abs_diff(10 * 48_000) <= 1024, "the sound lasts as long as the picture: {next}");
}

#[test]
fn annex_b_to_length_prefixed_and_avcc() {
    let _why = br_testwhy::why!("documented: H.264 Annex-B start-code NALUs convert to 4-byte length-prefixed MP4 samples and avcC record for MF replay muxing (agents.md 3.2)");
    let sps: &[u8] = &[0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
    let pps: &[u8] = &[0x68, 0xEB, 0xE3];
    let idr: &[u8] = &[0x65, 0x88, 0x84, 0x00];
    let mut au = vec![0, 0, 0, 1, 0x09, 0xF0];
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(sps);
    au.extend_from_slice(&[0, 0, 1]);
    au.extend_from_slice(pps);
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(idr);

    let mut dst = vec![0u8; au.len() * 2];
    let n = AnnexB::to_length_prefixed(&au, &mut dst, VideoCodec::H264);
    assert_eq!(4 + sps.len() + 4 + pps.len() + 4 + idr.len(), n);
    assert_eq!(
        sps.len() as i32,
        i32::from_be_bytes([dst[0], dst[1], dst[2], dst[3]])
    );
    let avcc = AnnexB::build_avcc(&au).unwrap();
    assert_eq!(1, avcc[0]);
    assert_eq!(0x64, avcc[1]);
    assert_eq!(0xFF, avcc[4]);
    assert_eq!(0xE1, avcc[5]);
}

#[test]
fn replay_scaling_fit_options() {
    let _why = br_testwhy::why!("documented: replay.resolution and replay.scalePercent produce even dimensions, never upscale, and stay within encoder max bounds (agents.md 3.2)");
    let (max_w, max_h) = (7680, 4320);
    assert_eq!((2560, 1440), ReplayScaling::fit(2560, 1440, Some("native"), 100, max_w, max_h));
    assert_eq!((2560, 1440), ReplayScaling::fit(2560, 1440, Some("2160p"), 100, max_w, max_h));
    assert_eq!((2560, 1440), ReplayScaling::fit(2560, 1440, Some("1440p"), 100, max_w, max_h));
    assert_eq!((1920, 1080), ReplayScaling::fit(2560, 1440, Some("1080p"), 100, max_w, max_h));
    assert_eq!((1600, 900), ReplayScaling::fit(2560, 1440, Some("900p"), 100, max_w, max_h));
    assert_eq!((1280, 720), ReplayScaling::fit(2560, 1440, Some("720p"), 100, max_w, max_h));
    assert_eq!((960, 540), ReplayScaling::fit(2560, 1440, Some("540p"), 100, max_w, max_h));
    assert_eq!((1280, 720), ReplayScaling::fit(2560, 1440, Some("scale"), 50, max_w, max_h));
    assert_eq!((640, 360), ReplayScaling::fit(2560, 1440, Some("scale"), 10, max_w, max_h));

    assert_eq!((900, 720), ReplayScaling::fit(1280, 1024, Some("720p"), 100, max_w, max_h));
    assert_eq!((1920, 1080), ReplayScaling::fit(1921, 1081, Some("native"), 100, max_w, max_h));
    assert_eq!((7680, 1920), ReplayScaling::fit(8000, 2000, Some("native"), 100, max_w, max_h));

    let (w, h) = ReplayScaling::fit(1921, 1081, Some("native"), 100, max_w, max_h);
    assert!(w % 2 == 0 && h % 2 == 0);
}

#[test]
fn canvas_layout_computations() {
    let _why = br_testwhy::why!("documented: composited replay CanvasLayout computes multi-monitor bounding boxes, negative origins, scaling, and even dimensions (agents.md 3.2)");
    let m = |index, left, top, width, height| MonitorPlacement {
        index,
        left,
        top,
        width,
        height,
    };

    let layout_a =
        CanvasLayout::compute(&[m(0, -1280, 0, 1280, 1024), m(1, 0, 0, 1920, 1080)], Some("native"), 100, 7680, 4320)
            .unwrap();
    assert_eq!(3200, layout_a.width);
    assert_eq!(1080, layout_a.height);
    assert_eq!(-1280, layout_a.origin_left);
    assert_eq!(0, layout_a.origin_top);
    assert_eq!(Rect::new(0, 0, 1280, 1024), layout_a.for_monitor(0).unwrap().rect);
    assert_eq!(Rect::new(1280, 0, 3200, 1080), layout_a.for_monitor(1).unwrap().rect);

    let layout_b =
        CanvasLayout::compute(&[m(0, 0, 0, 1920, 1080), m(1, 1920, -200, 1280, 1024)], Some("native"), 100, 7680, 4320)
            .unwrap();
    assert_eq!(3200, layout_b.width);
    assert_eq!(1280, layout_b.height);
    assert_eq!(0, layout_b.origin_left);
    assert_eq!(-200, layout_b.origin_top);
    assert_eq!(Rect::new(0, 200, 1920, 1280), layout_b.for_monitor(0).unwrap().rect);
    assert_eq!(Rect::new(1920, 0, 3200, 1024), layout_b.for_monitor(1).unwrap().rect);

    let layout_c = CanvasLayout::compute(
        &[
            m(0, 0, 0, 3840, 2160),
            m(1, 3840, 0, 3840, 2160),
            m(2, 7680, 0, 3840, 2160),
        ],
        Some("native"),
        100,
        7680,
        4320,
    )
    .unwrap();
    assert_eq!(7680, layout_c.width);
    assert_eq!(1440, layout_c.height);
    assert_eq!(Rect::new(0, 0, 2560, 1440), layout_c.for_monitor(0).unwrap().rect);
    assert_eq!(Rect::new(2560, 0, 5120, 1440), layout_c.for_monitor(1).unwrap().rect);
    assert_eq!(Rect::new(5120, 0, 7680, 1440), layout_c.for_monitor(2).unwrap().rect);

    let layout_d =
        CanvasLayout::compute(&[m(0, -1280, 0, 1280, 1024), m(1, 0, 0, 1920, 1080)], Some("1080p"), 100, 7680, 4320)
            .unwrap();
    assert_eq!(1080, layout_d.height);
    assert_eq!(3200, layout_d.width);

    let layout_e =
        CanvasLayout::compute(&[m(0, 100, 50, 2560, 1440)], Some("720p"), 100, 7680, 4320)
            .unwrap();
    assert_eq!(1280, layout_e.width);
    assert_eq!(720, layout_e.height);
    assert_eq!(Rect::new(0, 0, 1280, 720), layout_e.for_monitor(0).unwrap().rect);

    let layout_scale =
        CanvasLayout::compute(&[m(0, 0, 0, 2560, 1440)], Some("scale"), 75, 7680, 4320).unwrap();
    assert_eq!(1920, layout_scale.width);
    assert_eq!(1080, layout_scale.height);

    let layout_pair = CanvasLayout::compute(
        &[m(0, 0, 0, 1920, 1080), m(1, 1920, 0, 1280, 1024)],
        Some("720p"),
        100,
        7680,
        4320,
    )
    .unwrap();
    assert_eq!(2132, layout_pair.width);
    assert_eq!(720, layout_pair.height);

    assert!(layout_e.for_monitor(999).is_none());
    assert!(CanvasLayout::compute(&[], Some("native"), 100, 1920, 1080).is_err());
}

#[test]
fn dirty_mapper_empty_and_scaling() {
    let _why = br_testwhy::why!("documented: DirtyMapper maps desktop dirty rects to even NV12-aligned canvas rects clamped to destination bounds (agents.md 3.2)");
    assert!(DirtyMapper::is_empty(dirty_to_dest(Rect::new(0, 0, 0, 0), 1920, 1080, 960, 540, 2)));
    assert!(DirtyMapper::is_empty(dirty_to_dest(Rect::new(10, 10, 5, 5), 1920, 1080, 960, 540, 2)));

    let full = dirty_to_dest(Rect::new(0, 0, 1920, 1080), 1920, 1080, 960, 540, 2);
    assert_eq!(Rect::new(0, 0, 960, 540), full);

    let mapped = dirty_to_dest(Rect::new(100, 100, 110, 110), 1920, 1080, 960, 540, 2);
    assert_eq!(Rect::new(48, 48, 58, 58), mapped);
    assert_eq!(0, mapped.left % 2);
    assert_eq!(0, mapped.top % 2);
    assert_eq!(0, mapped.right % 2);
    assert_eq!(0, mapped.bottom % 2);
    assert!((0..=960).contains(&mapped.left));
    assert!((0..=960).contains(&mapped.right));
    assert!((0..=540).contains(&mapped.top));
    assert!((0..=540).contains(&mapped.bottom));

    let r = Rect::new(10, 20, 30, 40);
    let empty = Rect::default();
    assert_eq!(r, DirtyMapper::union(r, empty));
    assert_eq!(r, DirtyMapper::union(empty, r));
}

#[test]
fn frame_pacer_pacing_without_drift() {
    let _why = br_testwhy::why!("documented: replay FramePacer generates monotonic PTS ticks at configured replay.fps without cumulative clock drift (agents.md 3.2)");
    for fps in [24, 25, 144, 240] {
        let freq = 10_000_000i64;
        let mut pacer = FramePacer::new(fps, freq);
        let mut pts_list = Vec::new();
        let start = 1_000_000i64;
        let end = start + freq;
        let mut now = start;
        while now <= end {
            if let Some(pts) = pacer.try_tick(now) {
                pts_list.push(pts);
            }
            now += 50;
        }
        assert_eq!((fps + 1) as usize, pts_list.len());
        let expected_step = freq as f64 / fps as f64;
        for w in pts_list.windows(2) {
            assert!(w[1] > w[0]);
            let diff = w[1] - w[0];
            assert!(
                diff >= (expected_step - 1.0).floor() as i64
                    && diff <= (expected_step + 1.0).ceil() as i64
            );
        }
        assert_eq!(10_000_000, pts_list[fps as usize] - pts_list[0]);
    }
}

#[test]
fn frame_pacer_late_resets_and_skips_without_bunching() {
    let _why = br_testwhy::why!("documented: after a stall or pause, FramePacer resets its phase and skips missed intervals without emitting bunched frames (agents.md 3.2)");
    let freq = 10_000_000i64;
    let mut pacer = FramePacer::new(25, freq);
    let mut now = 1_000_000i64;
    let mut pts_list = Vec::new();
    for _ in 0..50_000 {
        if let Some(pts) = pacer.try_tick(now) {
            pts_list.push(pts);
        }
        now += 50;
    }
    assert!(pts_list.len() >= 2);
    let last_pts = *pts_list.last().unwrap();

    now += 2 * freq;
    let late_pts = pacer.try_tick(now).expect("expected late tick");
    assert!(late_pts > last_pts);

    let period = freq / 25;
    let mut t = 1;
    while t < period {
        assert!(pacer.try_tick(now + t).is_none());
        t += 50;
    }
    assert!(pacer.try_tick(now + period).is_some());
}

#[test]
fn fmp4_writer_video_timescale_for() {
    let _why = br_testwhy::why!("documented: fMP4 video timescale selects 90000 for standard rates and 990000 for 165 Hz so sample durations stay exact integers (agents.md 3.2)");
    assert_eq!(90_000, Fmp4Writer::video_timescale_for(30));
    assert_eq!(90_000, Fmp4Writer::video_timescale_for(24));
    assert_eq!(90_000, Fmp4Writer::video_timescale_for(144));
    assert_eq!(90_000, Fmp4Writer::video_timescale_for(240));
    assert_eq!(990_000, Fmp4Writer::video_timescale_for(165));
    assert_eq!(90_000, Fmp4Writer::video_timescale_for(0));
}

#[test]
fn replay_rate_normalize_and_effective() {
    let _why = br_testwhy::why!("documented: ReplayRate normalizes 59/143 Hz to 60/144 Hz and caps replay.fps at the monitor's max refresh rate (agents.md 3.2)");
    assert_eq!(60, ReplayRate::normalize_refresh(59));
    assert_eq!(144, ReplayRate::normalize_refresh(143));
    assert_eq!(60, ReplayRate::normalize_refresh(60));
    assert_eq!(60, ReplayRate::normalize_refresh(0));

    assert_eq!(60, ReplayRate::effective(144, 60));
    assert_eq!(60, ReplayRate::effective(60, 144));
    assert_eq!(30, ReplayRate::effective(7, 60));
    assert_eq!(240, ReplayRate::effective(240, 240));
}

#[test]
fn video_stream_continuity_and_multi_format_fmp4() {
    let _why = br_testwhy::why!("documented: mid-recording resolution change drops pre-keyframe packets and muxes multi-stsd fMP4 fragments with tfhd sample description indices (agents.md 3.2)");
    let seq = av1_seq_header_obu();
    let stream = VideoStream::new("cam", 16 << 20, Duration::from_secs(60), false).unwrap();

    let s1 = stream.begin_session(VideoCodec::Av1, 1280, 720, 30);
    assert_eq!(1, s1);

    stream.on_packet(s1, &make_av1_frame(&seq, false, 0), 1000 * SEC, false);
    assert_eq!(1, stream.dropped_before_key());

    let mut pts = 1000 * SEC;
    for i in 0..60u8 {
        let key = i % 30 == 0;
        pts += SEC / 30;
        stream.on_packet(s1, &make_av1_frame(&seq, key, i), pts, key);
    }

    let s2 = stream.begin_session(VideoCodec::Av1, 1920, 1080, 30);
    assert_eq!(2, s2);

    pts += SEC / 30;
    stream.on_packet(s1, &make_av1_frame(&seq, false, 60), pts, false);

    pts += SEC / 30;
    stream.on_packet(s2, &make_av1_frame(&seq, false, 61), pts, false);
    assert_eq!(2, stream.dropped_before_key());

    for i in 0..60u8 {
        let key = i % 30 == 0;
        pts += SEC / 30;
        stream.on_packet(s2, &make_av1_frame(&seq, key, 62 + i), pts, key);
    }

    let formats = stream.formats();
    assert_eq!(2, formats.len());
    assert!(formats.contains_key(&1));
    assert!(formats.contains_key(&2));

    let snap = stream.ring().snapshot(i64::MIN);
    let track = stream.to_mux_track(&snap).unwrap();

    let mut data = Vec::new();
    Fmp4Writer::write(&mut data, &[track]).unwrap();
    let boxes = Mp4Box::parse(&data, 0, data.len());

    let moov = boxes.iter().find(|b| b.ty == "moov").unwrap();
    let trak = moov.child("trak");
    let stsd = trak.child("mdia").child("minf").child("stbl").child("stsd");
    let entry_count = u32::from_be_bytes(
        data[stsd.offset + 12..stsd.offset + 16].try_into().unwrap(),
    );
    assert_eq!(2, entry_count);

    let moofs: Vec<&Mp4Box> = boxes.iter().filter(|b| b.ty == "moof").collect();
    assert!(!moofs.is_empty());

    let mut sample_desc_indices = Vec::new();
    for moof in &moofs {
        let tfhd = moof.child("traf").child("tfhd");
        let flags = u32::from_be_bytes(
            data[tfhd.offset + 8..tfhd.offset + 12].try_into().unwrap(),
        ) & 0x00FF_FFFF;
        assert_ne!(0, flags & 2, "tfhd must have flags & 2 set");
        let idx = u32::from_be_bytes(
            data[tfhd.offset + 16..tfhd.offset + 20].try_into().unwrap(),
        );
        sample_desc_indices.push(idx);
    }

    let first_two = sample_desc_indices.iter().position(|&x| x == 2).unwrap();
    assert!(first_two > 0);
    for &idx in &sample_desc_indices[..first_two] {
        assert_eq!(1, idx);
    }
    for &idx in &sample_desc_indices[first_two..] {
        assert_eq!(2, idx);
    }
    let trun = moofs[first_two].child("traf").child("trun");
    let first_sample_flags = u32::from_be_bytes(
        data[trun.offset + 28..trun.offset + 32].try_into().unwrap(),
    );
    assert_eq!(0x0200_0000u32, first_sample_flags);
}

#[test]
fn packet_ring_preserves_format_and_reports_in_use() {
    let _why = br_testwhy::why!("documented: PacketRing preserves per-packet format IDs and reports formats in use for multi-format fMP4 muxing (agents.md 3.2)");
    let ring = PacketRing::new(1 << 20, Duration::from_secs(10), false).unwrap();
    ring.write(&[1, 2, 3], 1000, true, 7);
    let snap = ring.snapshot(0);
    assert_eq!(1, snap.packets().len());
    assert_eq!(7, snap.packets()[0].format);
    assert!(ring.formats_in_use().contains(&7));
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap()
}

fn make_sample(ts: DateTime<Utc>, mon: i32, mark: u8) -> Sample {
    Sample {
        ts,
        monitor: mon,
        app: "game.exe".to_string(),
        title: "Boss".to_string(),
        site: String::new(),
        width: 1280,
        height: 720,
        bytes: vec![mark, mark, mark],
        mime: "image/webp".to_string(),
        grabbed: None,
        masks_age_ms: None,
    }
}

#[test]
fn stale_mask_samples_are_not_exported_while_text_redaction_is_on() {
    let _why = br_testwhy::why!("PRIVACY / P3 (fcf4c4b): replay samples with stale redaction masks must be excluded when text redaction is enabled (agents.md 3.2)");
    let fresh = Sample {
        masks_age_ms: Some(3_000),
        ..make_sample(t0(), 0, 1)
    };
    let stale = Sample {
        masks_age_ms: Some(7_000),
        ..make_sample(t0(), 1, 2)
    };
    let read_now = Sample {
        masks_age_ms: Some(0),
        ..make_sample(t0(), 2, 3)
    };
    let no_text = make_sample(t0(), 3, 4);
    assert!(ReplaySampler::masks_fresh(&fresh, 5, true));
    assert!(!ReplaySampler::masks_fresh(&stale, 5, true));
    assert!(ReplaySampler::masks_fresh(&stale, 5, false));
    assert!(!ReplaySampler::masks_fresh(&no_text, 5, true));

    let all = vec![fresh, stale, read_now, no_text];
    let kept = ReplaySampler::drop_stale_masks(all.clone(), 5, true);
    assert_eq!(vec![0, 2], kept.iter().map(|s| s.monitor).collect::<Vec<_>>());
    assert_eq!(4, ReplaySampler::drop_stale_masks(all, 5, false).len());
}

#[test]
fn a_sample_without_a_mask_age_is_not_fresh_while_a_redaction_is_on() {
    let _why = br_testwhy::why!("B20-N5: samples taken while every redaction was off have no mask age and counted as fresh, so a replay saved after a redaction was turned on put them into the history; an unknown age is not fresh");
    let no_age = make_sample(t0(), 0, 1);
    assert!(ReplaySampler::masks_fresh(&no_age, 5, false));
    assert!(!ReplaySampler::masks_fresh(&no_age, 5, true));
    assert!(ReplaySampler::drop_stale_masks(vec![no_age], 5, true).is_empty());
}

#[test]
fn index_replay_frames_skips_samples_with_stale_masks() {
    let _why = br_testwhy::why!("PRIVACY / P3 (6042438): AgentHost::replay_index_samples must skip samples with stale redaction masks while text redaction is on (agents.md 3.2)");
    let now = t0() + ChronoDuration::seconds(60);
    let sampler = ReplaySampler::with_clock(Arc::new(move || now));
    let start = now - ChronoDuration::seconds(20);
    let at = |sec: i64| start + ChronoDuration::seconds(sec);
    sampler.add(Sample { masks_age_ms: Some(0), ..make_sample(at(1), 0, 1) }, 130);
    sampler.add(Sample { masks_age_ms: Some(9_000), ..make_sample(at(2), 1, 2) }, 130);
    sampler.add(Sample { masks_age_ms: Some(4_000), ..make_sample(at(3), 2, 3) }, 130);
    sampler.add(make_sample(at(4), 3, 4), 130);

    let mut s = Settings::default();
    s.ocr.enabled = true;
    s.privacy.redact_passwords = true;
    s.replay.sample_seconds = 5;
    let kept = AgentHost::replay_index_samples(&sampler, start, now, &s);
    assert_eq!(
        vec![0, 2],
        kept.iter().map(|x| x.monitor).collect::<Vec<_>>()
    );

    s.privacy.redact_passwords = false;
    s.privacy.redact_cards = false;
    s.privacy.redact_ids = false;
    s.privacy.redact_birth_dates = false;
    s.privacy.redact_emails = false;
    s.privacy.redact_phones = false;
    s.privacy.redact_names = false;
    s.privacy.redact_addresses = false;
    assert_eq!(4, AgentHost::replay_index_samples(&sampler, start, now, &s).len());
}

#[test]
fn due_per_monitor_with_jitter_slack() {
    let _why = br_testwhy::why!("documented: ReplaySampler tracks sample cadence independently per monitor with jitter slack (agents.md 3.2)");
    let now = Arc::new(Mutex::new(t0()));
    let n_cb = now.clone();
    let r = ReplaySampler::with_clock(Arc::new(move || *n_cb.lock().unwrap()));
    assert!(r.due(0, 5));
    let t = *now.lock().unwrap();
    r.add(make_sample(t, 0, 1), 60);
    assert!(!r.due(0, 5));
    assert!(r.due(1, 5));
    *now.lock().unwrap() += ChronoDuration::milliseconds(4700);
    assert!(r.due(0, 5));
}

#[test]
fn add_copies_bytes_and_clear_zeroes() {
    let _why = br_testwhy::why!("PRIVACY / b3b066b: ReplaySampler::clear must zero cached sample image bytes in RAM on panic or purge (agents.md 3.2)");
    let now = t0();
    let r = ReplaySampler::with_clock(Arc::new(move || now));
    let mut s = make_sample(now, 0, 7);
    s.bytes = vec![7, 7];
    r.add(s, 60);
    assert_eq!(7, r.take(now, now, 5)[0].bytes[0]);
    let cleared = r.clear_for_test();
    assert_eq!(1, cleared.len());
    let (buf, orig_len) = &cleared[0];
    assert_eq!(2, *orig_len);
    assert!(buf.is_empty());
    assert!(buf.capacity() >= *orig_len);
    // SAFETY: `buf` has capacity >= `*orig_len` and `clear_for_test()` zeroed all `*orig_len` bytes before `clear()`.
    unsafe {
        assert_eq!(&[0u8, 0u8], std::slice::from_raw_parts(buf.as_ptr(), *orig_len));
    }
    assert_eq!(0, r.count());
    assert!(r.due(0, 5));
}

#[test]
fn trim_drops_old_samples_but_keeps_newest_old_one_per_monitor() {
    let _why = br_testwhy::why!("documented: ReplaySampler drops samples older than the replay window while retaining one newest carry-in sample per monitor (agents.md 3.2)");
    let now = Arc::new(Mutex::new(t0()));
    let n_cb = now.clone();
    let r = ReplaySampler::with_clock(Arc::new(move || *n_cb.lock().unwrap()));
    for i in 0..10i64 {
        r.add(make_sample(t0() + ChronoDuration::seconds(i * 5), 0, i as u8), 120);
    }
    r.add(make_sample(t0(), 1, 99), 120);
    assert_eq!(11, r.count());
    *now.lock().unwrap() = t0() + ChronoDuration::seconds(200);
    let t = *now.lock().unwrap();
    r.add(make_sample(t, 0, 50), 120);
    assert_eq!(2, r.count());
    assert!(r.take(t0(), t, 5).iter().all(|x| x.monitor != 1));
}

#[test]
fn take_returns_window_and_carries_in_still_screen() {
    let _why = br_testwhy::why!("documented: ReplaySampler::take returns samples in the clip window plus the carry-in sample for still screens (agents.md 3.2)");
    let r = ReplaySampler::with_clock(Arc::new(t0));
    r.add(make_sample(t0(), 0, 1), 300);
    r.add(make_sample(t0() + ChronoDuration::seconds(30), 0, 2), 300);
    r.add(make_sample(t0() + ChronoDuration::seconds(5), 1, 3), 300);
    r.add(make_sample(t0() + ChronoDuration::seconds(21), 1, 4), 300);
    r.add(make_sample(t0() + ChronoDuration::seconds(100), 0, 5), 300);
    let start = t0() + ChronoDuration::seconds(20);
    let got = r.take(start, t0() + ChronoDuration::seconds(60), 5);
    let summary: Vec<(DateTime<Utc>, i32, u8)> =
        got.iter().map(|s| (s.ts, s.monitor, s.bytes[0])).collect();
    assert_eq!(
        vec![
            (start, 0, 1),
            (t0() + ChronoDuration::seconds(21), 1, 4),
            (t0() + ChronoDuration::seconds(30), 0, 2),
        ],
        summary
    );
}

#[test]
fn a_picture_from_before_a_change_is_not_carried_into_the_clip() {
    let _why = br_testwhy::why!("a528c62d on the Optiplex: when the screen changed before a clip and that change had no saved sample yet, the search frame at 0:00 showed the last picture from before the change, which is not in the clip; only the picture of a screen that stayed still is carried in");
    let now = Arc::new(Mutex::new(t0()));
    let n_cb = now.clone();
    let r = ReplaySampler::with_clock(Arc::new(move || *n_cb.lock().unwrap()));
    let at = |s: i64| t0() + ChronoDuration::seconds(s);
    let change = |s: i64| {
        *now.lock().unwrap() = at(s);
        r.screen_changed(0, None);
    };
    change(9);
    r.screen_changed(0, Some(at(8)));
    r.add(make_sample(at(8), 0, 1), 300);
    r.add(make_sample(at(8), 1, 2), 300);
    let first = |start: i64| -> Vec<(i32, u8)> {
        r.take(at(start), at(60), 5).iter().filter(|s| s.ts == at(start)).map(|s| (s.monitor, s.bytes[0])).collect()
    };
    assert_eq!(vec![(0, 1), (1, 2)], first(20), "a still screen; the change is the one the sample shows");
    change(30);
    assert_eq!(vec![(0, 1), (1, 2)], first(29), "changed after the start of the clip");
    assert_eq!(vec![(1, 2)], first(31), "changed before the clip, no sample yet");
    r.screen_changed(0, Some(at(32)));
    assert_eq!(vec![(1, 2)], first(40), "the sample of the change was lost");
    r.add(make_sample(at(32), 0, 3), 300);
    assert_eq!(vec![(0, 3), (1, 2)], first(40));
}

#[test]
fn to_frames_offsets_are_clamped_to_the_clip() {
    let _why = br_testwhy::why!("documented: ReplaySampler::to_frames clamps replay frame offsets into [0, duration_ms] so search jumps never land outside the clip (agents.md 3.2)");
    let start = t0() + ChronoDuration::seconds(10);
    let samples = vec![
        make_sample(start, 0, 1),
        make_sample(start + ChronoDuration::milliseconds(12_500), 0, 1),
        make_sample(start + ChronoDuration::seconds(40), 0, 1),
        make_sample(start - ChronoDuration::seconds(1), 0, 1),
    ];
    let frames = ReplaySampler::to_frames("r1", start, 30_000, &samples);
    let offsets: Vec<i32> = frames.iter().map(|f| f.offset_ms).collect();
    assert_eq!(vec![0, 12_500, 30_000, 0], offsets);
    assert!(frames.iter().all(|f| f.replay_id == "r1"));
    assert_eq!("Boss", frames[0].title);
    assert_eq!("image/webp", frames[0].image_mime);
}

#[test]
fn carry_in_sample_keeps_its_grab_time_for_the_fence() {
    let _why = br_testwhy::why!("PRIVACY / b3b066b: re-stamped carry-in replay samples bypassed the purge fence; carry-in samples must keep their original grab timestamp as captured_at");
    let now = Utc.with_ymd_and_hms(2026, 11, 15, 12, 0, 0).unwrap();
    let sampler = ReplaySampler::with_clock(Arc::new(move || now));
    let grabbed = now - ChronoDuration::seconds(30);
    sampler.add(
        Sample {
            ts: grabbed,
            monitor: 0,
            app: "app".to_string(),
            title: "t".to_string(),
            site: String::new(),
            width: 64,
            height: 32,
            bytes: vec![1, 2, 3],
            mime: "image/webp".to_string(),
            grabbed: None,
            masks_age_ms: None,
        },
        130,
    );
    let start = now - ChronoDuration::seconds(10);
    let taken = sampler.take(start, now, 5);
    assert_eq!(1, taken.len());
    assert_eq!(start, taken[0].ts);
    assert_eq!(Some(grabbed), taken[0].grabbed);
    let frames = ReplaySampler::to_frames("rp", start, 10_000, &taken);
    assert_eq!(1, frames.len());
    assert_eq!(start, frames[0].ts);
    assert_eq!(Some(grabbed), frames[0].captured_at);

    sampler.add(
        Sample {
            ts: now - ChronoDuration::seconds(8),
            monitor: 0,
            app: "app".to_string(),
            title: "t".to_string(),
            site: String::new(),
            width: 64,
            height: 32,
            bytes: vec![4],
            mime: "image/webp".to_string(),
            grabbed: None,
            masks_age_ms: None,
        },
        130,
    );
    assert!(sampler.take(start, now, 5).iter().all(|s| s.grabbed.is_none()));
}

#[test]
fn dirty_region_update() {
    let _why = br_testwhy::why!("SAFETY: CanvasBlit::copy_rect copies only the specified dirty rect across both NV12 Y and UV planes without writing outside bounds");
    let (dst_pitch, dst_plane_h) = (64usize, 32usize);
    let mut canvas = vec![0xAAu8; dst_pitch * 48];
    let (src_pitch, src_plane_h) = (16usize, 8usize);
    let source = vec![0x55u8; src_pitch * 12];

    // SAFETY: `source` (16x12) and `canvas` (64x48) are distinct NV12 buffers large enough for their pitches and plane heights (3/2 * plane_height).
    unsafe {
        CanvasBlit::copy_rect(
            Nv12Ref {
                ptr: source.as_ptr(),
                pitch: src_pitch,
                plane_height: src_plane_h,
            },
            Nv12Mut {
                ptr: canvas.as_mut_ptr(),
                pitch: dst_pitch,
                plane_height: dst_plane_h,
            },
            Rect::new(4, 2, 10, 6),
            20,
            10,
        );
    }

    for y in 0..dst_plane_h {
        for x in 0..dst_pitch {
            let changed = (12..=15).contains(&y) && (24..=29).contains(&x);
            assert_eq!(if changed { 0x55 } else { 0xAA }, canvas[y * dst_pitch + x]);
        }
    }
    let uv_base = dst_pitch * dst_plane_h;
    for y in 0..dst_plane_h / 2 {
        for x in 0..dst_pitch {
            let changed = (6..=7).contains(&y) && (24..=29).contains(&x);
            assert_eq!(
                if changed { 0x55 } else { 0xAA },
                canvas[uv_base + y * dst_pitch + x]
            );
        }
    }
}

#[test]
fn fill_black_updates_rect_and_empty_rect_does_nothing() {
    let _why = br_testwhy::why!("PRIVACY / SAFETY: CanvasBlit::fill_black stamps NV12 black (Y=16, UV=128) for redaction masks and safely ignores empty or inverted rects (agents.md 3.2)");
    let (pitch, plane_h) = (64usize, 32usize);
    let mut canvas = vec![0xAAu8; pitch * 48];
    // SAFETY: `canvas` owns `pitch * plane_h * 3 / 2` writable NV12 bytes and the rect is in bounds.
    unsafe {
        CanvasBlit::fill_black(
            Nv12Mut {
                ptr: canvas.as_mut_ptr(),
                pitch,
                plane_height: plane_h,
            },
            Rect::new(2, 2, 6, 6),
        );
    }
    for y in 0..plane_h {
        for x in 0..pitch {
            let in_y = (2..=5).contains(&y) && (2..=5).contains(&x);
            assert_eq!(if in_y { 16 } else { 0xAA }, canvas[y * pitch + x]);
        }
    }
    let uv_base = pitch * plane_h;
    for y in 0..plane_h / 2 {
        for x in 0..pitch {
            let in_uv = (1..=2).contains(&y) && (2..=5).contains(&x);
            assert_eq!(
                if in_uv { 128 } else { 0xAA },
                canvas[uv_base + y * pitch + x]
            );
        }
    }
    let before = canvas.clone();
    // SAFETY: `canvas` owns `pitch * plane_h * 3 / 2` writable NV12 bytes; empty/inverted rects are no-ops.
    unsafe {
        for r in [
            Rect::new(0, 0, 0, 0),
            Rect::new(10, 10, 10, 10),
            Rect::new(10, 10, 8, 8),
        ] {
            CanvasBlit::fill_black(
                Nv12Mut {
                    ptr: canvas.as_mut_ptr(),
                    pitch,
                    plane_height: plane_h,
                },
                r,
            );
        }
    }
    assert_eq!(before, canvas);
}

#[test]
fn clear_sets_all_y_to_16_and_all_uv_to_128() {
    let _why = br_testwhy::why!("PRIVACY / SAFETY: CanvasBlit::clear fills the entire NV12 replay canvas with BT.709 black (Y=16, UV=128) so prior pixels cannot leak");
    let (pitch, plane_h, width) = (64usize, 32usize, 64usize);
    let mut canvas = vec![0u8; pitch * 48];
    // SAFETY: `canvas` owns `pitch * plane_h * 3 / 2` writable NV12 bytes with `width <= pitch`.
    unsafe {
        CanvasBlit::clear(
            Nv12Mut {
                ptr: canvas.as_mut_ptr(),
                pitch,
                plane_height: plane_h,
            },
            width,
        );
    }
    for y in 0..plane_h {
        for x in 0..width {
            assert_eq!(16, canvas[y * pitch + x]);
        }
    }
    let uv_base = pitch * plane_h;
    for y in 0..plane_h / 2 {
        for x in 0..width {
            assert_eq!(128, canvas[uv_base + y * pitch + x]);
        }
    }
}

fn test_arrow_shape() -> CursorShape {
    let n = 16usize;
    let mut black = vec![0u8; n * 4];
    let mut white = vec![0u8; n * 4];
    for i in 0..n {
        white[i * 4] = 255;
        white[i * 4 + 1] = 255;
        white[i * 4 + 2] = 255;
    }
    for i in [0, 1, 4, 5] {
        black[i * 4] = 255;
        black[i * 4 + 1] = 255;
        black[i * 4 + 2] = 255;
    }
    black[10 * 4] = 255;
    black[10 * 4 + 1] = 255;
    black[10 * 4 + 2] = 255;
    white[10 * 4] = 0;
    white[10 * 4 + 1] = 0;
    white[10 * 4 + 2] = 0;
    CursorShape::from_renders(&black, &white, 4, 4, 0, 0)
}

fn random_canvas(pitch: usize, h: usize) -> Vec<u8> {
    let mut c = vec![0u8; pitch * h * 3 / 2];
    let mut s = 7u64;
    for b in &mut c {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
        *b = (s >> 56) as u8;
    }
    c
}

#[test]
fn shape_from_renders_finds_alpha_and_invert() {
    let _why = br_testwhy::why!("documented: CursorShape extracts alpha, BT.709 Y, and monochrome invert pixels from black/white GDI cursor renders for replay pointer overlay (agents.md 3.2, 5)");
    let s = test_arrow_shape();
    assert_eq!(255, s.a[0]);
    assert_eq!(235, s.y[0]);
    assert_eq!(0, s.a[2]);
    assert!(s.invert[10]);
}

#[test]
fn draw_then_restore_gives_back_the_canvas() {
    let _why = br_testwhy::why!("documented: CursorPainter blends/inverts (251-Y) on NV12 and restore recovers the exact underlying canvas patch (agents.md 3.2, 5)");
    let (w, h, pitch) = (64usize, 32usize, 64usize);
    let mut c = random_canvas(pitch, h);
    let before = c.clone();
    let mut p = CursorPainter::new();
    // SAFETY: `c` owns `pitch * h * 3 / 2` writable NV12 bytes matching `clip` and `Nv12Mut`.
    unsafe {
        p.draw(
            Nv12Mut {
                ptr: c.as_mut_ptr(),
                pitch,
                plane_height: h,
            },
            &test_arrow_shape(),
            CursorDrawParams {
                cx: 9.0,
                cy: 7.0,
                sx: 1.0,
                sy: 1.0,
                clip: Rect::new(0, 0, w as i32, h as i32),
            },
        );
        assert!(p.has_patch());
        assert_eq!(235, c[7 * pitch + 9]);
        assert_eq!(251u8.wrapping_sub(before[9 * pitch + 11]), c[9 * pitch + 11]);
        assert_eq!(before[7 * pitch + 11], c[7 * pitch + 11]);
        p.restore(Nv12Mut {
            ptr: c.as_mut_ptr(),
            pitch,
            plane_height: h,
        });
    }
    assert!(!p.has_patch());
    assert_eq!(before, c);
}

#[test]
fn draw_is_clipped_to_the_monitor() {
    let _why = br_testwhy::why!("SAFETY: CursorPainter::draw must clip pointer rendering strictly to the monitor rect so pixels outside the clip boundary are never modified");
    let (h, pitch) = (32usize, 64usize);
    let mut c = random_canvas(pitch, h);
    let before = c.clone();
    let mut p = CursorPainter::new();
    // SAFETY: `c` owns `pitch * h * 3 / 2` writable NV12 bytes matching `Nv12Mut` and `clip` bounds.
    unsafe {
        p.draw(
            Nv12Mut {
                ptr: c.as_mut_ptr(),
                pitch,
                plane_height: h,
            },
            &test_arrow_shape(),
            CursorDrawParams {
                cx: 30.0,
                cy: 30.0,
                sx: 1.0,
                sy: 1.0,
                clip: Rect::new(0, 0, 32, 32),
            },
        );
        assert_eq!(before[30 * pitch + 32], c[30 * pitch + 32]);
        p.restore(Nv12Mut {
            ptr: c.as_mut_ptr(),
            pitch,
            plane_height: h,
        });
    }
    assert_eq!(before, c);
}

#[test]
fn a10_late_packet_of_the_old_session_is_dropped_after_clear() {
    let _why = br_testwhy::why!("PRIVACY / A10 (b3b066b): late encoded packets from a pre-purge or pre-panic session must be dropped after VideoStream::clear");
    let seq = av1_seq_header_obu();
    let s = VideoStream::new("canvas", 16 << 20, Duration::from_secs(60), false).unwrap();
    let sess = s.begin_session(VideoCodec::Av1, 1280, 720, 30);
    for i in 0..30i64 {
        s.on_packet(sess, &make_av1_frame(&seq, i == 0, i as u8), (i + 1) * 333_333, i == 0);
    }
    s.clear();
    s.on_packet(sess, &make_av1_frame(&seq, true, 99), 31 * 333_333, true);
    assert!(s.ring().snapshot(i64::MIN).packets().is_empty());

    let next = s.begin_session(VideoCodec::Av1, 1280, 720, 30);
    s.on_packet(next, &make_av1_frame(&seq, true, 100), 40 * 333_333, true);
    assert_eq!(1, s.ring().snapshot(i64::MIN).packets().len());
}

#[test]
fn a11_locked_bytes_cover_rings_and_snapshot() {
    let _why = br_testwhy::why!("N3 (1ad2f43): working-set floor calculation must count each video ring once plus 16 MiB export scratch and 8 MiB audio ring (agents.md 3.2, 5)");
    let ring = ReplayEngine::ring_capacity(8000, 120);
    assert_eq!(
        ring * 4 + (16 << 20) + (8 << 20),
        ReplayEngine::locked_bytes(8000, 120, 4)
    );
    assert!(ReplayEngine::locked_bytes(8000, 120, 1) > ReplayEngine::locked_bytes(8000, 30, 1));
}

#[test]
fn start_capture_reserve_skips_ring_when_replay_off() {
    let _why = br_testwhy::why!("N3 (1ad2f43): working-set floor reserved video ring bytes with replay off; reserve_bytes must skip video rings unless replay is enabled");
    let mut s = Settings::default();
    s.replay.enabled = false;
    s.audio.system = false;
    s.audio.mic = false;
    assert_eq!(0, ReplayEngine::reserve_bytes(&s, 3, &Default::default()));
    s.audio.system = true;
    assert_eq!(br_agent::replay::replay_engine::AUDIO_RING_BYTES, ReplayEngine::reserve_bytes(&s, 3, &Default::default()));
    s.replay.enabled = true;
    s.replay.bitrate_kbps = 6000;
    s.replay.seconds = 120;
    s.replay.layout = "composited".to_string();
    assert_eq!(ReplayEngine::locked_bytes(6000, 120, 1), ReplayEngine::reserve_bytes(&s, 3, &Default::default()));
}

#[test]
fn start_capture_reserve_counts_monitors_only_per_monitor() {
    let _why = br_testwhy::why!("N3 (1ad2f43): working-set floor must count one ring per monitor only in perMonitor layout and one ring in composited layout");
    let mut s = Settings::default();
    s.replay.enabled = true;
    s.replay.bitrate_kbps = 2000;
    s.replay.seconds = 60;
    s.replay.layout = "perMonitor".to_string();
    assert_eq!(ReplayEngine::locked_bytes(2000, 60, 3), ReplayEngine::reserve_bytes(&s, 3, &Default::default()));
    s.replay.layout = "composited".to_string();
    assert_eq!(ReplayEngine::locked_bytes(2000, 60, 1), ReplayEngine::reserve_bytes(&s, 3, &Default::default()));
}

#[test]
fn lite_builds_no_ring_and_reserves_nothing() {
    let _why = br_testwhy::why!("N3 (1ad2f43): Lite edition disables replay and audio capture so reserve_bytes must be zero and allocate no rings (agents.md 3.2)");
    let mut stored = Settings::default();
    stored.inference.edition = "lite".to_string();
    stored.replay.enabled = true;
    let e = br_contracts::edition::effective_settings(&stored, 26100);
    assert!(!e.replay.enabled);
    assert!(!e.audio.system && !e.audio.mic);
    assert_eq!(0, ReplayEngine::reserve_bytes(&e, 4, &Default::default()));
}

#[test]
fn working_set_floor_follows_locked_bytes_down() {
    let _why = br_testwhy::why!("N3 (1ad2f43): working-set floor must track locked_bytes plus 96 MiB base and 512 MiB max headroom, clamping negative inputs to zero");
    use br_agent::security::MemoryIsolation;
    let (min_hi, max_hi) = MemoryIsolation::floor_sizes(300 << 20);
    let (min_lo, max_lo) = MemoryIsolation::floor_sizes(8 << 20);
    assert_eq!((300 + 96) << 20, min_hi);
    assert_eq!(min_hi + (512 << 20), max_hi);
    assert!(min_lo < min_hi && max_lo < max_hi);
    assert_eq!(MemoryIsolation::floor_sizes(0), MemoryIsolation::floor_sizes(-5));
    assert_eq!(96 << 20, MemoryIsolation::floor_sizes(0).0);
}

#[test]
fn ring_budget_clamps_bitrate() {
    let _why = br_testwhy::why!("N7 (f603000): replay RAM cap is 256 MiB in Normal and below, clamping bitrate down to >= 500 kbps while leaving High..Full Steam uncapped (agents.md 3.2)");
    let budget = ReplayEngine::ring_budget_bytes(false);
    assert!(budget.is_some());
    assert_eq!(6000, ReplayEngine::budget_kbps(6000, 120, 1, budget));
    let k = ReplayEngine::budget_kbps(35_000, 120, 3, budget);
    assert!((500..35_000).contains(&k));
    assert!(ReplayEngine::ring_capacity(k, 120) * 3 <= budget.unwrap());
    assert!(ReplayEngine::ring_capacity(k + 10, 120) * 3 > budget.unwrap());
    assert_eq!(None, ReplayEngine::ring_budget_bytes(true));
    assert_eq!(35_000, ReplayEngine::budget_kbps(35_000, 120, 3, None));
    assert_eq!(500, ReplayEngine::budget_kbps(50_000, 3600, 8, budget));
}

#[test]
fn reserve_bytes_follow_the_ring_budget() {
    let _why = br_testwhy::why!("B-3 (edaf4e3, 545d1c6): reserve_bytes must follow the active or battery performance mode ring cap so battery mode caps replay RAM");
    let mut s = Settings::default();
    s.replay.enabled = true;
    s.replay.bitrate_kbps = 35_000;
    s.replay.seconds = 120;
    s.replay.layout = "perMonitor".to_string();
    let k = ReplayEngine::budget_kbps(35_000, 120, 3, ReplayEngine::ring_budget_bytes(false));
    assert_eq!(ReplayEngine::locked_bytes(k, 120, 3), ReplayEngine::reserve_bytes(&s, 3, &Default::default()));
    s.performance.mode = "fullSteam".to_string();
    assert!(ReplayEngine::mode_uncapped(&s, &Default::default()));
    assert_eq!(ReplayEngine::locked_bytes(35_000, 120, 3), ReplayEngine::reserve_bytes(&s, 3, &Default::default()), "no ring cap above Normal");
    s.performance.mode = "normal".to_string();
    assert!(!ReplayEngine::mode_uncapped(&s, &Default::default()));
    s.performance.mode = "fullSteam".to_string();
    s.performance.battery_mode = "normal".to_string();
    let on_battery = br_contracts::performance::PerfContext {
        has_battery: true,
        on_battery: true,
        ..Default::default()
    };
    assert!(!ReplayEngine::mode_uncapped(&s, &on_battery), "on battery the battery mode decides");
    assert_eq!(
        ReplayEngine::locked_bytes(k, 120, 3),
        ReplayEngine::reserve_bytes(&s, 3, &on_battery)
    );
}

fn n3_video_ring(window: Duration, capacity: usize, seconds: i64) -> PacketRing {
    let seq = av1_seq_header_obu();
    let ring = PacketRing::new(capacity, window, false).unwrap();
    for i in 0..seconds * 10 {
        let key = i % 10 == 0;
        ring.write(&make_av1_frame(&seq, key, i as u8), 1000 * SEC + i * SEC / 10, key, 0);
    }
    ring
}

#[test]
fn pinned_packets_survive_time_eviction() {
    let _why = br_testwhy::why!("N3 (ae7d146): zero-copy RingView pin must protect indexed packets from time-based eviction until the view drops (agents.md 5)");
    let seq = av1_seq_header_obu();
    let ring = n3_video_ring(Duration::from_secs(5), 1 << 20, 10);
    let view = br_agent::replay::RingView::new(&ring, i64::MIN);
    let index: Vec<br_agent::replay::RingPacket> = br_agent::replay::PacketSource::packets(&view).to_vec();
    assert!(!index.is_empty());
    for i in 100..150i64 {
        let key = i % 10 == 0;
        ring.write(&make_av1_frame(&seq, key, i as u8), 1000 * SEC + i * SEC / 10, key, 0);
    }
    let mut out = br_agent::replay::LockedScratch::new(false);
    assert!(ring.read_into(&index[..10], &mut out).is_ok());
    assert_eq!(index[..10].iter().map(|p| p.length).sum::<usize>(), out.bytes().len());
    drop(view);
    ring.write(&make_av1_frame(&seq, true, 1), 1000 * SEC + 150 * SEC / 10, true, 0);
    assert!(ring.read_into(&index[..10], &mut out).is_err());
}

#[test]
fn read_into_fails_after_capacity_eviction() {
    let _why = br_testwhy::why!("N3 (ae7d146): read_into must return RingMoved instead of reading overwritten bytes when capacity eviction passes a pinned range");
    let ring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    let big = vec![7u8; 300 * 1024];
    for i in 0..3i64 {
        assert!(ring.write(&big, i * SEC, true, 0));
    }
    let (index, _pin) = ring.index(i64::MIN);
    assert!(!index.is_empty());
    for i in 3..8i64 {
        assert!(ring.write(&big, i * SEC, true, 0));
    }
    let mut out = br_agent::replay::LockedScratch::new(false);
    assert_eq!(
        Err(br_agent::replay::RingMoved),
        ring.read_into(&index[..1], &mut out)
    );
}

#[test]
fn read_into_fails_after_panic_clear() {
    let _why = br_testwhy::why!("PRIVACY / N3 (ae7d146): ring.clear on panic or purge must invalidate any pinned RingView index so read_into refuses stale or recycled slots");
    let ring = n3_video_ring(Duration::ZERO, 1 << 20, 3);
    let (index, _pin) = ring.index(i64::MIN);
    ring.clear();
    let mut out = br_agent::replay::LockedScratch::new(false);
    assert!(ring.read_into(&index[..1], &mut out).is_err());
    let seq = av1_seq_header_obu();
    ring.write(&make_av1_frame(&seq, true, 9), 2000 * SEC, true, 0);
    assert!(ring.read_into(&index[..1], &mut out).is_err());
}

#[test]
fn ring_view_mux_equals_snapshot_mux() {
    let _why = br_testwhy::why!("N3 (ae7d146): zero-copy RingView muxing must produce byte-identical fMP4 output to RingSnapshot muxing (agents.md 5)");
    let seq = av1_seq_header_obu();
    let ring = n3_video_ring(Duration::ZERO, 1 << 20, 3);
    let snap = ring.snapshot(0);
    let view = br_agent::replay::RingView::new(&ring, 0);
    fn mux(seq: &[u8], samples: &dyn br_agent::replay::PacketSource) -> Vec<u8> {
        let tracks = vec![MuxTrack {
            kind: TrackKind::Video,
            codec: "av01".to_string(),
            video_codec: Some(VideoCodec::Av1),
            width: 1280,
            height: 720,
            sample_rate: 0,
            channels: 0,
            config: Av1::build_av1c(seq).unwrap(),
            default_duration_100ns: SEC / 10,
            samples,
            formats: None,
            fps: 0,
        }];
        let mut data = Vec::new();
        Fmp4Writer::write(&mut data, &tracks).unwrap();
        data
    }
    let a = mux(&seq, &snap);
    let b = mux(&seq, &view);
    assert!(!a.is_empty());
    assert_eq!(a, b);
}

#[test]
fn scratch_is_zeroed_on_wipe() {
    let _why = br_testwhy::why!("PRIVACY / N3 (ae7d146): LockedScratch::wipe must zero committed packet bytes after replay save so unencrypted video does not linger in RAM");
    let ring = n3_video_ring(Duration::ZERO, 1 << 20, 1);
    let (index, _pin) = ring.index(i64::MIN);
    let mut out = br_agent::replay::LockedScratch::new(false);
    ring.read_into(&index, &mut out).unwrap();
    assert!(!out.all_zero_for_test());
    out.wipe();
    assert!(out.all_zero_for_test());
    assert!(out.bytes().is_empty());
}

#[test]
fn watchdog_reports_an_encoder_error_at_once() {
    let _why = br_testwhy::why!("a6a1160: replay encoder failure silently stopped recording; EncoderWatchdog must surface an encoder error immediately (agents.md 5)");
    let mut w = EncoderWatchdog::new(0, EncoderWatchdog::DEFAULT_STALL_MS);
    assert!(w.check(10, 0, None).is_none());
    assert_eq!(
        Some("SyncOperation -17".to_string()),
        w.check(20, 0, Some("SyncOperation -17"))
    );
}

#[test]
fn watchdog_reports_a_stall_only_while_frames_go_in() {
    let _why = br_testwhy::why!("a6a1160: stalled encoder produced no output silently; EncoderWatchdog must trip after 3 s without packets while frames are submitted (agents.md 5)");
    let mut w = EncoderWatchdog::new(0, 3000);
    let mut packets = 0i64;
    for t in (0..5000).step_by(100) {
        w.attempt(t);
        packets += 1;
        assert!(w.check(t, packets, None).is_none());
    }
    let mut failure = None;
    for t in (5000..9000).step_by(100) {
        w.attempt(t);
        failure = w.check(t, packets, None);
        if failure.is_some() {
            break;
        }
    }
    let msg = failure.expect("expected stall failure");
    assert!(msg.starts_with("no output for"), "got {msg}");
}

#[test]
fn watchdog_ignores_a_pause_without_attempts() {
    let _why = br_testwhy::why!("a6a1160: EncoderWatchdog must not report a false encoder stall across idle pauses when no frames were submitted (agents.md 5)");
    let mut w = EncoderWatchdog::new(0, 3000);
    w.attempt(0);
    assert!(w.check(0, 1, None).is_none());
    w.attempt(60_000);
    assert!(w.check(60_000, 1, None).is_none());
    w.attempt(61_000);
    assert!(w.check(61_000, 2, None).is_none());

    let mut w = EncoderWatchdog::new(0, 3000);
    for t in (0..1000).step_by(100) {
        w.attempt(t);
        assert!(w.check(t, t / 100 + 1, None).is_none());
    }
    assert!(w.check(5_000, 10, None).is_none());
    w.attempt(5_000);
    assert!(w.check(5_100, 11, None).is_none());
}

#[test]
fn replay_ids_are_unique_within_a_second_and_old_ids_still_parse() {
    let _why = br_testwhy::why!("a6a1160: two replay saves in the same second collided on second-granularity IDs; millisecond IDs must stay unique while legacy second IDs still parse (agents.md 5)");
    let dir = TempDir::new("rid");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let s_cb = settings.clone();
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(move || s_cb.lock().unwrap().clone()),
        None,
    );
    let ts = Utc.with_ymd_and_hms(2026, 11, 15, 10, 20, 30).unwrap()
        + ChronoDuration::milliseconds(123);
    let a = lib.unique_id(ts);
    let b = lib.unique_id(ts);
    assert_eq!("20261115T102030123Z", a);
    assert_ne!(a, b);
    let tb = ReplayLibrary::try_parse_id(&b).unwrap();
    assert_eq!(ts + ChronoDuration::milliseconds(1), tb);
    let legacy = ReplayLibrary::try_parse_id("20261115T102030Z").unwrap();
    assert_eq!(Utc.with_ymd_and_hms(2026, 11, 15, 10, 20, 30).unwrap(), legacy);

    settings.lock().unwrap().replay.encrypt_exports = false;
    fs::create_dir_all(lib.plain_dir()).unwrap();
    let ts2 = ts + ChronoDuration::seconds(5);
    fs::write(
        lib.plain_dir()
            .join(format!("{}.mp4.partial", ReplayLibrary::new_id(ts2))),
        [1u8],
    )
    .unwrap();
    assert_ne!(ReplayLibrary::new_id(ts2), lib.unique_id(ts2));
}

#[test]
fn partial_replay_files_are_deleted_on_start_and_clips_kept() {
    let _why = br_testwhy::why!("dfe4d72: crashed replay saves left .partial files on disk; delete_partials on start must remove .partial files while keeping completed clips (agents.md 5)");
    let dir = TempDir::new("rpartials");
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        None,
    );
    fs::create_dir_all(lib.encrypted_dir()).unwrap();
    fs::write(lib.encrypted_dir().join("20261115T102030Z.mp4.enc.partial"), [1]).unwrap();
    fs::write(lib.encrypted_dir().join("20261115T102031123Z.mp4.partial"), [1]).unwrap();
    fs::write(lib.encrypted_dir().join("20261115T102032Z.mp4"), [1]).unwrap();
    assert_eq!(2, lib.delete_partials());
    let remaining: Vec<String> = fs::read_dir(lib.encrypted_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(vec!["20261115T102032Z.mp4".to_string()], remaining);
    assert_eq!(1, lib.list().len());
}

struct PlainWriter(File);
impl Write for PlainWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl ReplayBlobWriter for PlainWriter {
    fn finish_blob(mut self: Box<Self>) -> io::Result<()> {
        self.0.flush()
    }
}

struct FakeCipher;
impl ReplayBlobCipher for FakeCipher {
    fn open_write(&self, path: &Path) -> Result<Box<dyn ReplayBlobWriter>, String> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map(|f| Box::new(PlainWriter(f)) as Box<dyn ReplayBlobWriter>)
            .map_err(|e| e.to_string())
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, String> {
        File::open(path)
            .map(|f| Box::new(f) as Box<dyn Read + Send>)
            .map_err(|e| e.to_string())
    }
}

struct SlowSource {
    started: Arc<AtomicBool>,
    gate: Arc<(Mutex<bool>, Condvar)>,
    reads: i32,
    _file: Option<File>,
}

impl Read for SlowSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.reads == 0 {
            self.reads = 1;
            let n = buf.len().min(8);
            buf[..n].fill(7);
            return Ok(n);
        }
        self.started.store(true, Ordering::Release);
        let (lock, cv) = &*self.gate;
        let g = lock.lock().unwrap();
        let _ = cv.wait_timeout(g, Duration::from_millis(50));
        Ok(1)
    }
}

struct SlowCipher {
    started: Arc<AtomicBool>,
    gate: Arc<(Mutex<bool>, Condvar)>,
    open_calls: AtomicI32,
    hold_file: bool,
}

impl SlowCipher {
    fn new(hold_file: bool) -> Arc<Self> {
        Arc::new(Self {
            started: Arc::new(AtomicBool::new(false)),
            gate: Arc::new((Mutex::new(false), Condvar::new())),
            open_calls: AtomicI32::new(0),
            hold_file,
        })
    }
}

impl ReplayBlobCipher for SlowCipher {
    fn open_write(&self, _path: &Path) -> Result<Box<dyn ReplayBlobWriter>, String> {
        Err("unsupported".to_string())
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, String> {
        if self.open_calls.fetch_add(1, Ordering::AcqRel) == 0 {
            return Ok(Box::new(Cursor::new(Vec::<u8>::new())));
        }
        let f = if self.hold_file {
            Some(File::open(path).map_err(|e| e.to_string())?)
        } else {
            None
        };
        Ok(Box::new(SlowSource {
            started: self.started.clone(),
            gate: self.gate.clone(),
            reads: 0,
            _file: f,
        }))
    }
}

fn new_clip(home: &Path) -> String {
    let dir = DataPaths::replays_dir(home);
    fs::create_dir_all(&dir).unwrap();
    let id = ReplayLibrary::new_id(Utc::now());
    fs::write(dir.join(format!("{id}.mp4.enc")), [1, 2, 3]).unwrap();
    id
}

#[test]
fn a_replay_that_does_not_fit_on_the_drive_says_so() {
    let _why = br_testwhy::why!("0.8.0 round 5: saving a replay to a full drive said only 'Something went wrong in the agent'; the save names the full drive");
    let dir = TempDir::new("replayfull");
    let lib = ReplayLibrary::new(dir.path().to_path_buf(), Arc::new(Settings::default), None);
    let path = dir.path().join("20261225T120000000Z.mp4");
    let save = |code: i32| {
        let e = std::io::Error::from_raw_os_error(code);
        lib.write_clip(&path, false, |_| Err(format!("write mdat data: {e}")), &CancelToken::none()).unwrap_err().to_string()
    };
    for code in [112, 39] {
        assert_eq!(br_core::CommandProcessor::ERR_REPLAY_DRIVE_FULL, save(code));
    }
    assert!(save(5).contains("os error 5"));
}

#[test]
fn c1_bc_s1_replay_save_during_purge_all_leaves_no_clip() {
    let _why = br_testwhy::why!("PRIVACY / dfe4d72: replay save racing with purge-all could commit a clip after wipe; write_clip must abort and delete partial files (agents.md 5)");
    for encrypted in [true, false] {
        let dir = TempDir::new("c1save");
        let lib = Arc::new(ReplayLibrary::new(
            dir.path().to_path_buf(),
            Arc::new(Settings::default),
            Some(Arc::new(FakeCipher)),
        ));
        let path = dir.path().join("replays").join(format!(
            "20261117T120000000Z{}",
            if encrypted { ".mp4.enc" } else { ".mp4" }
        ));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lib2 = lib.clone();
        let err = lib
            .write_clip(
                &path,
                encrypted,
                move |s| {
                    s.write_all(&[1, 2, 3, 4]).unwrap();
                    lib2.on_purge_all();
                    Ok(1000)
                },
                &CancelToken::none(),
            )
            .expect_err("expected purge error");
        assert!(matches!(err, AgentError::InvalidOperation(_)));
        assert_eq!(
            "A purge ran during the replay save; the clip was discarded.",
            err.to_string()
        );
        assert!(!path.exists());
        assert!(!path.with_extension(if encrypted { "enc.partial" } else { "mp4.partial" }).exists());

        let ms = lib
            .write_clip(
                &path,
                encrypted,
                |s| {
                    s.write_all(&[5]).unwrap();
                    Ok(1000)
                },
                &CancelToken::none(),
            )
            .unwrap();
        assert_eq!(1000, ms);
        assert!(path.exists());
    }
}

#[test]
fn c1_purge_all_cancels_a_running_replay_export_and_deletes_the_copy() {
    let _why = br_testwhy::why!("PRIVACY / dfe4d72: purge-all must cancel an active replay export, delete its .partial file, and clear the export journal (agents.md 5)");
    let dir = TempDir::new("c1exp");
    let cipher = SlowCipher::new(false);
    let lib = Arc::new(ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(cipher.clone()),
    ));
    let id = new_clip(dir.path());
    let target = dir.path().join("out").join("clip.mp4");
    let partial = dir.path().join("out").join("clip.mp4.partial");

    let lib_bg = lib.clone();
    let id_bg = id.clone();
    let target_bg = target.clone();
    let handle = thread::spawn(move || lib_bg.export(&id_bg, &target_bg, &CancelToken::none()));

    assert!(until(|| cipher.started.load(Ordering::Acquire), Duration::from_secs(5)));
    assert!(partial.exists());
    let journal = fs::read_to_string(ExportJournal::path_for(dir.path())).unwrap();
    assert!(journal.contains(&partial.to_string_lossy().into_owned()));
    assert!(!target.exists());

    lib.on_purge_all();
    let err = handle.join().unwrap().expect_err("expected purge refusal");
    assert!(matches!(err, AgentError::InvalidOperation(ref m) if m == "Purge all is running."));
    assert!(!target.exists());
    assert!(!partial.exists());
    assert!(!ExportJournal::path_for(dir.path()).exists());
}

#[test]
fn c3_replay_export_cancelled_by_the_caller_deletes_its_partial_and_finished_export_is_renamed() {
    let _why = br_testwhy::why!("dfe4d72: cancelled replay export must delete its .partial copy while a completed export atomically renames and removes the journal (agents.md 5)");
    let dir = TempDir::new("c3exp");
    let cipher = SlowCipher::new(false);
    let lib = Arc::new(ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(cipher.clone()),
    ));
    let id = new_clip(dir.path());
    let target = dir.path().join("out").join("cancelled.mp4");
    let partial = dir.path().join("out").join("cancelled.mp4.partial");
    let cts = CancelSource::new();

    let lib_bg = lib.clone();
    let id_bg = id.clone();
    let target_bg = target.clone();
    let tok = cts.token();
    let handle = thread::spawn(move || lib_bg.export(&id_bg, &target_bg, &tok));

    assert!(until(|| cipher.started.load(Ordering::Acquire), Duration::from_secs(5)));
    cts.cancel();
    let err = handle.join().unwrap().expect_err("expected Cancelled");
    assert!(matches!(err, AgentError::Cancelled));
    assert!(!target.exists());
    assert!(!partial.exists());

    let plain = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(Arc::new(FakeCipher)),
    );
    let done = dir.path().join("out").join("done.mp4");
    plain.export(&id, &done, &CancelToken::none()).unwrap();
    assert_eq!(vec![1, 2, 3], fs::read(&done).unwrap());
    assert!(!dir.path().join("out").join("done.mp4.partial").exists());
    assert!(!ExportJournal::path_for(dir.path()).exists());
}

#[test]
fn c1_purge_all_through_the_agent_stops_a_replay_export_and_empties_replays() {
    let _why = br_testwhy::why!("PRIVACY / dfe4d72: full CoreHost purge-all must stop an in-flight ReplayLibrary export holding a file handle and leave replays dir empty (agents.md 5)");
    let dir = TempDir::new("c1seam");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    host.open_store(&CancelToken::none()).unwrap();
    let agent = AgentHost::new(
        host.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let cipher = SlowCipher::new(true);
    let lib = Arc::new(ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(cipher.clone()),
    ));
    let host_p = host.clone();
    lib.set_purging_all(Some(Arc::new(move || host_p.purging_all())));
    agent.set_replays_for_test(lib.clone());
    let agent_p = agent.clone();
    let _guard = host.on_purged(move |n| agent_p.on_purged(n));

    let id = new_clip(dir.path());
    let target = dir.path().join("out").join("seam.mp4");
    let lib_bg = lib.clone();
    let id_bg = id.clone();
    let target_bg = target.clone();
    let handle = thread::spawn(move || lib_bg.export(&id_bg, &target_bg, &CancelToken::none()));

    assert!(until(|| cipher.started.load(Ordering::Acquire), Duration::from_secs(5)));
    host.purge_all(&CancelToken::none());

    let err = handle.join().unwrap().expect_err("expected purge refusal");
    assert!(matches!(err, AgentError::InvalidOperation(ref m) if m == "Purge all is running."));
    assert!(!target.exists());
    assert!(!dir.path().join("out").join("seam.mp4.partial").exists());
    let replays_left = fs::read_dir(DataPaths::replays_dir(dir.path()))
        .map(|it| it.count())
        .unwrap_or(0);
    assert_eq!(0, replays_left);
    assert_eq!(0, host.last_purge_all_undeleted());
    agent.shutdown();
    host.shutdown();
}

#[test]
fn c1_save_and_export_are_refused_while_purge_all_runs() {
    let _why = br_testwhy::why!("PRIVACY / dfe4d72: write_clip and export must immediately refuse with InvalidOperation while purge-all is in progress (agents.md 5)");
    let dir = TempDir::new("c1refuse");
    let purging = Arc::new(AtomicBool::new(true));
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(Arc::new(FakeCipher)),
    );
    let p_cb = purging.clone();
    lib.set_purging_all(Some(Arc::new(move || p_cb.load(Ordering::Acquire))));

    let id = new_clip(dir.path());
    let clip = DataPaths::replays_dir(dir.path()).join("20261117T130000000Z.mp4.enc");
    let err = lib
        .write_clip(&clip, true, |_| Ok(1000), &CancelToken::none())
        .expect_err("expected refusal");
    assert!(matches!(err, AgentError::InvalidOperation(_)));
    assert_eq!("Purge all is running.", err.to_string());
    assert!(!clip.exists());

    let target = dir.path().join("out").join("refused.mp4");
    let err = lib
        .export(&id, &target, &CancelToken::none())
        .expect_err("expected purge refusal");
    assert!(matches!(err, AgentError::InvalidOperation(ref m) if m == "Purge all is running."));
    assert!(!target.exists());
}

struct FlagCipher {
    on_open: Arc<dyn Fn() + Send + Sync>,
}

impl ReplayBlobCipher for FlagCipher {
    fn open_write(&self, _path: &Path) -> Result<Box<dyn ReplayBlobWriter>, String> {
        Err("unsupported".to_string())
    }
    fn open_read(&self, _path: &Path) -> Result<Box<dyn Read + Send>, String> {
        (self.on_open)();
        Ok(Box::new(Cursor::new(vec![1u8, 2, 3])))
    }
}

#[test]
fn c1_export_whose_source_opened_as_purge_all_began_writes_nothing() {
    let _why = br_testwhy::why!("PRIVACY / dfe4d72: replay export whose source opened just as purge-all began must re-check purge state and write nothing to disk (agents.md 5)");
    let dir = TempDir::new("c1flag");
    let purging = Arc::new(AtomicBool::new(false));
    let p_set = purging.clone();
    let cipher = Arc::new(FlagCipher {
        on_open: Arc::new(move || p_set.store(true, Ordering::Release)),
    });
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(cipher),
    );
    let p_get = purging.clone();
    lib.set_purging_all(Some(Arc::new(move || p_get.load(Ordering::Acquire))));
    let id = new_clip(dir.path());
    purging.store(false, Ordering::Release);
    let target = dir.path().join("out").join("late.mp4");
    let err = lib
        .export(&id, &target, &CancelToken::none())
        .expect_err("expected purge refusal");
    assert!(matches!(err, AgentError::InvalidOperation(ref m) if m == "Purge all is running."));
    assert!(!target.exists());
    assert!(!dir.path().join("out").join("late.mp4.partial").exists());
    assert!(!ExportJournal::path_for(dir.path()).exists());
}

#[test]
fn app_purge_and_panic_discard_a_replay_save_in_flight() {
    let _why = br_testwhy::why!("PRIVACY / 8fccb1d: app purge or Panic during a replay save must discard the in-flight clip and delete its .partial file (agents.md 5)");
    let dir = TempDir::new("appdiscard");
    fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let agent = AgentHost::new(
        host.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let lib = agent.replays();
    let replays_dir = DataPaths::replays_dir(dir.path());
    fs::create_dir_all(&replays_dir).unwrap();

    let app = replays_dir.join("20261117T140000000Z.mp4");
    let agent_a = agent.clone();
    let err = lib
        .write_clip(
            &app,
            false,
            move |s| {
                s.write_all(&[1]).unwrap();
                agent_a.on_purged(&PurgeNotice {
                    reason: "purge".to_string(),
                    ids: Vec::new(),
                    from: None,
                    to: None,
                    newest: None,
                    scope: Some("app".to_string()),
                });
                Ok(1000)
            },
            &CancelToken::none(),
        )
        .expect_err("expected discard");
    assert!(matches!(err, AgentError::InvalidOperation(_)));
    assert!(!app.exists());

    let panic_path = replays_dir.join("20261117T140001000Z.mp4");
    let agent_b = agent.clone();
    let err = lib
        .write_clip(
            &panic_path,
            false,
            move |s| {
                s.write_all(&[1]).unwrap();
                agent_b.panic();
                Ok(1000)
            },
            &CancelToken::none(),
        )
        .expect_err("expected discard");
    assert!(matches!(err, AgentError::InvalidOperation(_)));
    assert!(!panic_path.exists());
    assert!(!replays_dir.join("20261117T140001000Z.mp4.partial").exists());
    agent.shutdown();
    host.shutdown();
}

struct FlippingStream {
    step: i32,
    on_end: Arc<dyn Fn() + Send + Sync>,
}

impl Read for FlippingStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.step == 0 {
            self.step = 1;
            let n = buf.len().min(8);
            buf[..n].fill(0x42);
            (self.on_end)();
            return Ok(n);
        }
        Ok(0)
    }
}

struct LockMidExportCipher {
    reads: AtomicI32,
    on_second: Arc<dyn Fn() + Send + Sync>,
}

impl ReplayBlobCipher for LockMidExportCipher {
    fn open_write(&self, path: &Path) -> Result<Box<dyn ReplayBlobWriter>, String> {
        FakeCipher.open_write(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, String> {
        if self.reads.fetch_add(1, Ordering::AcqRel) == 1 {
            return Ok(Box::new(FlippingStream {
                step: 0,
                on_end: self.on_second.clone(),
            }));
        }
        FakeCipher.open_read(path)
    }
}

#[test]
fn a_replay_is_read_in_pieces_and_refused_once_locked() {
    let _why = br_testwhy::why!("D-102: the player gets a saved replay in pieces; together they are the clip, and none is given while locked or after a delete");
    let dir = TempDir::new("readpart");
    let locked = Arc::new(AtomicBool::new(false));
    let cipher = br_core::BlobCipher::new(|| Ok(vec![9u8; 32].into()));
    let id = new_clip(dir.path());
    let data: Vec<u8> = (0..br_contracts::REPLAY_PART_BYTES * 2 + 5_000).map(|i| (i % 253) as u8).collect();
    let path = dir.path().join("replays").join(format!("{id}.mp4.enc"));
    let mut w = cipher.open_write(&path).unwrap();
    std::io::Write::write_all(&mut w, &data).unwrap();
    w.finish().unwrap();
    let lib = ReplayLibrary::new(dir.path().to_path_buf(), Arc::new(Settings::default), Some(Arc::new(cipher)));
    let l = locked.clone();
    lib.set_locked(Some(Arc::new(move || l.load(Ordering::Acquire))));
    let mut got = Vec::new();
    loop {
        let part = lib.read_part(&id, got.len() as u64).unwrap();
        assert_eq!(data.len() as u64, part.total);
        if part.bytes.is_empty() {
            break;
        }
        got.extend(part.bytes);
    }
    assert!(got == data);
    locked.store(true, Ordering::Release);
    assert!(lib.read_part(&id, 0).is_err());
    locked.store(false, Ordering::Release);
    lib.delete(&id).unwrap();
    assert!(matches!(lib.read_part(&id, 0), Err(AgentError::NotFound)));
}

#[test]
fn b1_replay_library_aborts_and_deletes_partial_when_gate_locks_mid_export() {
    let _why = br_testwhy::why!("PRIVACY / 5bdf397: if the security gate locks mid-export, ReplayLibrary::export must abort and delete the .partial copy (agents.md 5)");
    let dir = TempDir::new("b1lock");
    let id = new_clip(dir.path());
    let locked = Arc::new(AtomicBool::new(false));
    let l_set = locked.clone();
    let cipher = Arc::new(LockMidExportCipher {
        reads: AtomicI32::new(0),
        on_second: Arc::new(move || l_set.store(true, Ordering::Release)),
    });
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(cipher),
    );
    let l_get = locked.clone();
    lib.set_locked(Some(Arc::new(move || l_get.load(Ordering::Acquire))));

    let target = dir.path().join("out").join("locked.mp4");
    let err = lib
        .export(&id, &target, &CancelToken::none())
        .expect_err("expected locked error");
    assert!(matches!(err, AgentError::InvalidOperation(_)));
    assert!(!target.exists());
    assert!(!dir.path().join("out").join("locked.mp4.partial").exists());
}

#[test]
fn encoder_plan_orders_codecs_apis_and_adapters() {
    let _why = br_testwhy::why!("documented: replay encoder order is AV1 > HEVC > H.264, oneVPL > MF on Intel, driving GPU first, skipping WARP (agents.md 3.2)");
    assert_eq!(
        vec![VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264],
        EncoderPlan::codecs(Some("auto"))
    );
    assert_eq!(vec![VideoCodec::Av1], EncoderPlan::codecs(Some("av1_qsv")));
    assert_eq!(vec![VideoCodec::Hevc], EncoderPlan::codecs(Some("hevc_qsv")));
    assert_eq!(vec![VideoCodec::H264], EncoderPlan::codecs(Some("h264_qsv")));

    let intel = AdapterInfo {
        luid: 1,
        vendor_id: GpuDevices::VENDOR_INTEL,
        name: "Intel Arc".to_string(),
        software: false,
        integrated: true,
        vram_mb: 128,
        device_id: 0,
    };
    let nvidia = AdapterInfo {
        luid: 2,
        vendor_id: GpuDevices::VENDOR_NVIDIA,
        name: "NVIDIA RTX 3050".to_string(),
        software: false,
        integrated: false,
        vram_mb: 8192,
        device_id: 0,
    };
    let warp = AdapterInfo {
        luid: 3,
        vendor_id: 0x1414,
        name: "Microsoft Basic Render".to_string(),
        software: true,
        integrated: false,
        vram_mb: 0,
        device_id: 0,
    };
    assert_eq!(vec!["vpl", "mf"], EncoderPlan::apis(&intel, VideoCodec::Av1));
    assert_eq!(vec!["mf"], EncoderPlan::apis(&nvidia, VideoCodec::Av1));

    let out = OutputInfo {
        index: 0,
        device_name: "D0".to_string(),
        adapter_luid: 2,
        vendor_id: GpuDevices::VENDOR_NVIDIA,
        adapter_name: nvidia.name.clone(),
        left: 0,
        top: 0,
        width: 1920,
        height: 1080,
        monitor: 0,
        refresh_hz: 60,
    };
    let auto = EncoderPlan::adapter_order(
        &[warp.clone(), nvidia.clone(), intel.clone()],
        std::slice::from_ref(&out),
        Some("auto"),
    );
    assert_eq!(vec![nvidia.clone(), intel.clone()], auto);

    let named = EncoderPlan::adapter_order(
        &[warp, nvidia.clone(), intel.clone()],
        std::slice::from_ref(&out),
        Some("rtx"),
    );
    assert_eq!(vec![nvidia, intel], named);
}

#[test]
fn adapter_order_uses_effective_adapter_of_output() {
    let _why = br_testwhy::why!("C2 (0f95d68, 32f5002): hybrid GPU outputs must sort by the output's effective adapter LUID rather than vendor name to avoid cross-GPU copies");
    let intel = AdapterInfo {
        luid: 1,
        vendor_id: GpuDevices::VENDOR_INTEL,
        name: "Intel UHD".to_string(),
        software: false,
        integrated: true,
        vram_mb: 0,
        device_id: 0,
    };
    let nvidia = AdapterInfo {
        luid: 2,
        vendor_id: GpuDevices::VENDOR_NVIDIA,
        name: "NVIDIA RTX 4050".to_string(),
        software: false,
        integrated: false,
        vram_mb: 6144,
        device_id: 0,
    };
    let out = OutputInfo {
        index: 0,
        device_name: "D0".to_string(),
        adapter_luid: 1,
        vendor_id: GpuDevices::VENDOR_NVIDIA,
        adapter_name: nvidia.name.clone(),
        left: 0,
        top: 0,
        width: 1920,
        height: 1080,
        monitor: 0,
        refresh_hz: 60,
    };
    let order = EncoderPlan::adapter_order(
        &[nvidia.clone(), intel.clone()],
        std::slice::from_ref(&out),
        Some("auto"),
    );
    assert_eq!(vec![intel, nvidia], order);
}

#[test]
fn automatic_records_in_a_format_windows_can_play() {
    let _why = br_testwhy::why!("B14: automatic took HEVC because the GPU encodes it, on a Windows without an HEVC decoder, so no saved replay could be watched; playable formats come first, a chosen format stays");
    let cand = |luid: i64, codec: VideoCodec| EncoderCandidate {
        adapter: AdapterInfo { luid, vendor_id: 0, name: String::new(), software: false, integrated: true, vram_mb: 0, device_id: 0 },
        codec,
        api: "mf".to_string(),
    };
    let all = [cand(1, VideoCodec::Av1), cand(1, VideoCodec::Hevc), cand(1, VideoCodec::H264), cand(2, VideoCodec::H264)];
    let order = |setting: &str, plays: &[VideoCodec]| {
        let mut l = all.to_vec();
        EncoderPlan::playable_first(&mut l, Some(setting), |c| plays.contains(&c));
        l.iter().map(|c| (c.adapter.luid, c.codec)).collect::<Vec<_>>()
    };
    let as_given: Vec<_> = all.iter().map(|c| (c.adapter.luid, c.codec)).collect();
    assert_eq!(
        order("auto", &[VideoCodec::H264]),
        [(1, VideoCodec::H264), (2, VideoCodec::H264), (1, VideoCodec::Av1), (1, VideoCodec::Hevc)]
    );
    assert_eq!(order("auto", &[VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264]), as_given);
    assert_eq!(order("auto", &[]), as_given);
    assert_eq!(order("hevc", &[VideoCodec::H264]), as_given);
}

#[test]
fn encoder_plan_candidates_selection_order() {
    let _why = br_testwhy::why!("documented: EncoderPlan::candidates expands adapter order x codec priority x API order filtered by hardware availability (agents.md 3.2)");
    let make_output =
        |index: i32, name: &str, luid: i64, vendor_id: u32, adapter_name: &str, left: i32| {
            OutputInfo {
                index,
                device_name: name.to_string(),
                adapter_luid: luid,
                vendor_id,
                adapter_name: adapter_name.to_string(),
                left,
                top: 0,
                width: 1920,
                height: 1080,
                monitor: 0,
                refresh_hz: 60,
            }
        };

    let intel = AdapterInfo {
        luid: 1,
        vendor_id: GpuDevices::VENDOR_INTEL,
        name: "Intel Iris Xe".to_string(),
        software: false,
        integrated: true,
        vram_mb: 0,
        device_id: 0,
    };
    let nvidia = AdapterInfo {
        luid: 2,
        vendor_id: GpuDevices::VENDOR_NVIDIA,
        name: "NVIDIA GeForce RTX 4080".to_string(),
        software: false,
        integrated: false,
        vram_mb: 16384,
        device_id: 0,
    };
    let amd = AdapterInfo {
        luid: 3,
        vendor_id: GpuDevices::VENDOR_AMD,
        name: "AMD Radeon RX 7900".to_string(),
        software: false,
        integrated: false,
        vram_mb: 24576,
        device_id: 0,
    };
    let adapters = [intel.clone(), nvidia.clone(), amd.clone()];
    let outputs = [
        make_output(0, "Display1", 3, GpuDevices::VENDOR_AMD, "AMD Radeon RX 7900", 0),
        make_output(1, "Display2", 2, GpuDevices::VENDOR_NVIDIA, "NVIDIA GeForce RTX 4080", 1920),
        make_output(2, "Display3", 2, GpuDevices::VENDOR_NVIDIA, "NVIDIA GeForce RTX 4080", 3840),
    ];

    let available_a = |a: &AdapterInfo, c: VideoCodec, api: &str| {
        matches!(
            (a.luid, c, api),
            (1, VideoCodec::Av1, "vpl")
                | (1, VideoCodec::Hevc, "mf")
                | (1, VideoCodec::H264, "mf")
                | (2, VideoCodec::Hevc, "mf")
                | (2, VideoCodec::H264, "mf")
                | (3, VideoCodec::Hevc, "mf")
                | (3, VideoCodec::H264, "mf")
        )
    };

    let candidates_a =
        EncoderPlan::candidates(&adapters, &outputs, Some("auto"), Some("auto"), available_a);
    let expected_a = [
        (2i64, VideoCodec::Hevc, "mf"),
        (2, VideoCodec::H264, "mf"),
        (3, VideoCodec::Hevc, "mf"),
        (3, VideoCodec::H264, "mf"),
        (1, VideoCodec::Av1, "vpl"),
        (1, VideoCodec::Hevc, "mf"),
        (1, VideoCodec::H264, "mf"),
    ];
    assert_eq!(expected_a.len(), candidates_a.len());
    for (i, &(luid, codec, api)) in expected_a.iter().enumerate() {
        assert_eq!(luid, candidates_a[i].adapter.luid);
        assert_eq!(codec, candidates_a[i].codec);
        assert_eq!(api, candidates_a[i].api);
    }

    let outputs_b = [make_output(
        0,
        "Display1",
        2,
        GpuDevices::VENDOR_NVIDIA,
        "NVIDIA GeForce RTX 4080",
        0,
    )];
    let available_b = |a: &AdapterInfo, c: VideoCodec, api: &str| {
        matches!(
            (a.luid, c, api),
            (2, VideoCodec::Hevc, "mf") | (2, VideoCodec::H264, "mf")
        )
    };
    let candidates_b = EncoderPlan::candidates(
        std::slice::from_ref(&nvidia),
        &outputs_b,
        Some("auto"),
        Some("auto"),
        available_b,
    );
    let expected_b = [(2i64, VideoCodec::Hevc, "mf"), (2, VideoCodec::H264, "mf")];
    assert_eq!(expected_b.len(), candidates_b.len());
    for (i, &(luid, codec, api)) in expected_b.iter().enumerate() {
        assert_eq!(luid, candidates_b[i].adapter.luid);
        assert_eq!(codec, candidates_b[i].codec);
        assert_eq!(api, candidates_b[i].api);
    }

    let outputs_c = [make_output(
        0,
        "Display1",
        3,
        GpuDevices::VENDOR_AMD,
        "AMD Radeon RX 7900",
        0,
    )];
    let available_c = |a: &AdapterInfo, c: VideoCodec, api: &str| {
        matches!(
            (a.luid, c, api),
            (3, VideoCodec::Av1, "mf") | (3, VideoCodec::Hevc, "mf") | (3, VideoCodec::H264, "mf")
        )
    };
    let candidates_c = EncoderPlan::candidates(
        std::slice::from_ref(&amd),
        &outputs_c,
        Some("auto"),
        Some("auto"),
        available_c,
    );
    let expected_c = [
        (3i64, VideoCodec::Av1, "mf"),
        (3, VideoCodec::Hevc, "mf"),
        (3, VideoCodec::H264, "mf"),
    ];
    assert_eq!(expected_c.len(), candidates_c.len());
    for (i, &(luid, codec, api)) in expected_c.iter().enumerate() {
        assert_eq!(luid, candidates_c[i].adapter.luid);
        assert_eq!(codec, candidates_c[i].codec);
        assert_eq!(api, candidates_c[i].api);
    }

    let candidates_d =
        EncoderPlan::candidates(&adapters, &outputs, Some("auto"), Some("auto"), |_, _, _| false);
    assert!(candidates_d.is_empty());

    let candidates_e1 =
        EncoderPlan::candidates(&adapters, &outputs, Some("geforce"), Some("auto"), available_a);
    let expected_e1 = [
        (2i64, VideoCodec::Hevc, "mf"),
        (2, VideoCodec::H264, "mf"),
        (3, VideoCodec::Hevc, "mf"),
        (3, VideoCodec::H264, "mf"),
        (1, VideoCodec::Av1, "vpl"),
        (1, VideoCodec::Hevc, "mf"),
        (1, VideoCodec::H264, "mf"),
    ];
    assert_eq!(expected_e1.len(), candidates_e1.len());
    for (i, &(luid, codec, api)) in expected_e1.iter().enumerate() {
        assert_eq!(luid, candidates_e1[i].adapter.luid);
        assert_eq!(codec, candidates_e1[i].codec);
        assert_eq!(api, candidates_e1[i].api);
    }

    let candidates_e2 =
        EncoderPlan::candidates(&adapters, &outputs, Some("auto"), Some("h264"), available_a);
    let expected_e2 = [
        (2i64, VideoCodec::H264, "mf"),
        (3, VideoCodec::H264, "mf"),
        (1, VideoCodec::H264, "mf"),
    ];
    assert_eq!(expected_e2.len(), candidates_e2.len());
    for (i, &(luid, codec, api)) in expected_e2.iter().enumerate() {
        assert_eq!(luid, candidates_e2[i].adapter.luid);
        assert_eq!(codec, candidates_e2[i].codec);
        assert_eq!(api, candidates_e2[i].api);
    }
}

#[test]
fn ring_snapshot_drop_unlocks_with_original_length() {
    let _why = br_testwhy::why!("D3 (8bfca25): RingSnapshot::drop passed truncated length to VirtualUnlock instead of original committed length (agents.md 5)");
    let ring = PacketRing::new(64 * 1024, Duration::from_secs(10), true).unwrap();
    let snap = ring.snapshot(0);
    drop(snap);
}

#[test]
fn replay_disable_clears_streams_and_refuses_save() {
    let _why = br_testwhy::why!("D2 (8bfca25): disabling replay kept old ring memory live; configure(enabled=false) must drop streams to 0 bytes and refuse save (agents.md 5)");
    let devices = Arc::new(br_agent::capture::GpuDeviceCache::new());
    let eng = ReplayEngine::new(
        devices,
        Arc::new(Vec::new),
        Arc::new(Vec::new),
    );
    eng.configure(ReplayEngineConfig {
        enabled: false,
        layout: "allMonitors".to_string(),
        fps: 30,
        kbps: 4000,
        seconds: 30,
        encoder: "auto".to_string(),
        encoder_adapter: "auto".to_string(),
        resolution: "source".to_string(),
        scale_percent: 100,
        lock_memory: false,
        uncapped: false,
    });
    let mut out = Vec::new();
    let res = eng.save(&mut out, None, 30);
    assert_eq!(res.unwrap_err(), "Instant replay is off.");
    assert_eq!(eng.ring_bytes(), 0);
}

#[test]
fn a1_paused_replay_range_purge_clears_ring_and_samples() {
    let _why = br_testwhy::why!("PRIVACY / A1 (6b6a810): range purge while capture paused left purged packets and stale samples in replay RAM; purge must wipe both (agents.md 5)");
    use br_agent::capture::{CaptureService, GpuDeviceCache, OutputCapture};
    use br_agent::guardrails::GuardrailService;
    use br_agent::native::qpc;

    let dir = TempDir::new("a1-paused-purge");
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    let patch = serde_json::json!({
        "replay": { "enabled": true, "seconds": 30, "searchable": true, "encryptExports": false }
    });
    assert!(core.settings().try_update(&patch).is_none());

    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );

    let settings_store = core.settings().clone();
    let guard = GuardrailService::new(
        move || settings_store.current(),
        || false,
        Vec::new,
        dir.path(),
    );
    let settings_store2 = core.settings().clone();
    let capture = CaptureService::new(
        Arc::new(move || settings_store2.current()),
        Arc::new(|| true),
        Arc::new(|| true),
        guard,
        None,
        None,
        false,
    );

    let devices = Arc::new(GpuDeviceCache::new());
    let eng = ReplayEngine::new(devices, Arc::new(Vec::new), Arc::new(Vec::new));
    eng.set_paused(true);

    let stream = Arc::new(VideoStream::new("0", 1 << 20, Duration::from_secs(30), false).unwrap());
    let session = stream.begin_session(VideoCodec::Av1, 1280, 720, 30);
    let seq = av1_seq_header_obu();
    let now_qpc = OutputCapture::qpc_100ns(qpc());
    let ten_min_ago_pts = now_qpc - 600 * SEC;
    stream.on_packet(session, &make_av1_frame(&seq, true, 0), ten_min_ago_pts, true);
    stream.on_packet(
        session,
        &make_av1_frame(&seq, false, 1),
        ten_min_ago_pts + SEC / 30,
        false,
    );
    assert_eq!(2, stream.ring().count());
    eng.insert_stream_for_test(stream.clone(), true);
    capture.attach_engine_for_test(eng);
    agent.set_capture_for_test(capture);

    let now = Utc::now();
    let ten_min_ago = now - ChronoDuration::minutes(10);
    agent.sampler_for_test().push_for_test(Sample {
        ts: ten_min_ago,
        monitor: 0,
        app: "notepad".to_string(),
        title: "Secret".to_string(),
        site: String::new(),
        width: 64,
        height: 64,
        bytes: vec![0xAB; 64],
        mime: "image/webp".to_string(),
        grabbed: None,
        masks_age_ms: None,
    });
    assert_eq!(1, agent.sampler_for_test().count());

    agent.on_purged(&PurgeNotice {
        reason: "purge".to_string(),
        ids: Vec::new(),
        from: Some(ten_min_ago - ChronoDuration::minutes(1)),
        to: Some(ten_min_ago + ChronoDuration::minutes(1)),
        newest: Some(ten_min_ago),
        scope: Some("range".to_string()),
    });

    assert_eq!(0, stream.ring().count(), "paused ring must be cleared");
    assert!(
        stream.ring().committed_bytes_all_zero_for_test(),
        "ring memory must be zeroed"
    );
    assert_eq!(
        0,
        agent.sampler_for_test().count(),
        "paused replay samples must be cleared"
    );
    assert!(
        agent.save_replay(&CancelToken::none()).is_err(),
        "replay save after purge must write nothing from the purged range"
    );

    agent.sampler_for_test().push_for_test(Sample {
        ts: ten_min_ago,
        monitor: 0,
        app: "notepad".to_string(),
        title: "Stale".to_string(),
        site: String::new(),
        width: 64,
        height: 64,
        bytes: vec![0xCD; 64],
        mime: "image/webp".to_string(),
        grabbed: None,
        masks_age_ms: None,
    });
    assert_eq!(1, agent.sampler_for_test().count());
    agent.on_purged(&PurgeNotice {
        reason: "purge".to_string(),
        ids: Vec::new(),
        from: Some(now - ChronoDuration::days(2)),
        to: Some(now - ChronoDuration::days(1)),
        newest: Some(now - ChronoDuration::days(1)),
        scope: Some("range".to_string()),
    });
    assert_eq!(
        0,
        agent.sampler_for_test().count(),
        "stale paused sample older than ring window must be dropped on purge"
    );

    agent.shutdown();
    core.shutdown();
}

#[test]
fn rebuilt_ring_with_same_settings_keeps_its_shape_s1_7() {
    let _why = br_testwhy::why!("S1-7 (3227358): PacketRing rounded capacity to whole MiB so same-settings reconfigure always rebuilt and wiped the ring; same_shape must compare requested bytes");
    let want = br_agent::replay::ReplayEngine::ring_capacity(8000, 120) as usize;
    let ring = PacketRing::new(want, Duration::from_secs(120), false).unwrap();
    assert_ne!(want, ring.capacity(), "default capacity is not a whole MiB");
    assert!(ring.same_shape(want, Duration::from_secs(120), false));
    assert!(!ring.same_shape(want, Duration::from_secs(60), false));
    assert!(!ring.same_shape(want, Duration::from_secs(120), true));
    assert!(!ring.same_shape(want * 2, Duration::from_secs(120), false));
}

#[test]
fn pre_pause_gop_is_not_kept_after_a_long_pause_s1_2() {
    let _why = br_testwhy::why!("S1-2 (ed9fc4d): snapshot kept an old pre-pause GOP from before a long pause; eviction must drop stale pre-pause packets when new keyframes arrive");
    let ring = PacketRing::new(1 << 20, Duration::from_secs(10), false).unwrap();
    for i in 0..8i64 {
        ring.write(&packet(50, 1), i * SEC / 4, i % 4 == 0, 0);
    }
    let resume = 1800 * SEC;
    for i in 0..8i64 {
        ring.write(&packet(50, 1), resume + i * SEC / 4, i % 4 == 0, 0);
    }
    assert_eq!(Some(resume), ring.oldest_pts());
    let snap = ring.snapshot(resume + 2 * SEC - 10 * SEC);
    assert_eq!(resume, snap.packets()[0].pts);
}

#[test]
fn export_during_purge_all_returns_purge_refusal_s1_12() {
    let _why = br_testwhy::why!("S1-12 (13f64ff): replay export refused during purge-all must match CommandProcessor::REPLAY_PURGE_REFUSALS so IPC maps it cleanly (agents.md 5)");
    let dir = TempDir::new("s1_12");
    let purging = Arc::new(AtomicBool::new(true));
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(Arc::new(FakeCipher)),
    );
    let p_cb = purging.clone();
    lib.set_purging_all(Some(Arc::new(move || p_cb.load(Ordering::Acquire))));

    let id = new_clip(dir.path());
    let target = dir.path().join("out").join("clip.mp4");
    let err = lib
        .export(&id, &target, &CancelToken::none())
        .expect_err("expected purge refusal");
    assert!(
        matches!(err, AgentError::InvalidOperation(ref m) if br_core::CommandProcessor::REPLAY_PURGE_REFUSALS.contains(&m.as_str())),
        "expected purge refusal, got {err:?}"
    );
    assert!(!target.exists());
}

#[test]
fn duration_not_cached_on_transient_open_failure_s1_16() {
    let _why = br_testwhy::why!("S1-16 (13f64ff): transient file-open error cached 0 ms replay duration permanently; ReplayLibrary must only cache parsed positive duration (agents.md 5)");
    struct FlakyCipher {
        calls: AtomicI32,
        mp4: Vec<u8>,
    }

    impl ReplayBlobCipher for FlakyCipher {
        fn open_write(&self, _path: &Path) -> Result<Box<dyn ReplayBlobWriter>, String> {
            Err("unsupported".to_string())
        }
        fn open_read(&self, _path: &Path) -> Result<Box<dyn Read + Send>, String> {
            if self.calls.fetch_add(1, Ordering::AcqRel) == 0 {
                return Err("temporarily locked".to_string());
            }
            Ok(Box::new(Cursor::new(self.mp4.clone())))
        }
    }

    let mut mvhd = vec![0u8; 32];
    mvhd[0..4].copy_from_slice(&(32u32).to_be_bytes());
    mvhd[4..8].copy_from_slice(b"mvhd");
    mvhd[20..24].copy_from_slice(&(1000u32).to_be_bytes());
    mvhd[24..28].copy_from_slice(&(5000u32).to_be_bytes());
    let mut moov = Vec::new();
    moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
    moov.extend_from_slice(b"moov");
    moov.extend_from_slice(&mvhd);

    let dir = TempDir::new("s1_16");
    let id = new_clip(dir.path());
    let cipher = Arc::new(FlakyCipher {
        calls: AtomicI32::new(0),
        mp4: moov,
    });
    let lib = ReplayLibrary::new(
        dir.path().to_path_buf(),
        Arc::new(Settings::default),
        Some(cipher.clone()),
    );

    let first = lib.find(&id).expect("clip listed");
    assert_eq!(0, first.duration_ms);
    assert_eq!(1, cipher.calls.load(Ordering::Acquire));

    let second = lib.find(&id).expect("clip listed");
    assert_eq!(5000, second.duration_ms);
    assert_eq!(2, cipher.calls.load(Ordering::Acquire));

    let third = lib.find(&id).expect("clip listed");
    assert_eq!(5000, third.duration_ms);
    assert_eq!(2, cipher.calls.load(Ordering::Acquire));
}

fn av1_ring(seq: &[u8], from_s: i64, to_s: i64) -> PacketRing {
    let r = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    for i in from_s * 10..to_s * 10 {
        let key = i % 10 == 0;
        r.write(&make_av1_frame(seq, key, i as u8), 1000 * SEC + i * SEC / 10, key, 0);
    }
    r
}

fn av1_track<'a>(seq: &[u8], samples: &'a dyn PacketSource, width: i32) -> MuxTrack<'a> {
    MuxTrack {
        kind: TrackKind::Video,
        codec: "av01".to_string(),
        video_codec: Some(VideoCodec::Av1),
        width,
        height: 720,
        sample_rate: 0,
        channels: 0,
        config: Av1::build_av1c(seq).unwrap(),
        default_duration_100ns: SEC / 10,
        samples,
        formats: None,
        fps: 0,
    }
}

fn samples_per_fragment(data: &[u8]) -> Vec<u32> {
    Mp4Box::parse(data, 0, data.len())
        .iter()
        .filter(|b| b.ty == "moof")
        .map(|b| {
            let p = b.child("traf").child("trun").offset + 12;
            u32::from_be_bytes(data[p..p + 4].try_into().unwrap())
        })
        .collect()
}

#[test]
fn a_new_monitor_does_not_shorten_the_clip_of_the_others_s21_a4() {
    let _why = br_testwhy::why!("S21-A4: a clip began at the first picture of the newest stream, so 5 s after a monitor was plugged in a 60 s clip had 5 s of every monitor; it begins at the oldest stream, which also stays the first track, and every fragment stays short");
    let seq = av1_seq_header_obu();
    let (old, new) = (av1_ring(&seq, 0, 60), av1_ring(&seq, 55, 60));
    let (old_s, new_s) = (old.snapshot(0), new.snapshot(0));
    let mut data = Vec::new();
    let tracks = [av1_track(&seq, &new_s, 640), av1_track(&seq, &old_s, 1280)];
    assert_eq!(60_000, Fmp4Writer::write(&mut data, &tracks).unwrap());
    let per_fragment = samples_per_fragment(&data);
    assert_eq!(650, per_fragment.iter().sum::<u32>());
    assert!(per_fragment.iter().all(|&n| n <= 20), "{per_fragment:?}");
    let boxes = Mp4Box::parse(&data, 0, data.len());
    let trak = boxes[1].children.iter().find(|b| b.ty == "trak").unwrap();
    let tkhd = trak.child("tkhd").offset + trak.child("tkhd").size;
    let width = u32::from_be_bytes(data[tkhd - 8..tkhd - 4].try_into().unwrap()) >> 16;
    assert_eq!(1280, width, "the player shows the first track");
}

fn sound_track(samples: &dyn PacketSource) -> MuxTrack<'_> {
    MuxTrack {
        kind: TrackKind::Audio,
        codec: "mp4a".to_string(),
        video_codec: None,
        width: 0,
        height: 0,
        sample_rate: 48_000,
        channels: 2,
        config: vec![0x11, 0x90],
        default_duration_100ns: 1024 * SEC / 48_000,
        samples,
        formats: None,
        fps: 0,
    }
}

#[test]
fn black_out_keeps_the_time_line_and_nothing_of_the_picture_d15() {
    let _why = br_testwhy::why!("D-15 (P4): video recorded before a redaction was turned on stayed in the replay buffer; black_out puts the black picture of the same encoder in its place in every stream, also an ended one and one with two formats, wipes the memory and drops late packets, while length, sound and later video stay");
    let seq = av1_seq_header_obu();
    let eng = ReplayEngine::new(
        Arc::new(br_agent::capture::GpuDeviceCache::new()),
        Arc::new(Vec::new),
        Arc::new(Vec::new),
    );
    let black = make_av1_frame(&seq, true, 0xB1);
    let record = |v: &VideoStream, from: i64, count: i64| {
        let s = v.begin_session(VideoCodec::Av1, 1280, 720, 10);
        v.expect_black(from - SEC / 10);
        v.on_packet(s, &black, from - SEC / 10 + 5, true);
        for i in 0..count {
            v.on_packet(s, &make_av1_frame(&seq, i % 10 == 0, 7), from + i * SEC / 10, i % 10 == 0);
        }
        s
    };
    let new = |key: &str| Arc::new(VideoStream::new(key, 1 << 20, Duration::from_secs(60), false).unwrap());
    let (live, ended) = (new("live"), new("ended"));
    record(&live, 1000 * SEC, 105);
    let running = record(&live, 1011 * SEC, 95);
    record(&ended, 1000 * SEC, 43);
    assert_eq!((200, 43), (live.ring().count(), ended.ring().count()), "the black picture itself is not recorded");
    eng.insert_stream_for_test(live.clone(), true);
    eng.insert_stream_for_test(ended.clone(), true);
    let sound = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    for i in 0..(20 * 48_000 / 1024) as i64 {
        sound.write(&[0x21, 0x10, i as u8], 1000 * SEC + i * 1024 * SEC / 48_000, true, 0);
    }
    let clip = || {
        let (a, b, c) = (live.ring().snapshot(0), ended.ring().snapshot(0), sound.snapshot(0));
        let mut data = Vec::new();
        let tracks = [live.to_mux_track(&a).unwrap(), ended.to_mux_track(&b).unwrap(), sound_track(&c)];
        let ms = Fmp4Writer::write(&mut data, &tracks).unwrap();
        (ms, samples_per_fragment(&data))
    };
    let (ms, _) = clip();
    let ends = |v: &VideoStream| (v.ring().oldest_pts(), v.ring().newest_pts());
    let before = (ends(&live), ends(&ended));

    eng.black_out();
    assert_eq!(before, (ends(&live), ends(&ended)));
    for v in [&live, &ended] {
        let s = v.ring().snapshot(0);
        assert!(s.packets().iter().all(|p| p.key && s.data(*p) == black.as_slice()));
        assert!(s.packets().windows(2).all(|w| w[1].pts - w[0].pts <= SEC));
        assert_eq!(s.packets().iter().map(|p| p.length).sum::<usize>(), v.ring().nonzero_span_for_test(), "nothing else is left in memory");
    }
    assert_eq!(2, live.ring().formats_in_use().len());
    let (black_ms, fragments) = clip();
    assert_eq!(ms, black_ms);
    let picture_end = 1020 * SEC + SEC / 2 - 1000 * SEC;
    let sound_frames = (picture_end * 48_000 / SEC + 1023) / 1024;
    assert_eq!(sound_frames as usize, fragments.iter().sum::<u32>() as usize - live.ring().count() - ended.ring().count(), "sound, then silence up to the end of the picture");
    assert!(fragments.iter().all(|&n| n <= 60), "{fragments:?}");

    live.on_packet(running, &make_av1_frame(&seq, true, 7), 1021 * SEC, true);
    assert_eq!(before.0, ends(&live), "a picture still in the old encoder is dropped");
    let count = live.ring().count();
    eng.black_out();
    eng.black_out();
    assert_eq!(count, live.ring().count(), "nothing piles up");

    record(&live, 1022 * SEC, 20);
    assert_eq!(count + 20, live.ring().count(), "later video is recorded as always");
    let s = live.ring().snapshot(0);
    assert!(s.packets()[count..].iter().all(|p| s.data(*p) != black.as_slice()));
}

#[test]
fn black_out_drops_video_without_a_black_picture_d15() {
    let _why = br_testwhy::why!("D-15 (P4): when the encoder never delivered its black picture, or only a normal one arrived in its place, the older video is dropped, never kept and never used as the black picture");
    let seq = av1_seq_header_obu();
    let v = VideoStream::new("0", 1 << 20, Duration::from_secs(60), false).unwrap();
    let s = v.begin_session(VideoCodec::Av1, 1280, 720, 10);
    v.expect_black(1000 * SEC);
    for i in 1..30i64 {
        v.on_packet(s, &make_av1_frame(&seq, i % 10 == 1, 7), 1000 * SEC + i * SEC / 10, i % 10 == 1);
    }
    assert_eq!(29, v.ring().count());
    v.black_out();
    assert_eq!(0, v.ring().count());
    assert!(v.ring().committed_bytes_all_zero_for_test());
}

#[test]
fn a_monitor_that_stopped_early_does_not_make_one_huge_fragment_s21_a4() {
    let _why = br_testwhy::why!("S21-A4: fragments followed only the first video track, so the rest of the clip after its last picture went into one fragment held in memory");
    let seq = av1_seq_header_obu();
    let (short, long) = (av1_ring(&seq, 0, 5), av1_ring(&seq, 0, 60));
    let (short_s, long_s) = (short.snapshot(0), long.snapshot(0));
    let mut data = Vec::new();
    let tracks = [av1_track(&seq, &short_s, 640), av1_track(&seq, &long_s, 1280)];
    assert_eq!(60_000, Fmp4Writer::write(&mut data, &tracks).unwrap());
    let per_fragment = samples_per_fragment(&data);
    assert!(per_fragment.iter().all(|&n| n <= 20), "{per_fragment:?}");
}

#[test]
fn a_bitrate_change_keeps_the_replay_s21_a4() {
    let _why = br_testwhy::why!("S21-A4: a third monitor lowers the bitrate to fit the memory budget, and the new ring size threw away every recorded second; the pictures move to a ring of the new size");
    let window = Duration::from_secs(30);
    let seq = av1_seq_header_obu();
    let old = Arc::new(VideoStream::new("mon:1", 4 << 20, window, false).unwrap());
    let session = old.begin_session(VideoCodec::Av1, 1280, 720, 10);
    for i in 0..200i64 {
        old.on_packet(session, &make_av1_frame(&seq, i % 10 == 0, i as u8), 1000 * SEC + i * SEC / 10, i % 10 == 0);
    }
    let same = stream_for(Some(&old), "mon:1", 4 << 20, window, false).unwrap();
    assert!(Arc::ptr_eq(&old, &same));
    let small = stream_for(Some(&old), "mon:1", 2 << 20, window, false).unwrap();
    assert_eq!(2 << 20, small.ring().capacity(), "the memory budget holds");
    assert_eq!(200, small.ring().count());
    let (a, b) = (old.ring().snapshot(0), small.ring().snapshot(0));
    assert!(a.packets().iter().zip(b.packets()).all(|(x, y)| {
        (x.pts, x.key, x.format) == (y.pts, y.key, y.format) && a.data(*x) == b.data(*y)
    }));
    assert!(small.to_mux_track(&b).is_some(), "old pictures keep their format");
    assert_eq!(session + 1, small.begin_session(VideoCodec::Av1, 1280, 720, 10));
    let other = stream_for(Some(&old), "mon:1", 4 << 20, Duration::from_secs(60), false).unwrap();
    assert_eq!(0, other.ring().count(), "another length starts empty as before");

    let full = VideoStream::new("mon:1", 4 << 20, window, false).unwrap();
    for i in 0..30i64 {
        full.ring().write(&vec![i as u8; 100_000], 1000 * SEC + i * SEC / 10, i % 5 == 0, 1);
    }
    let cut = full.resized(2 << 20).unwrap();
    let newest = |s: &VideoStream| s.ring().snapshot(0).packets().last().map(|p| p.pts);
    assert_eq!(newest(&full), newest(&cut));
    assert!(cut.ring().live_bytes() <= 2 << 20 && cut.ring().count() >= 18);
}

#[test]
fn the_video_of_an_unplugged_monitor_stays_for_the_replay_length() {
    let _why = br_testwhy::why!("A4 rest: with one file part per monitor the video of an unplugged monitor was dropped at once, so a replay saved right after it had lost that monitor; it goes when it is older than the replay length");
    let seq = av1_seq_header_obu();
    let s = VideoStream::new("mon:1", 1 << 20, Duration::from_secs(30), false).unwrap();
    assert!(!still_in_replay("mon:1", &s, 0), "nothing recorded");
    let session = s.begin_session(VideoCodec::Av1, 1280, 720, 10);
    s.on_packet(session, &make_av1_frame(&seq, true, 0), 100 * SEC, true);
    s.on_packet(session, &make_av1_frame(&seq, false, 1), 110 * SEC, false);
    assert!(still_in_replay("mon:1", &s, 110 * SEC));
    assert!(!still_in_replay("mon:1", &s, 110 * SEC + 1));
    assert!(!still_in_replay("canvas", &s, 0), "another layout starts anew");
    s.clear();
    assert!(!still_in_replay("mon:1", &s, 0), "deleted");
}

#[test]
fn a_video_that_ended_before_the_clip_is_left_out_s21_b2_1() {
    let _why = br_testwhy::why!("S21-A B2-1: right after a long pause one monitor still had only old pictures, and a 30 s clip became 607 s long; a video that ended before the wanted time is left out when another one is current");
    let seq = av1_seq_header_obu();
    let now = br_agent::capture::OutputCapture::qpc_100ns(br_agent::native::qpc());
    let stream = |key: &str, ended_s: i64| {
        let v = Arc::new(VideoStream::new(key, 1 << 20, Duration::from_secs(30), false).unwrap());
        let s = v.begin_session(VideoCodec::Av1, 1280, 720, 10);
        for i in 0..100i64 {
            let pts = now - (ended_s + 10) * SEC + i * SEC / 10;
            v.on_packet(s, &make_av1_frame(&seq, i % 10 == 0, i as u8), pts, i % 10 == 0);
        }
        v
    };
    let (stale, current) = (stream("mon:1", 600), stream("mon:2", 0));
    let mut out = Vec::new();
    let ms = ReplayMux::save(&mut out, &[stale.clone(), current], None, 30).unwrap();
    assert!((9_000..=11_000).contains(&ms), "{ms} ms");
    out.clear();
    assert!(ReplayMux::save(&mut out, &[stale], None, 30).is_ok(), "old pictures alone are still saved");
}

#[test]
fn a_picture_lost_in_the_ring_move_takes_its_group_with_it_s21_b2_3() {
    let _why = br_testwhy::why!("S21-A B2-3: a picture that did not fit while the replay moved to a new ring left its followers behind, damaged until the next keyframe; the move goes on at the next keyframe");
    let old = PacketRing::new(4 << 20, Duration::from_secs(30), false).unwrap();
    for (i, len) in [(0i64, 100), (1, 1_500_000), (2, 100), (3, 100), (4, 100)] {
        old.write(&packet(len, i as u8), i * SEC, i != 2 && i != 4, 0);
    }
    let moved = old.resized(1 << 20).unwrap();
    let left: Vec<i64> = moved.snapshot(-1).packets().iter().map(|p| p.pts / SEC).collect();
    assert_eq!(vec![0, 3, 4], left);
}

#[test]
fn a_sample_in_flight_at_lock_is_not_kept_s21() {
    let _why = br_testwhy::why!("S21-A note 1: a replay sample still being read when Windows locked was added after the samples were cleared; samples grabbed before the clear are dropped");
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_cb = clock.clone();
    let r = ReplaySampler::with_clock(Arc::new(move || *clock_cb.lock().unwrap()));
    let start = *clock.lock().unwrap();
    let sample = |ts| Sample {
        ts,
        monitor: 0,
        app: String::new(),
        title: String::new(),
        site: String::new(),
        width: 8,
        height: 8,
        bytes: vec![1; 8],
        mime: "image/webp".to_string(),
        grabbed: None,
        masks_age_ms: None,
    };
    *clock.lock().unwrap() = start + ChronoDuration::seconds(5);
    r.clear();
    r.add(sample(start), 600);
    assert_eq!(0, r.count());
    let longest_hold = KeyframePipeline::HOLD_MAX_AGE_MS / 1000 + 240;
    r.add(sample(start + ChronoDuration::seconds(5 - longest_hold)), 600);
    assert_eq!(0, r.count(), "a held frame read long after the lock");
    r.add(sample(start + ChronoDuration::seconds(6)), 600);
    assert_eq!(1, r.count());
    *clock.lock().unwrap() = start - ChronoDuration::hours(1);
    r.add(sample(start - ChronoDuration::hours(1)), 600);
    assert_eq!(2, r.count(), "samples go on after the clock was set back");
}

#[test]
fn turning_replay_off_gives_the_memory_floor_back_s21() {
    let _why = br_testwhy::why!("S21-A note 3: the memory kept in RAM for the replay stayed reserved after replay was turned off, until a restart");
    use br_agent::security::MemoryIsolation;
    use windows::Win32::System::Memory::GetProcessWorkingSetSizeEx;
    use windows::Win32::System::Threading::GetCurrentProcess;
    let floor = || {
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: the pseudo-handle is always valid and the three out-pointers are live stack values.
        let _ = unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) };
        min
    };
    let cfg = |enabled| ReplayEngineConfig {
        enabled,
        layout: "composited".to_string(),
        fps: 30,
        kbps: 6000,
        seconds: 120,
        encoder: "auto".to_string(),
        encoder_adapter: "auto".to_string(),
        resolution: "native".to_string(),
        scale_percent: 100,
        lock_memory: true,
        uncapped: false,
    };
    let eng = ReplayEngine::new(Arc::new(br_agent::capture::GpuDeviceCache::new()), Arc::new(Vec::new), Arc::new(Vec::new));
    eng.configure(cfg(true));
    eng.start();
    assert!(MemoryIsolation::reserve_replay(120 << 20));
    let high = floor();
    eng.configure(cfg(false));
    assert!(until(|| floor() < high - (64 << 20), Duration::from_secs(5)));
    eng.stop();
}

#[test]
fn a_pause_in_the_sound_is_written_as_silence() {
    let _why = br_testwhy::why!("D-87: a pause over 2 s was one sound sample of several seconds (36 s of a 120 s replay), so programs that ignore sample durations played the sound too early; the pause is now filled with silent frames");
    let ring = PacketRing::new(1 << 20, Duration::ZERO, false).unwrap();
    let frame = 1024 * SEC / 48_000;
    let resume = 10 * frame + 4 * SEC;
    for i in 0..20i64 {
        let at = if i < 10 { i * frame } else { resume + (i - 10) * frame };
        ring.write(&[0x21, 0x10, i as u8], 1000 * SEC + at, true, 0);
    }
    let sound = ring.snapshot(0);
    let mut data = Vec::new();
    Fmp4Writer::write(
        &mut data,
        &[MuxTrack {
            kind: TrackKind::Audio,
            codec: "mp4a".to_string(),
            video_codec: None,
            width: 0,
            height: 0,
            sample_rate: 48_000,
            channels: 2,
            config: vec![0x11, 0x90],
            default_duration_100ns: frame,
            samples: &sound,
            formats: None,
            fps: 0,
        }],
    )
    .unwrap();

    let word = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
    let boxes = Mp4Box::parse(&data, 0, data.len());
    let mut samples = Vec::new();
    for (k, moof) in boxes.iter().enumerate().filter(|(_, b)| b.ty == "moof") {
        let trun = moof.child("traf").child("trun");
        let count = word(trun.offset + 12) as usize;
        let entries: Vec<(u32, u32)> = (0..count)
            .map(|i| trun.offset + 20 + i * 12)
            .map(|at| (word(at), word(at + 4)))
            .collect();
        let bytes: u32 = entries.iter().map(|e| e.1).sum();
        assert_eq!(boxes[k + 1].size, 8 + bytes as usize);
        samples.extend(entries);
    }
    let total: i64 = samples.iter().map(|s| s.0 as i64).sum();
    assert!(samples.iter().all(|s| s.0 < 2048), "a sample is longer than two frames");
    assert!((total - (4 * 48_000 + 20 * 1024)).abs() <= 2, "{total}");
}
