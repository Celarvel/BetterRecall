// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `ocr retry` UI verb (0.4.3): grammar, UI-only, reply shape, warnings refreshed after a retry.

mod common;

use std::sync::atomic::Ordering;

use br_contracts::OcrRetry;
use br_core::CommandProcessor;
use common::ports::PortFixture;

#[test]
fn ocr_verb_grammar_reply_and_pipe_gate() {
    let _why = br_testwhy::why!("documented: ocr retry is UI-only without unlock gate, validates USAGE_OCR, returns OcrRetry JSON and refreshes warnings (agents.md 2.2)");
    let f = PortFixture::new();
    let mut ui = PortFixture::ui();

    for bad in ["ocr", "ocr bogus", "ocr retry now"] {
        let (ok, _, err) = f.call(&mut ui, bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::USAGE_OCR, err.unwrap(), "{bad}");
    }

    let (ok, _, err) = f.call(&mut ui, "ocr retry");
    assert!(!ok);
    assert_eq!("Not supported.", err.unwrap());
    assert_eq!(0, f.agent.warnings_changed_calls.load(Ordering::Acquire));

    f.agent.unlocked.store(false, Ordering::Release);
    *f.agent.ocr_retry_reply.lock().unwrap() = Some(OcrRetry {
        retried: false,
        models_missing: vec!["ocr".to_string()],
    });
    let (ok, data, _) = f.call(&mut ui, "OCR Retry");
    assert!(ok);
    let r: OcrRetry = serde_json::from_value(data.unwrap()).unwrap();
    assert!(!r.retried);
    assert_eq!(vec!["ocr".to_string()], r.models_missing);
    assert_eq!(1, f.agent.warnings_changed_calls.load(Ordering::Acquire));

    *f.agent.ocr_retry_reply.lock().unwrap() = Some(OcrRetry {
        retried: true,
        models_missing: Vec::new(),
    });
    let (ok, data, _) = f.call(&mut ui, "ocr retry");
    assert!(ok);
    let data = data.unwrap();
    assert_eq!(serde_json::json!({ "retried": true, "modelsMissing": [] }), data);

    for mut other in [PortFixture::mcp(), PortFixture::pub_sess()] {
        let (ok, _, err) = f.call(&mut other, "ocr retry");
        assert!(!ok);
        assert_eq!("Unknown command 'ocr'.", err.unwrap());
    }

    assert!(f.p.help_verbs(br_core::PipeKind::Ui).iter().any(|v| v == "ocr"));
    assert!(!f.p.help_verbs(br_core::PipeKind::Public).iter().any(|v| v == "ocr"));
}

#[test]
fn capture_recheck_verb_parses() {
    let _why = br_testwhy::why!("documented: capture recheck is UI-only, validates USAGE_CAPTURE, and returns CaptureRecheck JSON borderless state (agents.md 2.2)");
    use br_contracts::CaptureRecheck;

    let f = PortFixture::new();
    let mut ui = PortFixture::ui();

    for bad in ["capture", "capture bogus", "capture recheck now"] {
        let (ok, _, err) = f.call(&mut ui, bad);
        assert!(!ok, "{bad}");
        assert_eq!(CommandProcessor::USAGE_CAPTURE, err.unwrap(), "{bad}");
    }

    let (ok, _, err) = f.call(&mut ui, "capture recheck");
    assert!(!ok);
    assert_eq!("Not supported.", err.unwrap());
    assert_eq!(0, f.agent.warnings_changed_calls.load(Ordering::Acquire));

    f.agent.unlocked.store(false, Ordering::Release);
    *f.agent.capture_recheck_reply.lock().unwrap() = Some(CaptureRecheck {
        borderless: "allowed".to_string(),
    });
    let (ok, data, _) = f.call(&mut ui, "Capture Recheck");
    assert!(ok);
    let data = data.unwrap();
    assert_eq!(serde_json::json!({ "borderless": "allowed" }), data);
    let parsed: CaptureRecheck = serde_json::from_value(data).unwrap();
    assert_eq!("allowed", parsed.borderless);
    assert_eq!(1, f.agent.warnings_changed_calls.load(Ordering::Acquire));

    for mut other in [PortFixture::mcp(), PortFixture::pub_sess()] {
        let (ok, _, err) = f.call(&mut other, "capture recheck");
        assert!(!ok);
        assert_eq!("Unknown command 'capture'.", err.unwrap());
    }

    assert!(f.p.help_verbs(br_core::PipeKind::Ui).iter().any(|v| v == "capture"));
    assert!(!f.p.help_verbs(br_core::PipeKind::Public).iter().any(|v| v == "capture"));
}
