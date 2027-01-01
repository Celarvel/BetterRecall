// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Selecting text on a picture, with a real mouse path through the drawn viewer.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, PlatformInput, Point, Render,
    Styled as _, Window, div, point, px, size,
};

use br_contracts::text_places::{LinePlace, TextPlaces};

use crate::fluent::tokens::FluentTheme;
use crate::mock::CaptureItem;
use crate::views::detail_pane::{DetailCallbacks, DetailState};
use crate::views::templates::CaptureImageSource;
use crate::views::viewer::{ViewerAction, ViewerCallbacks, ViewerInput, ViewerState, render_capture_viewer};

struct Host {
    state: ViewerState,
    detail: DetailState,
    picture: std::path::PathBuf,
}

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let none = || -> ViewerAction { Rc::new(|_, _| {}) };
        let weak = cx.entity().downgrade();
        let cb = ViewerCallbacks {
            on_close: none(),
            on_prev: none(),
            on_next: none(),
            on_toggle_full: none(),
            on_toggle_details: none(),
            on_toggle_actual: none(),
            on_copy_image: none(),
            on_copy_text: none(),
            on_copy_picked: none(),
            on_select_all: none(),
            on_changed: Rc::new(move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            }),
            on_read_again: none(),
            on_save: none(),
            on_delete: none(),
            on_close_result: none(),
            detail: DetailCallbacks {
                on_open_replay: Rc::new(|_, _, _, _| {}),
                on_describe: Rc::new(|_, _, _| {}),
                on_close_describe: Rc::new(|_, _, _| {}),
            },
        };
        let vp = window.viewport_size();
        let input = ViewerInput {
            state: &self.state,
            detail: &self.detail,
            image: Some(CaptureImageSource::File(self.picture.clone())),
            image_failed: false,
            pos: (0, 1),
            ai_enabled: false,
            viewport: (f32::from(vp.width), f32::from(vp.height)),
            scale: 1.0,
            can_save: true,
        };
        div()
            .size_full()
            .font(crate::i18n::ui_font())
            .bg(t.solid_bg_base)
            .text_color(t.text_primary)
            .child(render_capture_viewer(input, &t, cb, window))
    }
}

struct Stage {
    host: Entity<Host>,
    win: AnyWindowHandle,
    cx: HeadlessAppContext,
}

impl Stage {
    fn new(picture: std::path::PathBuf, text: String, places: &[u8]) -> Self {
        let words = gpui_ce_windows::headless::text_system().expect("text system");
        let mut cx = HeadlessAppContext::with_platform(words, Arc::new(()), gpui_ce_windows::headless::renderer);
        cx.allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::apply_theme_setting("dark", "mauve", cx);
        });
        let mut detail = DetailState::default();
        detail.item = Some(CaptureItem {
            id: "a".into(),
            ts: chrono::Utc::now(),
            kind: crate::mock::CaptureKind::Screen,
            app: "chat.exe".into(),
            title: "Chat".into(),
            snippet: String::new(),
            has_thumb: true,
            duration_s: None,
            is_weak: false,
            site: String::new(),
            replay_id: None,
            replay_offset_ms: None,
            text_match: false,
            query: String::new(),
            ago: String::new(),
        });
        detail.set_text(text);
        detail.set_places(places);
        let mut host = None;
        let win = cx
            .open_window(size(px(1300.0), px(860.0)), |window, cx| {
                let h = cx.new(|cx| Host { state: ViewerState::new(cx.focus_handle()), detail, picture });
                host = Some(h.clone());
                cx.new(|cx| gpui_component::Root::new(h, window, cx))
            })
            .expect("window");
        let mut s = Self { host: host.expect("host"), win: win.into(), cx };
        s.settle(60);
        for _ in 0..2 {
            s.cx.update(|cx| s.host.update(cx, |_, cx| cx.notify()));
            s.settle(60);
        }
        s
    }

    fn settle(&mut self, frames: usize) {
        for _ in 0..frames {
            self.cx.run_until_parked();
            self.cx.advance_clock(std::time::Duration::from_millis(16));
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
    }

    fn send(&mut self, e: PlatformInput) {
        self.cx
            .update_window(self.win, |_, w, cx| {
                w.dispatch_event(e, cx);
            })
            .expect("event");
        self.settle(2);
    }

    fn drag(&mut self, a: Point<Pixels>, b: Point<Pixels>, clicks: usize) {
        let m = Modifiers::default();
        self.send(PlatformInput::MouseMove(MouseMoveEvent { position: a, pressed_button: None, modifiers: m }));
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: a,
            modifiers: m,
            click_count: clicks,
            first_mouse: false,
        }));
        if a != b {
            self.send(PlatformInput::MouseMove(MouseMoveEvent {
                position: b,
                pressed_button: Some(MouseButton::Left),
                modifiers: m,
            }));
        }
        self.send(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: b,
            modifiers: m,
            click_count: clicks,
        }));
    }

    fn picked(&mut self) -> Option<String> {
        self.cx.update(|cx| self.host.read(cx).state.pick.text())
    }
}

fn page() -> (String, Vec<u8>) {
    let rows = [("General chat", 300, 40), ("Has anyone tried it", 300, 64), ("Yes same here", 300, 88), ("Members", 900, 40), ("Mara", 900, 64)];
    let place = |(t, x, y): &(&str, i32, i32)| LinePlace {
        x: *x,
        y: *y,
        w: 12 * t.len() as i32,
        h: 20,
        chars: (0..t.len() as i32).map(|i| [x + 12 * i, x + 12 * i + 12]).collect(),
    };
    let places = TextPlaces { width: 1200, height: 800, lines: rows.iter().map(place).collect() };
    ("General chat\nHas anyone tried it\nYes same here\n\nMembers\nMara".to_string(), places.encode())
}

#[test]
fn text_is_selected_on_the_picture_and_stays_in_its_block() {
    let _why = br_testwhy::why!("D-114: a drag over the picture selects the characters under it and never runs into the column beside it; a double click takes a word, a right click opens the menu over the viewer");
    let (text, places) = page();
    let mut s = Stage::new("none.png".into(), text, &places);
    let pick = s.cx.update(|cx| s.host.read(cx).state.pick.clone());
    let b = pick.picture_at();
    let p = |x: f32, y: f32| point(b.origin.x + b.size.width * (x / 1200.0), b.origin.y + b.size.height * (y / 800.0));
    s.drag(p(349.0, 74.0), p(1150.0, 90.0), 1);
    assert_eq!(s.picked().as_deref(), Some("anyone tried it\r\nYes same here"));
    s.drag(p(380.0, 74.0), p(380.0, 74.0), 2);
    assert_eq!(s.picked().as_deref(), Some("anyone"));
    s.drag(p(380.0, 74.0), p(380.0, 74.0), 3);
    assert_eq!(s.picked().as_deref(), Some("Has anyone tried it"));
    s.drag(p(700.0, 600.0), p(700.0, 600.0), 1);
    assert_eq!(s.picked(), None, "a click beside the text takes the selection away");
    s.send(PlatformInput::MouseDown(MouseDownEvent {
        button: MouseButton::Right,
        position: p(910.0, 74.0),
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    }));
    assert_eq!(pick.menu().and_then(|m| m.1), Some(1));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(s)));
}
