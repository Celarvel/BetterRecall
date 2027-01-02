// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Explicit text check: which window a line belongs to, and which scores count.

use br_agent::native::Rect;
use br_agent::privacy::window_text::{TitledWindow, items, note, split};
use br_contracts::OcrLine;
use br_contracts::explicit_text::ExplicitScore;

fn line(text: &str, x: i32, y: i32) -> OcrLine {
    OcrLine { text: text.to_string(), x, y, w: 100, h: 20, confidence: 0.9, cuts: Vec::new(), edges: Vec::new(), entities: None, icon_chars: 0 }
}

fn window(title: &str, left: i32, top: i32, right: i32, bottom: i32) -> TitledWindow {
    TitledWindow { area: Rect::new(left, top, right, bottom), title: title.to_string() }
}

#[test]
fn a_line_belongs_to_the_topmost_window_at_its_place() {
    let _why = br_testwhy::why!("D-118, verified behaviour: each window is judged on its own text only, also on a scaled picture of a second monitor and with a window behind the front one");
    let windows = [window("front", 2000, 100, 2800, 700), window("back", 1920, 0, 3840, 1000)];
    let lines = [line("in front", 100, 100), line("behind", 600, 100), line("taskbar", 100, 520)];
    let parts = split(&lines, (960, 540), Rect::new(1920, 0, 3840, 1080), &windows);
    let got: Vec<_> = parts.iter().map(|p| (p.window, p.blocks.join("|"))).collect();
    assert_eq!(got, [(Some(0), "in front".to_string()), (Some(1), "behind".to_string()), (None, "taskbar".to_string())]);
    let titles: Vec<_> = items(&parts, &windows).into_iter().map(|i| i.title).collect();
    assert_eq!(titles, ["front", "back", ""]);
}

#[test]
fn a_title_alone_covers_nothing_and_the_log_has_no_text() {
    let _why = br_testwhy::why!("D-118: a title alone must not cover a window, and the log must not hold titles or text of a screen");
    let s = |title, text| ExplicitScore { title, text, highest: None, all: None };
    assert!(!s(Some(9.0), None).is_explicit());
    assert!(!s(Some(9.0), Some(2.1)).is_explicit());
    assert!(s(Some(1.3), Some(2.2)).is_explicit());
    assert!(!s(Some(1.2), Some(2.5)).is_explicit());
    assert!(s(None, Some(2.6)).is_explicit());

    let windows = [window("secret title", 0, 0, 100, 100)];
    let parts = split(&[line("secret words", 0, 0)], (100, 100), Rect::new(0, 0, 100, 100), &windows);
    let log = note(0, &parts, &[s(Some(2.0), Some(4.0))], 1_000).join("\n");
    assert!(log.contains("would be covered"), "{log}");
    assert!(!log.contains("secret"), "{log}");
}
