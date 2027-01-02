// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Prompt windows of their own process: one runner, and answers that allow something wait until the user can have seen the window.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Bounds, Context, Div, FocusHandle, QuitMode, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Window, WindowBounds,
    WindowDecorations, WindowOptions, WindowsWindowBackground, px, size,
};
use gpui_component::Root;

use crate::{motion, platform, theme};

pub const ALLOW_DELAY: Duration = Duration::from_millis(500);

// PRIVACY: a screen reader says the question and its details when the focus comes to an answer.
pub fn spoken(el: Stateful<Div>, question: impl Into<SharedString>, details: &[String]) -> Stateful<Div> {
    el.role(gpui::Role::AlertDialog)
        .aria_label(question)
        .aria_description(details.join("\n"))
}

#[derive(Default)]
pub struct AllowDelay {
    active_since: Option<Instant>,
}

impl AllowDelay {
    pub fn started() -> Self {
        Self { active_since: Some(Instant::now()) }
    }

    fn window_active(&mut self, active: bool, now: Instant) {
        self.active_since = active.then(|| self.active_since.unwrap_or(now));
    }

    fn over_at(&self, now: Instant) -> bool {
        self.active_since.is_some_and(|t| now.duration_since(t) >= ALLOW_DELAY)
    }

    // PRIVACY: a click or key already under way when the prompt opens, or one that brings it back to the front, never allows anything.
    pub fn over(&self) -> bool {
        self.over_at(Instant::now())
    }
}

pub struct Prompt {
    pub name: &'static str,
    pub refuse: &'static str,
    pub width: f32,
    pub height: f32,
    pub timeout: Duration,
    pub theme: String,
    pub accent: String,
    pub capturable: bool,
}

pub trait PromptWindow: Render {
    fn allow_delay(&mut self) -> &mut AllowDelay;
    fn refuse_focus(&self) -> FocusHandle;

    fn first_focus(&self, _cx: &App) -> FocusHandle {
        self.refuse_focus()
    }
}

struct Answered;
impl gpui::Global for Answered {}

pub fn answer(choice: &str, cx: &mut App) {
    if cx.try_global::<Answered>().is_some() {
        return;
    }
    cx.set_global(Answered);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{choice}");
    let _ = out.flush();
    cx.quit();
}

pub fn read_request<T>(name: &str, max: u64, parse: impl FnOnce(&str) -> Result<T, String>) -> T {
    let mut input = String::new();
    // PRIVACY: cap stdin size and exit non-zero without printing an answer on malformed input.
    let read = std::io::stdin().lock().take(max).read_to_string(&mut input);
    match read.map_err(|e| e.to_string()).and_then(|_| parse(&input)) {
        Ok(request) => request,
        Err(e) => {
            eprintln!("br-ui: {name}: {e}");
            std::process::exit(2);
        }
    }
}

pub fn run<V: PromptWindow>(prompt: Prompt, build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static) -> ! {
    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            theme::apply_system_theme(cx);
            if !prompt.theme.is_empty() {
                theme::apply_theme_setting(&prompt.theme, &prompt.accent, cx);
            }
            motion::init(motion::MotionMode::System, cx);
            let refuse = prompt.refuse;
            let display = platform::display_for_cursor(cx);
            let bounds = Bounds::centered(display, size(px(prompt.width), px(prompt.height)), cx);
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                window_decorations: Some(WindowDecorations::Client),
                windows_window_background: WindowsWindowBackground::MicaBackdrop,
                display_id: display,
                is_resizable: false,
                is_minimizable: false,
                show: false,
                focus: true,
                ..Default::default()
            };
            let opened = cx.open_window(opts, move |window, cx| {
                window.set_window_title("BetterRecall");
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::apply_display_affinity(hwnd, prompt.capturable);
                    platform::set_launcher_topmost(hwnd, true);
                }
                theme::follow_app_theme(window, cx);
                motion::apply_to_window(window, cx);
                window.on_window_should_close(cx, move |_, cx| {
                    answer(refuse, cx);
                    true
                });
                let view = cx.new(|cx| build(window, cx));
                view.update(cx, |v, cx| watch(v, window, cx));
                let focus = view.read(cx).first_focus(cx);
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::show_hwnd(hwnd);
                }
                window.focus(&focus, cx);
                window.activate();
                cx.new(|cx| Root::new(view, window, cx))
            });
            if opened.is_err() {
                eprintln!("br-ui: {}: window did not open", prompt.name);
                std::process::exit(3);
            }
            // PRIVACY: fail closed by refusing when the time limit expires.
            cx.spawn(async move |cx| {
                cx.background_executor().timer(prompt.timeout).await;
                cx.update(|cx| answer(refuse, cx));
            })
            .detach();
        });
    std::process::exit(0)
}

fn watch<V: PromptWindow>(view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    changed(view, window, cx);
    cx.observe_window_activation(window, changed).detach();
}

fn changed<V: PromptWindow>(view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let active = window.is_window_active();
    view.allow_delay().window_active(active, Instant::now());
    cx.notify();
    if active {
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(ALLOW_DELAY + Duration::from_millis(20)).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_waits_until_the_prompt_was_in_front_s20_h39() {
        let _why = br_testwhy::why!("s20 H39: a click already under way when a prompt opened allowed the request; allowing answers wait 500 ms after the window is active, again after it was in the back");
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut d = AllowDelay::default();
        assert!(!d.over_at(at(5000)), "never active, never allowed");
        d.window_active(true, at(0));
        assert!(!d.over_at(at(499)));
        d.window_active(true, at(400));
        assert!(d.over_at(at(500)), "a repeated notice does not start it again");
        d.window_active(false, at(900));
        assert!(!d.over_at(at(2000)));
        d.window_active(true, at(2000));
        assert!(!d.over_at(at(2100)));
        assert!(d.over_at(at(2500)));
    }
}
