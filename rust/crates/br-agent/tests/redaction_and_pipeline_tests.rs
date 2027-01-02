// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Stage A5 tests: Redactor, RedactionMasks, KeyframePipeline, DescribeRedactor,
//! and capture/keyframe/thumbnail/redaction cases from Sweep2F, Sweep3I, Sweep3J,
//! Sweep3Leak, Sweep4P, Sweep4R, and Sweep5P.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use br_agent::capture::{
    CaptureService, ImageCodec, KeyframeGrab, KeyframePipeline, KeyframeReader, KeyframeRequest,
    KeyframeStore, OcrHealth, OutputCapture, OutputInfo, WorkerKeyframeReader,
};
use br_agent::codecs::Avif;
use br_agent::guardrails::{
    BadgeResult, GuardDecision, GuardReason, GuardSnapshot, GuardrailService, MonitorTop,
    WindowInfo, WindowInspector,
};
use br_agent::host::{AgentHost, AgentOptions, PauseController, gate_signals};
use br_agent::native::{Rect, tick_count64};
use br_agent::privacy::{
    AgentDescribeRedactor, PixelBox, RedactionMasks, RedactionOptions, Redactor,
};
use br_agent::thumbs::{AgentThumbnailer, KeyframeBlobStore};
use br_agent::worker::{WorkerClient, WorkerError, WorkerSupervisor};
use br_contracts::{
    CoreHostOptions, DataPaths, EmbeddingInfo, NewScreenCapture, OcrEntity, OcrLine, OcrResult,
    OcrSettings, PrivacySettings, PurgeScope, ReplaySettings, Settings, WorkerResponse,
};
use br_core::{CancelToken, CoreHost, DescribeRedactor, OutgoingImage, Thumbnailer};
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use common::{
    FakeSampleSink, FakeStore, FakeWorker, SwitchReader, TempDir, ocr_line, until, white_webp,
};

fn decode_pixel_r(webp: &[u8], x: i32, y: i32) -> u8 {
    let (bgra, w, _h) = ImageCodec::decode_bgra(webp, "image/webp").expect("decode webp");
    bgra[((y * w + x) as usize) * 4 + 2]
}

fn white_grab(
    monitor: i32,
    w: i32,
    h: i32,
    secrets: Option<Vec<Rect>>,
    seed: u64,
    fill_half: Option<u8>,
) -> KeyframeGrab {
    let req = KeyframeRequest {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: r"C:\app.exe".to_string(),
        title: "Title".to_string(),
        context: format!("ctx{seed}"),
        force: true,
        max_width: w,
        dirty_min_percent: 0.0,
        site: String::new(),
        keyframe: true,
        replay_sample: false,
        trigger: false,
        secrets,
        bounds: Rect::new(0, 0, w * 2, h * 2),
        mask_only: false,
        foreground: false,
        windows: None,
        titled: Arc::default(),
        hwnd: 0,
    };
    let mut g = KeyframeGrab::alloc(monitor, req, w, h, 0);
    g.pixels_mut().fill(255);
    if let Some(f) = fill_half {
        let half = g.pixels().len() / 2;
        g.pixels_mut()[..half].fill(f);
    }
    g
}

fn non_forced_grab(
    monitor: i32,
    w: i32,
    h: i32,
    fill: u8,
    keyframe: bool,
    sample: bool,
    ts: Option<DateTime<Utc>>,
) -> KeyframeGrab {
    let req = KeyframeRequest {
        ts: ts.unwrap_or_else(Utc::now),
        app: "app".to_string(),
        exe_path: r"C:\app.exe".to_string(),
        title: "Title".to_string(),
        context: "ctx".to_string(),
        force: false,
        max_width: w,
        dirty_min_percent: 0.0,
        site: String::new(),
        keyframe,
        replay_sample: sample,
        trigger: false,
        secrets: None,
        bounds: Rect::new(0, 0, w, h),
        mask_only: false,
        foreground: false,
        windows: None,
        titled: Arc::default(),
        hwnd: 0,
    };
    let mut g = KeyframeGrab::alloc(monitor, req, w, h, 0);
    g.pixels_mut().fill(255);
    let half = g.pixels().len() / 2;
    g.pixels_mut()[..half].fill(fill);
    g
}

fn card_ocr_result(x: i32, y: i32, entities_missing: bool) -> OcrResult {
    let text = "Card: 4111 1111 1111 1111";
    let cuts: Vec<i32> = (0..=text.len()).map(|i| x + (i as i32) * 6).collect();
    OcrResult {
        lines: vec![OcrLine {
            icon_chars: 0,
            text: text.to_string(),
            x,
            y,
            w: (text.len() as i32) * 6,
            h: 20,
            confidence: 0.99,
            cuts,
            edges: Vec::new(),
            entities: None,
        }],
        engine: "fake".to_string(),
        ms: 1.0,
        entities_missing,
        model: None,
    }
}

fn outgoing_white(w: i32, h: i32) -> OutgoingImage {
    OutgoingImage {
        bytes: white_webp(w, h),
        mime: "image/webp".to_string(),
        width: w,
        height: h,
        redacted: false,
    }
}

#[test]
fn defaults_are_the_sensitive_detectors_only() {
    let _why = br_testwhy::why!("documented: default privacy settings enable passwords, cards, IDs, birth dates, and OCR while leaving emails, phones, names, and addresses off (agents.md 3.2)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    assert!(d.passwords && d.cards && d.ids && d.birth_dates);
    assert!(!(d.emails || d.phones || d.names || d.addresses));
    assert!(OcrSettings::default().enabled);
}

#[test]
fn default_detectors() {
    let _why = br_testwhy::why!("PRIVACY: default redaction detectors must scrub Luhn cards, mod-97 IBANs, SSN/CCCD/passports, passwords, API keys, and birth dates without false-matching benign text (agents.md 3.2)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let cases = [
        ("Card 4111 1111 1111 1111 exp 12/29", "Card exp 12/29"),
        ("Visa 4111-1111-1111-1111", "Visa"),
        ("Order 4111 1111 1111 1112", "Order 4111 1111 1111 1112"),
        ("Tracking 1234567890123456", "Tracking 1234567890123456"),
        (
            "IBAN DE89 3704 0044 0532 0130 00 BIC COBADEFFXXX",
            "IBAN BIC COBADEFFXXX",
        ),
        ("GB82 WEST 1234 5698 7654 32", ""),
        ("Ref DE89 3704 0044 0532 0130 01", "Ref DE89"),
        ("Ref DE89 3704 0044 0532 0130 02", "Ref DE89 3704 0044 0532 0130 02"),
        ("SSN 078-05-1120 on file", "SSN on file"),
        ("Số CCCD: 001099012345", "Số CCCD:"),
        ("Passport No. C01X00T47 issued", "Passport No. issued"),
        ("Password: hunter2", "Password:"),
        ("Mật khẩu: abc123!", "Mật khẩu:"),
        (
            "export OPENAI=sk-proj-abcdefghijklmnopqrstuvwx",
            "export OPENAI=",
        ),
        ("Date of birth: 12/03/1990", "Date of birth:"),
        ("Ngày sinh 12 tháng 3 năm 1990", "Ngày sinh"),
        ("生年月日 1990年3月12日", "生年月日"),
        ("Meeting on 12/03/2026", "Meeting on 12/03/2026"),
        ("Pin to taskbar", "Pin to taskbar"),
        ("Forgot password?", "Forgot password?"),
    ];
    for (line, kept) in cases {
        let r = Redactor::apply(&[ocr_line(line, 0, 0, 20, None)], &[], d, "");
        assert_eq!(kept, r.text, "line: {line}");
    }
}

#[test]
fn email_and_phone_detectors() {
    let _why = br_testwhy::why!("PRIVACY: opt-in email and phone redactors must scrub addresses and international/local phone numbers while sparing version strings and timestamps (agents.md 3.2)");
    let cases = [
        ("Mail anna.schmidt@example.de now", "Mail now"),
        ("Call +49 30 1234567 today", "Call today"),
        ("(555) 123-4567", ""),
        ("Điện thoại 0912 345 678", "Điện thoại"),
        ("Build 10.0.26100.4652", "Build 10.0.26100.4652"),
        ("Updated 2026-11-12 10:30", "Updated 2026-11-12 10:30"),
    ];
    for (line, kept) in cases {
        let r = Redactor::apply(
            &[ocr_line(line, 0, 0, 20, None)],
            &[],
            RedactionOptions::ALL,
            "",
        );
        assert_eq!(kept, r.text, "line: {line}");
    }
}

#[test]
fn a_date_joined_to_a_time_is_not_a_phone_number() {
    let _why = br_testwhy::why!("BetterRecall OCR 2.0 drops the space between a date and a time (01.04.202219:29); the phone pattern then hid taskbar and file dates. Phone numbers must stay hidden");
    let kept = |line: &str| Redactor::apply(&[ocr_line(line, 0, 0, 20, None)], &[], RedactionOptions::ALL, "").text;
    for line in [
        "01.04.202219:29",
        "09-10-202605:39",
        "03.07.20266:26",
        "12-31-202423:59",
        "Phone backup 2026-04-2210:42",
        "report.pdf 08.12.202809:43 76 KB",
    ] {
        assert_eq!(line, kept(line));
    }
    for line in ["01.04.202219", "01.04.202229:29", "00.04.202219:29", "0912 345 678:29", "0912.345.678", "01.04.202219:295"] {
        assert_ne!(line, kept(line), "must stay hidden");
    }
}

#[test]
fn label_value_in_the_next_field_to_the_right_or_below() {
    let _why = br_testwhy::why!("PRIVACY: form-field redaction must black out and remove sensitive values in the OCR line immediately to the right of or below a password or birth-date label (agents.md 3.2)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let r = Redactor::apply(
        &[
            ocr_line("Password", 10, 10, 20, None),
            ocr_line("••••••••", 120, 12, 20, None),
            ocr_line("Sign in", 10, 80, 20, None),
            ocr_line("Date of birth", 300, 10, 20, None),
            ocr_line("03/12/1991", 300, 35, 20, None),
        ],
        &[],
        d,
        "",
    );
    assert_eq!("Date of birth\n\nPassword\n\nSign in", r.text);
    assert_eq!(2, r.spans);
    assert!(
        r.boxes
            .iter()
            .any(|b| b.x <= 120 && b.right() >= 200 && b.y <= 12)
    );
    assert!(
        r.boxes
            .iter()
            .any(|b| b.x <= 300 && b.y <= 35 && b.bottom() >= 55)
    );
}

#[test]
fn boxes_follow_character_cuts_with_padding() {
    let _why = br_testwhy::why!("PRIVACY: pixel redaction boxes must follow OCR character cuts expanded by Redactor::PAD on all sides so glyphs are fully blacked out (agents.md 3.2)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let r = Redactor::apply(&[ocr_line("Password: hunter2", 100, 50, 20, None)], &[], d, "");
    assert_eq!(1, r.boxes.len());
    assert_eq!(
        PixelBox::new(
            193 - Redactor::PAD,
            50 - Redactor::PAD,
            77 + 2 * Redactor::PAD,
            20 + 2 * Redactor::PAD
        ),
        r.boxes[0]
    );
}

#[test]
fn boxes_cover_the_first_and_last_character_when_cuts_are_late() {
    let _why = br_testwhy::why!("O-BAR: the black bar over an e-mail address, password or card number left up to half of the first character visible, because text recognition reports characters late in proportion to the line height and the box only added 2 px; the box now reaches a share of the line height into the neighbour character");
    for h in [12, 20, 40, 90] {
        let at = |share: i32| h * share / 100;
        let line = |text: &str, cuts: Vec<i32>| OcrLine {
            icon_chars: 0,
            text: text.to_string(),
            x: 0,
            y: 0,
            w: cuts.iter().copied().max().unwrap_or(0),
            h,
            confidence: 0.99,
            cuts,
            edges: Vec::new(),
            entities: None,
        };
        let (left, right) = (h * 3, h * 5);
        let spaced = line("a bc d", vec![0, left - at(30), left + at(30), h * 4, right - at(8), right + at(30), h * 6]);
        let b = Redactor::span_box(&spaced, 2, 4);
        assert!(b.x <= left && b.right() >= right, "h {h}: spaces, {b:?}");
        assert!(b.x >= left - at(30) - Redactor::PAD, "h {h}: the word before stays, {b:?}");
        assert!(b.right() <= right + at(10) + 1 + Redactor::PAD, "h {h}: the word after stays, {b:?}");
        let marks = line("a:bc,d", vec![0, left - at(20), left + at(45), h * 4, right - at(40), right + at(20), h * 6]);
        let b = Redactor::span_box(&marks, 2, 4);
        assert!(b.x <= left && b.right() >= right, "h {h}: marks, {b:?}");
        assert!(
            b.x >= left - at(20) - Redactor::PAD && b.right() <= right + at(20) + Redactor::PAD,
            "h {h}: at most the mark itself, {b:?}"
        );
        let falling = line("d cb a", spaced.cuts.iter().rev().copied().collect());
        assert_eq!(Redactor::span_box(&spaced, 2, 4), Redactor::span_box(&falling, 2, 4), "h {h}: falling cuts");
    }
}

fn late_line(text: &str, w: i32, h: i32, cuts: Vec<i32>) -> OcrLine {
    OcrLine {
        icon_chars: 0,
        text: text.to_string(),
        x: 0,
        y: 0,
        w,
        h,
        confidence: 0.99,
        cuts,
        edges: Vec::new(),
        entities: None,
    }
}

#[test]
fn boxes_cover_the_first_character_next_to_a_narrow_neighbour() {
    let _why = br_testwhy::why!("O-BAR Y2: a space, colon, dot or bracket with little or no width in the character cuts stopped the black bar at its own late cut, so part of the first character stayed visible; the bar now always reaches a least share of the line height");
    for h in [12, 20, 40, 90] {
        for mark in [' ', ':', '.', '('] {
            for width in [0, 1] {
                let (left, right) = (h * 3, h * 5);
                let near = left + h * 23 / 100;
                let cuts = vec![0, near - width, near, h * 4, right, right + width, h * 6];
                let line = late_line(&format!("a{mark}bc{mark}d"), h * 6, h, cuts.clone());
                let b = Redactor::span_box(&line, 2, 4);
                assert!(b.x <= left && b.right() >= right + h / 10, "h {h} {mark:?} {width}: {b:?}");
                assert!(b.x >= left - h / 20 - 1 - Redactor::PAD, "h {h} {mark:?} {width}: the character before stays, {b:?}");
                let falling = late_line(&format!("d{mark}cb{mark}a"), h * 6, h, cuts.into_iter().rev().collect());
                assert_eq!(b, Redactor::span_box(&falling, 2, 4), "h {h} {mark:?} {width}: falling cuts");
            }
        }
    }
}

#[test]
fn numbers_with_a_long_dash_are_found_and_ranges_are_not() {
    let _why = br_testwhy::why!("O-DASH: text recognition reads some hyphens as longer dashes, so a card number, social security number, id or birth date written with hyphens got no black bar; a long dash between two digits now counts as a hyphen, ranges of years, times and amounts stay readable and a number found without that stays found (D1)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let read = |t: &str| Redactor::apply(&[ocr_line(t, 0, 0, 20, None)], &[], d, "").text;
    for dash in ['\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}', '\u{FE63}', '\u{FF0D}'] {
        for (t, want) in [
            ("pay 5336~6342-7540~1271 now", "pay now"),
            ("pay 5336~6342~7540~1271 now", "pay now"),
            ("by 259~93-4545 from", "by from"),
            ("ID number: 12~3456~789 ok", "ID number: ok"),
            ("Date of birth: 12~03~1991 ok", "Date of birth: ok"),
        ] {
            assert_eq!(want, read(&t.replace('~', &dash.to_string())), "{dash:?} {t}");
        }
        for t in [
            "open 2020~2024 and 2021~2023",
            "from 10:00~12:30 and 14~16",
            "years 2018~2019 2019~2028",
            "pay 4539~5781~2046~9984 now",
            "costs 3000~3500 4000~4502 each",
            "sums 2000000~3000003 total",
            "passport valid 2020~2030",
            "ask~uncharacteristically long words",
            "pages 100~120, 5~6",
        ] {
            let t = t.replace('~', &dash.to_string());
            assert_eq!(t, read(&t), "{dash:?}");
        }
        for (t, want) in [
            ("4111 1111 1111 1111~3", "~3"),
            ("4111 1111 1111 1111~18", "~18"),
            ("26~4111 1111 1111 1111", "26~"),
            ("Date of birth: 5~12-03-1991", "Date of birth:"),
        ] {
            let read = read(&t.replace('~', &dash.to_string()));
            assert_eq!(want.replace('~', &dash.to_string()), read, "{dash:?} {t}: found before, still found");
        }
    }
}

#[test]
fn a_card_number_with_one_lost_digit_is_found() {
    let _why = br_testwhy::why!("O-LOST: text recognition can drop one of several equal digits in a row, so a grouped card number was read with 15 digits and got no black bar; four groups of four with one digit missing now count as a card if repeating a digit of the short group gives a valid number");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let read = |t: &str| Redactor::apply(&[ocr_line(t, 0, 0, 20, None)], &[], d, "").text;
    for (t, want) in [
        ("jungle 4111 1111 1111 111 kettle", "jungle kettle"),
        ("jungle 4111 1111 111 1111 kettle", "jungle kettle"),
        ("jungle 4111 111 1111 1111 kettle", "jungle kettle"),
        ("jungle 555-5555-5555-4444 kettle", "jungle kettle"),
        ("jungle 5555-5555-5555-444, kettle", "jungle , kettle"),
        ("jungle 5555\u{2013}5555-555\u{2014}4444 kettle", "jungle kettle"),
        ("card 4111 1111 1111 111 124 12/27", "card 124 12/27"),
        ("\u{5361}\u{53F7}4111 1111 1111 111\u{6709}\u{6548}", "\u{5361}\u{53F7} \u{6709}\u{6548}"),
        ("4111 1111 1111 1111 123", "123"),
        ("3782 822463 10005", ""),
    ] {
        assert_eq!(want, read(t), "{t}");
    }
    for t in [
        "sum 4111 1111 1111 112 total",
        "sum 1111 1111 1111 111 total",
        "sum 4111-1111 1111 111 total",
        "sum 4111 1111 1111 111 1111 total",
        "sum 4111 1111 1111 111.50 total",
        "sum 0.4111 1111 1111 111 total",
        "hash a4111-1111-1111-111 total",
        "years 2019 2020 2021 202 total",
    ] {
        assert_eq!(t, read(t), "stays readable");
    }
    assert_eq!(vec![(7, 25)], Redactor::string_spans("jungle 4111 1111 111 1111 kettle", d), "one bar over all four groups");
    let title = Redactor::apply(&[], &[], d, "pay 4111 1111 1111 111 now").title;
    assert_eq!("pay now", title);
}

#[test]
fn a_card_number_read_badly_by_windows_is_found() {
    let _why = br_testwhy::why!("R6 Lite card: Windows text recognition lost two or three digits of 4111 1111 1111 1111 and read zeros as letters, so these numbers got no black bar");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let read = |t: &str| Redactor::apply(&[ocr_line(t, 0, 0, 20, None)], &[], d, "").text;
    for t in [
        "4111 1111 1111 11",
        "4111 1111 1111 1",
        "4111 111 1111 111",
        "411 1111 111 1111",
        "4111-1111-1111-11",
        "4\u{f8}12 8888 8888 1881",
        "52e\u{f8} 8282 8282 8210",
        "4917 6100 e\u{f8}ee \u{f8}\u{d8}O\u{f8}",
        "2223 \u{f8}\u{f8}\u{f8}\u{f8} 4841 \u{f8}\u{f8}l\u{f8}",
        "4539 1488 \u{f8}343 6467",
    ] {
        assert_eq!("jungle kettle", read(&format!("jungle {t} kettle")), "{t}");
    }
    for t in [
        "sum 4111 1111 1111 12 total",
        "sum 4111 1111 1111 11 1111 total",
        "sum 4539 148 0343 646 total",
        "sum 4111 1111 1111 11.50 total",
        "code 4o12 8888 8888 1882 total",
        "code 4o12 8888 8888 1881a total",
        "years 2o19 2020 2021 2022 total",
        "some 4ooo easel oooo aloe 1234 total",
    ] {
        assert_eq!(t, read(t), "stays readable");
    }
}

#[test]
fn an_iban_with_one_lost_digit_is_found() {
    let _why = br_testwhy::why!("R5 capture 2: an IBAN read with one digit missing failed its check number and got no black bar; the length per country, the groups of four and the digits now decide");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let read = |t: &str| Redactor::apply(&[ocr_line(t, 0, 0, 20, None)], &[], d, "").text;
    for (t, want) in [
        ("jungle DE89 3704 0044 0532 013 00 kettle", "jungle kettle"),
        ("jungle DE89 370 0044 0532 0130 00 kettle", "jungle kettle"),
        ("jungle DE8 3704 0044 0532 0130 00 kettle", "jungle kettle"),
        ("jungle DE89 3704 0044 0532 0130 0 kettle", "jungle kettle"),
        ("jungle DE8937040044053201300 kettle", "jungle kettle"),
        ("jungle DE89 3704 0044 0532 013 00 BIC COBADEFF", "jungle BIC COBADEFF"),
        ("jungle GB82 WEST 1234 5698 765 32 kettle", "jungle kettle"),
        ("jungle FR14 2004 1010 0505 000 3M02 606 kettle", "jungle kettle"),
        ("jungle NO93 8601 111 947 kettle", "jungle kettle"),
    ] {
        assert_eq!(want, read(t), "{t}");
    }
    for t in [
        "order DE123456789 total",
        "track LV123456789CN total",
        "sum DE12 3456 7890 1234 5678 total",
        "row NO1 23 45 67 89 01 23 total",
        "room SE25 NEXT TRAIN DEPARTS FROM HERE",
        "part DE89370400440532013000417 total",
        "hash BE3C9A7710F24D5 total",
        "code XX89 3704 0044 0532 013 00 total",
    ] {
        assert_eq!(t, read(t), "stays readable");
    }
}

#[test]
fn entities_redact_names_and_addresses_by_setting() {
    let _why = br_testwhy::why!("PRIVACY: NER person and address spans must be redacted only when privacy.redactNames or privacy.redactAddresses is enabled (agents.md 3.2)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let line = ocr_line(
        "Ship to John Carter, 742 Evergreen Terrace",
        0,
        0,
        20,
        Some(vec![
            OcrEntity {
                start: 7,
                length: 12,
                label: "person".to_string(),
                score: 0.9,
            },
            OcrEntity {
                start: 21,
                length: 21,
                label: "address".to_string(),
                score: 0.9,
            },
        ]),
    );
    let mut names = d;
    names.names = true;
    assert_eq!(
        "Ship to , 742 Evergreen Terrace",
        Redactor::apply(std::slice::from_ref(&line), &[], names, "").text
    );
    let mut addr = d;
    addr.addresses = true;
    assert_eq!(
        "Ship to John Carter,",
        Redactor::apply(std::slice::from_ref(&line), &[], addr, "").text
    );
    assert_eq!(
        line.text,
        Redactor::apply(std::slice::from_ref(&line), &[], d, "").text
    );
}

#[test]
fn a1_ner_utf16_offsets_with_astral_characters() {
    let _why = br_testwhy::why!("PRIVACY / A1 (8bfca25): NER UTF-16 offsets shifted past surrogate-pair emojis leaving names unredacted; Redactor must convert UTF-16 code units accurately (agents.md 5)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let mut names = d;
    names.names = true;
    let mut line = ocr_line("😀😀 John Smith", 0, 0, 20, None);
    line.entities = Some(vec![OcrEntity {
        start: 5,
        length: 10,
        label: "person".to_string(),
        score: 0.95,
    }]);

    let res = Redactor::apply(std::slice::from_ref(&line), &[], names, "");
    assert_eq!("😀😀", res.text);
}

#[test]
fn ner_wanted_vs_entities() {
    let _why = br_testwhy::why!("PRIVACY / 8653ab5: ner_wanted() must be true whenever any redaction category is enabled while entities() tracks names and addresses specifically (agents.md 3.2)");
    assert!(!RedactionOptions::NONE.ner_wanted());
    assert!(!RedactionOptions::NONE.entities());

    let mut only_pw = RedactionOptions::NONE;
    only_pw.passwords = true;
    assert!(only_pw.ner_wanted());
    assert!(!only_pw.entities());

    let mut only_names = RedactionOptions::NONE;
    only_names.names = true;
    assert!(only_names.ner_wanted());
    assert!(only_names.entities());
}

#[test]
fn entity_labels_follow_their_own_switch_only() {
    let _why = br_testwhy::why!("PRIVACY / 8653ab5: every NER entity label must obey only its own PrivacySettings switch and ignore unsupported labels like organization (agents.md 3.2)");
    fn single_switch(idx: usize) -> RedactionOptions {
        let mut o = RedactionOptions::NONE;
        match idx {
            0 => o.names = true,
            1 => o.addresses = true,
            2 => o.passwords = true,
            3 => o.cards = true,
            4 => o.ids = true,
            5 => o.birth_dates = true,
            6 => o.emails = true,
            7 => o.phones = true,
            _ => unreachable!(),
        }
        o
    }

    let cases: [(&str, &str, i32, i32, usize, &str); 10] = [
        ("person", "Hi John Carter", 3, 11, 0, "Hi"),
        ("address", "At 742 Evergreen Terrace", 3, 21, 1, "At"),
        ("location", "In Hanoi", 3, 5, 1, "In"),
        ("password", "Secret hunter2", 7, 7, 2, "Secret"),
        ("card", "Pay 4111 1111 1111 1111", 4, 19, 3, "Pay"),
        ("iban", "Acct NL91ABNA0417164300", 5, 18, 4, "Acct"),
        ("id", "Ref AB123456", 4, 8, 4, "Ref"),
        ("birthDate", "Born 12/03/1990", 5, 10, 5, "Born"),
        ("email", "Contact user@local", 8, 10, 6, "Contact"),
        ("phone", "Dial 1234567890", 5, 10, 7, "Dial"),
    ];

    for (label, text, start, length, expected_switch, expected_redacted) in cases {
        let line = ocr_line(
            text,
            0,
            0,
            20,
            Some(vec![OcrEntity {
                start,
                length,
                label: label.to_string(),
                score: 0.95,
            }]),
        );
        assert_eq!(
            text,
            Redactor::apply(std::slice::from_ref(&line), &[], RedactionOptions::NONE, "").text,
            "label={label} with NONE"
        );
        for sw in 0..8 {
            let res = Redactor::apply(std::slice::from_ref(&line), &[], single_switch(sw), "");
            if sw == expected_switch {
                assert_eq!(expected_redacted, res.text, "label={label} with switch {sw}");
            } else {
                assert_eq!(text, res.text, "label={label} with other switch {sw}");
            }
        }
    }

    let unknown = ocr_line(
        "Keep FooBar",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 5,
            length: 6,
            label: "organization".to_string(),
            score: 0.99,
        }]),
    );
    assert_eq!(
        "Keep FooBar",
        Redactor::apply(&[unknown], &[], RedactionOptions::ALL, "").text
    );
}

#[test]
fn entity_deterministic_gates() {
    let _why = br_testwhy::why!("PRIVACY / 8653ab5: NER spans for cards, IBANs, IDs, birth dates, emails, and phones must pass deterministic validation gates to prevent false redactions (agents.md 3.2)");
    let mut cards = RedactionOptions::NONE;
    cards.cards = true;
    let card_line = ocr_line(
        "Card 4111 1111 1111 1111",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 0,
            length: 24,
            label: "card".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!("Card", Redactor::apply(&[card_line], &[], cards, "").text);

    let bad_card = ocr_line(
        "Order 1234 5678",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 0,
            length: 15,
            label: "card".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "Order 1234 5678",
        Redactor::apply(&[bad_card], &[], cards, "").text
    );

    let mut ids = RedactionOptions::NONE;
    ids.ids = true;
    let valid_iban = ocr_line(
        "Acct NL91ABNA0417164300",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 5,
            length: 18,
            label: "iban".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!("Acct", Redactor::apply(&[valid_iban], &[], ids, "").text);

    let invalid_iban = ocr_line(
        "Acct NL91ABNA0417164301",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 5,
            length: 18,
            label: "iban".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "Acct NL91ABNA0417164301",
        Redactor::apply(&[invalid_iban], &[], ids, "").text
    );

    let short_id = ocr_line(
        "Ref AB12",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 4,
            length: 4,
            label: "id".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!("Ref AB12", Redactor::apply(&[short_id], &[], ids, "").text);

    let good_id = ocr_line(
        "Ref AB123456",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 4,
            length: 8,
            label: "id".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!("Ref", Redactor::apply(&[good_id], &[], ids, "").text);

    let mut bday = RedactionOptions::NONE;
    bday.birth_dates = true;
    let bday_line = ocr_line(
        "born 12/03/1990 in Hanoi",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 0,
            length: 24,
            label: "birthDate".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "born in Hanoi",
        Redactor::apply(&[bday_line], &[], bday, "").text
    );

    let bday_unlabeled = ocr_line(
        "note 12/03/1990 in Hanoi",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 0,
            length: 24,
            label: "birthDate".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "note 12/03/1990 in Hanoi",
        Redactor::apply(&[bday_unlabeled], &[], bday, "").text
    );

    let mut emails = RedactionOptions::NONE;
    emails.emails = true;
    let bad_email = ocr_line(
        "Mail not-an-email",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 5,
            length: 12,
            label: "email".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "Mail not-an-email",
        Redactor::apply(&[bad_email], &[], emails, "").text
    );

    let fullwidth_email = ocr_line(
        "Mail user＠local",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 5,
            length: 10,
            label: "email".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "Mail",
        Redactor::apply(&[fullwidth_email], &[], emails, "").text
    );

    let mut phones = RedactionOptions::NONE;
    phones.phones = true;
    let good_phone = ocr_line(
        "0912 345 678",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 0,
            length: 12,
            label: "phone".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!("", Redactor::apply(&[good_phone], &[], phones, "").text);

    let order_num = ocr_line(
        "#1234567890",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 1,
            length: 10,
            label: "phone".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "#1234567890",
        Redactor::apply(&[order_num], &[], phones, "").text
    );

    let short_phone = ocr_line(
        "Call 1234567",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 5,
            length: 7,
            label: "phone".to_string(),
            score: 0.95,
        }]),
    );
    assert_eq!(
        "Call 1234567",
        Redactor::apply(&[short_phone], &[], phones, "").text
    );
}

#[test]
fn entity_and_regex_spans_union_and_merge() {
    let _why = br_testwhy::why!("PRIVACY / 8653ab5: overlapping regex and NER redaction spans must union and merge into one redacted span and one pixel box");
    let mut cards = RedactionOptions::NONE;
    cards.cards = true;

    let regex_only = ocr_line("Card 4111 1111 1111 1111", 0, 0, 20, None);
    let r1 = Redactor::apply(&[regex_only], &[], cards, "");
    assert_eq!("Card", r1.text);
    assert_eq!(1, r1.spans);

    let mut both = RedactionOptions::NONE;
    both.cards = true;
    both.passwords = true;
    let overlap = ocr_line(
        "Card 4111 1111 1111 1111",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 0,
            length: 14,
            label: "password".to_string(),
            score: 0.95,
        }]),
    );
    let r2 = Redactor::apply(&[overlap], &[], both, "");
    assert_eq!("", r2.text);
    assert_eq!(1, r2.spans);
    assert_eq!(1, r2.boxes.len());
}

#[test]
fn entity_utf16_after_emoji_maps_to_right_chars() {
    let _why = br_testwhy::why!("PRIVACY / 8653ab5: NER UTF-16 span offsets following a 4-byte emoji must map to the exact characters without corrupting surrounding text");
    let mut emails = RedactionOptions::NONE;
    emails.emails = true;
    let line = ocr_line(
        "🔑 user@local ok",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 3,
            length: 10,
            label: "email".to_string(),
            score: 0.95,
        }]),
    );
    let res = Redactor::apply(&[line], &[], emails, "");
    assert_eq!("🔑 ok", res.text);
}

#[test]
fn password_fields_black_out_and_drop_the_characters_inside() {
    let _why = br_testwhy::why!("PRIVACY: UIA password field rectangles must be blacked out and any OCR characters inside them dropped, gated by privacy.redactPasswords (agents.md 3.2)");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let field = PixelBox::new(118, 0, 62, 24);
    let line = ocr_line("Login: anna ●●●●●● done", 0, 2, 20, None);
    let r = Redactor::apply(std::slice::from_ref(&line), &[field], d, "");
    assert!(r.boxes.contains(&field));
    assert_eq!("Login: anna done", r.text);
    let mut off = d;
    off.passwords = false;
    assert!(Redactor::apply(&[line], &[field], off, "").boxes.is_empty());
}

#[test]
fn title_gets_the_string_detectors() {
    let _why = br_testwhy::why!("PRIVACY: window titles must run through the active string redaction detectors before storage (agents.md 3.2)");
    let r = Redactor::apply(&[], &[], RedactionOptions::ALL, "Inbox - anna@example.com - Gmail");
    assert_eq!("Inbox - - Gmail", r.title);
}

#[test]
fn reading_order_groups_rows_then_left_to_right() {
    let _why = br_testwhy::why!("documented: OCR lines are grouped into rows top-to-bottom then sorted left-to-right for stored text and form-field matching (agents.md 3.2)");
    let lines = [
        ocr_line("right", 300, 11, 20, None),
        ocr_line("second row", 0, 40, 20, None),
        ocr_line("left", 0, 10, 20, None),
    ];
    let texts: Vec<String> = Redactor::reading_order(&lines)
        .into_iter()
        .map(|l| l.text)
        .collect();
    assert_eq!(vec!["left", "right", "second row"], texts);
    assert_eq!(
        "left\nsecond row\n\nright",
        Redactor::apply(&lines, &[], RedactionOptions::NONE, "").text
    );
}

#[test]
fn checksums() {
    let _why = br_testwhy::why!("PRIVACY / e335b90: Luhn, IBAN mod-97 (rejecting non-ASCII chars without panicking), and card span bounds guard card and bank account redaction (agents.md 5)");
    assert!(Redactor::luhn("4111111111111111"));
    assert!(!Redactor::luhn("4111111111111112"));
    assert_eq!(Some(18), Redactor::iban_span("NL91ABNA0417164300"));
    assert_eq!(Some(22), Redactor::iban_span("NL91 ABNA 0417 1643 00 BIC"));
    assert_eq!(None, Redactor::iban_span("NL91ABNA0417164301"));
    assert_eq!(None, Redactor::iban_span("ZZ91ABNA0417164300"));
    assert_eq!(None, Redactor::iban_span("DE\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}"));
    assert_eq!(None, Redactor::iban_span("DE8\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}\u{1ed1}"));
    assert_eq!(None, Redactor::card_span("41111111111111112"));
    assert_eq!(Some((0, 19)), Redactor::card_span("4111 1111 1111 1111 2"));
}

#[test]
fn keyframe_boxes_map_to_desktop_and_back() {
    let _why = br_testwhy::why!("PRIVACY: RedactionMasks coordinate transforms must map keyframe boxes to virtual-desktop rects and back per monitor with edge clipping (agents.md 3.2)");
    let mon = Rect::new(1920, 0, 1920 + 2560, 1440);
    let d = RedactionMasks::to_desktop(&[PixelBox::new(100, 50, 20, 10)], 1280, 720, mon);
    assert_eq!(1, d.len());
    assert_eq!(Rect::new(1920 + 200, 100, 1920 + 240, 120), d[0]);
    let k = RedactionMasks::to_keyframe(&d, mon, 1280, 720);
    assert_eq!(vec![PixelBox::new(100, 50, 20, 10)], k);
    assert!(RedactionMasks::to_keyframe(&[Rect::new(0, 0, 100, 100)], mon, 1280, 720).is_empty());
    assert_eq!(
        vec![PixelBox::new(0, 0, 5, 5)],
        RedactionMasks::to_keyframe(&[Rect::new(1900, -10, 1930, 10)], mon, 1280, 720)
    );
}

#[test]
fn masks_replace_per_monitor_and_merge_for_the_replay() {
    let _why = br_testwhy::why!("PRIVACY: RedactionMasks replace per monitor, merge with guardrail and password rects for replay, and return MASK_EVERYTHING on closed snapshots (agents.md 3.2)");
    let m = RedactionMasks::new();
    m.set(0, vec![Rect::new(0, 0, 10, 10)]);
    m.set(1, vec![Rect::new(100, 0, 110, 10), Rect::new(120, 0, 130, 10)]);
    assert_eq!(3, m.all().len());
    m.set(1, Vec::new());
    assert_eq!(1, m.all().len());

    let mut snap = GuardSnapshot::closed();
    snap.is_closed_sentinel = false;
    snap.mask_rects = vec![Rect::new(5, 5, 6, 6)];
    snap.secrets = Some(vec![Rect::new(7, 7, 8, 8)]);
    assert_eq!(3, CaptureService::merge_masks(&snap, true, &m.all(), None).len());
    assert_eq!(2, CaptureService::merge_masks(&snap, false, &m.all(), None).len());
    m.clear();
    assert_eq!(snap.mask_rects, CaptureService::merge_masks(&snap, false, &m.all(), None));
    assert_eq!(
        vec![CaptureService::MASK_EVERYTHING],
        CaptureService::merge_masks(&GuardSnapshot::closed(), true, &[], None)
    );
}

#[test]
fn fill_blacks_out_clipped_boxes() {
    let _why = br_testwhy::why!("SAFETY: sole test exercising unsafe RedactionMasks::fill clipping out-of-bounds boxes without writing past the BGRA buffer");
    let mut px = vec![255u8; 8 * 4 * 4];
    // SAFETY: `px` owns `8 * 4 * 4` writable BGRA bytes matching width 8, height 4, and stride 32.
    unsafe {
        RedactionMasks::fill(px.as_mut_ptr(), 8, 4, 32, &[PixelBox::new(6, 2, 10, 10)]);
    }
    assert_eq!(&[0, 0, 0, 255], &px[(2 * 8 + 6) * 4..(2 * 8 + 6) * 4 + 4]);
    assert_eq!(&[0, 0, 0, 255], &px[(3 * 8 + 7) * 4..(3 * 8 + 7) * 4 + 4]);
    assert_eq!(255, px[(2 * 8 + 5) * 4]);
    assert_eq!(255, px[(8 + 6) * 4]);
}

fn run_pipe_once(
    mut s: Settings,
    reader: Arc<dyn KeyframeReader>,
    masks: Arc<RedactionMasks>,
    grab: KeyframeGrab,
    expect_stored: usize,
) -> (Arc<FakeStore>, Arc<KeyframePipeline>) {
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(masks),
        None,
    );
    pipe.post(grab);
    assert!(until(
        || pipe.kept() + pipe.redact_dropped() + pipe.failed() > 0,
        Duration::from_secs(5)
    ));
    assert_eq!(expect_stored, store.inner.lock().unwrap().screens.len());
    (store, pipe)
}

#[test]
fn stored_keyframe_has_black_boxes_and_redacted_text() {
    let _why = br_testwhy::why!("PRIVACY: KeyframePipeline must black out cards, passwords, and UIA password boxes on stored WebP keyframes, strip sensitive text, and update replay masks (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.quality = 95;
    let reader = SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![
                ocr_line("Card: 4111 1111 1111 1111", 10, 10, 20, None),
                ocr_line("Password:", 10, 50, 20, None),
                ocr_line("hunter2", 150, 50, 20, None),
                ocr_line("Meeting notes", 10, 100, 20, None),
            ],
            engine: "onnx".to_string(),
            ms: 5.0,
            entities_missing: false,
            model: None,
        })
    });
    let masks = Arc::new(RedactionMasks::new());
    let (store, pipe) = run_pipe_once(
        s,
        reader.clone(),
        masks.clone(),
        white_grab(0, 400, 200, Some(vec![Rect::new(600, 300, 700, 340)]), 0, None),
        1,
    );
    pipe.stop();
    let cap = store.inner.lock().unwrap().screens.values().next().unwrap().clone();
    assert_eq!(Some("Card:\n\nPassword:\n\nMeeting notes"), cap.text.as_deref());
    assert_eq!(Some(true), *reader.last_entities.lock().unwrap());
    assert!(decode_pixel_r(&cap.image, 100, 20) < 40);
    assert!(decode_pixel_r(&cap.image, 170, 60) < 40);
    assert!(decode_pixel_r(&cap.image, 320, 160) < 40);
    assert!(decode_pixel_r(&cap.image, 40, 110) > 200);
    assert!(decode_pixel_r(&cap.image, 380, 10) > 200);
    let all_masks = masks.all();
    assert!(
        all_masks
            .iter()
            .any(|r| r.left <= 600 && r.right >= 700 && r.top <= 300 && r.bottom >= 340)
    );
    assert_eq!(3, all_masks.len());
}

#[test]
fn avif_keyframe_is_encoded_after_redaction() {
    let _why = br_testwhy::why!("PRIVACY: AVIF encoding must happen after pixel redaction so black boxes are baked into stored AVIF keyframes (agents.md 3.2)");
    if !Avif::try_load() {
        return;
    }
    let mut s = Settings::default();
    s.keyframes.format = "avif".to_string();
    s.keyframes.quality = 95;
    let reader = SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![ocr_line("Card: 4111 1111 1111 1111", 10, 10, 20, None)],
            engine: "onnx".to_string(),
            ms: 5.0,
            entities_missing: false,
            model: None,
        })
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 400, 200, None, 0, None));
    assert!(until(
        || pipe.kept() + pipe.redact_dropped() + pipe.failed() > 0,
        Duration::from_secs(10)
    ));
    pipe.stop();
    let cap = store.inner.lock().unwrap().screens.values().next().unwrap().clone();
    assert_eq!("image/avif", cap.image_mime);
    assert_eq!(Some("Card:"), cap.text.as_deref());
    let (bgra, w, _) = Avif::decode(&cap.image).unwrap();
    assert!(bgra[((20 * w + 100) as usize) * 4 + 2] < 40);
    assert!(bgra[((150 * w + 380) as usize) * 4 + 2] > 200);
}

#[test]
fn replay_sample_is_redacted_and_titled_like_a_keyframe() {
    let _why = br_testwhy::why!("PRIVACY: searchable replay samples must undergo pixel and title redaction before delivery to the sampler without creating a keyframe row (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.quality = 95;
    let reader = SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![ocr_line("Card: 4111 1111 1111 1111", 10, 10, 20, None)],
            engine: "onnx".to_string(),
            ms: 5.0,
            entities_missing: false,
            model: None,
        })
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let sink = FakeSampleSink::new();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_sampler(Some(sink.clone()));
    let mut g = white_grab(0, 400, 200, None, 0, None);
    g.request.keyframe = false;
    g.request.replay_sample = true;
    g.request.title = "Pay 4111 1111 1111 1111".to_string();
    pipe.post(g);
    assert!(until(|| sink.count() > 0, Duration::from_secs(5)));
    pipe.stop();
    assert!(store.inner.lock().unwrap().screens.is_empty());
    let sample = &sink.snapshot()[0];
    assert!(decode_pixel_r(&sample.bytes, 100, 20) < 40);
    assert!(!sample.title.contains("4111"));
}

#[test]
fn ocr_failure_drops_the_keyframe_when_text_redaction_is_on() {
    let _why = br_testwhy::why!("PRIVACY: when any text redactor is enabled, OCR failure must fail closed and drop the keyframe rather than store unredacted pixels (agents.md 3.2)");
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    let (_, pipe) = run_pipe_once(
        Settings::default(),
        reader,
        Arc::new(RedactionMasks::new()),
        white_grab(0, 64, 32, None, 0, None),
        0,
    );
    assert_eq!(1, pipe.redact_dropped());
    pipe.stop();
}

#[test]
fn ocr_failure_stores_without_text_when_no_text_detector_is_on() {
    let _why = br_testwhy::why!("documented: when all text redactors are off, OCR failure still stores the keyframe without OCR text and increments ocr_failed (agents.md 3.2)");
    let mut s = Settings::default();
    s.privacy.redact_passwords = false;
    s.privacy.redact_cards = false;
    s.privacy.redact_ids = false;
    s.privacy.redact_birth_dates = false;
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Reply("Device failed: busy.".to_string())));
    let (store, pipe) = run_pipe_once(
        s,
        reader,
        Arc::new(RedactionMasks::new()),
        white_grab(0, 64, 32, None, 0, None),
        1,
    );
    assert!(store.inner.lock().unwrap().screens.values().next().unwrap().text.is_none());
    assert_eq!(1, pipe.ocr_failed());
    pipe.stop();
}

#[test]
fn a_loading_model_drops_the_screen_and_asks_for_it_again_without_redaction() {
    let _why = br_testwhy::why!("B20-N3: with every text redaction off, a screen read while the OCR model was loading was stored without text for good; it is dropped and grabbed again");
    let mut s = Settings::default();
    s.privacy.redact_passwords = false;
    s.privacy.redact_cards = false;
    s.privacy.redact_ids = false;
    s.privacy.redact_birth_dates = false;
    s.privacy.redact_emails = false;
    s.privacy.redact_phones = false;
    s.privacy.redact_names = false;
    s.privacy.redact_addresses = false;
    let store = FakeStore::new();
    let st_cb = store.clone();
    let asked = Arc::new(Mutex::new(Vec::<i32>::new()));
    let asked_cb = asked.clone();
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model loading: ocr.".to_string()))
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_ocr_dropped(Some(Arc::new(move |m| asked_cb.lock().unwrap().push(m))));
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(
        || pipe.kept() == 1 || asked.lock().unwrap().as_slice() == [0],
        Duration::from_secs(5)
    ));
    assert_eq!(0, pipe.kept());
    assert_eq!(&[0], asked.lock().unwrap().as_slice());

    reader.set_answer(|| Ok(card_ocr_result(10, 10, false)));
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert!(store.inner.lock().unwrap().screens.values().next().unwrap().text.is_some());
    pipe.stop();
}

#[test]
fn missing_ocr_model_drops_the_screen_unless_nothing_is_redacted() {
    let _why = br_testwhy::why!("B17 / user decision 2026-12-23: without the OCR model screens were stored with readable passwords and card numbers; they are dropped while a text redaction is on and stored without text only when every text redaction is off");
    let missing = || SwitchReader::with_answer(|| Err(WorkerError::Reply("Model not installed: ocr.".to_string())));
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(missing()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(until(|| pipe.ocr_unavailable() == 1, Duration::from_secs(5)));
    assert!(pipe.ocr_not_installed());
    assert_eq!(0, pipe.kept());
    assert!(store.inner.lock().unwrap().screens.is_empty());
    pipe.stop();

    let mut open = Settings::default();
    open.privacy.redact_passwords = false;
    open.privacy.redact_cards = false;
    open.privacy.redact_ids = false;
    open.privacy.redact_birth_dates = false;
    open.privacy.redact_emails = false;
    open.privacy.redact_phones = false;
    open.privacy.redact_names = false;
    open.privacy.redact_addresses = false;
    let (store, pipe) = run_pipe_once(
        open,
        missing(),
        Arc::new(RedactionMasks::new()),
        white_grab(0, 64, 32, None, 0, None),
        1,
    );
    assert!(store.inner.lock().unwrap().screens.values().next().unwrap().text.is_none());
    assert_eq!(1, pipe.ocr_unavailable());
    assert!(!pipe.masks_unchecked());
    pipe.stop();
}

#[test]
fn ocr_off_skips_the_worker_and_entities_follow_the_name_setting() {
    let _why = br_testwhy::why!("documented: ocr.enabled = false bypasses the OCR worker completely while enabling redactNames requests NER entities from the worker (agents.md 3.2)");
    let mut s = Settings::default();
    s.ocr.enabled = false;
    let reader = SwitchReader::new();
    let (store, pipe) = run_pipe_once(
        s,
        reader.clone(),
        Arc::new(RedactionMasks::new()),
        white_grab(0, 64, 32, None, 0, None),
        1,
    );
    assert_eq!(0, reader.calls.load(Ordering::Acquire));
    assert!(store.inner.lock().unwrap().screens.values().next().unwrap().text.is_none());
    pipe.stop();

    let mut s2 = Settings::default();
    s2.privacy.redact_names = true;
    let (store2, pipe2) = run_pipe_once(
        s2,
        reader.clone(),
        Arc::new(RedactionMasks::new()),
        white_grab(0, 64, 32, None, 1, None),
        1,
    );
    assert_eq!(Some(true), *reader.last_entities.lock().unwrap());
    assert_eq!(
        Some(""),
        store2.inner.lock().unwrap().screens.values().next().unwrap().text.as_deref()
    );
    pipe2.stop();
}

#[test]
fn card_number_is_blacked_out_and_marked_redacted() {
    let _why = br_testwhy::why!("PRIVACY: AgentDescribeRedactor must black out card numbers on outgoing AI/MCP images and mark them redacted = true (agents.md 3.2)");
    let reader = SwitchReader::with_answer(|| Ok(card_ocr_result(10, 10, false)));
    let r = AgentDescribeRedactor::new(reader.clone(), Arc::new(Settings::default), None, None);
    let outp = r
        .redact("s_1", outgoing_white(200, 60), &CancelToken::none())
        .unwrap();
    assert!(outp.redacted);
    assert_eq!("image/webp", outp.mime);
    assert_eq!(1, reader.calls.load(Ordering::Acquire));
    assert!(decode_pixel_r(&outp.bytes, 100, 20) < 40);
    assert!(decode_pixel_r(&outp.bytes, 20, 20) > 200);
}

#[test]
fn clean_text_goes_out_unchanged_but_checked() {
    let _why = br_testwhy::why!("PRIVACY: AgentDescribeRedactor passes clean images through unchanged while marking redacted = true after OCR verification (agents.md 3.2)");
    let input = outgoing_white(200, 60);
    let reader = SwitchReader::with_answer(|| {
        let text = "Meeting notes";
        let cuts: Vec<i32> = (0..=text.len()).map(|i| 10 + (i as i32) * 6).collect();
        Ok(OcrResult {
            lines: vec![OcrLine {
                icon_chars: 0,
                text: text.to_string(),
                x: 10,
                y: 10,
                w: 78,
                h: 20,
                confidence: 0.99,
                cuts,
                edges: Vec::new(),
                entities: None,
            }],
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    let r = AgentDescribeRedactor::new(reader, Arc::new(Settings::default), None, None);
    let outp = r.redact("s_1", input.clone(), &CancelToken::none()).unwrap();
    assert!(outp.redacted);
    assert_eq!(input.bytes, outp.bytes);
}

#[test]
fn missing_model_or_ocr_off_sends_as_stored_and_says_so() {
    let _why = br_testwhy::why!("PRIVACY: when OCR is off or not installed, AgentDescribeRedactor returns stored bytes with redacted = false so callers know it was not re-checked (agents.md 3.2)");
    let input = outgoing_white(200, 60);
    let missing_r = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model not installed: ocr.".to_string()))
    });
    let a = AgentDescribeRedactor::new(missing_r, Arc::new(Settings::default), None, None)
        .redact("s_1", input.clone(), &CancelToken::none())
        .unwrap();
    assert!(!a.redacted);
    assert_eq!(input.bytes, a.bytes);

    let mut off = Settings::default();
    off.ocr.enabled = false;
    let reader = SwitchReader::with_answer(|| Ok(card_ocr_result(10, 10, false)));
    let b = AgentDescribeRedactor::new(reader.clone(), Arc::new(move || off.clone()), None, None)
        .redact("s_1", input, &CancelToken::none())
        .unwrap();
    assert!(!b.redacted);
    assert_eq!(0, reader.calls.load(Ordering::Acquire));
}

#[test]
fn chat_may_send_its_checked_images() {
    let _why = br_testwhy::why!("PRIVACY: AgentDescribeRedactor::redacts_images() must return true so br-core chat permits sending redacted images (agents.md 3.2)");
    let r: Box<dyn DescribeRedactor> = Box::new(AgentDescribeRedactor::new(
        SwitchReader::new(),
        Arc::new(Settings::default),
        None,
        None,
    ));
    assert!(r.redacts_images());
}

#[test]
fn ocr_failure_blocks_the_send() {
    let _why = br_testwhy::why!("PRIVACY: OCR failure in AgentDescribeRedactor must fail closed and refuse to send an unredacted image to AI or MCP callers (agents.md 3.2)");
    let reader =
        SwitchReader::with_answer(|| Err(WorkerError::Reply("Device failed: x.".to_string())));
    let r = AgentDescribeRedactor::new(reader, Arc::new(Settings::default), None, None);
    let err = r
        .redact("s_1", outgoing_white(200, 60), &CancelToken::none())
        .expect_err("must fail");
    assert!(err.to_string().contains("not sent"));
}

#[test]
fn no_text_detector_on_needs_no_ocr() {
    let _why = br_testwhy::why!("documented: when every text redactor is disabled, AgentDescribeRedactor skips calling the OCR worker and marks the image checked (agents.md 3.2)");
    let mut s = Settings::default();
    s.privacy.redact_passwords = false;
    s.privacy.redact_cards = false;
    s.privacy.redact_ids = false;
    s.privacy.redact_birth_dates = false;
    let reader = SwitchReader::with_answer(|| Ok(card_ocr_result(10, 10, false)));
    let outp = AgentDescribeRedactor::new(reader.clone(), Arc::new(move || s.clone()), None, None)
        .redact("s_1", outgoing_white(200, 60), &CancelToken::none())
        .unwrap();
    assert!(outp.redacted);
    assert_eq!(0, reader.calls.load(Ordering::Acquire));
}

#[test]
fn purged_capture_is_not_served_from_the_thumbnail_cache() {
    let _why = br_testwhy::why!("PRIVACY: clearing the thumbnail cache on purge must ensure a purged capture is never served again from RAM (agents.md 3.2)");
    let store = FakeStore::new();
    let id = store.add_screen(NewScreenCapture {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: String::new(),
        title: "t".to_string(),
        monitor: 0,
        width: 320,
        height: 180,
        d_hash: 0,
        image: white_webp(320, 180),
        image_mime: "image/webp".to_string(),
        keep_keyframe: true,
        site: String::new(),
        change: None,
        switch: false,
        text: None,
        places: None,
        ocr_rev: None,
    });
    let st = store.clone();
    let thumbs = AgentThumbnailer::new(
        Arc::new(move || Some(st.clone() as Arc<dyn KeyframeBlobStore>)),
        Arc::new(Settings::default),
    );
    assert!(thumbs.get_thumb(&id, 160, &CancelToken::none()).is_some());
    store.inner.lock().unwrap().screens.clear();
    thumbs.clear_cache();
    assert!(thumbs.get_thumb(&id, 160, &CancelToken::none()).is_none());
}

#[test]
fn thumbnail_read_while_a_purge_runs_is_not_cached() {
    let _why = br_testwhy::why!("PRIVACY / aafcc58: a thumbnail read racing with a purge clear_cache must not be stored into the thumbnail cache after the purge generation advances");
    let store = FakeStore::new();
    let id = store.add_screen(NewScreenCapture {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: String::new(),
        title: "t".to_string(),
        monitor: 0,
        width: 320,
        height: 180,
        d_hash: 0,
        image: white_webp(320, 180),
        image_mime: "image/webp".to_string(),
        keep_keyframe: true,
        site: String::new(),
        change: None,
        switch: false,
        text: None,
        places: None,
        ocr_rev: None,
    });
    let slot: Arc<Mutex<Option<Arc<AgentThumbnailer>>>> = Arc::new(Mutex::new(None));
    let once = Arc::new(AtomicBool::new(true));
    let slot_cb = slot.clone();
    let st_cb = store.clone();
    let thumbs = Arc::new(AgentThumbnailer::new(
        Arc::new(move || {
            if once.swap(false, Ordering::AcqRel)
                && let Some(ref t) = *slot_cb.lock().unwrap()
            {
                t.clear_cache();
            }
            Some(st_cb.clone() as Arc<dyn KeyframeBlobStore>)
        }),
        Arc::new(Settings::default),
    ));
    *slot.lock().unwrap() = Some(thumbs.clone());
    assert!(thumbs.get_thumb(&id, 160, &CancelToken::none()).is_some());
    assert_eq!(0, thumbs.cache().count());
}

#[test]
fn samples_stop_while_a_pause_stops_keyframes_and_inference() {
    let _why = br_testwhy::why!("documented: CaptureService::sample_due gates replay sampling on replay.enabled, searchable, pause flags, monitor count, and interval (agents.md 3.2)");
    let r = ReplaySettings {
        enabled: true,
        searchable: true,
        sample_seconds: 5,
        ..ReplaySettings::default()
    };
    assert!(CaptureService::sample_due(&r, false, false, 1, 5000, false, 5000));
    assert!(!CaptureService::sample_due(&r, false, true, 1, 5000, false, 5000));
    assert!(!CaptureService::sample_due(&r, true, false, 1, 5000, false, 5000));
    assert!(!CaptureService::sample_due(&r, false, false, 0, 5000, false, 5000));
    assert!(!CaptureService::sample_due(&r, false, false, 1, 4000, false, 5000));
}

#[test]
fn sample_interval_stretches_with_ocr_time() {
    let _why = br_testwhy::why!("P3 (fcf4c4b): replay sample interval scales with measured OCR time x monitor count clamped to [2 s, 60 s] so slow OCR cannot saturate the worker (agents.md 3.2)");
    assert_eq!(15_000, CaptureService::sample_interval_ms(5, 4_000.0, 3));
    assert_eq!(5_000, CaptureService::sample_interval_ms(5, 500.0, 3));
    assert_eq!(60_000, CaptureService::sample_interval_ms(5, 40_000.0, 3));
    assert_eq!(5_000, CaptureService::sample_interval_ms(5, 0.0, 0));
    assert_eq!(2_000, CaptureService::sample_interval_ms(1, f64::NAN, 2));
    assert_eq!(60_000, CaptureService::sample_interval_ms(90, 0.0, 1));

    let r = ReplaySettings {
        enabled: true,
        searchable: true,
        sample_seconds: 5,
        ..ReplaySettings::default()
    };
    let stretched = CaptureService::sample_interval_ms(r.sample_seconds, 4_000.0, 3);
    assert!(!CaptureService::sample_due(&r, false, false, 1, 5_000, false, stretched));
    assert!(CaptureService::sample_due(&r, false, false, 1, 15_000, false, stretched));
}

#[test]
fn ocr_ewma_seeds_then_smooths() {
    let _why = br_testwhy::why!("P3 (fcf4c4b): OCR time EWMA must seed from the first valid sample, smooth with alpha 0.3, and ignore NaN or negative durations");
    assert_eq!(1_000.0, CaptureService::ocr_ewma_ms(0.0, 1_000.0));
    let next = CaptureService::ocr_ewma_ms(1_000.0, 2_000.0);
    assert!((next - 1_300.0).abs() < 1e-9);
    assert_eq!(1_300.0, CaptureService::ocr_ewma_ms(1_300.0, f64::NAN));
    assert_eq!(1_300.0, CaptureService::ocr_ewma_ms(1_300.0, -5.0));
}

fn p3_sample_pipe(
    s: Settings,
    reader: Arc<SwitchReader>,
    masks: Arc<RedactionMasks>,
) -> (Arc<KeyframePipeline>, Arc<FakeSampleSink>) {
    let store = FakeStore::new();
    let st_cb = store.clone();
    let sink = FakeSampleSink::new();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(masks),
        None,
    );
    pipe.set_sampler(Some(sink.clone()));
    (pipe, sink)
}

fn p3_card_reader() -> Arc<SwitchReader> {
    SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![ocr_line("Card: 4111 1111 1111 1111", 10, 10, 20, None)],
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    })
}

fn p3_sample_grab(monitor: i32) -> KeyframeGrab {
    let mut g = white_grab(monitor, 400, 200, None, 1, None);
    g.request.keyframe = false;
    g.request.replay_sample = true;
    g
}

fn p3_read_keyframe(pipe: &KeyframePipeline, reader: &SwitchReader, masks: &RedactionMasks) {
    pipe.post(white_grab(0, 400, 200, None, 0, None));
    assert!(until(
        || !masks.all().is_empty() && reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
}

fn p3_settings() -> Settings {
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    s.keyframes.quality = 95;
    s.ocr.enabled = true;
    s.replay.searchable = true;
    s.replay.sample_seconds = 5;
    s.privacy.redact_cards = true;
    s
}

#[test]
fn sample_skips_ocr_when_monitor_read_recently() {
    let _why = br_testwhy::why!("P3 (6042438): replay samples skip redundant OCR when the monitor's text masks are fresher than sample_seconds while still applying those masks (agents.md 3.2)");
    let reader = p3_card_reader();
    let masks = Arc::new(RedactionMasks::new());
    let (pipe, sink) = p3_sample_pipe(p3_settings(), reader.clone(), masks.clone());
    let times = Arc::new(Mutex::new(Vec::<f64>::new()));
    let times_cb = times.clone();
    pipe.set_ocr_time(Some(Arc::new(move |ms| times_cb.lock().unwrap().push(ms))));
    p3_read_keyframe(&pipe, &reader, &masks);
    pipe.post(white_grab(0, 400, 200, None, 1, None));
    assert!(until(|| pipe.ocr_read() == 2, Duration::from_secs(5)));
    assert_eq!(1, times.lock().unwrap().len());

    pipe.post(p3_sample_grab(0));
    assert!(until(|| sink.count() > 0, Duration::from_secs(5)));
    pipe.stop();
    assert_eq!(2, reader.calls.load(Ordering::Acquire));
    assert_eq!(1, pipe.sample_ocr_skipped());
    assert_eq!(1, times.lock().unwrap().len());
    let sample = &sink.snapshot()[0];
    let age = sample.masks_age_ms.expect("text redaction is on");
    assert!((0..5_000).contains(&age));
    assert!(decode_pixel_r(&sample.bytes, 100, 20) < 40);
    assert!(decode_pixel_r(&sample.bytes, 380, 150) > 200);
}

#[test]
fn time_asleep_does_not_count_as_ocr_time() {
    let _why = br_testwhy::why!("Optiplex hibernate 2026-12-24: a read that was running when the PC went to sleep counted the time asleep, so the average rose to 80 s and replay text was checked every 60 s instead of every 5 s for minutes; the read time comes from the clock that stands still during sleep");
    let reader = p3_card_reader();
    let masks = Arc::new(RedactionMasks::new());
    let (pipe, _sink) = p3_sample_pipe(p3_settings(), reader.clone(), masks.clone());
    let times = Arc::new(Mutex::new(Vec::<f64>::new()));
    let times_cb = times.clone();
    pipe.set_ocr_time(Some(Arc::new(move |ms| times_cb.lock().unwrap().push(ms))));
    p3_read_keyframe(&pipe, &reader, &masks);
    let calls = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let clock = calls.clone();
    pipe.set_awake_clock_for_test(Arc::new(move || clock.fetch_add(1, Ordering::AcqRel) * 40));
    reader.set_delay(Duration::from_millis(400));
    pipe.post(white_grab(0, 400, 200, None, 1, None));
    assert!(until(|| pipe.ocr_read() == 2, Duration::from_secs(5)));
    pipe.stop();
    assert_eq!(vec![40.0], *times.lock().unwrap());
}

#[test]
fn only_a_finished_read_of_a_loaded_model_counts_as_ocr_time() {
    let _why = br_testwhy::why!("B20-N2: failed reads, 'Model loading' answers and the slow first read after a load went into the OCR time estimate, so replay samples came less often; only finished reads after the first one count");
    let failed = || Err(WorkerError::Reply("Device failed: busy.".to_string()));
    let loading = || Err(WorkerError::Reply("Model loading: ocr.".to_string()));
    let good = || Ok(card_ocr_result(10, 10, false));
    let reader = SwitchReader::new();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(p3_settings),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let times = Arc::new(AtomicUsize::new(0));
    let times_cb = times.clone();
    pipe.set_ocr_time(Some(Arc::new(move |_| {
        times_cb.fetch_add(1, Ordering::AcqRel);
    })));
    let mut n = 0;
    let mut read = |ok: bool| {
        n += 1;
        let before = pipe.ocr_read() + pipe.redact_dropped();
        pipe.post(white_grab(0, 64, 32, None, n, None));
        assert!(until(
            || pipe.ocr_read() + pipe.redact_dropped() == before + 1,
            Duration::from_secs(20)
        ));
        assert_eq!(ok, !pipe.masks_unchecked());
        times.load(Ordering::Acquire)
    };
    reader.set_answer(good);
    assert_eq!(0, read(true), "first read of the worker");
    assert_eq!(1, read(true));
    reader.set_answer(failed);
    assert_eq!(1, read(false), "a failed read");
    reader.set_answer(loading);
    assert_eq!(1, read(false), "the model loads again");
    reader.set_answer(good);
    assert_eq!(1, read(true), "first read after that load");
    assert_eq!(2, read(true));
    reader.set_run(2);
    assert_eq!(2, read(true), "first read of the next worker");
    assert_eq!(3, read(true));
    pipe.stop();
}

#[test]
fn sample_reads_when_masks_are_older_than_sample_seconds() {
    let _why = br_testwhy::why!("PRIVACY / P3 (6042438): replay samples must run fresh OCR once cached text masks are older than replay.sampleSeconds (agents.md 3.2)");
    let reader = p3_card_reader();
    let masks = Arc::new(RedactionMasks::new());
    let (pipe, sink) = p3_sample_pipe(p3_settings(), reader.clone(), masks.clone());
    p3_read_keyframe(&pipe, &reader, &masks);
    pipe.set_read_ok_at_for_test(0, tick_count64() - 10_000);

    pipe.post(p3_sample_grab(0));
    assert!(until(|| sink.count() > 0, Duration::from_secs(5)));
    pipe.stop();
    assert_eq!(2, reader.calls.load(Ordering::Acquire));
    assert_eq!(0, pipe.sample_ocr_skipped());
    let sample = &sink.snapshot()[0];
    assert_eq!(Some(0), sample.masks_age_ms);
    assert!(decode_pixel_r(&sample.bytes, 100, 20) < 40);
}

#[test]
fn sample_skips_ocr_without_text_redaction() {
    let _why = br_testwhy::why!("P3 (6042438): replay samples skip worker OCR when all text redactors are turned off (agents.md 3.2)");
    let mut s = p3_settings();
    s.privacy.redact_passwords = false;
    s.privacy.redact_cards = false;
    s.privacy.redact_ids = false;
    s.privacy.redact_birth_dates = false;
    s.privacy.redact_emails = false;
    s.privacy.redact_phones = false;
    s.privacy.redact_names = false;
    s.privacy.redact_addresses = false;
    let reader = p3_card_reader();
    let masks = Arc::new(RedactionMasks::new());
    let (pipe, sink) = p3_sample_pipe(s, reader.clone(), masks);

    pipe.post(p3_sample_grab(0));
    assert!(until(|| sink.count() > 0, Duration::from_secs(5)));
    pipe.stop();
    assert_eq!(0, reader.calls.load(Ordering::Acquire));
    assert_eq!(1, pipe.sample_ocr_skipped());
    assert_eq!(None, sink.snapshot()[0].masks_age_ms);
}

#[test]
fn unchecked_monitor_sample_still_reads() {
    let _why = br_testwhy::why!("PRIVACY / P3 (6042438): replay samples must run OCR when a monitor is marked unchecked even if a prior read happened recently (agents.md 3.2)");
    let reader = p3_card_reader();
    let masks = Arc::new(RedactionMasks::new());
    let (pipe, sink) = p3_sample_pipe(p3_settings(), reader.clone(), masks.clone());
    p3_read_keyframe(&pipe, &reader, &masks);
    pipe.mark_all_unchecked();
    assert!(pipe.monitor_unchecked(0));

    pipe.post(p3_sample_grab(0));
    assert!(until(|| sink.count() > 0, Duration::from_secs(5)));
    pipe.stop();
    assert_eq!(2, reader.calls.load(Ordering::Acquire));
    assert_eq!(0, pipe.sample_ocr_skipped());
    assert_eq!(Some(0), sink.snapshot()[0].masks_age_ms);
    assert!(!pipe.monitor_unchecked(0));
}

#[test]
fn repeated_failures_mark_ocr_failing_and_warn_at_most_every_ten_minutes() {
    let _why = br_testwhy::why!("documented: OcrHealth marks OCR failing after FAILING_AFTER consecutive failures, rate-limits warnings to 10 minutes, and clears on success (agents.md 3.2)");
    let now = Arc::new(AtomicI64::new(0));
    let n1 = now.clone();
    let h = OcrHealth::new(Arc::new(move || n1.load(Ordering::Acquire)));
    for _ in 1..OcrHealth::FAILING_AFTER {
        assert!(!h.failed());
    }
    assert!(!h.failing());
    assert!(h.failed());
    assert!(h.failing());
    assert!(!h.failed());
    now.fetch_add(600_000, Ordering::AcqRel);
    assert!(h.failed());
    assert!(!h.read(false, false));
    assert!(!h.failing());
}

#[test]
fn missing_entities_are_reported_only_when_names_or_addresses_were_asked() {
    let _why = br_testwhy::why!("documented: OcrHealth reports entities_missing only when names or addresses were requested, warns once, and clears when NER returns (agents.md 3.2)");
    let now = Arc::new(AtomicI64::new(0));
    let n1 = now.clone();
    let h = OcrHealth::new(Arc::new(move || n1.load(Ordering::Acquire)));
    assert!(!h.read(false, true));
    assert!(!h.entities_missing());
    assert!(h.read(true, true));
    assert!(h.entities_missing());
    assert!(!h.read(true, true));
    let _ = h.read(true, false);
    assert!(!h.entities_missing());
}

#[test]
fn a_screen_without_text_says_nothing_about_the_name_detector() {
    let _why = br_testwhy::why!("D-36 (0.8.0): the worker answers entitiesMissing=false for a screen without text, so a blank screen ended the warning about readable names and would have ended Ignore; only a read with text counts as a working detector");
    let h = OcrHealth::default();
    let with_text = |missing| card_ocr_result(0, 0, missing);
    let blank = || OcrResult { lines: Vec::new(), ..with_text(false) };
    let _ = h.read_result(true, &with_text(true));
    let _ = h.read_result(true, &blank());
    assert!(h.entities_missing() && !h.take_entities_worked());
    let _ = h.read_result(true, &with_text(false));
    assert!(!h.entities_missing() && h.take_entities_worked() && !h.take_entities_worked());
    let _ = h.read_result(false, &with_text(false));
    assert!(!h.take_entities_worked(), "nobody asked the detector");
}

#[test]
fn persistent_ocr_error_is_reported_instead_of_silently_dropping_every_keyframe() {
    let _why = br_testwhy::why!("aafcc58: repeated OCR device errors silently dropped every keyframe; pipeline must flip ocr_health().failing() after FAILING_AFTER drops");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Device failed: npu.".to_string()))
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    for i in 0..OcrHealth::FAILING_AFTER {
        let before = pipe.redact_dropped();
        pipe.post(white_grab(0, 64, 32, None, i as u64, None));
        assert!(until(|| pipe.redact_dropped() > before, Duration::from_secs(5)));
    }
    pipe.stop();
    assert_eq!(OcrHealth::FAILING_AFTER, pipe.redact_dropped());
    assert!(store.inner.lock().unwrap().screens.is_empty());
    assert!(pipe.ocr_health().failing());
}

#[test]
fn ocr_retry_clears_failing_and_restarts_the_unchecked_warning_delay_but_keeps_masks() {
    let _why = br_testwhy::why!("PRIVACY / 23b6c48: retry_ocr clears failing/entities_missing and resets timeout and warning clock while keeping masks_unchecked until a real read succeeds");
    let s = Settings::default();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Transport("Worker pipe closed.".to_string()))
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    for _ in 0..OcrHealth::FAILING_AFTER {
        let _ = pipe.ocr_health().failed();
    }
    let _ = pipe.ocr_health().read(true, true);
    for _ in 0..OcrHealth::FAILING_AFTER {
        let _ = pipe.ocr_health().failed();
    }
    assert!(pipe.ocr_health().failing());
    assert!(pipe.ocr_health().entities_missing());
    assert!(pipe.masks_unchecked());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert!(pipe.unchecked_for_ms() >= CaptureService::WARN_AFTER_MS);

    pipe.retry_ocr();
    assert!(!pipe.ocr_health().failing());
    assert!(!pipe.ocr_health().entities_missing());
    assert!(pipe.masks_unchecked(), "masks stay until a read really succeeds");
    assert!(pipe.unchecked_for_ms() < CaptureService::WARN_AFTER_MS);
    assert_eq!(KeyframePipeline::OCR_TIMEOUT, pipe.ocr_wait());
    pipe.stop();
}

#[test]
fn broken_name_detector_keeps_storing_with_pattern_redaction() {
    let _why = br_testwhy::why!("PRIVACY: when NER is missing, KeyframePipeline must still run pattern redaction, store keyframes, and flag entities_missing without marking OCR failing (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    s.privacy.redact_names = true;
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![ocr_line("Card: 4111 1111 1111 1111", 10, 10, 20, None)],
            engine: "onnx".to_string(),
            ms: 5.0,
            entities_missing: true,
            model: None,
        })
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 400, 200, None, 1, None));
    assert!(until(
        || pipe.kept() + pipe.redact_dropped() + pipe.failed() > 0,
        Duration::from_secs(5)
    ));
    pipe.stop();
    let cap = store.inner.lock().unwrap().screens.values().next().unwrap().clone();
    assert_eq!(Some("Card:"), cap.text.as_deref());
    assert!(pipe.ocr_health().entities_missing());
    assert!(!pipe.ocr_health().failing());
}

#[test]
fn names_on_with_the_detector_missing_or_present() {
    let _why = br_testwhy::why!("PRIVACY / 77a1eb7: AgentDescribeRedactor must set redacted = false when redactNames is on and NER is missing while still blacking out pattern-matched boxes");
    let cases = [
        (true, true, false),
        (false, true, true),
        (true, false, true),
    ];
    for (names, entities_missing, expect_redacted) in cases {
        let mut s = Settings::default();
        s.privacy.redact_names = names;
        let reader = SwitchReader::with_answer(move || Ok(card_ocr_result(10, 10, entities_missing)));
        let r = AgentDescribeRedactor::new(reader, Arc::new(move || s.clone()), None, None);
        let outp = r
            .redact("s_1", outgoing_white(200, 60), &CancelToken::none())
            .unwrap();
        assert_eq!(
            expect_redacted, outp.redacted,
            "names={names} entities_missing={entities_missing}"
        );
        assert!(decode_pixel_r(&outp.bytes, 100, 20) < 40);
    }
}

#[test]
fn a3_card_followed_or_preceded_by_digits_is_redacted() {
    let _why = br_testwhy::why!("PRIVACY / A3 (aafcc58): card numbers next to expiry, CVV, or order digits were missed by digit boundaries; Redactor must redact the card and keep adjacent digits");
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    let cases = [
        ("4111 1111 1111 1111 12/26", "12/26"),
        ("4111 1111 1111 1111 123", "123"),
        ("4111-1111-1111-1111 07", "07"),
        ("4012-8888-8888-1881 07", "07"),
        ("Order 12 4111 1111 1111 1111", "Order 12"),
        ("Card 5500 0000 0000 0004 123", "Card 123"),
        (
            "Order 4111 1111 1111 1112 12/26",
            "Order 4111 1111 1111 1112 12/26",
        ),
        ("Serial 41111111111111112", "Serial 41111111111111112"),
    ];
    for (line, kept) in cases {
        let r = Redactor::apply(&[ocr_line(line, 0, 0, 20, None)], &[], d, "");
        assert_eq!(kept, r.text, "line: {line}");
        if kept != line {
            assert!(!r.boxes.is_empty());
        }
    }
}

#[test]
fn a3_window_is_the_card_groups_only() {
    let _why = br_testwhy::why!("PRIVACY / A3 (aafcc58): Redactor::card_span must match only the exact Luhn-valid card groups without consuming adjacent numbers");
    assert_eq!(Some((0, 19)), Redactor::card_span("4111 1111 1111 1111 12"));
    assert_eq!(Some((3, 19)), Redactor::card_span("12 4111 1111 1111 1111"));
    assert_eq!(Some((0, 19)), Redactor::card_span("4111 1111 1111 1111"));
    assert_eq!(None, Redactor::card_span("4111 1111 1111 1112 12"));
}

#[test]
fn card_after_order_number_and_two_cards_are_redacted_s2_6() {
    let _why = br_testwhy::why!("PRIVACY / S2-6 (e335b90): a card after an order number or two cards on one line were missed; card_spans must find and redact every valid card (agents.md 5)");
    assert_eq!(vec![(5, 19)], Redactor::card_spans("1234 4111 1111 1111 1111"));
    assert_eq!(
        vec![(0, 19), (20, 19)],
        Redactor::card_spans("4111 1111 1111 1111 5555 5555 5555 4444")
    );
    let d = RedactionOptions::from_privacy(&PrivacySettings::default());
    for (line, kept) in [
        ("Order 1234 4111 1111 1111 1111", "Order 1234"),
        ("Pay 4111 1111 1111 1111 5555 5555 5555 4444", "Pay"),
    ] {
        let r = Redactor::apply(&[ocr_line(line, 0, 0, 20, None)], &[], d, "");
        assert_eq!(kept, r.text, "line: {line}");
        assert!(!r.boxes.is_empty(), "line: {line}");
    }
}

#[test]
fn window_title_loses_what_the_text_loses() {
    let _why = br_testwhy::why!("s20 G8: a password, ID, birth date or name removed from the screen text stayed readable in the window title; the label rules run on the title and values removed from the text are removed from it too");
    let mut o = RedactionOptions::from_privacy(&PrivacySettings::default());
    let title = |lines: &[OcrLine], o: RedactionOptions, t: &str| Redactor::apply(lines, &[], o, t).title;
    assert_eq!("password:", title(&[], o, "password: hunter2x - Notepad"));
    assert_eq!("Passport no: - Notepad", title(&[], o, "Passport no: AB12345 - Notepad"));
    assert_eq!("Reset your password - Example", title(&[], o, "Reset your password - Example"));

    let secret = ocr_line("PIN code: 4711x", 0, 0, 20, None);
    assert_eq!("Door - Notes", title(&[secret], o, "Door 4711x - Notes"));

    let line = ocr_line(
        "Hi John Carter",
        0,
        0,
        20,
        Some(vec![OcrEntity {
            start: 3,
            length: 11,
            label: "person".to_string(),
            score: 0.9,
        }]),
    );
    assert_eq!("Mail to John Carter", title(std::slice::from_ref(&line), o, "Mail to John Carter"));
    o.names = true;
    assert_eq!("Mail to", title(std::slice::from_ref(&line), o, "Mail to John Carter"));
    assert_eq!("John Carters", title(&[line], o, "John Carters"), "whole words only");

    let login = [
        ocr_line("Password", 0, 0, 20, None),
        ocr_line("Sign in", 0, 30, 20, None),
    ];
    assert_eq!("Sign in - Example", title(&login, o, "Sign in - Example"));
}

#[test]
fn napas_troy_and_split_card_numbers_are_removed() {
    let _why = br_testwhy::why!("s20 G10: Napas (9704) and Troy (9792) cards and numbers shown in separate boxes or on two rows stayed readable; both prefixes are accepted and neighbouring digit-only lines are joined before the card check");
    let o = RedactionOptions::from_privacy(&PrivacySettings::default());
    for line in ["9704 3612 3456 7895", "9792000012345677", "9704361234567890120"] {
        let r = Redactor::apply(&[ocr_line(line, 0, 0, 20, None)], &[], o, "");
        assert_eq!("", r.text, "{line}");
    }
    let order = "9812 3612 3456 7894";
    assert_eq!(order, Redactor::apply(&[ocr_line(order, 0, 0, 20, None)], &[], o, "").text);

    let fields: Vec<OcrLine> = ["4111", "1111", "1111", "1111"]
        .iter()
        .enumerate()
        .map(|(i, t)| ocr_line(t, i as i32 * 80, 0, 20, None))
        .collect();
    let r = Redactor::apply(&fields, &[], o, "");
    assert_eq!("", r.text);
    assert_eq!(4, r.boxes.len());

    let rows = [
        ocr_line("BANK", 0, 0, 20, None),
        ocr_line("4111 1111", 0, 30, 20, None),
        ocr_line("1111 1111", 0, 60, 20, None),
        ocr_line("12/29", 0, 90, 20, None),
    ];
    assert_eq!("BANK\n12/29", Redactor::apply(&rows, &[], o, "").text);

    let table: Vec<OcrLine> = ["2021", "2022", "2023", "2024", "4111", "1111", "1111", "1112"]
        .iter()
        .enumerate()
        .map(|(i, t)| ocr_line(t, (i as i32 % 4) * 80, (i as i32 / 4) * 30, 20, None))
        .collect();
    assert_eq!(8, Redactor::apply(&table, &[], o, "").text.lines().filter(|l| !l.is_empty()).count(), "plain numbers stay");
    let mut far = fields;
    far[1].x = 2_000;
    far[2].x = 2_080;
    far[3].x = 2_160;
    assert_eq!(4, Redactor::apply(&far, &[], o, "").text.lines().filter(|l| !l.is_empty()).count(), "not neighbours");
}

fn make_guard() -> Arc<GuardrailService> {
    GuardrailService::new(
        Settings::default,
        || false,
        Vec::new,
        Path::new(r"C:\nowhere\"),
    )
}

fn fresh_snap(per_monitor: HashMap<i32, MonitorTop>, decision: GuardDecision) -> GuardSnapshot {
    let fg = WindowInspector::foreground_root();
    GuardSnapshot {
        taken_at_ms: tick_count64(),
        foreground: WindowInspector::describe(fg),
        decision,
        badge: BadgeResult::NotBrowser,
        any_affinity: false,
        mask_rects: Vec::new(),
        per_monitor,
        site: String::new(),
        secrets: None,
        fg_epoch: 0,
        is_closed_sentinel: false,
        probes_off: false,
    }
}

#[test]
fn a1_stale_snapshot_masks_the_new_foreground_window_not_the_canvas() {
    let _why = br_testwhy::why!("PRIVACY / A1 (aafcc58): on foreground switch before scan finishes, unscanned_foreground_pure must mask only the new window rect (or full screen if bounds missing)");
    let fg_window = WindowInfo {
        hwnd: 42,
        pid: 1,
        exe_path: r"C:\a\app.exe".to_string(),
        title: "App".to_string(),
        class_name: "Cls".to_string(),
    };
    let snap = GuardSnapshot {
        taken_at_ms: tick_count64(),
        foreground: Some(fg_window),
        decision: GuardDecision::ALLOWED,
        badge: BadgeResult::NotBrowser,
        any_affinity: false,
        mask_rects: Vec::new(),
        per_monitor: HashMap::new(),
        site: String::new(),
        secrets: None,
        fg_epoch: 3,
        is_closed_sentinel: false,
        probes_off: false,
    };
    let bounds = Rect::new(100, 100, 900, 700);
    assert!(GuardrailService::unscanned_foreground_pure(&snap, 3, 42, Some(bounds)).is_none());
    assert_eq!(
        Some(bounds),
        GuardrailService::unscanned_foreground_pure(&snap, 4, 42, Some(bounds))
    );
    assert_eq!(
        Some(bounds),
        GuardrailService::unscanned_foreground_pure(&snap, 3, 77, Some(bounds))
    );
    assert_eq!(
        Some(CaptureService::MASK_EVERYTHING),
        GuardrailService::unscanned_foreground_pure(&snap, 4, 77, None)
    );
    assert!(GuardrailService::unscanned_foreground_pure(&snap, 4, 0, None).is_none());
    assert!(
        GuardrailService::unscanned_foreground_pure(&GuardSnapshot::closed(), 4, 77, Some(bounds))
            .is_none()
    );

    let masks = CaptureService::merge_masks(
        &snap,
        false,
        &[],
        GuardrailService::unscanned_foreground_pure(&snap, 4, 77, Some(bounds)),
    );
    assert_eq!(vec![bounds], masks);
    assert!(!masks.contains(&CaptureService::MASK_EVERYTHING));
}

#[test]
fn a1_replay_masks_are_not_empty_while_keyframes_refuse_the_snapshot() {
    let _why = br_testwhy::why!("PRIVACY / A1 (aafcc58): while current_for_keyframe denies a stale snapshot after foreground switch, CaptureService::masks() must still mask the unscanned foreground for replay");
    let guard = make_guard();
    let mut per = HashMap::new();
    per.insert(
        0,
        MonitorTop {
            monitor: 0,
            window: None,
            denied_visible: false,
        },
    );
    let snap = fresh_snap(per, GuardDecision::ALLOWED);
    guard.set_snapshot_for_test(snap.clone());
    guard.on_foreground_event();
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        None,
        None,
        false,
    );
    let kf = guard.current_for_keyframe(2000);
    let masks = cs.masks();
    assert!(!kf.decision.allow);
    if WindowInspector::foreground_root() != 0 {
        assert!(!masks.is_empty());
    }
    let injected = GuardrailService::unscanned_foreground_pure(
        &snap,
        snap.fg_epoch + 1,
        42,
        Some(Rect::new(10, 10, 500, 400)),
    );
    let merged = CaptureService::merge_masks(&snap, false, &[], injected);
    assert!(!merged.is_empty());
}

#[test]
fn a7_snapshot_from_before_a_rebuild_is_not_applied_to_renumbered_monitors() {
    let _why = br_testwhy::why!("PRIVACY / A7 (aafcc58): a guardrail snapshot from before a monitor topology rebuild must not allow keyframes on renumbered monitors");
    let guard = make_guard();
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        None,
        None,
        false,
    );
    let a = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    let b = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 1,
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 1920,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    let b0 = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));

    cs.set_outputs_for_test(vec![a.clone(), b.clone()], true);
    let keys: Vec<i32> = cs.monitor_bounds().into_iter().map(|(k, _)| k).collect();
    let a_top = WindowInfo {
        hwnd: 1,
        pid: 1,
        exe_path: r"C:\a\notepad.exe".to_string(),
        title: "A doc".to_string(),
        class_name: "Notepad".to_string(),
    };
    let mut per = HashMap::new();
    per.insert(
        keys[0],
        MonitorTop {
            monitor: keys[0],
            window: Some(a_top),
            denied_visible: false,
        },
    );
    per.insert(
        keys[1],
        MonitorTop {
            monitor: keys[1],
            window: None,
            denied_visible: true,
        },
    );
    guard.set_snapshot_for_test(fresh_snap(per, GuardDecision::ALLOWED));
    cs.request_keyframes(false, true, false, false);
    assert_eq!(
        Some("A doc"),
        a.pending_keyframe().as_ref().map(|r| r.title.as_str())
    );
    assert!(b.pending_keyframe().is_none());

    cs.set_outputs_for_test(vec![b0.clone()], true);
    cs.request_keyframes(false, true, false, false);
    assert!(b0.pending_keyframe().is_none());
}

#[test]
fn a9_panic_keeps_replay_redaction_masks() {
    let _why = br_testwhy::why!("PRIVACY / A9 (aafcc58): Panic clears rings and pending grabs but must retain RedactionMasks so replay cannot resume with unmasked text");
    let guard = make_guard();
    let mut per = HashMap::new();
    per.insert(
        0,
        MonitorTop {
            monitor: 0,
            window: None,
            denied_visible: false,
        },
    );
    guard.set_snapshot_for_test(fresh_snap(per, GuardDecision::ALLOWED));
    let masks = Arc::new(RedactionMasks::new());
    let kp = KeyframePipeline::new(
        Arc::new(|| None),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        None,
        Some(masks.clone()),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(kp.clone()),
        Some(masks.clone()),
        false,
    );
    let b = Rect::new(100, 100, 400, 130);
    masks.set(0, vec![b]);
    cs.panic();
    assert!(masks.all().contains(&b));
    assert!(cs.masks().contains(&b));
    kp.stop();
}

struct BlockedReader {
    calls: AtomicUsize,
    gate: Mutex<bool>,
    cv: Condvar,
}

impl BlockedReader {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            gate: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn release(&self) {
        *self.gate.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

impl KeyframeReader for BlockedReader {
    fn read(
        &self,
        _bgra: &[u8],
        _width: i32,
        _height: i32,
        _stride: i32,
        _entities: bool,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        let mut g = self.gate.lock().unwrap();
        while !*g && !ct.is_cancelled() {
            let (next, _) = self
                .cv
                .wait_timeout(g, Duration::from_millis(20))
                .unwrap();
            g = next;
        }
        if ct.is_cancelled() {
            return Err(WorkerError::Cancelled);
        }
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    }
}

#[test]
fn grabs_the_full_queue_refuses_are_freed_at_once() {
    let _why = br_testwhy::why!("aafcc58: superseded or queue-full dropped KeyframeGrab pixel buffers leaked RAM; pipeline must drop refused grabs immediately");
    let reader = BlockedReader::new();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(300)),
    );
    let live = Arc::new(AtomicI64::new(0));
    pipe.post(white_grab(0, 64, 32, None, 0, None).with_live_counter(live.clone()));
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
    for i in 1..=20u64 {
        pipe.post(white_grab(0, 64, 32, None, i, None).with_live_counter(live.clone()));
    }
    assert_eq!(0, pipe.dropped());
    assert_eq!(19, pipe.superseded());
    assert_eq!(2, live.load(Ordering::Acquire));
    for m in 1..=7i32 {
        pipe.post(white_grab(m, 64, 32, None, 100 + m as u64, None).with_live_counter(live.clone()));
    }
    assert_eq!(2, pipe.dropped());
    assert_eq!(7, live.load(Ordering::Acquire));
    reader.release();
    pipe.stop();
    assert_eq!(0, live.load(Ordering::Acquire));
}

#[test]
fn grab_in_ocr_during_flush_is_dropped_s1_3() {
    let _why = br_testwhy::why!("PRIVACY / S1-3 (fb506b5): a grab already in worker OCR during Panic or purge flush was stored afterward; flush generation must drop it on return (agents.md 5)");
    let reader = BlockedReader::new();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(300)),
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
    pipe.flush();
    reader.release();
    pipe.post(white_grab(0, 64, 32, None, 2, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) == 2, Duration::from_secs(5)));
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)), "the grab after the flush is kept");
    thread::sleep(Duration::from_millis(100));
    assert_eq!(1, pipe.kept(), "the grab read during the flush must be dropped");
    pipe.stop();
}

#[test]
fn ocr_slower_than_the_timeout_gets_a_longer_wait_and_keyframes_are_kept() {
    let _why = br_testwhy::why!("P1 (8b810a0, aafcc58): OCR slower than initial timeout doubles adaptive wait and recovers the held keyframe instead of dropping it (agents.md 3.2)");
    let reader = SwitchReader::new();
    let (first_wait, read_time) = (Duration::from_millis(400), Duration::from_millis(600));
    reader.next_reads_never_end(1);
    reader.set_delay(read_time);
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(first_wait),
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(
        || pipe.ocr_timeouts() >= 1 && pipe.hold_recovered() == 1 && pipe.kept() == 1,
        Duration::from_secs(90)
    ));
    assert!(pipe.ocr_wait() >= read_time * 2);
    assert_eq!(0, pipe.redact_dropped());
    pipe.post(white_grab(0, 64, 32, None, 2, Some(200)));
    assert!(until(|| pipe.kept() == 2, Duration::from_secs(90)));
    assert_eq!(2, pipe.ocr_read());
    assert_eq!(0, pipe.redact_dropped());
    let cut_off = reader.cut_off_after.lock().unwrap().clone();
    assert!(cut_off.len() as i64 <= pipe.ocr_timeouts(), "a read that ends just as its time is up counts as timed out, not as cut off: {cut_off:?}");
    assert!(cut_off[1..].iter().all(|d| *d >= read_time), "only a stalled PC cuts off another read: {cut_off:?}");
    assert!(pipe.ocr_wait() >= read_time * 2);
    pipe.stop();
}

#[test]
fn a_very_slow_read_is_kept_and_the_replay_is_black_while_it_runs() {
    let _why = br_testwhy::why!("PRIVACY / check 114, 2026-12-30: a screen full of long lines took 111 to 158 s and was never saved with a limit of 120 s; the limit is 240 s now, and new private text must not stay readable in the replay for that long");
    let reader = SwitchReader::new();
    reader.next_reads_never_end(3);
    reader.set_delay(Duration::from_millis(1000));
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_millis(200)),
    );
    for n in 1..=3 {
        pipe.post(white_grab(0, 64, 32, None, n, None));
        assert!(until(|| pipe.ocr_timeouts() >= n as i64, Duration::from_secs(20)));
    }
    pipe.post(white_grab(0, 64, 32, None, 4, None));
    assert!(until(|| pipe.ocr_read() >= 1 && !pipe.masks_unchecked(), Duration::from_secs(60)), "a read longer than four times the usual limit is kept");
    assert_eq!(Duration::from_millis(1600), pipe.ocr_wait());
    let calls = reader.calls.load(Ordering::Acquire);
    pipe.post(white_grab(0, 64, 32, None, 5, Some(200)));
    assert!(until(|| reader.calls.load(Ordering::Acquire) > calls, Duration::from_secs(20)));
    assert!(pipe.masks_unchecked(), "black while the slow read runs");
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(60)), "readable again after it");
    pipe.stop();
}

struct OneAtATimeReader {
    read_time: Duration,
    free_at: Mutex<std::time::Instant>,
}

impl KeyframeReader for OneAtATimeReader {
    fn read(
        &self,
        _bgra: &[u8],
        _width: i32,
        _height: i32,
        _stride: i32,
        _entities: bool,
        ct: &CancelToken,
    ) -> Result<OcrResult, WorkerError> {
        let done_at = {
            let mut free = self.free_at.lock().unwrap();
            *free = (*free).max(std::time::Instant::now()) + self.read_time;
            *free
        };
        if ct.wait_timeout(done_at.saturating_duration_since(std::time::Instant::now())) {
            return Err(WorkerError::Cancelled);
        }
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    }

    fn late_read(&self) -> bool {
        std::time::Instant::now() < *self.free_at.lock().unwrap()
    }
}

#[test]
fn a_read_that_was_given_up_does_not_use_up_the_time_of_the_next_one() {
    let _why = br_testwhy::why!("check 114, 2027-01-02: on a page of long lines each read took about 150 s. Reads that were given up kept running in the worker, so every new read waited behind them, ran out of time too, and no screen was saved for 12 minutes; the next read now waits until the worker is free, and its time starts then");
    let reader = Arc::new(OneAtATimeReader {
        read_time: Duration::from_millis(2600),
        free_at: Mutex::new(std::time::Instant::now()),
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_millis(400)),
    );
    let mut n = 0;
    let kept = until(
        || {
            n += 1;
            pipe.post(white_grab(0, 64, 32, None, n, None));
            std::thread::sleep(Duration::from_millis(100));
            pipe.ocr_read() >= 1
        },
        Duration::from_secs(20),
    );
    assert!(kept, "no screen was read in 20 s, {} reads ran out of time", pipe.ocr_timeouts());
    assert!(pipe.ocr_timeouts() <= 2, "{} reads ran out of time", pipe.ocr_timeouts());
    pipe.stop();
}

#[test]
fn ocr_wait_follows_the_read_time() {
    let _why = br_testwhy::why!("documented: adaptive OCR timeout doubles on timeout up to 240 s (check 114, 2026-12-30: a screen full of long lines took 111 to 158 s on a slow PC and was never saved with 120 s) and shrinks to 2x actual read time floored at base 30 s (agents.md 3.2)");
    let cases = [
        (30, 30, 0, true, 60),
        (30, 60, 0, true, 120),
        (30, 120, 0, true, 240),
        (30, 240, 0, true, 240),
        (30, 240, 158, false, 240),
        (30, 120, 35, false, 70),
        (30, 70, 2, false, 30),
        (30, 30, 90, false, 120),
    ];
    for (base_s, cur_s, took_s, timed_out, expect_s) in cases {
        assert_eq!(
            Duration::from_secs(expect_s),
            KeyframePipeline::next_ocr_wait(
                Duration::from_secs(base_s),
                Duration::from_secs(cur_s),
                Duration::from_secs(took_s),
                timed_out
            )
        );
    }
}

#[test]
fn a_h1_keyframe_in_ocr_during_purge_all_is_not_stored_in_the_new_store() {
    let _why = br_testwhy::why!("PRIVACY / A-H1 (aafcc58): a keyframe in worker OCR when purge_all swaps the store must be discarded instead of written into the new store (agents.md 5)");
    let dir = TempDir::new("s4p-ah1");
    std::fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    core.open_store(&CancelToken::none()).unwrap();

    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let ocr_n = Arc::new(AtomicUsize::new(0));
    let entered_cb = entered.clone();
    let release_cb = release.clone();
    let ocr_cb = ocr_n.clone();

    let worker = FakeWorker::new();
    worker.set_handler(move |req, _| {
        if req.op != "ocr" {
            return None;
        }
        if ocr_cb.fetch_add(1, Ordering::AcqRel) == 0 {
            *entered_cb.0.lock().unwrap() = true;
            entered_cb.1.notify_all();
            let mut g = release_cb.0.lock().unwrap();
            while !*g {
                let (next, _) = release_cb
                    .1
                    .wait_timeout(g, Duration::from_secs(10))
                    .unwrap();
                g = next;
            }
        }
        let mut resp = WorkerResponse::ok(req.id);
        resp.ocr = Some(OcrResult {
            lines: Vec::new(),
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        });
        Some((resp, Vec::new()))
    });
    let sup = WorkerSupervisor::new(worker, dir.path().to_path_buf(), || 600);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let metas = Arc::new(Mutex::new(Vec::new()));
    let metas_cb = metas.clone();
    let core_cb = core.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || core_cb.store().map(|st| st as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(move |m| metas_cb.lock().unwrap().push(m)),
        Some(Arc::new(WorkerKeyframeReader::new(client))),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(20)),
    );

    pipe.post(white_grab(0, 64, 32, None, 0, Some(200)));
    {
        let mut g = entered.0.lock().unwrap();
        while !*g {
            let (next, res) = entered.1.wait_timeout(g, Duration::from_secs(10)).unwrap();
            assert!(!res.timed_out(), "OCR never reached worker");
            g = next;
        }
    }

    core.purge_all(&CancelToken::none());
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    thread::sleep(Duration::from_millis(250));

    let mut post_grab = white_grab(1, 64, 32, None, 1, Some(50));
    post_grab.request.ts = Utc::now() + ChronoDuration::milliseconds(5);
    pipe.post(post_grab);
    assert!(until(|| pipe.kept() >= 1, Duration::from_secs(10)));
    pipe.stop();
    sup.dispose();

    let all = PurgeScope {
        kind: "all".to_string(),
        from: None,
        to: None,
        app: None,
        site: None,
        id: None,
    };
    assert_eq!(1, core.store().unwrap().count_purge(&all).unwrap());
    let ms = metas.lock().unwrap();
    assert_eq!(1, ms.len());
    assert_eq!(1, ms[0].monitor);
    core.shutdown();
}

#[test]
fn c2_th1_masks_are_unchecked_until_ocr_reads_and_again_while_it_fails() {
    let _why = br_testwhy::why!("PRIVACY / C2-TH1 (aafcc58): masks_unchecked must stay true until OCR reads, flip back true on OCR failure while notifying ocr_dropped, and clear on recovery");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::new();
    let dropped = Arc::new(Mutex::new(Vec::<i32>::new()));
    let dropped_cb = dropped.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_ocr_dropped(Some(Arc::new(move |m| dropped_cb.lock().unwrap().push(m))));

    assert!(pipe.masks_unchecked());
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert!(!pipe.masks_unchecked());

    reader.set_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    pipe.post(non_forced_grab(0, 64, 32, 0, true, false, None));
    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));
    assert!(pipe.masks_unchecked());
    assert_eq!(vec![0], *dropped.lock().unwrap());

    reader.set_answer(|| {
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    let calls = reader.calls.load(Ordering::Acquire);
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert_eq!(calls + 1, reader.calls.load(Ordering::Acquire));
    assert_eq!(1, pipe.kept());
    pipe.stop();
}

#[test]
fn ocr_not_installed_keeps_the_text_masks_unchecked() {
    let _why = br_testwhy::why!("B17 / user decision 2026-12-23: C2 (aafcc58) cleared masks_unchecked without the OCR model, so replays showed text nobody had checked; it stays unchecked and the replay stays black");
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model not installed: ocr.".to_string()))
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| pipe.ocr_not_installed(), Duration::from_secs(5)));
    assert!(pipe.masks_unchecked());
    pipe.stop();
}

#[test]
fn c2_sample_grab_with_searchable_off_refreshes_the_masks_only() {
    let _why = br_testwhy::why!("PRIVACY / C2 (aafcc58): with replay.searchable off, sample grabs still run OCR to refresh replay RedactionMasks without storing keyframes or samples");
    let mut s = Settings::default();
    s.replay.searchable = false;
    let store = FakeStore::new();
    let st_cb = store.clone();
    let masks = Arc::new(RedactionMasks::new());
    let reader = SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![ocr_line("Card: 4111 1111 1111 1111", 0, 0, 20, None)],
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    let sink = FakeSampleSink::new();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(masks.clone()),
        None,
    );
    pipe.set_sampler(Some(sink.clone()));
    pipe.post(non_forced_grab(0, 400, 40, 255, false, true, None));
    assert!(until(|| !masks.all().is_empty(), Duration::from_secs(5)));
    assert!(!pipe.masks_unchecked());
    assert!(store.inner.lock().unwrap().screens.is_empty());
    assert_eq!(0, sink.count());
    pipe.stop();
}

#[test]
fn c2_samples_keep_running_through_storage_battery_and_fullscreen_pauses() {
    let _why = br_testwhy::why!("PRIVACY / C2 (aafcc58): storage, battery, and fullscreen pauses stop keyframes while keeping replay mask-refresh samples active; user pause stops both");
    let r = ReplaySettings {
        searchable: false,
        ..ReplaySettings::default()
    };
    assert!(!CaptureService::sample_due(&r, false, false, 1, 5000, false, 5000));
    assert!(CaptureService::sample_due(&r, false, false, 1, 5000, true, 5000));
    assert!(!CaptureService::sample_due(&r, true, false, 1, 5000, true, 5000));

    let p = PauseController::new();
    for why in ["storage", "battery", "fullscreen"] {
        p.set(why, None);
        assert!(p.keyframes_paused());
        assert!(!p.continuous_paused(true));
    }
    p.set("user", None);
    assert!(p.continuous_paused(true));
    assert_eq!(Some("storage".to_string()), p.current().0);
}

#[test]
fn c2_replay_masks_the_foreground_while_text_masks_are_unchecked_and_warns() {
    let _why = br_testwhy::why!("PRIVACY / C2, P9 (aafcc58, efefc81): unchecked text masks black out the foreground in replay and surface Failing or Behind status after configured thresholds");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let s1 = settings.clone();
    let s2 = settings.clone();
    let guard = make_guard();
    let fg_now = WindowInspector::foreground_root();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let reader = SwitchReader::new();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.lock().unwrap().clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s2.lock().unwrap().clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );

    let unchecked_masks = cs.masks();
    assert!(cs.replay_text_state().is_none());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert_eq!(
        Some(br_contracts::ReplayTextReason::Failing),
        cs.replay_text_state().map(|s| s.reason)
    );
    assert!(cs.replay_text_unchecked());

    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    let checked_masks = cs.masks();
    assert!(cs.replay_text_state().is_none());
    assert!(!cs.replay_text_unchecked());
    assert_eq!(checked_masks.len() + 1, unchecked_masks.len());
    let extra = *unchecked_masks.last().unwrap();
    if fg_now == 0 {
        assert_eq!(CaptureService::MASK_EVERYTHING, extra);
    } else {
        assert!(extra.right > extra.left || extra == CaptureService::MASK_EVERYTHING);
    }

    reader.set_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    pipe.post(non_forced_grab(0, 64, 32, 0, true, false, None));
    assert!(until(|| pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(cs.replay_text_state().is_none());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert!(cs.replay_text_state().is_none());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_BEHIND_MS);
    assert_eq!(
        Some(br_contracts::ReplayTextReason::Behind),
        cs.replay_text_state().map(|s| s.reason)
    );
    settings.lock().unwrap().ocr.enabled = false;
    assert!(cs.replay_text_state().is_none());
    assert_eq!(checked_masks.len(), cs.masks().len());
    pipe.stop();
}

fn cover_rig(settings: &Arc<Mutex<Settings>>, reader: &Arc<SwitchReader>) -> (Arc<KeyframePipeline>, Arc<CaptureService>, Arc<GuardrailService>) {
    let (s1, s2) = (settings.clone(), settings.clone());
    let store = FakeStore::new();
    let masks = Arc::new(RedactionMasks::new());
    let guard = make_guard();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(store.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.lock().unwrap().clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(masks.clone()),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s2.lock().unwrap().clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        Some(pipe.clone()),
        Some(masks),
        false,
    );
    (pipe, cs, guard)
}

fn cover_screens(cs: &CaptureService, pipe: &KeyframePipeline, screens: &[(i32, i32)]) {
    let list = screens
        .iter()
        .map(|&(index, left)| {
            Arc::new(OutputCapture::new(
                OutputInfo {
                    index,
                    device_name: format!(r"\\.\DISPLAY{}", index + 1),
                    adapter_luid: 1,
                    vendor_id: 0x8086,
                    adapter_name: "gpu".to_string(),
                    left,
                    top: -40_000,
                    width: 1920,
                    height: 1080,
                    monitor: 0,
                    refresh_hz: 60,
                },
                cs.devices().clone(),
                Arc::new(|_| {}),
            ))
        })
        .collect();
    cs.set_outputs_for_test(list, false);
    pipe.track_monitors(&screens.iter().map(|s| s.0).collect::<Vec<_>>());
}

#[test]
fn a_screen_that_could_not_be_read_is_hidden_as_a_whole() {
    let _why = br_testwhy::why!("O-COVER: after a read that timed out or failed, the replay hid only the window in front, so a small window in front showed the unread page beside it without bars, and a front window on another screen left the unread screen open; the whole screen is hidden until it was read");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let reader = SwitchReader::new();
    let (pipe, cs, guard) = cover_rig(&settings, &reader);
    let masks = || {
        guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
        cs.masks()
    };
    let (left, right) = (Rect::new(-50_000, -40_000, -48_080, -38_920), Rect::new(-48_080, -40_000, -46_160, -38_920));
    let read = |monitor: i32, fill: u8| {
        let calls = reader.calls.load(Ordering::Acquire);
        pipe.post(non_forced_grab(monitor, 64, 32, fill, true, false, None));
        assert!(until(|| reader.calls.load(Ordering::Acquire) > calls, Duration::from_secs(5)));
    };
    let ok = || {
        Ok(OcrResult { lines: Vec::new(), engine: "fake".to_string(), ms: 1.0, entities_missing: false, model: None })
    };
    cover_screens(&cs, &pipe, &[(0, -50_000), (1, -48_080)]);
    read(0, 255);
    read(1, 255);
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(!masks().contains(&left) && !masks().contains(&right), "both read");

    for timed_out in [false, true] {
        reader.set_worker_free(false);
        reader.set_answer(move || Err(if timed_out { WorkerError::Cancelled } else { WorkerError::Transport("Worker pipe closed.".to_string()) }));
        read(1, 10 + u8::from(timed_out));
        assert!(until(|| pipe.monitor_unchecked(1), Duration::from_secs(5)));
        assert!(masks().contains(&right), "timed out {timed_out}: the whole unread screen");
        assert!(!masks().contains(&left), "the read screen stays as it is");
        settings.lock().unwrap().ocr.enabled = false;
        assert!(!masks().contains(&right), "text recognition off");
        settings.lock().unwrap().ocr.enabled = true;
        let before = settings.lock().unwrap().privacy.clone();
        settings.lock().unwrap().privacy = PrivacySettings {
            redact_passwords: false,
            redact_cards: false,
            redact_ids: false,
            redact_birth_dates: false,
            redact_emails: false,
            redact_phones: false,
            redact_names: false,
            redact_addresses: false,
            ..before.clone()
        };
        assert!(!masks().contains(&right), "nothing is to be redacted");
        settings.lock().unwrap().privacy = before;
        assert!(masks().contains(&right));
        reader.set_answer(ok);
        read(1, 100 + u8::from(timed_out));
        assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
        assert!(!masks().contains(&right), "read again");
    }

    reader.set_answer(|| Err(WorkerError::Reply("Model loading: ocr".to_string())));
    read(1, 40);
    assert!(until(|| pipe.monitor_unchecked(1), Duration::from_secs(5)));
    assert!(masks().contains(&right), "the model still loads");
    reader.set_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    read(1, 50);
    assert!(until(|| masks().contains(&right), Duration::from_secs(5)));
    cover_screens(&cs, &pipe, &[(0, -50_000)]);
    assert!(masks().contains(&left) && !masks().contains(&right), "screens are numbered again after one was unplugged");
    cover_screens(&cs, &pipe, &[]);
    assert!(masks().contains(&CaptureService::MASK_EVERYTHING), "no screen is known");
    cover_screens(&cs, &pipe, &[(0, -50_000), (1, -48_080)]);
    assert!(masks().contains(&left) && masks().contains(&right));
    reader.set_answer(ok);
    read(0, 70);
    read(1, 70);
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(!masks().contains(&left) && !masks().contains(&right));
    pipe.mark_all_unchecked();
    assert!(masks().contains(&left) && masks().contains(&right), "all screens are unread again");
    pipe.stop();
}

#[test]
fn an_unread_screen_is_hidden_as_a_whole_after_a_start() {
    let _why = br_testwhy::why!("O-COVER after a start: until the first text read ended, the replay hid only the window in front, so text beside or behind it stayed readable; every unread screen is hidden as a whole");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let (pipe, cs, guard) = cover_rig(&settings, &SwitchReader::new());
    pipe.set_ocr_installed(true);
    let masks = || {
        guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
        cs.masks()
    };
    assert!(masks().contains(&CaptureService::MASK_EVERYTHING), "no screen is known yet");
    cover_screens(&cs, &pipe, &[(0, -50_000), (1, -48_080)]);
    let (left, right) = (Rect::new(-50_000, -40_000, -48_080, -38_920), Rect::new(-48_080, -40_000, -46_160, -38_920));
    assert_eq!(vec![left, right], masks(), "both screens, once each");
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.monitor_unchecked(0), Duration::from_secs(5)));
    assert_eq!(vec![right], masks(), "only the unread one");
    pipe.post(non_forced_grab(1, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(masks().is_empty());
    settings.lock().unwrap().ocr.enabled = false;
    pipe.mark_all_unchecked();
    assert!(masks().is_empty(), "text recognition off");
    pipe.stop();
}

#[test]
fn screens_already_read_are_hidden_again_after_a_rebuild_and_while_text_recognition_starts() {
    let _why = br_testwhy::why!("O-COVER after a start, C3: screens that were read before a display change, or before text recognition started again, hid only the window in front, or nothing while the first read of an already running worker loaded the model; they are hidden as a whole until the new read ends");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let reader = SwitchReader::new();
    let (pipe, cs, guard) = cover_rig(&settings, &reader);
    pipe.set_ocr_installed(true);
    let masks = || {
        guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
        cs.masks()
    };
    let (left, right) = (Rect::new(-50_000, -40_000, -48_080, -38_920), Rect::new(-48_080, -40_000, -46_160, -38_920));
    let read_both = |fill: u8| {
        pipe.post(non_forced_grab(0, 64, 32, fill, true, false, None));
        pipe.post(non_forced_grab(1, 64, 32, fill, true, false, None));
        assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
        assert!(masks().is_empty());
    };
    cover_screens(&cs, &pipe, &[(0, -50_000), (1, -48_080)]);
    read_both(255);
    cover_screens(&cs, &pipe, &[(0, -50_000), (1, -48_080)]);
    assert_eq!(vec![left, right], masks(), "read before the rebuild");
    read_both(10);

    let go = Arc::new(AtomicBool::new(false));
    let hold = |go: Arc<AtomicBool>| move || assert!(until(|| go.load(Ordering::Acquire), Duration::from_secs(10)));
    let wait = hold(go.clone());
    reader.set_ready(false, move |_| {
        wait();
        Ok(0)
    });
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| pipe.worker_starting(), Duration::from_secs(5)));
    pipe.post(non_forced_grab(1, 64, 32, 255, true, false, None));
    assert_eq!(vec![left, right], masks(), "text recognition starts again");
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_STARTING_MS);
    assert_eq!(Some(br_contracts::ReplayTextReason::Starting), cs.replay_text_state().map(|s| s.reason));
    reader.set_is_ready(true);
    go.store(true, Ordering::Release);
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(masks().is_empty());

    reader.set_ready(true, |_| Ok(0));
    go.store(false, Ordering::Release);
    let wait = hold(go.clone());
    reader.set_answer(move || {
        wait();
        Ok(OcrResult { lines: Vec::new(), engine: "fake".to_string(), ms: 1.0, entities_missing: false, model: None })
    });
    reader.set_run(2);
    let calls = reader.calls.load(Ordering::Acquire);
    pipe.post(non_forced_grab(0, 64, 32, 0, true, false, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) > calls, Duration::from_secs(5)));
    pipe.post(non_forced_grab(1, 64, 32, 0, true, false, None));
    assert_eq!(vec![left, right], masks(), "the first read of a new worker");
    go.store(true, Ordering::Release);
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    go.store(false, Ordering::Release);
    let calls = reader.calls.load(Ordering::Acquire);
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) > calls, Duration::from_secs(5)));
    assert!(masks().is_empty(), "later reads of the same worker leave a read screen open");
    go.store(true, Ordering::Release);
    pipe.stop();
}

#[test]
fn a_held_picture_does_not_mark_the_screen_as_read_while_a_newer_one_waits() {
    let _why = br_testwhy::why!("O-LATE: a held picture of page A was read again while page B already waited; that marked the screen as read and the replay showed page B without bars; the screen stays unread until the newer picture was read, which happens next, also on a screen that never stands still");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let (pipe, _cs, _guard) = cover_rig(&settings, &reader);
    pipe.track_monitors(&[0]);
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));

    let empty = || OcrResult { lines: Vec::new(), engine: "fake".to_string(), ms: 1.0, entities_missing: false, model: None };
    let (step, during) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    let (step2, during2, weak) = (step.clone(), during.clone(), Arc::downgrade(&pipe));
    reader.set_answer(move || {
        let p = weak.upgrade().expect("pipeline");
        let n = step2.fetch_add(1, Ordering::AcqRel);
        during2.lock().unwrap().push(p.monitor_unchecked(0));
        if n < 3 {
            p.post(white_grab(0, 64, 32, None, 2 + n as u64, Some(60 * n as u8)));
        }
        Ok(empty())
    });
    reader.set_worker_free(true);
    assert!(until(|| step.load(Ordering::Acquire) == 4, Duration::from_secs(10)));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)), "every picture was read");
    assert_eq!(
        vec![true, true, false, false],
        *during.lock().unwrap(),
        "unread while the held picture and page B are read, then checked although a newer picture always waits"
    );
    assert_eq!(1, pipe.hold_recovered());
    assert!(until(|| pipe.kept() == 4, Duration::from_secs(5)), "all pictures are saved");
    pipe.stop();
}

#[test]
fn replay_stays_black_without_the_ocr_model_and_only_one_banner_says_so() {
    let _why = br_testwhy::why!("B17 / user decision 2026-12-23: without the OCR model replays showed text nobody had checked; the whole picture is masked while a text redaction is on, and the ocr-missing banner replaces the replay text warning");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let s1 = settings.clone();
    let s2 = settings.clone();
    let guard = make_guard();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model not installed: ocr.".to_string()))
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.lock().unwrap().clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s2.lock().unwrap().clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );
    assert_eq!(Some(&CaptureService::MASK_EVERYTHING), cs.masks().last(), "black before the first read");
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| pipe.ocr_not_installed(), Duration::from_secs(5)));
    assert_eq!(Some(&CaptureService::MASK_EVERYTHING), cs.masks().last());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_BEHIND_MS);
    assert!(cs.replay_text_state().is_none());
    reader.set_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    let calls = reader.calls.load(Ordering::Acquire);
    pipe.post(non_forced_grab(0, 64, 32, 0, true, false, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) > calls, Duration::from_secs(5)));
    pipe.stop();
    assert!(pipe.ocr_not_installed(), "another read error does not mean the model is there");
    assert_eq!(Some(&CaptureService::MASK_EVERYTHING), cs.masks().last());
    settings.lock().unwrap().ocr.enabled = false;
    assert!(!cs.masks().contains(&CaptureService::MASK_EVERYTHING));
}

#[test]
fn replay_stays_black_when_windows_ocr_has_no_language() {
    let _why = br_testwhy::why!("B17 / V4: Windows OCR without a usable language counted as a passing failure while our own model was installed, so only the window in front was masked in replays; the whole picture is masked");
    let mut s = Settings::default();
    s.ocr.engine = "windows".to_string();
    let (s1, s2) = (s.clone(), s);
    let guard = make_guard();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.clone()),
        Arc::new(|_| {}),
        Some(SwitchReader::with_answer(|| {
            Err(WorkerError::Reply("Model not installed: windows-ocr.".to_string()))
        })),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_ocr_installed(true);
    let cs = CaptureService::new(
        Arc::new(move || s2.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );
    assert_eq!(Some(&CaptureService::MASK_EVERYTHING), cs.masks().last(), "black before the first read");
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(until(|| pipe.windows_ocr_unusable(), Duration::from_secs(5)));
    assert_eq!(Some(&CaptureService::MASK_EVERYTHING), cs.masks().last());
    assert!(cs.replay_text_state().is_none());
    pipe.stop();
    assert_eq!(0, pipe.kept());
}

#[test]
fn screens_without_text_recognition_are_saved_only_when_the_setting_is_off() {
    let _why = br_testwhy::why!("user decision 2026-12-23: privacy.requireTextRecognition (default on) decides alone whether screens and replays are kept without the OCR model; a passing read error still drops them");
    assert!(Settings::default().privacy.require_text_recognition);
    let mut s = Settings::default();
    s.privacy.require_text_recognition = false;
    let (s1, s2) = (s.clone(), s);
    let guard = make_guard();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model not installed: ocr.".to_string()))
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s2.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert!(pipe.ocr_not_installed() && !pipe.masks_unchecked());
    assert!(!cs.masks().contains(&CaptureService::MASK_EVERYTHING));
    pipe.track_monitors(&[0, 1]);
    pipe.hide_until_read();
    assert_eq!(2, pipe.hidden_monitors().len(), "W2: the model may have been installed since the last try");
    pipe.post(white_grab(0, 64, 32, None, 10, None));
    assert!(until(|| pipe.hidden_monitors().is_empty(), Duration::from_secs(5)), "merge of D-15: a new redaction would keep the replay black for good, because no read ever comes");
    assert!(!cs.masks().contains(&CaptureService::MASK_EVERYTHING));
    assert!(until(|| pipe.kept() == 2, Duration::from_secs(5)));
    let kept = pipe.kept();
    reader.set_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    pipe.post(non_forced_grab(0, 64, 32, 0, true, false, None));
    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));
    assert_eq!(kept, pipe.kept());
    assert_eq!(vec![0], pipe.hidden_monitors(), "O-COVER: a failed read hides the whole screen, and only that one: the screens hidden before the try without the model must not come back");
    assert!(!pipe.ocr_not_installed() && pipe.masks_unchecked(), "dropped screens and an open replay would follow different rules");
    reader.set_answer(|| Err(WorkerError::Reply("Model not installed: ocr.".to_string())));
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| pipe.hidden_monitors().is_empty() && !pipe.masks_unchecked(), Duration::from_secs(5)), "W1: the next try without the model ends it");
    pipe.stop();
}

#[test]
fn th1_retry_reaches_the_output_of_that_monitor() {
    let _why = br_testwhy::why!("TH1 (aafcc58): an OCR drop on monitor 1 must set the keyframe retry flag on monitor 1's OutputCapture only and not on monitor 0");
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Transport("down".to_string())));
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        make_guard(),
        Some(pipe.clone()),
        None,
        false,
    );
    let a = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    let b = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 1,
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 1920,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    cs.set_outputs_for_test(vec![a.clone(), b.clone()], false);
    pipe.post(white_grab(1, 64, 32, None, 0, None));
    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));
    assert!(!a.is_retry_keyframe_set());
    assert!(b.is_retry_keyframe_set());
    pipe.stop();
}

#[test]
fn th2_a_cold_worker_start_is_not_counted_as_slow_ocr() {
    let _why = br_testwhy::why!("TH2 (aafcc58): waiting for a cold worker startup must not trigger an OCR timeout or inflate adaptive ocr_wait()");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::new();
    reader.set_ready(false, |ct| {
        if ct.wait_timeout(Duration::from_millis(450)) {
            return Err(WorkerError::Cancelled);
        }
        Ok(0)
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_millis(200)),
    );
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(
        || pipe.kept() + pipe.redact_dropped() > 0,
        Duration::from_secs(5)
    ));
    assert_eq!(1, pipe.kept());
    assert_eq!(0, pipe.redact_dropped());
    assert_eq!(Duration::from_millis(200), pipe.ocr_wait());
    pipe.stop();
}

#[test]
fn am6_describe_waits_as_long_as_keyframe_ocr_and_not_for_the_worker_start() {
    let _why = br_testwhy::why!("AM6 (aafcc58): AgentDescribeRedactor inherits adaptive keyframe OCR wait without counting worker start time and distinguishes TIMED_OUT vs BUSY");
    let reader = SwitchReader::with_answer(|| Ok(card_ocr_result(10, 10, false)));
    reader.set_delay(Duration::from_millis(350));
    reader.set_ready(false, |ct| {
        if ct.wait_timeout(Duration::from_millis(350)) {
            return Err(WorkerError::Cancelled);
        }
        Ok(0)
    });
    let adaptive = AgentDescribeRedactor::new(
        reader.clone(),
        Arc::new(Settings::default),
        None,
        Some(Arc::new(|| Duration::from_secs(60))),
    )
    .with_min_wait(Duration::from_millis(200));
    let outp = adaptive
        .redact("s_1", outgoing_white(300, 60), &CancelToken::none())
        .unwrap();
    assert!(outp.redacted);

    let fixed_wait = AgentDescribeRedactor::new(
        reader.clone(),
        Arc::new(Settings::default),
        None,
        None,
    )
    .with_min_wait(Duration::from_millis(200));
    reader.next_reads_never_end(1);
    let err = fixed_wait
        .redact("s_1", outgoing_white(300, 60), &CancelToken::none())
        .expect_err("timeout");
    assert_eq!(AgentDescribeRedactor::TIMED_OUT, err.to_string());

    reader.set_ready(true, |_| Ok(2));
    reader.next_reads_never_end(1);
    let err2 = fixed_wait
        .redact("s_1", outgoing_white(300, 60), &CancelToken::none())
        .expect_err("busy");
    assert_eq!(AgentDescribeRedactor::BUSY, err2.to_string());
}

#[test]
fn cas1_downscaled_image_is_checked_against_the_full_size_keyframe() {
    let _why = br_testwhy::why!("PRIVACY / CAS1 (aafcc58): downscaled outgoing AI/MCP images must run OCR against the full-size WebP or AVIF keyframe so small text is not missed");
    let mut formats: Vec<(&str, &str, Vec<u8>)> = vec![(
        "webp",
        "image/webp",
        outgoing_white(800, 120).bytes,
    )];
    if Avif::try_load() {
        let px = vec![255u8; 800 * 120 * 4];
        // SAFETY: `px` holds `800 * 120 * 4` tightly packed BGRA bytes matching stride `800 * 4`.
        let avif =
            unsafe { ImageCodec::encode_bgra(px.as_ptr(), 800, 120, 800 * 4, "avif", 80) }.unwrap();
        formats.push(("avif", "image/avif", avif));
    }

    for (label, mime, bytes) in formats {
        let store = FakeStore::new();
        let id = store.add_screen(NewScreenCapture {
            ts: Utc::now(),
            app: "app".to_string(),
            exe_path: String::new(),
            title: "t".to_string(),
            monitor: 0,
            width: 800,
            height: 120,
            d_hash: 0,
            image: bytes,
            image_mime: mime.to_string(),
            keep_keyframe: true,
            site: String::new(),
            change: None,
            switch: false,
            text: None,
            places: None,
            ocr_rev: None,
        });
        let reader = SwitchReader::with_answer(|| {
            Ok(OcrResult {
                lines: vec![ocr_line("Card: 4111 1111 1111 1111", 40, 40, 20, None)],
                engine: "fake".to_string(),
                ms: 1.0,
                entities_missing: false,
                model: None,
            })
        });
        let st_cb = store.clone();
        let r = AgentDescribeRedactor::new(
            reader.clone(),
            Arc::new(Settings::default),
            Some(Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeBlobStore>))),
            None,
        );
        let outp = r
            .redact(&id, outgoing_white(400, 60), &CancelToken::none())
            .unwrap();
        assert_eq!(
            (800, 120),
            (*reader.last_w.lock().unwrap(), *reader.last_h.lock().unwrap()),
            "format={label}"
        );
        assert!(outp.redacted, "format={label}");
        assert_eq!((400, 60), (outp.width, outp.height), "format={label}");
        assert!(decode_pixel_r(&outp.bytes, 100, 25) < 40, "format={label}");
        assert!(decode_pixel_r(&outp.bytes, 25, 25) > 200, "format={label}");
    }
}

#[test]
fn cas1_unreadable_keyframe_leaves_the_image_not_checked() {
    let _why = br_testwhy::why!("PRIVACY / CAS1 (aafcc58): when the stored full-size keyframe is unreadable, AgentDescribeRedactor falls back to the downscaled image and sets redacted = false");
    let store = FakeStore::new();
    let id = store.add_screen(NewScreenCapture {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: String::new(),
        title: "t".to_string(),
        monitor: 0,
        width: 800,
        height: 120,
        d_hash: 0,
        image: vec![1, 2, 3, 4],
        image_mime: "image/webp".to_string(),
        keep_keyframe: true,
        site: String::new(),
        change: None,
        switch: false,
        text: None,
        places: None,
        ocr_rev: None,
    });
    let reader = SwitchReader::new();
    let st_cb = store.clone();
    let outp = AgentDescribeRedactor::new(
        reader.clone(),
        Arc::new(Settings::default),
        Some(Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeBlobStore>))),
        None,
    )
    .redact(&id, outgoing_white(400, 60), &CancelToken::none())
    .unwrap();
    assert!(!outp.redacted);
    assert_eq!(
        (400, 60),
        (*reader.last_w.lock().unwrap(), *reader.last_h.lock().unwrap())
    );
}

#[test]
fn cas1_boxes_scale_outwards() {
    let _why = br_testwhy::why!("PRIVACY / CAS1 (aafcc58): redaction boxes mapped from full-size keyframe to downscaled outgoing image must scale outwards with padding and clamp to image bounds");
    let b = AgentDescribeRedactor::scale_boxes(&[PixelBox::new(101, 41, 191, 21)], 800, 120, 400, 60);
    assert_eq!(vec![PixelBox::new(48, 18, 100, 15)], b);
    let edge = AgentDescribeRedactor::scale_boxes(
        &[PixelBox::new(0, 0, 10, 10), PixelBox::new(790, 110, 10, 10)],
        800,
        120,
        400,
        60,
    );
    assert_eq!(PixelBox::new(0, 0, 7, 7), edge[0]);
    assert_eq!(PixelBox::new(393, 53, 7, 7), edge[1]);
}

#[test]
fn m2_worker_start_and_queue_drops_mark_masks_unchecked_until_a_newer_grab_reads() {
    let _why = br_testwhy::why!("PRIVACY / M2 (aafcc58): worker restart marks masks unchecked until a newer grab reads while superseding a waiting grab is not counted as an OCR drop");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let start_next = Arc::new(AtomicBool::new(false));
    let sn_cb = start_next.clone();
    let reader = SwitchReader::new();
    reader.set_ready(true, move |ct| {
        if sn_cb.swap(false, Ordering::AcqRel) {
            let _ = ct.wait_timeout(Duration::from_millis(500));
        }
        Ok(0)
    });
    let dropped = Arc::new(Mutex::new(Vec::<i32>::new()));
    let dropped_cb = dropped.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_ocr_dropped(Some(Arc::new(move |m| dropped_cb.lock().unwrap().push(m))));

    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));

    start_next.store(true, Ordering::Release);
    reader.set_is_ready(false);
    let reads = reader.calls.load(Ordering::Acquire);
    pipe.post(non_forced_grab(0, 64, 32, 10, true, false, None));
    assert!(
        until(|| pipe.masks_unchecked(), Duration::from_secs(5)),
        "masks did not become unchecked during worker start"
    );
    for i in 0..6u8 {
        pipe.post(non_forced_grab(0, 64, 32, 20 + i, true, false, None));
    }
    pipe.post(non_forced_grab(0, 64, 32, 90, true, false, None));
    assert_eq!(6, pipe.superseded());
    assert!(dropped.lock().unwrap().is_empty(), "a replaced grab is not a drop");
    reader.set_is_ready(true);
    assert!(until(
        || reader.calls.load(Ordering::Acquire) >= reads + 2,
        Duration::from_secs(5)
    ));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));

    pipe.post(non_forced_grab(0, 64, 32, 120, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    pipe.stop();
}

#[test]
fn s1_text_masks_are_checked_per_monitor() {
    let _why = br_testwhy::why!("PRIVACY / S1 (aafcc58): masks_unchecked tracks each monitor independently so reading monitor 0 never clears monitor 1's unchecked state");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(SwitchReader::new()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.track_monitors(&[0, 1]);
    pipe.post(non_forced_grab(0, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.monitor_unchecked(0), Duration::from_secs(5)));
    assert!(pipe.monitor_unchecked(1));
    assert!(pipe.masks_unchecked());

    pipe.post(non_forced_grab(1, 64, 32, 255, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    pipe.mark_all_unchecked();
    assert!(pipe.monitor_unchecked(0) && pipe.monitor_unchecked(1));
    pipe.stop();
}

#[test]
fn whole_monitors_stay_black_until_they_are_read_for_a_new_redaction() {
    let _why = br_testwhy::why!("D-15 B1: after a redaction was turned on only the window in front was black in the new replay video, so a mail window beside it was recorded before the first text read; whole monitors stay black until a read that began after the change, however long that takes");
    let settings = Arc::new(Mutex::new(Settings::default()));
    settings.lock().unwrap().ocr.enabled = true;
    settings.lock().unwrap().privacy.redact_emails = true;
    let store = FakeStore::new();
    let reader = SwitchReader::new();
    let (st, se) = (store.clone(), settings.clone());
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || se.lock().unwrap().clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let c = clock.clone();
    pipe.set_clock_for_test(Arc::new(move || c.load(Ordering::Acquire)));
    let guard = make_guard();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let se = settings.clone();
    let cs = CaptureService::new(
        Arc::new(move || se.lock().unwrap().clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        None,
        false,
    );
    let monitor = |index: i32| Rect::new(20_000 + index * 2000, 0, 21_920 + index * 2000, 1080);
    let outputs = (0..2)
        .map(|index| {
            let r = monitor(index);
            Arc::new(OutputCapture::new(
                OutputInfo {
                    index,
                    device_name: format!(r"\\.\DISPLAY{}", index + 1),
                    adapter_luid: 1,
                    vendor_id: 0x8086,
                    adapter_name: "gpu".to_string(),
                    left: r.left,
                    top: r.top,
                    width: 1920,
                    height: 1080,
                    monitor: 0,
                    refresh_hz: 60,
                },
                cs.devices().clone(),
                Arc::new(|_| {}),
            ))
        })
        .collect();
    cs.set_outputs_for_test(outputs, false);
    pipe.set_ocr_installed(true);
    pipe.track_monitors(&[0, 1]);
    let black = || {
        let m = cs.masks();
        (m.contains(&monitor(0)), m.contains(&monitor(1)))
    };
    let read = |m: i32| {
        pipe.post(non_forced_grab(m, 64, 32, 255, true, false, None));
        assert!(until(|| !pipe.monitor_unchecked(m), Duration::from_secs(5)));
    };
    assert_eq!((true, true), black(), "nothing was read yet");
    read(0);
    read(1);
    assert_eq!((false, false), black());
    pipe.mark_all_unchecked();
    assert_eq!((true, true), black());

    let before = non_forced_grab(0, 64, 32, 10, true, false, None);
    pipe.hide_until_read();
    assert_eq!((true, true), black());
    let reads = pipe.ocr_read();
    pipe.post(before);
    assert!(until(|| pipe.ocr_read() > reads, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(100));
    assert_eq!((true, true), black(), "a read from before the change does not count");
    read(0);
    assert!(until(|| black() == (false, true), Duration::from_secs(5)));
    pipe.track_monitors(&[0, 1]);
    assert_eq!((true, true), black(), "new monitor numbers are not known to be read");
    settings.lock().unwrap().privacy = PrivacySettings {
        redact_passwords: false,
        redact_cards: false,
        redact_ids: false,
        redact_birth_dates: false,
        redact_emails: false,
        redact_phones: false,
        redact_names: false,
        redact_addresses: false,
        ..PrivacySettings::default()
    };
    assert_eq!((false, false), black(), "no redaction, nothing to wait for");
    settings.lock().unwrap().privacy.redact_emails = true;
    pipe.hide_until_read();
    pipe.track_monitors(&[1]);
    assert_eq!(vec![1], pipe.hidden_monitors(), "an unplugged monitor is forgotten");
    assert!(black().1);

    reader.set_answer(|| Err(WorkerError::Reply("no".to_string())));
    let calls = reader.calls.load(Ordering::Acquire);
    for i in 0..8 {
        pipe.post(non_forced_grab(1, 64, 32, 20 + i * 20, true, false, None));
        assert!(until(|| reader.calls.load(Ordering::Acquire) > calls + i as usize, Duration::from_secs(5)));
    }
    clock.fetch_add(3_600_000, Ordering::AcqRel);
    assert!(black().1, "text recognition that keeps failing never opens the monitor");
    reader.set_answer(|| Ok(OcrResult { lines: Vec::new(), engine: "fake".to_string(), ms: 1.0, entities_missing: false, model: None }));
    read(1);
    assert!(until(|| black() == (false, false), Duration::from_secs(5)), "the first read that works does");
    pipe.stop();
}

#[test]
fn a_new_scan_ends_the_wait_for_password_fields() {
    let _why = br_testwhy::why!("D-15 B3: after password redaction was turned on the last scan had not looked for password fields, which counted as none, so a field was readable in the replay for up to half a second; the change counts like a new window in front until a scan that began after it, and that scan always ends the wait");
    let guard = make_guard();
    let refused = || guard.current_for_keyframe(60_000).decision.reason == GuardReason::ForegroundChanged;
    if WindowInspector::foreground_root() == 0 {
        return;
    }
    let allowed = || {
        guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
        !refused()
    };
    assert!(until(allowed, Duration::from_secs(5)), "control");
    guard.on_foreground_event();
    assert!(refused());
    assert!(guard.unscanned_foreground(&guard.current(60_000)).is_some());
    guard.start();
    assert!(until(|| !refused(), Duration::from_secs(20)));
    guard.stop();
}

#[test]
fn a_screenshot_under_way_is_dropped_and_taken_again() {
    let _why = br_testwhy::why!("D-15 follow-up: a screenshot that was being read when password redaction was turned on was stored without the password fields hidden; it is dropped, and the same picture can be stored again afterwards");
    let store = FakeStore::new();
    let st = store.clone();
    let reader = SwitchReader::new();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        None,
        None,
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        make_guard(),
        Some(pipe.clone()),
        None,
        false,
    );
    let stored = || store.inner.lock().unwrap().screens.len();
    reader.set_delay(Duration::from_millis(500));
    pipe.post(non_forced_grab(0, 64, 32, 40, true, false, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) == 1, Duration::from_secs(5)));
    cs.drop_screenshots_in_flight();
    reader.set_delay(Duration::ZERO);
    let reads = pipe.ocr_read();
    assert!(until(|| pipe.ocr_read() > reads, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(0, stored());
    pipe.post(non_forced_grab(0, 64, 32, 40, true, false, None));
    assert!(until(|| stored() == 1, Duration::from_secs(10)), "the picture is not lost");
    pipe.stop();
}

#[test]
fn s2_denied_foreground_still_refreshes_the_masks_of_other_monitors() {
    let _why = br_testwhy::why!("PRIVACY / S2 (aafcc58): while a denied window is foreground on one monitor, capture still posts mask-only grabs for other visible monitors except on session lock");
    assert!(CaptureService::refresh_masks_while_denied(GuardReason::DenyProcess));
    assert!(CaptureService::refresh_masks_while_denied(GuardReason::PrivateBadge));
    assert!(!CaptureService::refresh_masks_while_denied(GuardReason::SessionLocked));
    assert!(!CaptureService::refresh_masks_while_denied(GuardReason::ForegroundChanged));

    let guard = make_guard();
    let pipe = KeyframePipeline::new(
        Arc::new(|| None),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        None,
        None,
        None,
    );
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        Some(pipe.clone()),
        None,
        false,
    );
    let a = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    let b = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 1,
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 1920,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    cs.set_outputs_for_test(vec![a.clone(), b.clone()], false);
    let mut per = HashMap::new();
    per.insert(
        0,
        MonitorTop {
            monitor: 0,
            window: None,
            denied_visible: true,
        },
    );
    per.insert(
        1,
        MonitorTop {
            monitor: 1,
            window: None,
            denied_visible: false,
        },
    );
    guard.set_snapshot_for_test(fresh_snap(per, GuardDecision::deny(GuardReason::DenyProcess)));
    cs.request_keyframes(false, true, false, false);
    assert!(a.pending_keyframe().is_none());
    let req = b.pending_keyframe().expect("mask-only req");
    assert!(req.mask_only);
    assert!(!req.keyframe);
    assert!(req.app.is_empty());
    assert!(req.title.is_empty());
    pipe.stop();
}

fn many_lines_with_one_card() -> OcrResult {
    let mut res = card_ocr_result(10, 10, false);
    let filler = OcrLine { icon_chars: 0, text: "nothing to hide in this line of text".to_string(), y: 100, ..res.lines[0].clone() };
    res.lines.extend(std::iter::repeat_n(filler, 3000));
    res
}

#[test]
fn the_boxes_of_a_read_are_there_before_its_monitor_counts_as_checked() {
    let _why = br_testwhy::why!("D-15 C5: a read marked its monitor as checked before its boxes were known, so the replay showed a password and a card number for up to half a second after an agent start; the boxes are set first, in one step with the mark");
    let mut s = Settings::default();
    s.ocr.enabled = true;
    s.replay.enabled = true;
    let guard = make_guard();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let reader = SwitchReader::with_answer(|| Ok(many_lines_with_one_card()));
    let store = FakeStore::new();
    let boxes = Arc::new(RedactionMasks::new());
    let (s1, s2) = (s.clone(), s);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(store.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(boxes.clone()),
        None,
    );
    pipe.track_monitors(&[0]);
    let cs = CaptureService::new(
        Arc::new(move || s2.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        Some(pipe.clone()),
        Some(boxes.clone()),
        false,
    );
    for again in [false, true] {
        if again {
            pipe.mark_all_unchecked();
            boxes.clear();
        }
        pipe.post(non_forced_grab(0, 640, 480, if again { 0 } else { 255 }, true, false, None));
        let until_ms = tick_count64() + 60_000;
        loop {
            assert!(tick_count64() < until_ms, "the read never finished");
            guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
            assert!(!cs.masks().is_empty(), "no cover and no box at the same time");
            let (now, state) = pipe.boxes_with_state(&boxes);
            assert!(state.any() || !now.is_empty(), "checked without its boxes");
            if !state.any() {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!cs.masks().contains(&CaptureService::MASK_EVERYTHING));
        assert_eq!(1, boxes.get(0).len());
    }
    pipe.stop();
}

#[test]
fn a_read_older_than_the_last_change_sets_no_boxes_and_one_without_a_place_stays_unchecked() {
    let _why = br_testwhy::why!("D-15 C5: a read that was older than the last change could still replace the boxes, and a read whose boxes have no place on the desktop counted as checked; neither may lift the cover");
    let mut s = Settings::default();
    s.ocr.enabled = true;
    let store = FakeStore::new();
    let boxes = Arc::new(RedactionMasks::new());
    let reader = SwitchReader::with_answer(|| Ok(card_ocr_result(10, 10, false)));
    let st = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(boxes.clone()),
        None,
    );
    pipe.track_monitors(&[0]);
    let old = non_forced_grab(0, 640, 480, 255, true, false, None);
    pipe.mark_all_unchecked();
    pipe.post(old);
    assert!(until(|| store.inner.lock().unwrap().screens.len() == 1, Duration::from_secs(5)));
    assert!(boxes.all().is_empty() && pipe.monitor_unchecked(0), "stale");

    let mut lost = non_forced_grab(0, 640, 480, 0, true, false, None);
    lost.request.bounds = Rect::default();
    pipe.post(lost);
    assert!(until(|| store.inner.lock().unwrap().screens.len() == 2, Duration::from_secs(5)));
    assert!(boxes.all().is_empty() && pipe.monitor_unchecked(0), "no place for the boxes");

    pipe.post(non_forced_grab(0, 640, 480, 255, true, false, None));
    assert!(until(|| !pipe.monitor_unchecked(0), Duration::from_secs(5)));
    assert_eq!(1, boxes.all().len());
    pipe.stop();
}

#[test]
fn a_protected_window_does_not_stop_the_reads_for_the_replay_masks() {
    let _why = br_testwhy::why!("D-15 C1: while a window that forbids screenshots was open anywhere, no screen was read any more, so text opened later was readable in the replay without a banner; the reads for the masks go on and nothing of them is stored");
    let mut s = Settings::default();
    s.ocr.enabled = true;
    s.replay.enabled = true;
    s.privacy.redact_emails = true;
    let pipe = KeyframePipeline::new(Arc::new(|| None), Arc::new(Settings::default), Arc::new(|_| {}), None, None, None);
    let cs = CaptureService::new(
        Arc::new(move || s.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        make_guard(),
        Some(pipe.clone()),
        None,
        false,
    );
    let output = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    cs.set_outputs_for_test(vec![output.clone()], false);
    let ask = |reason| {
        let tops = HashMap::from([(0, MonitorTop { monitor: 0, window: None, denied_visible: false })]);
        cs.request_keyframes_with_snap(fresh_snap(tops, GuardDecision::deny(reason)), false, true, true, false);
        output.pending_keyframe()
    };
    assert!(ask(GuardReason::SessionLocked).is_none());
    let q = ask(GuardReason::DisplayAffinity).expect("a read for the masks");
    assert!(q.mask_only && !q.keyframe);
    assert!(cs.guard_held().is_empty(), "a read that fails shows its banner");
    pipe.stop();
}

#[test]
fn denied_window_clears_the_queued_screenshot_s20_a1() {
    let _why = br_testwhy::why!("s20 A1: a queued screenshot stayed armed after the guard denied capture and was stored later; a deny and a denied window on the screen must both clear it");
    let guard = make_guard();
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        None,
        None,
        false,
    );
    let out = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    cs.set_outputs_for_test(vec![out.clone()], false);
    let per = |denied_visible: bool| {
        HashMap::from([(
            0,
            MonitorTop {
                monitor: 0,
                window: None,
                denied_visible,
            },
        )])
    };
    let ask = |snap: GuardSnapshot| cs.request_keyframes_with_snap(snap, false, true, false, false);

    ask(fresh_snap(per(false), GuardDecision::ALLOWED));
    assert!(out.pending_keyframe().is_some());
    ask(fresh_snap(per(false), GuardDecision::deny(GuardReason::ForegroundChanged)));
    assert!(out.pending_keyframe().is_none(), "deny");

    ask(fresh_snap(per(false), GuardDecision::ALLOWED));
    ask(fresh_snap(per(true), GuardDecision::ALLOWED));
    assert!(out.pending_keyframe().is_none(), "denied window on this screen");
}

#[test]
fn replay_masks_include_where_a_denied_window_was_just_seen_s20_a9() {
    let _why = br_testwhy::why!("s20 A9/G11: replay masks were only the rectangles of the last guard scan, so a moved, closed or minimized private window was recorded beside or without its mask; masks() must add the recent places");
    let guard = make_guard();
    guard.set_snapshot_for_test(fresh_snap(HashMap::new(), GuardDecision::ALLOWED));
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        None,
        None,
        false,
    );
    let place = Rect::new(-900_100, -900_100, -900_000, -900_000);
    assert!(!cs.masks().contains(&place));
    guard.set_denied_for_test(&[(0, place)]);
    assert!(cs.masks().contains(&place));
}

#[test]
fn s9_describe_does_not_hang_behind_a_worker_start() {
    let _why = br_testwhy::why!("S9 (aafcc58): AgentDescribeRedactor must return STARTING after start_wait instead of hanging indefinitely behind a slow worker boot");
    let reader = SwitchReader::with_answer(|| Ok(card_ocr_result(10, 10, false)));
    reader.set_ready(false, |ct| {
        if ct.wait_timeout(Duration::from_secs(3)) {
            return Err(WorkerError::Cancelled);
        }
        Ok(0)
    });
    let r = AgentDescribeRedactor::new(reader, Arc::new(Settings::default), None, None)
        .with_start_wait(Duration::from_millis(200));
    let err = r
        .redact("s_1", outgoing_white(300, 60), &CancelToken::none())
        .expect_err("starting");
    assert_eq!(AgentDescribeRedactor::STARTING, err.to_string());
}

#[test]
fn a1_cold_or_restarted_worker_in_read_clears_masks_unchecked_after_ocr_succeeds() {
    let _why = br_testwhy::why!("A1, P9 (aafcc58, efefc81): cold or restarted worker reports Starting after WARN_AFTER_STARTING_MS and clears masks_unchecked and banner after CLEAR_AFTER_OK_MS");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let entered_cb = entered.clone();
    let gate_cb = gate.clone();

    let reader = SwitchReader::new();
    reader.set_ready(false, move |ct| {
        *entered_cb.0.lock().unwrap() = true;
        entered_cb.1.notify_all();
        let mut g = gate_cb.0.lock().unwrap();
        while !*g && !ct.is_cancelled() {
            let (next, _) = gate_cb
                .1
                .wait_timeout(g, Duration::from_millis(20))
                .unwrap();
            g = next;
        }
        if ct.is_cancelled() {
            Err(WorkerError::Cancelled)
        } else {
            Ok(0)
        }
    });

    let guard = make_guard();
    let s1 = s.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        guard,
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );

    pipe.track_monitors(&[0]);
    pipe.post(non_forced_grab(
        0,
        64,
        32,
        10,
        true,
        false,
        Some(Utc::now() - ChronoDuration::seconds(2)),
    ));
    {
        let mut g = entered.0.lock().unwrap();
        while !*g {
            let (next, res) = entered.1.wait_timeout(g, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out());
            g = next;
        }
    }
    assert!(until(|| pipe.masks_unchecked(), Duration::from_secs(5)));
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert!(pipe.worker_starting());
    assert!(cs.replay_text_state().is_none());
    pipe.set_any_unchecked_at_ms_for_test(
        tick_count64() - CaptureService::WARN_AFTER_STARTING_MS,
    );
    assert_eq!(
        Some(br_contracts::ReplayTextReason::Starting),
        cs.replay_text_state().map(|s| s.reason)
    );

    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(5)));
    assert!(!pipe.masks_unchecked());
    assert!(!cs.replay_text_unchecked());
    let ok_now = tick_count64();
    assert!(cs.replay_text_state_at(ok_now).is_some());
    assert!(cs.replay_text_state_at(ok_now + CaptureService::CLEAR_AFTER_OK_MS).is_none());

    *entered.0.lock().unwrap() = false;
    *gate.0.lock().unwrap() = false;
    pipe.post(non_forced_grab(
        0,
        64,
        32,
        40,
        true,
        false,
        Some(Utc::now() - ChronoDuration::seconds(2)),
    ));
    {
        let mut g = entered.0.lock().unwrap();
        while !*g {
            let (next, res) = entered.1.wait_timeout(g, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out());
            g = next;
        }
    }
    assert!(until(|| pipe.masks_unchecked(), Duration::from_secs(5)));
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert!(pipe.worker_starting());
    assert!(cs.replay_text_state().is_none());
    pipe.set_any_unchecked_at_ms_for_test(
        tick_count64() - CaptureService::WARN_AFTER_STARTING_MS,
    );
    assert_eq!(
        Some(br_contracts::ReplayTextReason::Starting),
        cs.replay_text_state().map(|s| s.reason)
    );

    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert!(until(|| pipe.ocr_read() == 2, Duration::from_secs(5)));
    assert!(!pipe.masks_unchecked());
    let ok_now2 = tick_count64();
    assert!(cs.replay_text_state_at(ok_now2).is_some());
    assert!(cs.replay_text_state_at(ok_now2 + CaptureService::CLEAR_AFTER_OK_MS).is_none());
    pipe.stop();
}

#[test]
fn a1_static_second_monitor_stays_checked_and_queued_monitor_clears_after_worker_starts() {
    let _why = br_testwhy::why!("A1 (aafcc58): an unchanged second monitor stays checked during worker restart until it posts a grab, then clears once the worker starts and reads it");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let stall = Arc::new(AtomicBool::new(false));
    let entered_cb = entered.clone();
    let gate_cb = gate.clone();
    let stall_cb = stall.clone();

    let reader = SwitchReader::new();
    reader.set_ready(true, move |ct| {
        if !stall_cb.load(Ordering::Acquire) {
            return Ok(0);
        }
        *entered_cb.0.lock().unwrap() = true;
        entered_cb.1.notify_all();
        let mut g = gate_cb.0.lock().unwrap();
        while !*g && !ct.is_cancelled() {
            let (next, _) = gate_cb
                .1
                .wait_timeout(g, Duration::from_millis(20))
                .unwrap();
            g = next;
        }
        if ct.is_cancelled() {
            Err(WorkerError::Cancelled)
        } else {
            Ok(0)
        }
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.track_monitors(&[0, 1]);
    pipe.post(non_forced_grab(0, 64, 32, 10, true, false, None));
    pipe.post(non_forced_grab(1, 64, 32, 10, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));

    stall.store(true, Ordering::Release);
    reader.set_is_ready(false);
    pipe.post(non_forced_grab(0, 64, 32, 30, true, false, None));
    {
        let mut g = entered.0.lock().unwrap();
        while !*g {
            let (next, res) = entered.1.wait_timeout(g, Duration::from_secs(5)).unwrap();
            assert!(!res.timed_out());
            g = next;
        }
    }
    assert!(until(|| pipe.monitor_unchecked(0), Duration::from_secs(5)));
    assert!(!pipe.monitor_unchecked(1));

    pipe.post(non_forced_grab(1, 64, 32, 50, true, false, None));
    assert!(pipe.monitor_unchecked(1));

    stall.store(false, Ordering::Release);
    reader.set_is_ready(true);
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert!(until(|| pipe.ocr_read() == 4, Duration::from_secs(5)));
    assert!(!pipe.masks_unchecked());
    pipe.stop();
}

#[test]
fn a2_describe_redactor_preserves_bytes_when_thumbnail_cache_clears() {
    let _why = br_testwhy::why!("A2 (aafcc58): AgentDescribeRedactor must own copied output bytes so clearing the thumbnail cache never corrupts or zeroes an already-returned image");
    let store = FakeStore::new();
    let webp = outgoing_white(640, 360);
    let id = store.add_screen(NewScreenCapture {
        ts: Utc::now(),
        app: "app".to_string(),
        exe_path: String::new(),
        title: "t".to_string(),
        monitor: 0,
        width: 640,
        height: 360,
        d_hash: 0,
        image: webp.bytes,
        image_mime: "image/webp".to_string(),
        keep_keyframe: true,
        site: String::new(),
        change: None,
        switch: false,
        text: None,
        places: None,
        ocr_rev: None,
    });
    let st_t = store.clone();
    let thumbs = AgentThumbnailer::new(
        Arc::new(move || Some(st_t.clone() as Arc<dyn KeyframeBlobStore>)),
        Arc::new(Settings::default),
    );
    let t = thumbs
        .get_thumb(&id, 320, &CancelToken::none())
        .expect("thumb");
    let original = t.bytes.clone();

    let clean_reader = SwitchReader::with_answer(|| {
        Ok(OcrResult {
            lines: vec![ocr_line("Hello world", 10, 10, 20, None)],
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    let st1 = store.clone();
    let clean = AgentDescribeRedactor::new(
        clean_reader.clone(),
        Arc::new(Settings::default),
        Some(Arc::new(move || Some(st1.clone() as Arc<dyn KeyframeBlobStore>))),
        None,
    )
    .redact(
        &id,
        OutgoingImage {
            bytes: t.bytes.clone(),
            mime: t.mime.clone(),
            width: t.width,
            height: t.height,
            redacted: false,
        },
        &CancelToken::none(),
    )
    .unwrap();
    assert!(clean.redacted);

    let mut no_det = Settings::default();
    no_det.privacy.redact_passwords = false;
    no_det.privacy.redact_cards = false;
    no_det.privacy.redact_ids = false;
    no_det.privacy.redact_birth_dates = false;
    let st2 = store.clone();
    let unchecked_out = AgentDescribeRedactor::new(
        clean_reader.clone(),
        Arc::new(move || no_det.clone()),
        Some(Arc::new(move || Some(st2.clone() as Arc<dyn KeyframeBlobStore>))),
        None,
    )
    .redact(
        &id,
        OutgoingImage {
            bytes: t.bytes.clone(),
            mime: t.mime.clone(),
            width: t.width,
            height: t.height,
            redacted: false,
        },
        &CancelToken::none(),
    )
    .unwrap();

    let mut ocr_off = Settings::default();
    ocr_off.ocr.enabled = false;
    let st3 = store.clone();
    let off_out = AgentDescribeRedactor::new(
        clean_reader,
        Arc::new(move || ocr_off.clone()),
        Some(Arc::new(move || Some(st3.clone() as Arc<dyn KeyframeBlobStore>))),
        None,
    )
    .redact(
        &id,
        OutgoingImage {
            bytes: t.bytes.clone(),
            mime: t.mime.clone(),
            width: t.width,
            height: t.height,
            redacted: false,
        },
        &CancelToken::none(),
    )
    .unwrap();

    let missing_r = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model not installed: ocr.".to_string()))
    });
    let st4 = store.clone();
    let missing_out = AgentDescribeRedactor::new(
        missing_r,
        Arc::new(Settings::default),
        Some(Arc::new(move || Some(st4.clone() as Arc<dyn KeyframeBlobStore>))),
        None,
    )
    .redact(
        &id,
        OutgoingImage {
            bytes: t.bytes.clone(),
            mime: t.mime.clone(),
            width: t.width,
            height: t.height,
            redacted: false,
        },
        &CancelToken::none(),
    )
    .unwrap();

    thumbs.clear_cache();
    assert_eq!(0, thumbs.cache().count());
    for outp in [&clean, &unchecked_out, &off_out, &missing_out] {
        assert_eq!(original, outp.bytes);
        assert_eq!(b"RIFF", &outp.bytes[..4]);
        assert!(ImageCodec::decode_bgra(&outp.bytes, "image/webp").is_ok());
    }
}

#[test]
fn a2_seam_unrelated_purge_through_agent_keeps_describe_redactor_bytes_intact() {
    let _why = br_testwhy::why!("A2 (aafcc58): purging an unrelated capture through CoreHost and AgentHost clears the thumbnail cache while leaving redacted outgoing image bytes intact");
    let dir = TempDir::new("s5p-a2");
    std::fs::write(
        DataPaths::settings_file(dir.path()),
        r#"{"security":{"keyProtection":"dpapi"}}"#,
    )
    .unwrap();
    let core = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: dir.path().to_path_buf(),
            install_dir: dir.path().to_path_buf(),
        },
        false,
    );
    core.open_store(&CancelToken::none()).unwrap();
    let agent = AgentHost::new(
        core.clone(),
        AgentOptions {
            install_dir: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            autostart: false,
        },
    );
    let agent_for_purge = agent.clone();
    let _pg = core.on_purged(move |n| agent_for_purge.on_purged(n));

    let worker = FakeWorker::new();
    worker.set_handler(|req, _| {
        if req.op != "ocr" {
            return None;
        }
        let mut resp = WorkerResponse::ok(req.id);
        resp.ocr = Some(OcrResult {
            lines: Vec::new(),
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        });
        Some((resp, Vec::new()))
    });
    let sup = WorkerSupervisor::new(worker, dir.path().to_path_buf(), || 120);
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let core_s = core.clone();
    let core_st = core.clone();
    let redactor = AgentDescribeRedactor::new(
        Arc::new(WorkerKeyframeReader::new(client)),
        Arc::new(move || core_s.settings().current()),
        Some(Arc::new(move || {
            core_st.store().map(|st| st as Arc<dyn KeyframeBlobStore>)
        })),
        None,
    );

    let store = core.store().unwrap();
    let img_a = outgoing_white(640, 360);
    let img_b = outgoing_white(640, 360);
    let id_a = store
        .add_screen_capture(&NewScreenCapture {
            ts: Utc::now() - ChronoDuration::minutes(2),
            app: "notepad".to_string(),
            exe_path: String::new(),
            title: "note A".to_string(),
            monitor: 0,
            width: 640,
            height: 360,
            d_hash: 1,
            image: img_a.bytes,
            image_mime: "image/webp".to_string(),
            keep_keyframe: true,
            site: String::new(),
            change: None,
            switch: false,
            text: None,
            places: None,
            ocr_rev: None,
        })
        .unwrap();
    let id_b = store
        .add_screen_capture(&NewScreenCapture {
            ts: Utc::now() - ChronoDuration::minutes(1),
            app: "calc".to_string(),
            exe_path: String::new(),
            title: "calc B".to_string(),
            monitor: 0,
            width: 640,
            height: 360,
            d_hash: 2,
            image: img_b.bytes,
            image_mime: "image/webp".to_string(),
            keep_keyframe: true,
            site: String::new(),
            change: None,
            switch: false,
            text: None,
            places: None,
            ocr_rev: None,
        })
        .unwrap();
    let emb = EmbeddingInfo {
        model_id: "fake".to_string(),
        revision: "r1".to_string(),
        dim: 4,
        text_revision: None,
        text_only: false,
    };
    store.set_embedding(&id_a, &[1.0, 0.0, 0.0, 0.0], &emb).unwrap();
    store.set_embedding(&id_b, &[1.0, 0.0, 0.0, 0.0], &emb).unwrap();

    let t = agent
        .thumbs()
        .get_thumb(&id_a, 320, &CancelToken::none())
        .expect("thumb");
    let original = t.bytes.clone();
    let outp = redactor
        .redact(
            &id_a,
            OutgoingImage {
                bytes: t.bytes,
                mime: t.mime,
                width: t.width,
                height: t.height,
                redacted: false,
            },
            &CancelToken::none(),
        )
        .unwrap();
    assert!(outp.redacted);

    assert_eq!(1, store.purge(&PurgeScope::for_id(&id_b)).unwrap());
    assert_eq!(0, agent.thumbs().cache().count());
    assert_eq!(original, outp.bytes);
    assert!(ImageCodec::decode_bgra(&outp.bytes, "image/webp").is_ok());

    sup.dispose();
    agent.shutdown();
    core.shutdown();
}

#[test]
fn track_monitors_rejects_pre_rebuild_grab_for_mask_check_s1_11() {
    let _why = br_testwhy::why!("PRIVACY / S1-11 (13f64ff): a grab captured before track_monitors rebuild must not mark the rebuilt monitor checked or write stale boxes into RedactionMasks (agents.md 5)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let masks = Arc::new(RedactionMasks::new());
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(SwitchReader::new()),
        Some(masks.clone()),
        None,
    );

    let mut stale = non_forced_grab(0, 64, 32, 200, true, false, None);
    stale.request.secrets = Some(vec![Rect::new(0, 0, 32, 16)]);

    pipe.track_monitors(&[0]);
    masks.clear();
    assert!(pipe.monitor_unchecked(0));
    assert!(pipe.masks_unchecked());

    pipe.post(stale);
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(5)));
    assert!(
        pipe.monitor_unchecked(0),
        "pre-rebuild grab must not mark the rebuilt monitor checked"
    );
    assert!(
        pipe.masks_unchecked(),
        "masks_unchecked must stay true until a post-rebuild grab is checked"
    );
    assert!(
        masks.all().is_empty(),
        "pre-rebuild grab must not write old boxes onto the rebuilt monitor"
    );

    pipe.post(non_forced_grab(0, 64, 32, 120, true, false, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(!pipe.monitor_unchecked(0));
    pipe.stop();
}

#[test]
fn input_burst_does_not_retrigger_while_idle_s1_14() {
    let _why = br_testwhy::why!("S1-14 (13f64ff): advance_input_burst retriggered repeatedly while idle; after firing once at burst end it must remain quiet for arbitrary idle spans (agents.md 5)");
    let mut last_tick = 0u32;
    let mut burst = false;
    assert!(!CaptureService::advance_input_burst(&mut last_tick, &mut burst, 10_000, 0));
    assert!(burst);
    assert!(!CaptureService::advance_input_burst(&mut last_tick, &mut burst, 10_000, 500));
    assert!(CaptureService::advance_input_burst(&mut last_tick, &mut burst, 10_000, 750));
    assert!(!burst);
    for idle in [1000u32, 1250, 1516, 5000, 60_000] {
        assert!(!CaptureService::advance_input_burst(&mut last_tick, &mut burst, 10_000, idle));
        assert!(!burst);
    }
}

#[test]
fn set_pending_keyframe_merges_flags_s1_15() {
    let _why = br_testwhy::why!("S1-15 (13f64ff): set_pending_keyframe must merge keyframe, sample, force, and trigger flags without letting mask-only requests overwrite real keyframes (agents.md 5)");
    use br_agent::capture::{GpuDeviceCache, OutputCapture, OutputInfo};

    let out = OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: "D0".to_string(),
            adapter_luid: 0,
            vendor_id: 0,
            adapter_name: "test".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        Arc::new(GpuDeviceCache::new()),
        Arc::new(|_| {}),
    );

    let mut first = white_grab(0, 64, 64, None, 1, None).request.clone();
    first.force = true;
    first.keyframe = false;
    first.replay_sample = true;
    first.trigger = false;
    first.mask_only = false;
    out.set_pending_keyframe(Some(first));

    let mut second = white_grab(0, 64, 64, None, 2, None).request.clone();
    second.force = false;
    second.keyframe = true;
    second.replay_sample = false;
    second.trigger = true;
    second.mask_only = false;
    second.app = "editor".to_string();
    out.set_pending_keyframe(Some(second));

    let merged = out.pending_keyframe().expect("merged pending");
    assert!(merged.force);
    assert!(merged.keyframe);
    assert!(merged.replay_sample);
    assert!(merged.trigger);
    assert!(!merged.mask_only);
    assert_eq!("editor", merged.app);

    let mut mask_req = white_grab(0, 64, 64, None, 3, None).request.clone();
    mask_req.app = String::new();
    mask_req.force = false;
    mask_req.keyframe = false;
    mask_req.replay_sample = true;
    mask_req.mask_only = true;
    out.set_pending_keyframe(Some(mask_req));

    let kept = out.pending_keyframe().expect("kept pending");
    assert!(!kept.mask_only);
    assert!(kept.keyframe);
    assert!(kept.replay_sample);
    assert!(kept.force);
    assert_eq!("editor", kept.app);
}

#[test]
fn bc2_panic_drops_pending_keyframe_requests() {
    let _why = br_testwhy::why!("PRIVACY / BC2 (f88a64a): Panic left pending keyframe requests armed on OutputCapture; CaptureService::panic must clear them at once (agents.md 5)");
    let guard = make_guard();
    let cs = CaptureService::new(
        Arc::new(Settings::default),
        Arc::new(|| false),
        Arc::new(|| false),
        guard.clone(),
        None,
        None,
        false,
    );
    let out = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    cs.set_outputs_for_test(vec![out.clone()], true);
    out.set_pending_keyframe(Some(KeyframeRequest {
        ts: Utc::now(),
        app: "notepad".to_string(),
        exe_path: String::new(),
        title: "doc".to_string(),
        context: String::new(),
        force: true,
        max_width: 1280,
        dirty_min_percent: 0.0,
        site: String::new(),
        keyframe: true,
        replay_sample: false,
        trigger: false,
        secrets: None,
        bounds: Rect::new(0, 0, 1920, 1080),
        mask_only: false,
        foreground: false,
        windows: None,
        titled: Arc::default(),
        hwnd: 0,
    }));
    assert!(out.pending_keyframe().is_some());
    cs.panic();
    assert!(out.pending_keyframe().is_none());
}

#[test]
fn span_box_maps_utf16_cuts_and_falling_cuts() {
    let _why = br_testwhy::why!("PRIVACY / 971b90d: Redactor::span_box miscalculated pixel boxes for UTF-16 surrogate pairs and right-to-left (falling) character cut arrays (agents.md 5)");
    let text = "\u{1F600} ab";
    let cuts: Vec<i32> = (0..=5).map(|i| i * 10).collect();
    let line = OcrLine {
        icon_chars: 0,
        text: text.to_string(),
        x: 0,
        y: 0,
        w: 50,
        h: 20,
        confidence: 0.99,
        cuts,
        edges: Vec::new(),
        entities: None,
    };
    let b = Redactor::span_box(&line, 2, 4);
    let want = Redactor::span_box(
        &OcrLine {
            icon_chars: 0,
            cuts: vec![0, 20, 30, 40, 50],
            ..line.clone()
        },
        2,
        4,
    );
    assert_eq!(want, b);
    let rtl = OcrLine {
        icon_chars: 0,
        cuts: vec![50, 40, 30, 20, 10],
        text: "abcd".to_string(),
        ..line
    };
    let r = Redactor::span_box(&rtl, 1, 3);
    let ltr = Redactor::span_box(
        &OcrLine {
            icon_chars: 0,
            cuts: vec![10, 20, 30, 40, 50],
            ..rtl.clone()
        },
        1,
        3,
    );
    assert_eq!(ltr.w, r.w);
}

fn n20_pipe(reader: Arc<SwitchReader>, masks: Arc<RedactionMasks>) -> Arc<KeyframePipeline> {
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    KeyframePipeline::new(
        Arc::new(move || Some(store.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(masks),
        None,
    )
}

#[test]
fn failed_read_of_a_removed_monitor_does_not_keep_masks_unchecked_n20() {
    let _why = br_testwhy::why!("N20 (edf24ab): a failed OCR read for a disconnected monitor kept masks_unchecked stuck on; grabs for removed monitors must not hold the warning on (agents.md 5)");
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Transport("Worker pipe closed.".to_string())));
    let pipe = n20_pipe(reader.clone(), Arc::new(RedactionMasks::new()));
    pipe.track_monitors(&[0, 1]);
    let stale = white_grab(1, 64, 32, None, 0, None);
    pipe.track_monitors(&[0]);
    pipe.post(stale);
    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));

    reader.set_answer(|| {
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "fake".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(
        until(|| !pipe.masks_unchecked(), Duration::from_secs(5)),
        "the removed monitor must not hold the replay-text warning on"
    );
    pipe.stop();
}

#[test]
fn read_of_a_removed_monitor_writes_no_replay_masks_n20() {
    let _why = br_testwhy::why!("N20 (edf24ab): a completed OCR read for a disconnected monitor must not write stale boxes into RedactionMasks (agents.md 5)");
    let masks = Arc::new(RedactionMasks::new());
    let pipe = n20_pipe(SwitchReader::new(), masks.clone());
    pipe.track_monitors(&[0, 1]);
    let stale = white_grab(1, 64, 32, Some(vec![Rect::new(0, 0, 32, 16)]), 0, None);
    pipe.track_monitors(&[0]);
    masks.clear();
    pipe.post(stale);
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(5)));
    assert!(masks.all().is_empty(), "old boxes must not land in the masks");
    pipe.stop();
}

#[test]
fn grab_dropped_while_the_store_is_closed_asks_for_a_new_one_n21() {
    let _why = br_testwhy::why!("N21 (edf24ab): a grab dropped while the store was closed left the monitor unchecked without retrying; pipeline must fire ocr_dropped to request a fresh grab (agents.md 5)");
    let s = Settings::default();
    let asked = Arc::new(Mutex::new(Vec::<i32>::new()));
    let pipe = KeyframePipeline::new(
        Arc::new(|| None),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(SwitchReader::new()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let rec = asked.clone();
    pipe.set_ocr_dropped(Some(Arc::new(move |m| rec.lock().unwrap().push(m))));
    pipe.track_monitors(&[0]);
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(until(|| asked.lock().unwrap().as_slice() == [0], Duration::from_secs(5)));
    assert!(pipe.monitor_unchecked(0));
    pipe.stop();
}

#[test]
fn ocr_model_still_loading_counts_as_starting_for_the_replay_text_warning() {
    let _why = br_testwhy::why!("f3d6acb: Model loading: ocr. replies triggered false Failing warnings; pipeline must treat them as worker_starting (Starting reason) until OCR succeeds (agents.md 5)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model loading: ocr.".to_string()))
    });
    let s1 = s.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        make_guard(),
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );

    pipe.track_monitors(&[0]);
    pipe.post(non_forced_grab(
        0,
        64,
        32,
        10,
        true,
        false,
        Some(Utc::now() - ChronoDuration::seconds(2)),
    ));
    assert!(until(|| pipe.worker_starting(), Duration::from_secs(5)));
    assert!(pipe.masks_unchecked());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert!(cs.replay_text_state().is_none());
    pipe.set_any_unchecked_at_ms_for_test(
        tick_count64() - CaptureService::WARN_AFTER_STARTING_MS,
    );
    assert_eq!(
        Some(br_contracts::ReplayTextReason::Starting),
        cs.replay_text_state().map(|s| s.reason)
    );

    reader.set_answer(|| Ok(card_ocr_result(10, 10, false)));
    pipe.post(non_forced_grab(
        0,
        64,
        32,
        40,
        true,
        false,
        Some(Utc::now() - ChronoDuration::seconds(1)),
    ));
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(5)));
    assert!(!pipe.worker_starting());
    assert!(!pipe.masks_unchecked());
    let ok_now = tick_count64();
    assert!(cs.replay_text_state_at(ok_now).is_some());
    assert!(cs.replay_text_state_at(ok_now + CaptureService::CLEAR_AFTER_OK_MS).is_none());
    pipe.stop();
}

#[test]
fn the_first_read_of_a_worker_counts_as_starting_while_it_waits_for_the_model() {
    let _why = br_testwhy::why!("B20-N1: the first read waits up to 20 s in the worker while the OCR model loads, and the replay showed 'cannot check screen text' after 5 s; that wait counts as starting, a later failure does not");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let loaded = Arc::new(AtomicBool::new(false));
    let loaded_cb = loaded.clone();
    let reader = SwitchReader::with_answer(move || {
        assert!(until(|| loaded_cb.load(Ordering::Acquire), Duration::from_secs(20)));
        Err(WorkerError::Reply("Device failed: busy.".to_string()))
    });
    let s1 = s.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s1.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let cs = CaptureService::new(
        Arc::new(move || s.clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        make_guard(),
        Some(pipe.clone()),
        Some(Arc::new(RedactionMasks::new())),
        false,
    );
    pipe.track_monitors(&[0]);
    pipe.post(non_forced_grab(0, 64, 32, 10, true, false, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) == 1, Duration::from_secs(5)));
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - 4 * CaptureService::WARN_AFTER_MS);
    assert!(pipe.masks_unchecked(), "the replay stays black while the model loads");
    assert!(cs.replay_text_state().is_none());

    loaded.store(true, Ordering::Release);
    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));
    assert!(!pipe.worker_starting());
    assert!(pipe.masks_unchecked());
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - CaptureService::WARN_AFTER_MS);
    assert_eq!(
        Some(br_contracts::ReplayTextReason::Failing),
        cs.replay_text_state().map(|s| s.reason)
    );
    pipe.stop();
}

#[test]
fn a_load_that_never_ends_counts_as_failing() {
    let _why = br_testwhy::why!("B20-P1: when the graphics or NPU driver hung while the OCR model loaded, every read answered 'Model loading' for ever, so no screen was saved and nobody was told; after 5 minutes it counts as a failed read, a slow first load does not, and a finished load starts the time again");
    let loading = || Err(WorkerError::Reply("Model loading: ocr.".to_string()));
    let reader = SwitchReader::with_answer(loading);
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(p3_settings),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let now = Arc::new(AtomicI64::new(10_000));
    let now_cb = now.clone();
    pipe.set_clock_for_test(Arc::new(move || now_cb.load(Ordering::Acquire)));
    let mut n = 0;
    let mut read = |times: i64| {
        for _ in 0..times {
            n += 1;
            let before = pipe.ocr_read() + pipe.redact_dropped();
            pipe.post(white_grab(0, 64, 32, None, n, None));
            assert!(until(
                || pipe.ocr_read() + pipe.redact_dropped() == before + 1,
                Duration::from_secs(20)
            ));
        }
    };
    read(1);
    now.fetch_add(KeyframePipeline::LOADING_FAILS_AFTER_MS - 1, Ordering::AcqRel);
    read(OcrHealth::FAILING_AFTER);
    assert!(!pipe.ocr_health().failing() && pipe.worker_starting());

    reader.set_answer(|| Ok(card_ocr_result(10, 10, false)));
    read(1);
    now.fetch_add(KeyframePipeline::LOADING_FAILS_AFTER_MS, Ordering::AcqRel);
    reader.set_answer(loading);
    read(OcrHealth::FAILING_AFTER);
    assert!(!pipe.ocr_health().failing(), "a new load has its own 5 minutes");

    now.fetch_add(KeyframePipeline::LOADING_FAILS_AFTER_MS, Ordering::AcqRel);
    read(OcrHealth::FAILING_AFTER);
    assert!(pipe.ocr_health().failing() && !pipe.worker_starting());
    assert!(pipe.masks_unchecked());
    pipe.stop();
}

#[test]
fn a_read_by_a_worker_with_old_settings_is_done_again_once() {
    let _why = br_testwhy::why!("B20-P2: when the text engine changed while a worker was starting, the screen was read with the old settings and marked as checked; a read that finds a restart pending is dropped and grabbed again, once, by the new worker");
    let launcher = FakeWorker::new();
    let sup = WorkerSupervisor::new(launcher.clone(), std::path::PathBuf::from("x"), || 120);
    let change = Arc::new(AtomicBool::new(true));
    let (sup_cb, change_cb) = (Arc::downgrade(&sup), change.clone());
    launcher.set_handler(move |req, _| {
        if req.op == "ocr" && change_cb.swap(false, Ordering::AcqRel) {
            sup_cb.upgrade().unwrap().request_restart("ocr.engine");
        }
        (req.op == "ocr").then(|| {
            let mut resp = WorkerResponse::ok(req.id);
            resp.ocr = Some(card_ocr_result(10, 10, false));
            (resp, Vec::new())
        })
    });
    let client = Arc::new(WorkerClient::new(sup.clone()));
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(p3_settings),
        Arc::new(|_| {}),
        Some(Arc::new(WorkerKeyframeReader::new(client))),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let asked = Arc::new(AtomicUsize::new(0));
    let asked_cb = asked.clone();
    pipe.set_ocr_dropped(Some(Arc::new(move |_| {
        asked_cb.fetch_add(1, Ordering::AcqRel);
    })));
    pipe.track_monitors(&[0]);
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| asked.load(Ordering::Acquire) + pipe.kept() as usize == 1, Duration::from_secs(20)));
    assert_eq!(0, pipe.kept());
    assert!(pipe.monitor_unchecked(0));
    for n in 2..5u64 {
        pipe.post(white_grab(0, 64, 32, None, n, None));
        assert!(until(|| pipe.kept() as u64 == n - 1, Duration::from_secs(20)), "grab {n}");
    }
    assert!(!pipe.monitor_unchecked(0));
    assert_eq!(1, asked.load(Ordering::Acquire));
    assert_eq!(2, launcher.starts());
    assert!(!pipe.ocr_health().failing() && !sup.restart_pending());
    pipe.stop();
    sup.dispose();
}

#[test]
fn full_queue_keeps_the_newest_grab_so_the_screen_gets_checked() {
    let _why = br_testwhy::why!("fd6d97b: a full OCR queue dropped new grabs leaving screens unchecked; superseding with the newest grab ensures the monitor becomes checked (agents.md 5)");
    let reader = BlockedReader::new();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(300)),
    );
    pipe.track_monitors(&[0]);
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
    for i in 1..=20u64 {
        pipe.post(white_grab(0, 64, 32, None, i, None));
    }
    assert_eq!(0, pipe.dropped());
    assert_eq!(19, pipe.superseded());
    assert!(pipe.monitor_unchecked(0));
    reader.release();
    assert!(
        until(|| !pipe.monitor_unchecked(0), Duration::from_secs(10)),
        "the newest grabs were read, so the screen counts as checked"
    );
    pipe.stop();
}

fn blocked_pipeline(reader: &Arc<BlockedReader>) -> Arc<KeyframePipeline> {
    let store = FakeStore::new();
    let st_cb = store.clone();
    KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(300)),
    )
}

fn slot_grab(monitor: i32, keyframe: bool, sample: bool, foreground: bool, ticks: i64) -> KeyframeGrab {
    let mut g = non_forced_grab(monitor, 8, 4, 0, keyframe, sample, None);
    g.request.foreground = foreground;
    g.grab_ticks = ticks;
    g
}

#[test]
fn newer_grab_of_same_monitor_replaces_waiting_one() {
    let _why = br_testwhy::why!("P4 (63f0074): latest-wins per-monitor pending slot replaces and frees an older waiting grab at once so OCR never wastes time on stale frames (agents.md 3.2)");
    let reader = BlockedReader::new();
    let pipe = blocked_pipeline(&reader);
    pipe.post(white_grab(1, 64, 32, None, 0, None));
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
    let old_live = Arc::new(AtomicI64::new(0));
    let new_live = Arc::new(AtomicI64::new(0));
    pipe.post(white_grab(0, 64, 32, None, 1, None).with_live_counter(old_live.clone()));
    pipe.post(white_grab(0, 64, 32, None, 2, None).with_live_counter(new_live.clone()));
    assert_eq!(1, pipe.superseded());
    assert_eq!(0, pipe.dropped());
    assert_eq!(0, old_live.load(Ordering::Acquire), "replaced grab is freed at once");
    assert_eq!(1, new_live.load(Ordering::Acquire));
    reader.release();
    assert!(until(|| pipe.kept() == 2, Duration::from_secs(5)));
    assert_eq!(2, reader.calls.load(Ordering::Acquire), "one read per monitor");
    pipe.stop();
    assert_eq!(0, new_live.load(Ordering::Acquire));
}

#[test]
fn replaced_sample_keeps_keyframe_flag() {
    let _why = br_testwhy::why!("P4 (63f0074): when a newer replay sample replaces a waiting keyframe on the same monitor, the merged grab must preserve keyframe = true");
    let reader = BlockedReader::new();
    let pipe = blocked_pipeline(&reader);
    pipe.post(white_grab(1, 64, 32, None, 0, None));
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    pipe.post(non_forced_grab(0, 64, 32, 10, false, true, None));
    assert_eq!(1, pipe.superseded());
    reader.release();
    assert!(
        until(|| pipe.kept() == 2, Duration::from_secs(5)),
        "the merged grab of monitor 0 was stored as a keyframe"
    );
    pipe.stop();
}

#[test]
fn mask_only_grab_never_becomes_a_keyframe() {
    let _why = br_testwhy::why!("PRIVACY / edaf4e3: a mask-only grab taken while a denied window was foreground must never supersede or merge into a pending keyframe slot (agents.md 5)");
    let reader = BlockedReader::new();
    let pipe = blocked_pipeline(&reader);
    pipe.post(white_grab(1, 64, 32, None, 0, None));
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 1,
        Duration::from_secs(5)
    ));
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    let mut mask = non_forced_grab(0, 64, 32, 10, false, true, None);
    mask.request.mask_only = true;
    mask.request.app = String::new();
    mask.request.title = String::new();
    mask.request.exe_path = String::new();
    pipe.post(mask);
    assert_eq!(0, pipe.superseded(), "a mask refresh never replaces a pending keyframe");
    reader.release();
    assert!(until(
        || reader.calls.load(Ordering::Acquire) == 3,
        Duration::from_secs(5)
    ));
    assert!(until(|| pipe.kept() >= 2, Duration::from_secs(5)), "the allowed app's keyframe is stored");
    assert!(
        !until(|| pipe.kept() >= 3, Duration::from_millis(500)),
        "a grab taken while the foreground was denied is not stored"
    );
    assert_eq!(2, pipe.kept());
    pipe.stop();
}

#[test]
fn foreground_keyframe_is_taken_first() {
    let _why = br_testwhy::why!("P4 (63f0074): KeyframePipeline::pick_next must pick the foreground monitor's keyframe ahead of background monitors and samples (agents.md 3.2)");
    let slots = vec![
        slot_grab(0, true, false, false, 10),
        slot_grab(2, false, true, false, 1),
        slot_grab(1, true, false, true, 20),
    ];
    assert_eq!(Some(2), KeyframePipeline::pick_next(&slots));
    assert_eq!(Some(0), KeyframePipeline::pick_next(&slots[..2]));
    assert_eq!(None, KeyframePipeline::pick_next(&[]));
}

#[test]
fn keyframe_is_taken_before_sample() {
    let _why = br_testwhy::why!("P4 (63f0074): KeyframePipeline::pick_next must pick keyframes ahead of replay samples and rank mask-only grabs with samples (agents.md 3.2)");
    let slots = vec![
        slot_grab(0, false, true, true, 1),
        slot_grab(1, true, false, false, 9),
        slot_grab(2, true, true, false, 5),
    ];
    assert_eq!(Some(2), KeyframePipeline::pick_next(&slots));
    assert_eq!(Some(1), KeyframePipeline::pick_next(&slots[..2]));
    let mut mask = slot_grab(3, true, false, true, 0);
    mask.request.mask_only = true;
    let slots = vec![mask, slot_grab(4, false, true, false, 2)];
    assert_eq!(Some(0), KeyframePipeline::pick_next(&slots), "mask-only ranks with samples");
}

#[test]
fn warning_clock_follows_each_screen_not_any_screen() {
    let _why = br_testwhy::why!("fd6d97b: unchecked-text warning clock must track each monitor separately so a newly unchecked monitor does not inherit another monitor's old timer (agents.md 5)");
    let fail = Arc::new(AtomicBool::new(false));
    let f2 = fail.clone();
    let reader = SwitchReader::with_answer(move || {
        if f2.load(Ordering::Acquire) {
            Err(WorkerError::Reply("busy".to_string()))
        } else {
            Ok(OcrResult {
                lines: Vec::new(),
                engine: "fake".to_string(),
                ms: 1.0,
                entities_missing: false,
                model: None,
            })
        }
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(300)),
    );
    pipe.track_monitors(&[0, 1]);
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    pipe.post(white_grab(1, 64, 32, None, 2, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    assert!(pipe.reads_working());

    fail.store(true, Ordering::Release);
    pipe.post(white_grab(0, 64, 32, None, 3, None));
    assert!(until(|| pipe.monitor_unchecked(0), Duration::from_secs(5)));
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - 60_000);
    assert!(pipe.unchecked_for_ms() >= 60_000, "screen 0 really waits a minute");

    pipe.post(white_grab(1, 64, 32, None, 4, None));
    assert!(until(|| pipe.monitor_unchecked(1), Duration::from_secs(5)));
    fail.store(false, Ordering::Release);
    pipe.post(white_grab(0, 64, 32, None, 5, None));
    assert!(until(|| !pipe.monitor_unchecked(0), Duration::from_secs(5)));
    assert!(pipe.masks_unchecked(), "screen 1 still waits");
    assert!(
        pipe.unchecked_for_ms() < CaptureService::WARN_AFTER_MS,
        "screen 1 only just became unchecked: {} ms",
        pipe.unchecked_for_ms()
    );
    pipe.stop();
}

#[test]
fn held_screen_is_left_out_of_the_warning_clock() {
    let _why = br_testwhy::why!("d41afa8: guardrail-held monitors triggered false replay-text warnings; unchecked_for_ms_except must exclude held screens and restart their clock on release (agents.md 5)");
    let fail = Arc::new(AtomicBool::new(true));
    let f2 = fail.clone();
    let reader = SwitchReader::with_answer(move || {
        if f2.load(Ordering::Acquire) {
            Err(WorkerError::Reply("busy".to_string()))
        } else {
            Ok(OcrResult {
                lines: Vec::new(),
                engine: "fake".to_string(),
                ms: 1.0,
                entities_missing: false,
                model: None,
            })
        }
    });
    let store = FakeStore::new();
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        Some(Duration::from_secs(300)),
    );
    pipe.track_monitors(&[0, 1]);
    pipe.post(white_grab(1, 64, 32, None, 1, None));
    assert!(until(|| pipe.monitor_unchecked(1), Duration::from_secs(5)));
    fail.store(false, Ordering::Release);
    pipe.post(white_grab(1, 64, 32, None, 2, None));
    pipe.post(white_grab(0, 64, 32, None, 3, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));

    fail.store(true, Ordering::Release);
    pipe.post(white_grab(0, 64, 32, None, 4, None));
    assert!(until(|| pipe.monitor_unchecked(0), Duration::from_secs(5)));
    pipe.set_any_unchecked_at_ms_for_test(tick_count64() - 60_000);
    assert!(pipe.unchecked_for_ms() >= 60_000);
    assert_eq!(0, pipe.unchecked_for_ms_except(&[0]), "only the held screen waits");
    assert!(pipe.unchecked_for_ms_except(&[1]) >= 60_000, "a held other screen changes nothing");

    pipe.restart_unchecked_clock_for(0);
    assert!(
        pipe.unchecked_for_ms() < CaptureService::WARN_AFTER_MS,
        "clock restarted: {} ms",
        pipe.unchecked_for_ms()
    );
    fail.store(false, Ordering::Release);
    pipe.post(white_grab(0, 64, 32, None, 5, None));
    assert!(until(|| !pipe.masks_unchecked(), Duration::from_secs(5)));
    pipe.stop();
}

#[test]
fn transcription_waits_for_screen_reads() {
    let _why = br_testwhy::why!("fd6d97b: ScreenReadsFirst holds Whisper transcription behind active OCR screen reads up to max wait and exits immediately on cancel (agents.md 5)");
    use br_agent::worker::ScreenReadsFirst;
    use br_core::CancelSource;
    let gate = Arc::new(ScreenReadsFirst::new());
    let cs = CancelSource::new();
    assert!(gate.wait_for_reads(Duration::from_secs(5), &cs.token()), "no read: goes at once");

    let read = gate.read();
    assert_eq!(1, gate.reads());
    let g2 = gate.clone();
    let tok = cs.token();
    let t0 = std::time::Instant::now();
    let waiter = thread::spawn(move || {
        let ok = g2.wait_for_reads(Duration::from_secs(60), &tok);
        (ok, t0.elapsed())
    });
    thread::sleep(Duration::from_millis(300));
    assert!(!waiter.is_finished(), "waits while a screen is read");
    drop(read);
    let (ok, waited) = waiter.join().unwrap();
    assert!(ok);
    assert!(waited >= Duration::from_millis(250) && waited < Duration::from_secs(50));
    assert_eq!(0, gate.reads());

    let _held = gate.read();
    let t0 = std::time::Instant::now();
    assert!(gate.wait_for_reads(Duration::from_millis(200), &cs.token()), "max wait: goes anyway");
    assert!(t0.elapsed() >= Duration::from_millis(150));
    cs.cancel();
    assert!(!gate.wait_for_reads(Duration::from_secs(10), &cs.token()), "cancelled");
}

#[test]
fn sample_lane_promotes_screen_unchecked_over_30_s() {
    let _why = br_testwhy::why!("P2 (0470c06): sample_lane promotes a replay sample to WorkerLane::Keyframe once a screen has been unchecked for more than 30 s (agents.md 3.2)");
    use br_agent::capture::keyframe_pipeline::{UNCHECKED_PROMOTE_MS, sample_lane};
    use br_agent::worker::WorkerLane;
    let now = 100_000;
    assert_eq!(WorkerLane::Sample, sample_lane(None, now));
    assert_eq!(WorkerLane::Sample, sample_lane(Some(now - 5_000), now));
    assert_eq!(
        WorkerLane::Sample,
        sample_lane(Some(now - UNCHECKED_PROMOTE_MS), now)
    );
    assert_eq!(
        WorkerLane::Keyframe,
        sample_lane(Some(now - UNCHECKED_PROMOTE_MS - 1), now)
    );
}

#[test]
fn timed_out_keyframe_is_held_and_stored_after_a_later_read() {
    let _why = br_testwhy::why!("P1 (8b810a0): a timed-out keyframe is held in RAM and stored with its original timestamp once a retry OCR read succeeds (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = calls.clone();
    let reader = SwitchReader::with_answer(move || {
        if calls_cb.fetch_add(1, Ordering::AcqRel) == 0 {
            Err(WorkerError::Cancelled)
        } else {
            Ok(OcrResult {
                lines: vec![ocr_line("hello world", 5, 5, 16, None)],
                engine: "onnx".to_string(),
                ms: 4.0,
                entities_missing: false,
                model: None,
            })
        }
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let mut g = white_grab(0, 64, 32, None, 1, None);
    let orig_ts = Utc::now() - ChronoDuration::seconds(42);
    g.request.ts = orig_ts;
    pipe.post(g);

    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert_eq!(0, pipe.redact_dropped());
    assert_eq!(1, pipe.hold_recovered());
    assert_eq!(0, pipe.held_count());
    let guard = store.inner.lock().unwrap();
    let cap = guard.screens.values().next().unwrap();
    assert_eq!(orig_ts, cap.ts);
    assert!(cap.text.as_deref().unwrap_or("").contains("hello world"));
    drop(guard);
    pipe.stop();
}

#[test]
fn a_screen_whose_read_was_cut_off_by_a_worker_restart_is_kept() {
    let _why = br_testwhy::why!("0.8.0 hand check round 1c: every screen that was being read while the worker stopped for new model files was dropped; it is held now and read again when the worker is back");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = calls.clone();
    let reader = SwitchReader::with_answer(move || {
        if calls_cb.fetch_add(1, Ordering::AcqRel) == 0 {
            Err(WorkerError::Transport(br_agent::worker::STOPPED_MESSAGE.to_string()))
        } else {
            Ok(OcrResult {
                lines: vec![ocr_line("hello world", 5, 5, 16, None)],
                engine: "onnx".to_string(),
                ms: 4.0,
                entities_missing: false,
                model: None,
            })
        }
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let mut g = white_grab(0, 64, 32, None, 1, None);
    let orig_ts = Utc::now() - ChronoDuration::seconds(42);
    g.request.ts = orig_ts;
    pipe.post(g);

    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert_eq!(0, pipe.redact_dropped());
    assert_eq!(1, pipe.hold_recovered());
    assert_eq!(0, pipe.held_count());
    let guard = store.inner.lock().unwrap();
    let cap = guard.screens.values().next().unwrap();
    assert_eq!(orig_ts, cap.ts);
    assert!(cap.text.as_deref().unwrap_or("").contains("hello world"));
    drop(guard);
    pipe.stop();
}

#[test]
fn held_keyframe_is_never_stored_without_a_read() {
    let _why = br_testwhy::why!("PRIVACY / P1 (8b810a0): a held keyframe whose hold age expires without a successful OCR read must be dropped and never stored unredacted (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let now = Arc::new(AtomicI64::new(10_000));
    let now_cb = now.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_clock_for_test(Arc::new(move || now_cb.load(Ordering::Acquire)));
    pipe.set_hold_limits_for_test(3, 1_000);

    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));
    now.fetch_add(1_000, Ordering::AcqRel);
    assert!(until(|| pipe.hold_dropped_age() == 1, Duration::from_secs(5)));
    assert_eq!(1, pipe.redact_dropped());
    assert_eq!(0, pipe.held_count());
    assert!(store.inner.lock().unwrap().screens.is_empty());
    pipe.stop();
}

#[test]
fn held_keyframe_dropped_by_age_sends_the_no_ocr_signal() {
    let _why = br_testwhy::why!("s20 K14: a held keyframe dropped because no read came in time sent no 'no_ocr' signal, so a Recall Gate rule on blocked captures did not run; the age drop sends it now");
    let app = "k14-age-drop.exe";
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let now = Arc::new(AtomicI64::new(10_000));
    let now_cb = now.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_clock_for_test(Arc::new(move || now_cb.load(Ordering::Acquire)));
    pipe.set_hold_limits_for_test(3, 1_000);
    gate_signals::set_wanted(gate_signals::WANT_BLOCKED);

    let mut g = white_grab(0, 64, 32, None, 1, None);
    g.request.app = app.to_string();
    pipe.post(g);
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));
    now.fetch_add(1_000, Ordering::AcqRel);
    assert!(until(|| pipe.hold_dropped_age() == 1, Duration::from_secs(5)));
    let hits = gate_signals::drain()
        .into_iter()
        .filter(|s| matches!(s, gate_signals::Signal::Blocked { app: a, reason: "no_ocr", .. } if a == app))
        .count();
    gate_signals::set_wanted(0);
    pipe.stop();
    assert_eq!(1, hits);
}

#[test]
fn hold_is_bounded_per_monitor() {
    let _why = br_testwhy::why!("P1 (8b810a0): held keyframe queue is capped at HOLD_PER_MONITOR per monitor, evicting the oldest and notifying ocr_dropped when full (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let dropped = Arc::new(Mutex::new(Vec::<i32>::new()));
    let dropped_cb = dropped.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_ocr_dropped(Some(Arc::new(move |m| {
        dropped_cb.lock().unwrap().push(m);
    })));

    let total = KeyframePipeline::HOLD_PER_MONITOR + 1;
    for i in 0..total {
        pipe.post(white_grab(0, 64, 32, None, i as u64, Some((i * 10) as u8)));
        assert!(until(
            || reader.calls.load(Ordering::Acquire) == i + 1,
            Duration::from_secs(5)
        ));
    }
    assert!(until(
        || pipe.hold_dropped_full() == 1,
        Duration::from_secs(5)
    ));
    assert_eq!(KeyframePipeline::HOLD_PER_MONITOR, pipe.held_count());
    assert_eq!(1, pipe.redact_dropped());
    assert_eq!(vec![0], *dropped.lock().unwrap());
    pipe.stop();
}

#[test]
fn flush_clears_hold_and_zeroes_pixels() {
    let _why = br_testwhy::why!("PRIVACY / P1 (8b810a0): pipe.flush() on Panic or purge must immediately clear held keyframes and release/zero their pixel buffers (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let live = Arc::new(AtomicI64::new(0));
    let g = white_grab(0, 64, 32, None, 1, None).with_live_counter(live.clone());
    pipe.post(g);
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));
    assert_eq!(1, live.load(Ordering::Acquire));

    pipe.flush();
    assert_eq!(0, pipe.held_count());
    assert_eq!(1, pipe.hold_cleared());
    assert_eq!(0, pipe.redact_dropped());
    assert_eq!(0, live.load(Ordering::Acquire));
    pipe.stop();
}

#[test]
fn pause_clears_hold() {
    let _why = br_testwhy::why!("PRIVACY / P1 (8b810a0): pausing capture clears held keyframes via clear_hold without counting them as redaction drops (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));

    pipe.clear_hold("paused");
    assert_eq!(0, pipe.held_count());
    assert_eq!(1, pipe.hold_cleared());
    assert_eq!(0, pipe.redact_dropped());
    pipe.stop();
}

#[test]
fn samples_are_not_held() {
    let _why = br_testwhy::why!("P1 (8b810a0): timed-out replay samples are dropped immediately rather than held in RAM like keyframes (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let mut g = white_grab(0, 64, 32, None, 1, None);
    g.request.keyframe = false;
    g.request.replay_sample = true;
    pipe.post(g);

    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));
    assert_eq!(0, pipe.held_count());
    assert_eq!(0, pipe.held_total());
    pipe.stop();
}

#[test]
fn late_retry_of_an_older_frame_keeps_newer_masks() {
    let _why = br_testwhy::why!("PRIVACY / edaf4e3: a late OCR retry of an older held frame must not overwrite fresher RedactionMasks written by a newer frame (agents.md 5)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let masks = Arc::new(RedactionMasks::new());
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(masks.clone()),
        None,
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));
    reader.set_answer(|| Ok(card_ocr_result(5, 5, false)));
    pipe.post(white_grab(0, 64, 32, None, 2, None));
    assert!(until(|| !masks.get(0).is_empty(), Duration::from_secs(5)));
    reader.set_answer(|| {
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "onnx".to_string(),
            ms: 2.0,
            entities_missing: false,
            model: None,
        })
    });
    reader.set_worker_free(true);
    assert!(until(|| pipe.held_count() == 0, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(100));
    assert!(!masks.get(0).is_empty(), "the older frame's empty boxes do not replace newer masks");
    assert!(!pipe.masks_unchecked());
    pipe.stop();
}

#[test]
fn retry_waits_for_worker_free() {
    let _why = br_testwhy::why!("P1 (8b810a0): held keyframes wait until the OCR worker reports free before retrying so retries do not starve live screen reads (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.held_count() == 1, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(80));
    assert_eq!(1, reader.calls.load(Ordering::Acquire));

    reader.set_answer(|| {
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "onnx".to_string(),
            ms: 2.0,
            entities_missing: false,
            model: None,
        })
    });
    reader.set_worker_free(true);
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert_eq!(1, pipe.hold_recovered());
    assert_eq!(2, reader.calls.load(Ordering::Acquire));
    pipe.stop();
}

#[test]
fn no_text_redaction_stores_without_text_unchanged() {
    let _why = br_testwhy::why!("P1 (8b810a0): when all text redactors are off, a timed-out keyframe is stored directly without text instead of being held (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    s.privacy.redact_passwords = false;
    s.privacy.redact_cards = false;
    s.privacy.redact_ids = false;
    s.privacy.redact_birth_dates = false;
    s.privacy.redact_emails = false;
    s.privacy.redact_phones = false;
    s.privacy.redact_names = false;
    s.privacy.redact_addresses = false;
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    assert_eq!(1, pipe.ocr_failed());
    assert_eq!(0, pipe.held_total());
    assert!(store.inner.lock().unwrap().screens.values().next().unwrap().text.is_none());
    pipe.stop();
}

#[test]
fn a_missing_windows_text_language_is_remembered_until_a_read_works() {
    let _why = br_testwhy::why!("V4 (B17): the agent did not tell a missing Windows text recognition language from a missing model, so the banner gave advice that did not help; the pipeline remembers which one the worker named");
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Reply("Model not installed: windows-ocr.".to_string())));
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(Settings::default),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    assert!(!pipe.windows_ocr_unusable());
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.ocr_unavailable() == 1, Duration::from_secs(5)));
    assert!(pipe.ocr_not_installed() && pipe.windows_ocr_unusable());

    reader.set_answer(|| Err(WorkerError::Reply("Model not installed: ocr.".to_string())));
    pipe.post(white_grab(0, 64, 32, None, 2, Some(10)));
    assert!(until(|| pipe.ocr_unavailable() == 2, Duration::from_secs(5)));
    assert!(pipe.ocr_not_installed() && !pipe.windows_ocr_unusable());

    pipe.set_ocr_installed(true);
    reader.set_answer(|| Err(WorkerError::Reply("Model not installed: windows-ocr.".to_string())));
    pipe.post(white_grab(0, 64, 32, None, 3, Some(20)));
    assert!(until(|| pipe.windows_ocr_unusable(), Duration::from_secs(5)));
    assert!(until(|| pipe.ocr_unavailable() == 3, Duration::from_secs(5)));
    assert!(pipe.ocr_not_installed(), "our own model does not help while Windows OCR is chosen");

    reader.set_answer(|| {
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "windows".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    pipe.post(white_grab(0, 64, 32, None, 4, Some(30)));
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(5)));
    assert!(!pipe.windows_ocr_unusable() && !pipe.ocr_not_installed());
    pipe.stop();
}

#[test]
fn permanent_missing_ocr_sets_ocr_not_installed() {
    let _why = br_testwhy::why!("P1 (8b810a0): Model not installed: ocr. sets ocr_not_installed() for UI/status reporting and clears it once a subsequent OCR read succeeds (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| {
        Err(WorkerError::Reply("Model not installed: ocr.".to_string()))
    });
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    assert!(!pipe.ocr_not_installed());
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.ocr_unavailable() == 1, Duration::from_secs(5)));
    assert!(pipe.ocr_not_installed());

    reader.set_answer(|| {
        Ok(OcrResult {
            lines: Vec::new(),
            engine: "onnx".to_string(),
            ms: 1.0,
            entities_missing: false,
            model: None,
        })
    });
    pipe.post(white_grab(0, 64, 32, None, 2, Some(10)));
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(5)));
    assert!(!pipe.ocr_not_installed());
    pipe.stop();
}

#[test]
fn forced_timeout_increments_ocr_timeouts() {
    let _why = br_testwhy::why!("P6 (91acdae): OCR timeouts must increment both ocr_timeouts() and drop_counts().ocr_timeouts for per-reason pipeline diagnostics (agents.md 3.2)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader = SwitchReader::with_answer(|| Err(WorkerError::Cancelled));
    reader.set_worker_free(false);
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.post(white_grab(0, 64, 32, None, 1, None));
    assert!(until(|| pipe.ocr_timeouts() == 1, Duration::from_secs(5)));
    assert_eq!(1, pipe.drop_counts().ocr_timeouts);
    pipe.stop();
}

#[test]
fn full_queue_eviction_increments_worker_busy() {
    let _why = br_testwhy::why!("P6 (91acdae): full-queue eviction across distinct monitors must increment drop_counts().worker_busy for per-reason pipeline diagnostics (agents.md 3.2)");
    let reader = BlockedReader::new();
    let pipe = blocked_pipeline(&reader);
    pipe.post(white_grab(0, 16, 8, None, 0, None));
    assert!(until(|| reader.calls.load(Ordering::Acquire) == 1, Duration::from_secs(5)));
    for m in 1..=(KeyframePipeline::CHANNEL_CAPACITY as i32 + 1) {
        pipe.post(white_grab(m, 16, 8, None, m as u64, None));
    }
    assert_eq!(1, pipe.dropped());
    assert_eq!(1, pipe.drop_counts().worker_busy);
    reader.release();
    pipe.stop();
}

#[test]
fn missing_recogniser_with_ocr_installed_drops_keyframe_when_redaction_on() {
    let _why = br_testwhy::why!("PRIVACY / S7 (81c559a): when OCR is installed but a script recogniser is missing, Model not installed: ocr. must fail closed and drop the keyframe (agents.md 5)");
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = FakeStore::new();
    let st_cb = store.clone();
    let reader =
        SwitchReader::with_answer(|| Err(WorkerError::Reply("Model not installed: ocr.".to_string())));
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(reader),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_ocr_installed(true);
    pipe.post(white_grab(0, 64, 32, None, 0, None));
    assert!(until(|| pipe.redact_dropped() == 1, Duration::from_secs(5)));
    assert!(store.inner.lock().unwrap().screens.is_empty());
    assert_eq!(0, pipe.ocr_unavailable());
    pipe.stop();
}

#[test]
fn password_label_needs_an_assignment_or_its_own_line() {
    let _why = br_testwhy::why!("fc43519: prose mentioning password or quoted Password: falsely redacted adjacent text; password labels must be an assignment or standalone form label");
    let mut pw = RedactionOptions::NONE;
    pw.passwords = true;
    let prose = "Black out password boxes in the active window";
    assert_eq!(prose, Redactor::apply(&[ocr_line(prose, 0, 0, 20, None)], &[], pw, "").text);
    let quoted = "text after labels such as \"Password:\"…";
    let below = "and the line under it";
    let lines = [ocr_line(quoted, 0, 0, 20, None), ocr_line(below, 0, 30, 20, None)];
    let res = Redactor::apply(&lines, &[], pw, "");
    assert!(res.text.contains(below), "{}", res.text);
    assert_eq!(
        "Password:",
        Redactor::apply(&[ocr_line("Password: hunter2", 0, 0, 20, None)], &[], pw, "").text
    );
    let label = [ocr_line("Password", 0, 0, 20, None), ocr_line("hunter2", 0, 30, 20, None)];
    assert!(!Redactor::apply(&label, &[], pw, "").text.contains("hunter2"));
    let form = [ocr_line("Enter your password:", 0, 0, 20, None), ocr_line("hunter2", 0, 30, 20, None)];
    assert!(!Redactor::apply(&form, &[], pw, "").text.contains("hunter2"));
}

#[test]
fn ner_birth_date_needs_a_birth_label_nearby() {
    let _why = br_testwhy::why!("fc43519: NER falsely tagged ordinary dates as birthDate; NER birth-date redaction must require a birth label nearby");
    let mut bday = RedactionOptions::NONE;
    bday.birth_dates = true;
    let date = |y: i32| {
        ocr_line(
            "09/12/2026",
            0,
            y,
            20,
            Some(vec![OcrEntity {
                start: 0,
                length: 10,
                label: "birthDate".to_string(),
                score: 0.95,
            }]),
        )
    };
    assert_eq!("09/12/2026", Redactor::apply(&[date(0)], &[], bday, "").text);
    let labelled = [ocr_line("Date of birth", 0, 0, 20, None), date(30)];
    assert!(!Redactor::apply(&labelled, &[], bday, "").text.contains("09/12/2026"));
}

#[test]
fn a_picture_the_store_refused_is_kept_next_time_s21_a3() {
    let _why = br_testwhy::why!("S21-A3: a picture counted as kept before it was stored, so after one store error the unchanged screen was never stored; it is asked for again 30 s later, not at every interval");
    struct Flaky(Arc<FakeStore>, AtomicBool);
    impl KeyframeStore for Flaky {
        fn add_screen_capture(
            &self,
            cap: &NewScreenCapture,
        ) -> Result<String, br_agent::capture::KeyframeStoreError> {
            if self.1.load(Ordering::Acquire) {
                return Err(br_agent::capture::KeyframeStoreError::Other("disk full".to_string()));
            }
            self.0.add_screen_capture(cap)
        }
    }
    let mut s = Settings::default();
    s.keyframes.format = "webp".to_string();
    let store = Arc::new(Flaky(FakeStore::new(), AtomicBool::new(true)));
    let st_cb = store.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(SwitchReader::new()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let retried = Arc::new(AtomicUsize::new(0));
    let retried_cb = retried.clone();
    pipe.set_ocr_dropped(Some(Arc::new(move |_| {
        retried_cb.fetch_add(1, Ordering::AcqRel);
    })));
    let clock = Arc::new(AtomicI64::new(1_000));
    let clock_cb = clock.clone();
    pipe.set_clock_for_test(Arc::new(move || clock_cb.load(Ordering::Acquire)));
    let grab = || non_forced_grab(0, 64, 32, 0, true, false, None);
    pipe.post(grab());
    assert!(until(|| pipe.failed() == 1, Duration::from_secs(5)));
    clock.fetch_add(KeyframePipeline::KEEP_RETRY_MS - 1, Ordering::AcqRel);
    pipe.post(grab());
    assert!(until(|| pipe.skipped_similar() == 1, Duration::from_secs(5)));
    assert_eq!(0, retried.load(Ordering::Acquire), "no retry before its time");
    clock.fetch_add(1, Ordering::AcqRel);
    assert!(
        until(|| retried.load(Ordering::Acquire) == 1, Duration::from_secs(5)),
        "the screen is asked for a new grab"
    );
    pipe.post(grab());
    assert!(until(|| pipe.failed() == 2, Duration::from_secs(5)));
    store.1.store(false, Ordering::Release);
    clock.fetch_add(KeyframePipeline::KEEP_RETRY_MS, Ordering::AcqRel);
    assert!(until(|| retried.load(Ordering::Acquire) == 2, Duration::from_secs(5)));
    pipe.post(grab());
    assert!(until(|| pipe.kept() == 1, Duration::from_secs(5)));
    clock.fetch_add(KeyframePipeline::KEEP_RETRY_MS, Ordering::AcqRel);
    pipe.post(grab());
    assert!(until(|| pipe.skipped_similar() == 2, Duration::from_secs(5)));
    pipe.stop();
    assert_eq!(2, retried.load(Ordering::Acquire), "a stored picture needs no retry");
}

#[test]
fn a_still_screen_is_not_forced_when_text_recognition_is_off_s21_a2() {
    let _why = br_testwhy::why!("S21-A2: with text recognition off no monitor ever counts as checked, so each replay sample forced the keyframe and a still screen was stored again and again");
    let settings = Arc::new(Mutex::new(Settings::default()));
    let store = FakeStore::new();
    let st_cb = store.clone();
    let s_pipe = settings.clone();
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st_cb.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s_pipe.lock().unwrap().clone()),
        Arc::new(|_| {}),
        Some(SwitchReader::new()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    let s_cap = settings.clone();
    let cs = CaptureService::new(
        Arc::new(move || s_cap.lock().unwrap().clone()),
        Arc::new(|| false),
        Arc::new(|| false),
        make_guard(),
        Some(pipe.clone()),
        None,
        false,
    );
    let out = Arc::new(OutputCapture::new(
        OutputInfo {
            index: 0,
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_luid: 1,
            vendor_id: 0x8086,
            adapter_name: "gpu".to_string(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            monitor: 0,
            refresh_hz: 60,
        },
        cs.devices().clone(),
        Arc::new(|_| {}),
    ));
    cs.set_outputs_for_test(vec![out.clone()], false);
    let forced = || {
        out.set_pending_keyframe(None);
        let snap = GuardSnapshot {
            decision: GuardDecision::ALLOWED,
            is_closed_sentinel: false,
            per_monitor: HashMap::from([(0, MonitorTop { monitor: 0, window: None, denied_visible: false })]),
            ..GuardSnapshot::closed()
        };
        cs.request_keyframes_with_snap(snap, false, true, true, false);
        out.pending_keyframe().expect("request queued").force
    };
    assert!(forced(), "control: text masks wanted and nothing read yet");
    settings.lock().unwrap().ocr.enabled = false;
    assert!(!forced(), "text recognition off: a sample must not force the keyframe");
    pipe.stop();
}

#[test]
fn a_number_in_an_arabic_line_is_covered_where_it_stands() {
    let _why = br_testwhy::why!("0.8.0 OCR 2.0: characters of a right-to-left line do not follow each other from left to right, so a box made from neighbouring cuts would cover the wrong place; it is made from the edges of each character, and from the whole line when they do not fit the text");
    let text = "\u{627}\u{628} 1234 \u{62c}";
    let edges = vec![[90, 100], [80, 90], [70, 80], [30, 40], [40, 50], [50, 60], [60, 70], [20, 30], [10, 20]];
    let mut l = OcrLine { icon_chars: 0, text: text.into(), x: 10, y: 5, w: 90, h: 10, confidence: 0.9, cuts: Vec::new(), edges, entities: None };
    let b = Redactor::span_box(&l, 3, 7);
    assert!(b.x <= 30 && b.x + b.w >= 70, "{b:?}");
    assert!(b.x > 10 && b.x + b.w < 100, "only the number and its margin: {b:?}");
    l.edges.pop();
    let b = Redactor::span_box(&l, 3, 7);
    assert!(b.x <= 10 && b.x + b.w >= 100, "{b:?}");
}

#[test]
fn a_misread_arabic_card_number_is_hidden() {
    let _why = br_testwhy::why!("hand-check round 1 of 0.8.0, check 147: card numbers in Arabic and Persian digits stayed readable in saved screens, because text recognition misreads some digits and the groups stand in reverse, so the checksum failed; length and groups are enough for these digits");
    let cards = RedactionOptions { cards: true, ..Default::default() };
    let swap = |t: &str, zero: u32| -> String {
        t.chars().map(|c| c.to_digit(10).and_then(|d| char::from_u32(zero + d)).unwrap_or(c)).collect()
    };
    let read = ["9903 3010 2336 5620", "5425 2334 3010 99031", "062023363009903", "9626 90130009 7011", "60110009 9013 94241", "9903-3010-2336-5625"];
    let other = ["1401 1402 1403 1404", "0912 345 6789", "2026-12-29 10:26", "12000 34000 56000", "1250 3400 5600", "9786001234567"];
    for zero in [0x0660, 0x06F0] {
        for text in read {
            assert_eq!(vec![(2, 2 + text.len())], Redactor::string_spans(&format!("x {} y", swap(text, zero)), cards), "{text}");
        }
        for text in other {
            assert!(Redactor::string_spans(&swap(text, zero), cards).is_empty(), "{text}");
        }
    }
    assert_eq!(vec![(0, 17)], Redactor::string_spans(&swap("\u{3a3}03907873\u{3f5}721)687", 0x06F0), cards));
    let _heh = br_testwhy::why!("hand-check round 1 of 0.8.0, check 147: a big card line stayed readable because its 5 was read as the letter heh; now heh and alef beside an Arabic digit count as digits");
    assert_eq!(vec![(1, 20)], Redactor::string_spans(&swap("(562\u{647}-2336-3010-9903)", 0x06F0), cards));
    assert!(Redactor::string_spans(&swap("562\u{647}\u{627} 2336 3010 990", 0x06F0), cards).is_empty());
    assert!(Redactor::string_spans("9903 3010 2336 5620", cards).is_empty());
}

#[test]
fn a_card_number_with_fives_read_as_s_or_dollar_is_hidden() {
    let _why = br_testwhy::why!("card sheets on the Optiplex, 2026-12-30: at 8 pt the first 5 of a card number was read as $ or S by both text models, so the number stayed readable; S and $ now count as a 5 in four groups of four");
    let cards = RedactionOptions { cards: true, ..Default::default() };
    for (text, span) in [
        ("Visa $425 2334 3010 9903", (5, 24)),
        ("Card number: $425 2334 3010 9903", (13, 32)),
        ("Visa S425 2334 3010 9903", (5, 24)),
        ("Pay with SSSS SSSS SSS5 4444", (9, 28)),
        ("$425-2334-3010-9903", (0, 19)),
        ("Card number: 5555 $ss5 $5s5 4444", (13, 32)),
    ] {
        assert_eq!(vec![span], Redactor::string_spans(text, cards), "{text}");
    }
    for text in ["Visa $425 2334 3010 9905", "SSSS SSSS SSSS 4444", "$425 $233 $301 $990", "5555 $555 5555 4444", "SSDS SSSS SSS5 4444", "costs $425 2334 3010"] {
        assert!(Redactor::string_spans(text, cards).is_empty(), "{text}");
    }
}

#[test]
fn a_card_number_with_a_misread_run_of_equal_digits_is_hidden() {
    let _why = br_testwhy::why!("hand-check round 1 of 0.8.0, check 110: small card numbers with many equal digits stayed readable in saved screens, because text recognition loses several of them, the spaces, or joins the label to the number; the long run is now made longer or shorter until the number is valid");
    let cards = RedactionOptions { cards: true, ..Default::default() };
    for (text, span) in [
        ("Vis8411111111 1111 1111", (3, 23)),
        ("411111 11 1111", (0, 14)),
        ("Card number:4111111111111", (12, 25)),
        ("Pay with 41111111", (9, 17)),
        ("Visa 4111111111111 12/28", (5, 18)),
        ("444333322221111", (0, 15)),
        ("601111111117", (0, 12)),
        ("sum 411111111111111 total", (4, 19)),
    ] {
        assert_eq!(vec![span], Redactor::string_spans(text, cards), "{text}");
    }
    for text in [
        "4000 4000 4000 4000", "5100 5000 5000 5000", "5000000000000", "420000000000", "1700000000000", "555-555-4444",
        "Order 5555555555", "1111 1111 1111", "40000000", "0x41111111", "4111 1111", "4 111 111 111", "4.1111111111", "#ff5555555555", "5111111 5222222",
    ] {
        assert!(Redactor::string_spans(text, cards).is_empty(), "{text}");
    }
}

#[test]
fn numbers_in_other_digits_are_hidden_like_0_to_9_s25() {
    let _why = br_testwhy::why!("S25-O1: the rules for cards, phones and dates counted only 0-9, so the same number in Arabic, Persian, Hindi, Thai or full-width digits stayed readable; digits are compared as 0-9, one character for one");
    let all = RedactionOptions { cards: true, phones: true, ..Default::default() };
    let swap = |t: &str, zero: u32| -> String {
        t.chars().map(|c| c.to_digit(10).and_then(|d| char::from_u32(zero + d)).unwrap_or(c)).collect()
    };
    for text in ["card 4111 1111 1111 1111 x", "tel +84 901 234 567 x"] {
        let want = Redactor::string_spans(text, all);
        assert!(!want.is_empty(), "{text}");
        for zero in [0x0660, 0x06F0, 0x0966, 0x0E50, 0xFF10] {
            assert_eq!(want, Redactor::string_spans(&swap(text, zero), all), "{text} with digits from {zero:x}");
        }
    }
    let parts: Vec<String> = ["4111", "1111", "1111", "1111"].iter().map(|p| swap(p, 0x06F0)).collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    assert!(br_core::text_redaction::split_card(&parts));
}

#[test]
fn a_replay_sample_in_a_pause_does_not_become_the_waiting_screenshot() {
    let _why = br_testwhy::why!("sweep 26 A3: in an automatic pause a replay sample replaced the screenshot that waited for text recognition and took over its flag, so a picture from the pause was saved");
    let reader = p3_card_reader();
    let store = FakeStore::new();
    let (st, sink) = (store.clone(), FakeSampleSink::new());
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(p3_settings),
        Arc::new(|_| {}),
        Some(reader.clone()),
        Some(Arc::new(RedactionMasks::new())),
        None,
    );
    pipe.set_sampler(Some(sink.clone()));
    reader.set_delay(Duration::from_millis(800));
    let titled = |mut g: KeyframeGrab, title: &str| {
        g.request.title = title.to_string();
        g
    };
    pipe.post(titled(white_grab(0, 400, 200, None, 0, None), "first"));
    assert!(until(|| reader.calls.load(Ordering::Acquire) == 1, Duration::from_secs(5)));
    pipe.post(titled(white_grab(0, 400, 200, None, 90, None), "before the pause"));
    assert!(pipe.set_keyframes_paused(true));
    assert!(!pipe.set_keyframes_paused(true), "the pause begins once");
    pipe.post(titled(p3_sample_grab(0), "in the pause"));
    assert!(until(|| sink.count() == 1, Duration::from_secs(10)));
    pipe.stop();
    let mut saved: Vec<String> = store.inner.lock().unwrap().screens.values().map(|c| c.title.clone()).collect();
    saved.sort();
    assert_eq!(saved, ["before the pause", "first"]);
}

#[test]
fn values_and_marked_numbers_in_other_digits_are_hidden() {
    let _why = br_testwhy::why!("sweep 26 C2 and G7: a password in full-width or Arabic digits went from the text but stayed in the window title, and a phone number or ID in such digits that only the name model finds stayed readable; both sides are compared in 0 to 9");
    let o = RedactionOptions::from_privacy(&PrivacySettings::default());
    let line = ocr_line("PIN code: \u{FF14}\u{FF17}\u{FF11}\u{FF11}x", 0, 0, 20, None);
    assert_eq!("Door - Notes", Redactor::apply(&[line], &[], o, "Door \u{FF14}\u{FF17}\u{FF11}\u{FF11}x - Notes").title);
    let arabic = "\u{0660}\u{0661}\u{0662}\u{0663}\u{0664}\u{0665}\u{0666}\u{0667}\u{0668}\u{0669}";
    let marked = |label: &str| {
        let e = OcrEntity { start: 5, length: 10, label: label.to_string(), score: 0.9 };
        Redactor::apply(&[ocr_line(&format!("Dial {arabic}"), 0, 0, 20, Some(vec![e]))], &[], RedactionOptions { ids: label == "id", phones: label == "phone", ..RedactionOptions::NONE }, "").text
    };
    assert_eq!(("Dial", "Dial"), (marked("phone").trim(), marked("id").trim()));
}
