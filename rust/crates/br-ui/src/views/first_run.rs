// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::path::PathBuf;

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement as _, Render, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, div, img, px,
};
use gpui_component::input::InputState;
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentDropdownButton, FluentToggleSwitch, fluent_card, render_fluent_text_box,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};

pub const TOTAL_STEPS: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnlockMethod {
    WindowsHello,
    #[cfg_attr(not(test), allow(dead_code))]
    Password,
}

impl UnlockMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowsHello => "windows_hello",
            Self::Password => "password",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstRunChoices {
    pub capture: bool,
    pub replay: bool,
    pub speech: bool,
    pub autostart: bool,
    pub unlock: UnlockMethod,
}

impl Default for FirstRunChoices {
    fn default() -> Self {
        Self {
            capture: true,
            replay: true,
            speech: false,
            autostart: true,
            unlock: UnlockMethod::WindowsHello,
        }
    }
}

/// Pure state machine for the 6-step introduction flow (re-opened from Help).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstRunState {
    pub step: usize,
    pub choices: FirstRunChoices,
    pub completed: bool,
    pub skipped: bool,
}

impl Default for FirstRunState {
    fn default() -> Self {
        Self::new()
    }
}

impl FirstRunState {
    pub fn new() -> Self {
        Self {
            step: 1,
            choices: FirstRunChoices::default(),
            completed: false,
            skipped: false,
        }
    }

    pub fn next(&mut self) {
        if self.step < TOTAL_STEPS {
            self.step += 1;
        }
    }

    pub fn back(&mut self) {
        if self.step > 1 {
            self.step -= 1;
        }
    }

    pub fn skip(&mut self) {
        self.skipped = true;
        self.completed = true;
    }

    pub fn finish(&mut self) {
        self.skipped = false;
        self.completed = true;
    }

    pub fn can_go_back(&self) -> bool {
        self.step > 1
    }

    pub fn is_last_step(&self) -> bool {
        self.step == TOTAL_STEPS
    }

    pub fn to_done_json(&self) -> String {
        format!(
            "{{\"capture\":{},\"replay\":{},\"speech\":{},\"autostart\":{},\"unlock\":\"{}\",\"skipped\":{},\"step\":{}}}",
            self.choices.capture,
            self.choices.replay,
            self.choices.speech,
            self.choices.autostart,
            self.choices.unlock.as_str(),
            self.skipped,
            self.step,
        )
    }
}

pub enum FirstRunEvent {
    Done,
}

pub struct FirstRunView {
    state: FirstRunState,
    assets_dir: Option<PathBuf>,
    demo_search_input: Entity<InputState>,
    focus_handle: FocusHandle,
}

impl EventEmitter<FirstRunEvent> for FirstRunView {}

impl FirstRunView {
    pub fn new(
        assets_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let demo_search_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Search your recall history...");
            st.set_value("invoice", window, cx);
            st
        });

        Self {
            state: FirstRunState::new(),
            assets_dir,
            demo_search_input,
            focus_handle: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state = FirstRunState::new();
        self.demo_search_input.update(cx, |st, cx| {
            st.set_value("invoice", window, cx);
        });
        cx.notify();
    }

    fn finish_flow(&mut self, skipped: bool, cx: &mut Context<Self>) {
        if skipped {
            self.state.skip();
        } else {
            self.state.finish();
        }
        eprintln!("firstrun-done {}", self.state.to_done_json());
        cx.emit(FirstRunEvent::Done);
    }

    fn render_step(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = FluentTheme::of(cx);

        match self.state.step {
            1 => v_flex()
                .gap(px(12.0))
                .child(title("Welcome to BetterRecall").text_color(t.text_primary))
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(6.0))
                            .child(
                                body_strong("Search your own screen and speech history")
                                    .text_color(t.text_primary),
                            )
                            .child(
                                body("BetterRecall indexes your screen and speech locally so you can find anything you saw or heard in seconds.")
                                    .text_color(t.text_secondary),
                            )
                            .child(
                                body("Everything stays on this PC. Nothing is uploaded, and no account is required.")
                                    .text_color(t.text_secondary),
                            ),
                    ),
                )
                .into_any_element(),

            2 => v_flex()
                .gap(px(12.0))
                .child(title("What is captured and what is skipped").text_color(t.text_primary))
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(4.0))
                            .child(body_strong("Captured locally").text_color(t.text_primary))
                            .child(body("• Screen keyframes").text_color(t.text_secondary))
                            .child(body("• Instant replay buffer").text_color(t.text_secondary))
                            .child(body("• Speech, only if you turn it on").text_color(t.text_secondary)),
                    ),
                )
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(4.0))
                            .child(body_strong("Skipped automatically").text_color(t.text_primary))
                            .child(body("• Private / incognito browser windows").text_color(t.text_secondary))
                            .child(body("• Apps you exclude are never captured (including password managers and remote desktop apps by default)").text_color(t.text_secondary))
                            .child(body("• Excluded folders and window titles").text_color(t.text_secondary))
                            .child(body("• BetterRecall itself").text_color(t.text_secondary)),
                    ),
                )
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(4.0))
                            .child(body_strong("Blacked out automatically").text_color(t.text_primary))
                            .child(body("• Password fields and detected sensitive data are blacked out before storage").text_color(t.text_secondary)),
                    ),
                )
                .into_any_element(),

            3 => v_flex()
                .gap(px(12.0))
                .child(title("Privacy controls").text_color(t.text_primary))
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(2.0))
                            .child(body_strong("Pause capture anytime").text_color(t.text_primary))
                            .child(caption("Press Ctrl+Alt+P or use the tray icon to pause and resume immediately.").text_color(t.text_secondary)),
                    ),
                )
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(2.0))
                            .child(body_strong("Exclusions").text_color(t.text_primary))
                            .child(caption("Apps you exclude are never captured, along with excluded folders and window titles.").text_color(t.text_secondary)),
                    ),
                )
                .child(
                    fluent_card(&t).p(px(16.0)).child(
                        v_flex()
                            .gap(px(2.0))
                            .child(body_strong("Lock and delete history").text_color(t.text_primary))
                            .child(caption("Lock your vault with Windows Hello or a password, and delete any time range or all history at any time.").text_color(t.text_secondary)),
                    ),
                )
                .into_any_element(),

            4 => {
                let hotkey_row = |keys: &'static str, desc: &'static str| {
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .py(px(4.0))
                        .child(body_strong(keys).text_color(t.text_primary))
                        .child(body(desc).text_color(t.text_secondary))
                };
                v_flex()
                    .gap(px(12.0))
                    .child(title("Keyboard shortcuts").text_color(t.text_primary))
                    .child(
                        fluent_card(&t).p(px(16.0)).child(
                            v_flex()
                                .gap(px(4.0))
                                .child(hotkey_row("Ctrl+Alt+Space", "Open search launcher"))
                                .child(hotkey_row("Ctrl+Alt+P", "Pause or resume capture"))
                                .child(hotkey_row("Ctrl+Alt+R", "Save instant replay"))
                                .child(hotkey_row(
                                    "Ctrl+Alt+Shift+X",
                                    "Panic: pauses capture, clears memory, and locks immediately",
                                )),
                        ),
                    )
                    .into_any_element()
            }

            5 => {
                let demo_img_path = self.assets_dir.as_ref().map(|d| d.join("mail-invoice.png"));
                v_flex()
                    .gap(px(12.0))
                    .child(title("Search demo").text_color(t.text_primary))
                    .child(
                        body("Type a word you remember — BetterRecall finds matching frames and transcripts.")
                            .text_color(t.text_secondary),
                    )
                    .child(render_fluent_text_box(
                        "firstrun-demo-search",
                        &self.demo_search_input,
                        false,
                        false,
                        None,
                        window,
                        cx,
                    ))
                    .child(
                        fluent_card(&t)
                            .w(px(360.0))
                            .overflow_hidden()
                            .child(
                                v_flex()
                                    .child(match demo_img_path {
                                        Some(p) if p.is_file() => img(p)
                                            .w_full()
                                            .h(px(180.0))
                                            .object_fit(ObjectFit::Cover)
                                            .into_any_element(),
                                        _ => div()
                                            .w_full()
                                            .h(px(180.0))
                                            .bg(t.subtle_fill_secondary)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                caption("mail-invoice.png (demo preview)")
                                                    .text_color(t.text_secondary),
                                            )
                                            .into_any_element(),
                                    })
                                    .child(
                                        v_flex()
                                            .p(px(12.0))
                                            .gap(px(2.0))
                                            .child(
                                                body_strong("Invoice #4821 — Acme Cloud")
                                                    .text_color(t.text_primary),
                                            )
                                            .child(caption("Outlook").text_color(t.text_secondary)),
                                    ),
                            ),
                    )
                    .into_any_element()
            }

            _ => {
                type ToggleChangeFn = Box<dyn Fn(bool, &mut Window, &mut gpui::App) + 'static>;
                let toggle_card =
                    |id: &'static str,
                     heading: &'static str,
                     desc: &'static str,
                     checked: bool,
                     on_change: ToggleChangeFn| {
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(body_strong(heading).text_color(t.text_primary))
                                        .child(caption(desc).text_color(t.text_secondary)),
                                )
                                .child(
                                    FluentToggleSwitch::new(id, checked)
                                        .accessible_name(heading)
                                        .on_off_content("On", "Off")
                                        .on_toggle(move |val, window, cx| {
                                            on_change(val, window, cx)
                                        }),
                                ),
                        )
                    };

                let weak1 = cx.entity().downgrade();
                let weak2 = cx.entity().downgrade();
                let weak3 = cx.entity().downgrade();
                let weak4 = cx.entity().downgrade();
                v_flex()
                    .gap(px(10.0))
                    .child(title("Setup").text_color(t.text_primary))
                    .child(toggle_card(
                        "firstrun-capture",
                        "Capture",
                        "Record screen keyframes in the background",
                        self.state.choices.capture,
                        Box::new(move |checked, _, cx| {
                            let _ = weak1.update(cx, |this, cx| {
                                this.state.choices.capture = checked;
                                cx.notify();
                            });
                        }),
                    ))
                    .child(toggle_card(
                        "firstrun-replay",
                        "Instant replay",
                        "Keep a rolling local replay buffer",
                        self.state.choices.replay,
                        Box::new(move |checked, _, cx| {
                            let _ = weak2.update(cx, |this, cx| {
                                this.state.choices.replay = checked;
                                cx.notify();
                            });
                        }),
                    ))
                    .child(toggle_card(
                        "firstrun-speech",
                        "Speech",
                        "Transcribe spoken audio locally",
                        self.state.choices.speech,
                        Box::new(move |checked, _, cx| {
                            let _ = weak3.update(cx, |this, cx| {
                                this.state.choices.speech = checked;
                                cx.notify();
                            });
                        }),
                    ))
                    .child(toggle_card(
                        "firstrun-autostart",
                        "Start with Windows",
                        "Launch BetterRecall automatically when you sign in",
                        self.state.choices.autostart,
                        Box::new(move |checked, _, cx| {
                            let _ = weak4.update(cx, |this, cx| {
                                this.state.choices.autostart = checked;
                                cx.notify();
                            });
                        }),
                    ))
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(
                                            body_strong("Unlock method").text_color(t.text_primary),
                                        )
                                        .child(
                                            caption("Choose how to unlock your local vault")
                                                .text_color(t.text_secondary),
                                        )
                                        .child(
                                            caption("Set a password in Settings > Security first")
                                                .text_color(t.text_secondary),
                                        ),
                                )
                                .child(
                                    FluentDropdownButton::new("firstrun-unlock", "Windows Hello")
                                        .min_w(px(180.0))
                                        .disabled(true),
                                ),
                        ),
                    )
                    .child(
                        caption("Cloud AI stays off. You can turn it on later in Settings.")
                            .text_color(t.text_secondary),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for FirstRunView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_back = self.state.can_go_back();
        let is_last = self.state.is_last_step();
        let step_num = self.state.step;
        let t = FluentTheme::of(cx);
        let step_body = self.render_step(window, cx);

        div()
            .id("firstrun-scroll")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(780.0))
                    .pt(px(16.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(16.0))
                    .child(
                        caption(format!("Step {step_num} of {TOTAL_STEPS}"))
                            .text_color(t.text_secondary),
                    )
                    .child(step_body)
                    .child(
                        h_flex()
                            .w_full()
                            .pt(px(16.0))
                            .border_t_1()
                            .border_color(t.card_stroke_default)
                            .items_center()
                            .justify_between()
                            .child(
                                FluentButton::new("firstrun-skip")
                                    .subtle()
                                    .label("Skip introduction")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.finish_flow(true, cx);
                                    })),
                            )
                            .child(
                                h_flex()
                                    .gap(px(8.0))
                                    .child(
                                        FluentButton::new("firstrun-back")
                                            .disabled(!can_back)
                                            .label("Back")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.state.back();
                                                if !this.state.can_go_back() {
                                                    window.focus(&this.focus_handle, cx);
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        FluentButton::new("firstrun-primary")
                                            .accent()
                                            .label(if is_last { "Finish" } else { "Next" })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if is_last {
                                                    this.finish_flow(false, cx);
                                                } else {
                                                    this.state.next();
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_bounds_next_and_back() {
        let mut s = FirstRunState::new();
        assert_eq!(s.step, 1);
        assert!(!s.can_go_back());
        s.back();
        assert_eq!(s.step, 1);

        for expected in 2..=TOTAL_STEPS {
            s.next();
            assert_eq!(s.step, expected);
        }
        assert!(s.is_last_step());
        assert!(s.can_go_back());
        s.next();
        assert_eq!(s.step, TOTAL_STEPS);

        s.back();
        assert_eq!(s.step, TOTAL_STEPS - 1);
    }

    #[test]
    fn skip_marks_completed_and_skipped() {
        let mut s = FirstRunState::new();
        s.next();
        s.skip();
        assert!(s.completed);
        assert!(s.skipped);
        let json = s.to_done_json();
        assert!(json.contains("\"skipped\":true"));
        assert!(json.contains("\"step\":2"));
    }

    #[test]
    fn finish_marks_completed_and_not_skipped() {
        let mut s = FirstRunState::new();
        for _ in 1..TOTAL_STEPS {
            s.next();
        }
        s.choices.capture = false;
        s.choices.unlock = UnlockMethod::Password;
        s.finish();
        assert!(s.completed);
        assert!(!s.skipped);
        let json = s.to_done_json();
        assert!(json.contains("\"capture\":false"));
        assert!(json.contains("\"speech\":false"));
        assert!(json.contains("\"unlock\":\"password\""));
        assert!(json.contains("\"skipped\":false"));
        assert!(json.contains("\"step\":6"));
    }

    #[test]
    fn default_choices_speech_is_off() {
        let s = FirstRunState::new();
        assert!(s.choices.capture);
        assert!(s.choices.replay);
        assert!(!s.choices.speech);
        assert!(s.choices.autostart);
        assert!(s.to_done_json().contains("\"speech\":false"));
    }
}
