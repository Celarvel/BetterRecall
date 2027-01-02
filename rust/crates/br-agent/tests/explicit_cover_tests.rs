// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Covered windows with explicit text in the capture pipeline. Own test program: the switch for the text model is shared.

mod common;

use std::sync::Arc;
use std::time::Duration;

use br_agent::capture::{KeyframeGrab, KeyframePipeline, KeyframeReader, KeyframeRequest, KeyframeStore};
use br_agent::native::Rect;
use br_agent::privacy::RedactionMasks;
use br_agent::privacy::window_text::{self, Cover, TitledWindow};
use br_agent::worker::WorkerError;
use br_contracts::explicit_text::{ExplicitItem, ExplicitScore, MODEL_DIR, MODEL_FILE};
use br_contracts::{OcrResult, Settings};
use br_core::CancelToken;
use chrono::Utc;

use common::{FakeSampleSink, FakeStore, TempDir, ocr_line, until};

struct Reader;

impl KeyframeReader for Reader {
    fn read(&self, _: &[u8], _: i32, _: i32, _: i32, _: bool, _: &CancelToken) -> Result<OcrResult, WorkerError> {
        Ok(OcrResult { lines: vec![ocr_line("a story", 10, 10, 20, None)], engine: "fake".into(), ms: 1.0, entities_missing: false, model: None })
    }

    fn explicit_text(&self, items: &[ExplicitItem]) -> Result<Option<Vec<ExplicitScore>>, WorkerError> {
        Ok(Some(items.iter().map(|_| ExplicitScore { title: Some(9.0), text: Some(9.0) }).collect()))
    }
}

fn grab(hwnd: isize, title: &str, fill: u8, keyframe: bool) -> KeyframeGrab {
    let window = |hwnd, area, title: &str| TitledWindow { hwnd, area, title: title.into(), app: String::new() };
    let titled: Arc<[TitledWindow]> = vec![window(3, Rect::new(0, 190, 400, 200), ""), window(1, Rect::new(0, 0, 200, 100), "a story")].into();
    let req = KeyframeRequest {
        ts: Utc::now(),
        app: "browser".into(),
        exe_path: r"C:\browser.exe".into(),
        title: title.into(),
        context: "ctx".into(),
        force: true,
        max_width: 400,
        dirty_min_percent: 0.0,
        site: "story.example".into(),
        keyframe,
        replay_sample: !keyframe,
        trigger: false,
        secrets: None,
        bounds: Rect::new(0, 0, 400, 200),
        mask_only: false,
        foreground: true,
        windows: None,
        titled,
        hwnd,
    };
    let mut g = KeyframeGrab::alloc(0, req, 400, 200, 0);
    g.pixels_mut().fill(255);
    let half = g.pixels().len() / 2;
    g.pixels_mut()[..half].fill(fill);
    g
}

#[test]
fn a_sample_with_the_masks_of_the_last_read_hides_the_title_of_a_covered_window() {
    let _why = br_testwhy::why!("sweep 26 A1: a replay sample that took over the masks of the last read kept the title and site of a window covered for explicit text; the covered windows are kept with the masks. H2: a title that changed in between kept its name too; the window decides");
    let dir = TempDir::new("explicit-cover");
    let model = dir.path().join(MODEL_DIR);
    std::fs::create_dir_all(&model).unwrap();
    std::fs::write(model.join(MODEL_FILE), b"x").unwrap();
    window_text::look_for_model(dir.path());

    let store = FakeStore::new();
    let (st, sink, masks) = (store.clone(), FakeSampleSink::new(), Arc::new(RedactionMasks::new()));
    let mut s = Settings::default();
    s.keyframes.format = "webp".into();
    s.replay.searchable = true;
    s.replay.sample_seconds = 60;
    s.privacy.nsfw_filter = true;
    s.privacy.nsfw_text = true;
    let pipe = KeyframePipeline::new(
        Arc::new(move || Some(st.clone() as Arc<dyn KeyframeStore>)),
        Arc::new(move || s.clone()),
        Arc::new(|_| {}),
        Some(Arc::new(Reader)),
        Some(masks),
        None,
    );
    pipe.set_sampler(Some(sink.clone()));
    pipe.post(grab(1, "a story, page 2", 0, true));
    assert!(until(|| pipe.ocr_read() == 1, Duration::from_secs(10)));
    pipe.post(grab(1, "a story, page 3", 0, false));
    assert!(until(|| sink.count() == 1, Duration::from_secs(10)));
    pipe.post(grab(2, "mail", 0, false));
    assert!(until(|| sink.count() == 2, Duration::from_secs(10)));
    pipe.stop();
    assert_eq!(pipe.sample_ocr_skipped(), 2);
    let got: Vec<_> = sink.snapshot().into_iter().map(|x| (x.title, x.site)).collect();
    assert_eq!(got, [(String::new(), String::new()), ("mail".to_string(), "story.example".to_string())]);
    let saved: Vec<String> = store.inner.lock().unwrap().screens.values().map(|c| c.title.clone()).collect();
    assert_eq!(saved, [String::new()]);
}

#[test]
fn two_explicit_windows_on_top_of_each_other_count_their_shared_area_once() {
    let _why = br_testwhy::why!("sweep 26 H6: the area two covered windows share counted twice, so a screen that was half harmless was not saved at all");
    let w = |right| TitledWindow { hwnd: 0, area: Rect::new(0, 0, right, 100), title: String::new(), app: String::new() };
    let bounds = Rect::new(0, 0, 100, 100);
    assert!(!Cover::of(vec![0, 1], &[w(45), w(50)], bounds).leaves_nothing(bounds));
    assert!(Cover::of(vec![0, 1], &[w(45), w(95)], bounds).leaves_nothing(bounds));
}
