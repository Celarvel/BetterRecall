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
const NPU_DOWN: (f32, f32) = (1162.0, NPU_Y);
const CARD_SWITCH: (f32, f32) = (1206.0, NPU_Y + 104.0);
const AUTOMATIC_ORDER: (f32, f32) = (702.0, NPU_Y - 61.0);
const NPU_Y: f32 = 1274.0;
const PROCESSOR_LIMIT: (f32, f32) = (1105.0, 3232.0);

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

pub(crate) fn on_stage(run: fn()) {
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

fn order_and_limits() {
    let a = agent(false, false);
    let mut s = Stage::on(a.clone(), 1300.0, 2600.0);
    s.go("settings:performance", 40);
    press(&mut s, NPU_DOWN);
    let order = a.settings().performance.device_order;
    assert_eq!("npu", order[1], "one step down: {order:?}");
    press(&mut s, CARD_SWITCH);
    shot(&mut s, "own-order");
    assert_eq!(1, a.settings().performance.devices_off.len(), "{:?}", a.settings().performance.devices_off);
    press(&mut s, AUTOMATIC_ORDER);
    let p = a.settings().performance;
    assert!(p.device_order.is_empty() && p.devices_off.is_empty(), "Automatic takes the own order and the switches back");

    let mut s = Stage::on(a.clone(), 1300.0, 3400.0);
    s.go("settings:inference.cpuThreads", 40);
    s.go("settings:performance.limitCpu", 200);
    press(&mut s, PROCESSOR_LIMIT);
    for _ in 0..100 {
        if a.settings().performance.limit_cpu != 0 {
            break;
        }
        s.settle(10);
    }
    let by_mouse = a.settings().performance.limit_cpu;
    assert!((70..=95).contains(&by_mouse), "{by_mouse}");
    for (key, want) in [("right", by_mouse + 1), ("pageup", by_mouse + 11), ("left", by_mouse + 10), ("pagedown", by_mouse), ("end", 100), ("home", 10)] {
        s.key(key);
        for _ in 0..100 {
            s.settle(10);
            if a.settings().performance.limit_cpu == want.min(100) {
                break;
            }
        }
        assert_eq!(want.min(100), a.settings().performance.limit_cpu, "{key}");
    }
    shot(&mut s, "own-limit");
    assert_eq!(vec!["performance.limitCpu".to_string()], a.settings().performance.custom);
}

#[test]
fn the_order_of_the_hardware_and_a_limit_are_saved_from_mouse_and_keyboard() {
    let _why = br_testwhy::why!("0.8.0 Auto hardware: checked by hand on the page; arrows and switches save the own order, Automatic takes both back, a limit follows mouse, arrows, Page Up/Down, Home and End");
    on_stage(order_and_limits);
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
        for (at, theme, w) in [("performance", "light", 1300.0), ("performance", "dark", 700.0), ("models", "light", 1300.0), ("models", "dark", 700.0), ("inferencePerformance", "light", 1300.0)] {
            let mut s = Stage::on(agent(battery, true), w, 2600.0);
            s.cx.update(|cx| crate::theme::apply_theme_setting(theme, "mauve", cx));
            s.go(&format!("settings:{at}"), 40);
            shot(&mut s, &format!("{name}-tall-{at}-{theme}-{w}"));
        }
        for (key, theme) in [("inference.cpuThreads", "light"), ("performance.limitCpu", "dark")] {
            let mut s = Stage::on(agent(battery, true), 1300.0, 3400.0);
            s.cx.update(|cx| crate::theme::apply_theme_setting(theme, "mauve", cx));
            s.go("settings:inference.cpuThreads", 40);
            s.go(&format!("settings:{key}"), 40);
            shot(&mut s, &format!("{name}-open-{key}"));
        }
        let mut s = page(&agent(battery, false), "light", 1300.0);
        s.go("settings:inference.idleExitS", 40);
        shot(&mut s, &format!("{name}-scrolled-to-a-row"));
    }
    let a = Arc::new(MockAgent::new(MockOptions { processor_only: true, ..MockOptions::default() }));
    let mut s = Stage::on(a, 1300.0, 2600.0);
    s.go("settings:performance.limitCpu", 40);
    shot(&mut s, "processor-only");
}

#[test]
#[ignore = "writes pictures for a look by eye, with BR_PROMPT_SHOTS"]
fn performance_page_pictures() {
    let _why = br_testwhy::why!("0.8.0 Performance and Quality Limit: pictures with and without a battery, preset and own values, light, dark and high contrast");
    on_stage(pictures);
}
