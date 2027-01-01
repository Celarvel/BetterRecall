// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Picture test: a prompt on any page darkens the whole window, up to every edge.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, InputEvent as _, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div, px, size,
};

use crate::args::{LaunchArgs, Page};
use crate::fluent::controls::modal_shown;
use crate::fluent::tokens::FluentTheme;
use crate::mock::{AgentApi, MockAgent, MockOptions};
use crate::views::shell::MainShell;

const MAX_TABS: usize = 110;

struct Host(Entity<MainShell>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        div()
            .size_full()
            .font(crate::i18n::ui_font())
            .bg(t.solid_bg_base)
            .text_color(t.text_primary)
            .child(self.0.clone())
    }
}

fn keep_com() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: takes no pointers; the reference is kept until the test program ends.
        let _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() };
    });
}

fn today_late() -> chrono::DateTime<chrono::Utc> {
    let late = chrono::Local::now().date_naive().and_hms_opt(23, 0, 0).expect("time");
    late.and_local_timezone(chrono::Local).earliest().expect("local time").to_utc()
}

pub(crate) struct Stage {
    shell: Entity<MainShell>,
    pub(crate) win: AnyWindowHandle,
    pub(crate) cx: HeadlessAppContext,
}

impl Stage {
    fn new(w: f32, h: f32) -> Self {
        Self::on(Arc::new(MockAgent::with_now(MockOptions::default(), today_late())), w, h)
    }

    pub(crate) fn on(agent: Arc<dyn AgentApi>, w: f32, h: f32) -> Self {
        keep_com();
        let text = gpui_ce_windows::headless::text_system().expect("text system");
        let mut cx = HeadlessAppContext::with_platform(text, Arc::new(()), gpui_ce_windows::headless::renderer);
        cx.allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply_theme_setting("light", "mauve", cx);
        });
        let args = LaunchArgs { mock: true, mock_no_shell: true, ..LaunchArgs::default() };
        let mut shell = None;
        let win = cx
            .open_window(size(px(w), px(h)), |window, cx| {
                let s = cx.new(|cx| {
                    MainShell::new(agent, &args, true, None, Rc::new(|_, _, _| {}), Rc::new(|_, _| {}), window, cx)
                });
                shell = Some(s.clone());
                let host = cx.new(|_| Host(s));
                cx.new(|cx| gpui_component::Root::new(host, window, cx))
            })
            .expect("window");
        let mut stage = Self { cx, win: win.into(), shell: shell.expect("shell") };
        stage.settle(20);
        stage
    }

    pub(crate) fn settle(&mut self, frames: usize) {
        for _ in 0..frames {
            self.cx.run_until_parked();
            self.cx.advance_clock(Duration::from_millis(16));
            std::thread::sleep(Duration::from_millis(4));
            let _ = self.cx.update_window(self.win, |_, w, _| w.refresh());
        }
        self.cx.run_until_parked();
    }

    pub(crate) fn go(&mut self, spec: &str, frames: usize) {
        let (page, sub) = Page::parse_spec(spec);
        let shell = self.shell.clone();
        self.cx
            .update_window(self.win, |_, w, cx| shell.update(cx, |v, cx| v.navigate(page, sub, w, cx)))
            .expect("navigate");
        self.settle(frames);
    }

    pub(crate) fn key(&mut self, key: &str) {
        self.cx
            .update_window(self.win, |_, w, cx| {
                w.dispatch_keystroke(gpui::Keystroke::parse(key).expect("key"), cx);
            })
            .expect("key press");
        self.settle(1);
    }

    fn prompt(&mut self) -> bool {
        self.cx.update_window(self.win, |_, w, _| modal_shown(w)).expect("window")
    }

    pub(crate) fn picture(&mut self) -> image::RgbaImage {
        self.settle(45);
        self.cx.capture_screenshot(self.win).expect("picture")
    }

    fn open_a_prompt(&mut self, spec: &str) -> bool {
        self.go(spec, 12);
        let mut seen = std::collections::HashSet::new();
        for tabs in 1..=MAX_TABS {
            self.cx
                .update_window(self.win, |_, w, cx| {
                    w.blur(cx);
                    for _ in 0..tabs {
                        w.focus_next(cx);
                    }
                })
                .expect("focus");
            let at = self.cx.update_window(self.win, |_, w, cx| w.focused(cx).map(|f| format!("{f:?}"))).expect("focus");
            if !seen.insert(at) {
                continue;
            }
            self.settle(1);
            self.key("enter");
            self.settle(1);
            if self.prompt() {
                return true;
            }
            self.key("escape");
            self.go(spec, 2);
        }
        false
    }
}

struct Closing(Option<Stage>);

impl Drop for Closing {
    fn drop(&mut self) {
        let stage = self.0.take();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(stage)));
    }
}

fn light(p: &image::Rgba<u8>) -> i32 {
    i32::from(p[0]) + i32::from(p[1]) + i32::from(p[2])
}

fn undimmed(before: &image::RgbaImage, after: &image::RgbaImage) -> (usize, f32) {
    let (w, h) = before.dimensions();
    let darker = |x: u32, y: u32| light(after.get_pixel(x, y)) + 30 < light(before.get_pixel(x, y));
    let mut edges = 0;
    for x in (2..w - 2).step_by(8) {
        edges += usize::from(!darker(x, 2)) + usize::from(!darker(x, h - 3));
    }
    for y in (2..h - 2).step_by(8) {
        edges += usize::from(!darker(2, y)) + usize::from(!darker(w - 3, y));
    }
    let (mut same, mut all) = (0usize, 0usize);
    for y in (0..h).step_by(5) {
        for x in (0..w).step_by(5) {
            let card = (w / 4..w * 4 / 5).contains(&x) && (h * 3 / 20..h * 9 / 10).contains(&y);
            if card || light(before.get_pixel(x, y)) < 90 {
                continue;
            }
            all += 1;
            same += usize::from((light(after.get_pixel(x, y)) - light(before.get_pixel(x, y))).abs() < 6);
        }
    }
    (edges, same as f32 / all as f32)
}

fn walk(specs: &[&str], w: f32, h: f32) -> (Vec<String>, Vec<String>) {
    let (mut bad, mut none) = (Vec::new(), Vec::new());
    for spec in specs {
        let mut s = Closing(Some(Stage::new(w, h)));
        let s = s.0.as_mut().expect("stage");
        if !s.open_a_prompt(spec) {
            println!("{spec}: no prompt");
            none.push((*spec).to_string());
            continue;
        }
        let after = s.picture();
        s.key("escape");
        s.settle(20);
        let before = s.picture();
        if s.prompt() {
            bad.push(format!("{spec}: Escape did not close the prompt"));
            continue;
        }
        if let Ok(dir) = std::env::var("BR_PROMPT_SHOTS") {
            let name = spec.replace(':', "-");
            let _ = after.save(format!("{dir}/{name}-{w}.png"));
            let _ = before.save(format!("{dir}/{name}-{w}-before.png"));
        }
        let (edges, same) = undimmed(&before, &after);
        println!("{spec} {w}: edge points not darker {edges}, unchanged {:.2} %", same * 100.0);
        if edges > 0 || same > if w < 1000.0 { 0.2 } else { 0.005 } {
            bad.push(format!("{spec} {w}: edge points not darker {edges}, unchanged {:.2} %", same * 100.0));
        }
    }
    (bad, none)
}

pub(crate) fn click(s: &mut Stage, x: f32, y: f32, click_count: usize) {
    let at = gpui::point(px(x), px(y));
    s.cx
        .update_window(s.win, |_, w, cx| {
            let button = gpui::MouseButton::Left;
            w.dispatch_event(gpui::MouseMoveEvent { position: at, ..Default::default() }.to_platform_input(), cx);
            w.dispatch_event(gpui::MouseDownEvent { button, position: at, click_count, ..Default::default() }.to_platform_input(), cx);
            w.dispatch_event(gpui::MouseUpEvent { button, position: at, click_count, ..Default::default() }.to_platform_input(), cx);
        })
        .expect("click");
    s.settle(30);
}

#[test]
fn a_click_on_the_sheet_beside_the_viewer_closes_it() {
    let _why = br_testwhy::why!("prompt dimming (2026-12-26): the sheet lies between the page and the viewer; a click beside the picture must still close it, and a click on the side menu must do nothing");
    if gpui_ce_windows::headless::renderer().is_err() {
        println!("skipped, no graphics device");
        return;
    }
    let mut s = Closing(Some(Stage::new(1300.0, 800.0)));
    let s = s.0.as_mut().expect("stage");
    s.go("timeline", 40);
    let before = s.picture();
    click(s, 400.0, 470.0, 1);
    click(s, 400.0, 470.0, 2);
    assert!(s.prompt(), "a double click opens the viewer");
    let (edges, _) = undimmed(&before, &s.picture());
    assert_eq!(edges, 0, "edge points not darker");
    click(s, 100.0, 230.0, 1);
    assert!(s.prompt(), "the side menu is out of reach");
    click(s, 266.0, 400.0, 1);
    assert!(!s.prompt(), "a click beside the picture closes the viewer");
}

#[test]
fn only_the_sheet_darkens_the_window() {
    let _why = br_testwhy::why!("prompt dimming (2026-12-26): a new part of the window stayed bright each time, because every part drew its own dark strip; only `window_smoke` (and the fade after it in the shell) may use the smoke colour");
    let mut uses = Vec::new();
    let mut dirs = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
    while let Some(dir) = dirs.pop() {
        for f in std::fs::read_dir(dir).expect("folder").flatten() {
            let path = f.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let text = std::fs::read_to_string(&path).expect("source");
                let n = text.matches(concat!("smoke_fill", "_default")).count();
                if n > 0 && !["tokens.rs", "catppuccin.rs"].contains(&name.as_str()) {
                    uses.push((name, n));
                }
            }
        }
    }
    uses.sort();
    assert_eq!(uses, [("dialog.rs".to_string(), 1), ("shell.rs".to_string(), 1)]);
}

#[test]
fn a_prompt_darkens_the_whole_window_on_every_page() {
    let _why = br_testwhy::why!("prompt dimming (2026-12-26): each part of the window was darkened on its own, so the Settings menu, the page heading and the title bar stayed bright; one sheet covers the whole window right under the prompt");
    if let Err(e) = gpui_ce_windows::headless::renderer() {
        println!("skipped, no graphics device: {e:#}");
        return;
    }
    let mut specs = vec!["timeline", "chat", "replays", "danger", "mcp", "gate"];
    let subs: Vec<String> = crate::views::settings_schema::SETTINGS_NAV_GROUPS
        .iter()
        .map(|g| format!("settings:{}", g.id))
        .collect();
    specs.extend(subs.iter().map(String::as_str));
    specs.push("about");
    let parts: Vec<Vec<&str>> = (0..6).map(|i| specs.iter().copied().skip(i).step_by(6).collect()).collect();
    let (mut bad, mut none) = (Vec::new(), Vec::new());
    std::thread::scope(|s| {
        let runs: Vec<_> = parts
            .iter()
            .map(|p| {
                std::thread::Builder::new()
                    .stack_size(16 << 20)
                    .spawn_scoped(s, move || walk(p, 1300.0, 800.0))
                    .expect("thread")
            })
            .chain(std::iter::once(
                std::thread::Builder::new()
                    .stack_size(16 << 20)
                    .spawn_scoped(s, || walk(&["about", "settings:shortcuts", "replays"], 760.0, 600.0))
                    .expect("thread"),
            ))
            .collect();
        for run in runs {
            let (b, n) = run.join().expect("page walk");
            bad.extend(b);
            none.extend(n);
        }
    });
    println!("no prompt reached with the keyboard: {none:?}");
    assert!(bad.is_empty(), "{bad:#?}");
    assert!(specs.len() - none.len() >= 8, "prompts opened on too few pages, none on {none:?}");
}

fn line_len(p: &image::RgbaImage, x: f32) -> u32 {
    let (scale, accent) = (p.width() as f32 / 620.0, light_accent(p));
    (0..p.height()).filter(|y| close(p.get_pixel((x * scale) as u32, *y), &accent)).count() as u32
}

fn close(a: &image::Rgba<u8>, b: &image::Rgba<u8>) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) < 6)
}

fn light_accent(p: &image::RgbaImage) -> image::Rgba<u8> {
    let scale = p.width() as f32 / 620.0;
    *p.get_pixel((610.5 * scale) as u32, (164.0 * scale) as u32)
}

#[test]
fn the_knob_of_the_scroll_line_can_be_dragged() {
    let _why = br_testwhy::why!(
        "0.8.0 scroll line: dragging the knob scrolls the page, also with the mouse beside it, and ends on release"
    );
    let mut c = Closing(Some(Stage::new(620.0, 640.0)));
    let s = c.0.as_mut().expect("stage");
    s.go("bench", 20);
    let send = |s: &mut Stage, input: gpui::PlatformInput| {
        s.cx.update_window(s.win, |_, w, cx| w.dispatch_event(input, cx)).expect("mouse");
        s.settle(3);
    };
    let button = gpui::MouseButton::Left;
    let at = |x: f32, y: f32| gpui::point(px(x), px(y));
    let moved = |x: f32, y: f32, down: bool| {
        gpui::MouseMoveEvent { position: at(x, y), pressed_button: down.then_some(button), ..Default::default() }
            .to_platform_input()
    };
    let before = line_len(&s.picture(), 610.5);
    let knob = 156.0 + 31.0;
    send(s, moved(600.0, knob, false));
    send(
        s,
        gpui::MouseDownEvent { button, position: at(600.0, knob), click_count: 1, ..Default::default() }
            .to_platform_input(),
    );
    send(s, moved(300.0, knob + 200.0, true));
    let dragged = line_len(&s.picture(), 610.5);
    assert!(dragged > before + 150, "the line went from {before} to {dragged}");
    send(
        s,
        gpui::MouseUpEvent { button, position: at(300.0, knob + 200.0), click_count: 1, ..Default::default() }
            .to_platform_input(),
    );
    send(s, moved(300.0, knob, false));
    let after = line_len(&s.picture(), 610.5);
    assert!(after.abs_diff(dragged) < 12, "the line still moved after the release: {dragged} to {after}");
}
