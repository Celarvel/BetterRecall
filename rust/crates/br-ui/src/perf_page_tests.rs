// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Picture tests of the page "Performance and Quality Limit".

use std::sync::Arc;

use crate::mock::{AgentApi, MockAgent, MockOptions};
use crate::prompt_sheet_tests::{Stage, click};

const POWER_BATTERY: (f32, f32) = (767.0, 176.0);
const POWER_PLUGGED: (f32, f32) = (620.0, 176.0);
const TILE_HIGH: (f32, f32) = (656.0, 299.0);
const TILE_HIGHEST: (f32, f32) = (860.0, 299.0);
const INTERVAL_UP: (f32, f32) = (1241.0, 465.0);
const FRAME_RATE_LIST: (f32, f32) = (1200.0, 670.0);
const DESKTOP_INTERVAL_RESET: (f32, f32) = (1106.0, 520.0);
const DESKTOP_RESET_ALL: (f32, f32) = (1205.0, 148.0);

fn agent(battery: bool, custom: bool) -> Arc<MockAgent> {
    let a = Arc::new(MockAgent::new(MockOptions { battery, ..MockOptions::default() }));
    if custom {
        let mut s = a.settings();
        s.performance.mode = "high".into();
        s.capture.interval_ms = 3000;
        s.replay.fps = 24;
        s.performance.custom = vec!["capture.intervalMs".into(), "replay.fps".into()];
        a.apply_settings(s).expect("settings");
    }
    a
}

fn page(a: &Arc<MockAgent>, theme: &str, w: f32) -> Stage {
    let mut s = Stage::on(a.clone(), w, 960.0);
    s.cx.update(|cx| crate::theme::apply_theme_setting(theme, "mauve", cx));
    s.go("settings:performance", 20);
    s
}

fn shot(s: &mut Stage, name: &str) {
    if let Ok(dir) = std::env::var("BR_PROMPT_SHOTS") {
        s.picture().save(format!("{dir}/{name}.png")).expect("save");
    }
}

fn press(s: &mut Stage, at: (f32, f32)) {
    click(s, at.0, at.1, 1);
    s.settle(10);
}

fn on_stage(run: fn()) {
    if gpui_ce_windows::headless::renderer().is_err() {
        println!("skipped, no graphics device");
        return;
    }
    std::thread::Builder::new().stack_size(16 << 20).spawn(run).expect("thread").join().expect("page");
}

fn perf(a: &MockAgent) -> (String, String, Vec<String>) {
    let p = a.settings().performance;
    (p.mode, p.battery_mode, p.custom)
}

fn choose_on_a_laptop() {
    let a = agent(true, false);
    let mut s = page(&a, "light", 1300.0);
    press(&mut s, POWER_BATTERY);
    shot(&mut s, "laptop-1-battery-side");
    press(&mut s, TILE_HIGH);
    assert_eq!(("normal".into(), "high".into(), vec![]), perf(&a), "the tile sets the side that is shown");
    press(&mut s, POWER_PLUGGED);
    press(&mut s, INTERVAL_UP);
    shot(&mut s, "laptop-2-edited");
    assert!(perf(&a).2.is_empty(), "a changed value waits for Save");
    press(&mut s, TILE_HIGHEST);
    shot(&mut s, "laptop-3-highest");
    assert_eq!(("highest".into(), "high".into(), vec![]), perf(&a));
    assert_eq!(2_000, a.settings().capture.interval_ms, "the unsaved value is gone");
    press(&mut s, FRAME_RATE_LIST);
    shot(&mut s, "laptop-4-list");
}

#[test]
fn a_preset_goes_to_the_shown_power_source_and_replaces_own_values() {
    let _why = br_testwhy::why!("0.8.0 Performance and Quality Limit: one grid serves plugged in and battery; a tile sets the shown side only and drops saved and unsaved own values");
    on_stage(choose_on_a_laptop);
}

fn reset_on_a_desktop() {
    let a = agent(false, true);
    let mut s = page(&a, "light", 1300.0);
    press(&mut s, DESKTOP_INTERVAL_RESET);
    shot(&mut s, "desktop-row-reset");
    assert_eq!(("high".into(), "low".into(), vec!["replay.fps".to_string()]), perf(&a), "one row only");
    press(&mut s, DESKTOP_RESET_ALL);
    shot(&mut s, "desktop-all-reset");
    assert_eq!(("high".into(), "low".into(), vec![]), perf(&a));
}

#[test]
fn a_row_reset_clears_one_own_value_and_the_button_all() {
    let _why = br_testwhy::why!("0.8.0 Performance and Quality Limit: Custom ends by a row's reset or by Reset to the preset, and a row's reset leaves the other own values");
    on_stage(reset_on_a_desktop);
}

fn pictures() {
    for (battery, name) in [(false, "desktop"), (true, "battery")] {
        for theme in ["light", "dark", "high-contrast"] {
            for custom in [false, true] {
                let mut s = page(&agent(battery, custom), theme, 1300.0);
                shot(&mut s, &format!("{name}-{theme}-{}", if custom { "custom" } else { "preset" }));
            }
        }
        let mut s = page(&agent(battery, false), "light", 700.0);
        shot(&mut s, &format!("{name}-narrow"));
        for sub in ["governance", "inference", "inferencePerformance", "index", "bench"] {
            let mut s = page(&agent(battery, false), "light", 1300.0);
            s.go(&format!("settings:{sub}"), 20);
            shot(&mut s, &format!("{name}-page-{sub}"));
        }
    }
}

#[test]
#[ignore = "writes pictures for a look by eye, with BR_PROMPT_SHOTS"]
fn performance_page_pictures() {
    let _why = br_testwhy::why!("0.8.0 Performance and Quality Limit: pictures with and without a battery, preset and own values, light, dark and high contrast");
    on_stage(pictures);
}
