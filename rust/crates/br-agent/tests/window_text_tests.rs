// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Explicit text check: which window a line belongs to, and which scores count.

use br_agent::native::Rect;
use br_agent::privacy::window_text::{Cover, TitledWindow, items, note, split};
use br_contracts::OcrLine;
use br_contracts::explicit_text::ExplicitScore;

fn line(text: &str, x: i32, y: i32) -> OcrLine {
    OcrLine { text: text.to_string(), x, y, w: 100, h: 20, confidence: 0.9, cuts: Vec::new(), edges: Vec::new(), entities: None, icon_chars: 0 }
}

fn window(title: &str, left: i32, top: i32, right: i32, bottom: i32) -> TitledWindow {
    TitledWindow { hwnd: 0, area: Rect::new(left, top, right, bottom), title: title.to_string(), app: format!("{title}-app") }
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
    let s = |title, text| ExplicitScore { title, text };
    assert!(!s(Some(9.0), None).is_explicit());
    assert!(!s(Some(9.0), Some(2.1)).is_explicit());
    assert!(s(Some(1.3), Some(2.2)).is_explicit());
    assert!(!s(Some(1.2), Some(2.5)).is_explicit());
    assert!(s(None, Some(2.6)).is_explicit());

    let windows = [window("secret title", 0, 0, 100, 100)];
    let parts = split(&[line("secret words", 0, 0)], (100, 100), Rect::new(0, 0, 100, 100), &windows);
    let log = note(0, &parts, &[s(Some(2.0), Some(4.0))], 1_000).join("\n");
    assert!(log.contains("covered"), "{log}");
    assert!(!log.contains("secret"), "{log}");
}

#[test]
fn only_the_visible_part_of_an_explicit_window_is_covered() {
    let _why = br_testwhy::why!("D-118, verified behaviour: the explicit window goes with its text and title, the harmless window in front of it and the one beside it stay");
    let bounds = Rect::new(0, 0, 1000, 1000);
    let windows = [window("front", 100, 100, 300, 300), window("story", 0, 0, 500, 1000), window("beside", 500, 0, 1000, 1000)];
    let cover = Cover::of(vec![1], &windows, bounds);
    let size = |r: &Rect| i64::from(r.width()) * i64::from(r.height());
    assert_eq!(cover.areas.iter().map(size).sum::<i64>(), 500 * 1000 - 200 * 200);
    assert!(cover.areas.iter().all(|a| a.right <= 500 && !(a.left < 300 && a.right > 100 && a.top < 300 && a.bottom > 100)));
    let lines = [line("front text", 120, 120), line("story text", 320, 500), line("beside text", 600, 500)];
    let left: Vec<_> = cover.without_its_lines(&lines, (1000, 1000), bounds, &windows).into_iter().map(|l| l.text).collect();
    assert_eq!(left, ["front text", "beside text"]);
    assert!(cover.has_window(0, "story", &windows) && !cover.has_window(0, "front", &windows));
    assert!(!cover.leaves_nothing(bounds));
}

#[test]
fn an_explicit_window_over_the_whole_screen_leaves_nothing() {
    let _why = br_testwhy::why!("D-118, verified behaviour: a screen that would be almost only black is not saved, and a second explicit window in front leaves no hole");
    let bounds = Rect::new(1920, 0, 3840, 1080);
    let windows = [window("one", 2000, 100, 2800, 700), window("two", 1910, -10, 3850, 1040)];
    assert!(Cover::of(vec![0, 1], &windows, bounds).leaves_nothing(bounds));
    assert!(!Cover::of(vec![0], &windows, bounds).leaves_nothing(bounds));
    assert!(Cover::of(vec![], &windows, bounds).is_empty());
}

#[test]
fn a_covered_window_names_its_own_program() {
    let _why = br_testwhy::why!("round 2e: the program was looked up by process id after text recognition, so a rule got an empty name when the window had closed; the name is now taken with the picture");
    let windows = [window("front", 0, 0, 100, 100), window("back", 0, 0, 800, 600), window("back", 800, 0, 1600, 600)];
    let apps = |explicit| Cover::of(explicit, &windows, Rect::new(0, 0, 1600, 600)).apps(&windows).into_iter().collect::<Vec<_>>();
    assert_eq!(apps(vec![1, 2]), ["back-app"]);
    assert_eq!(apps(vec![0, 1]), ["back-app", "front-app"]);
    assert!(apps(Vec::new()).is_empty());
}
