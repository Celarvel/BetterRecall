// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `ShortcutsPage` port (`src/BetterRecall.UI/Views/ShortcutsPage.xaml(.cs)`):
//! Global shortcuts list (7 actions), WinUI `KeyChipStyle` keycaps, Change (live key-combo
//! recorder `ContentDialog` with clash validation), and trash Remove button.

use std::sync::Arc;
use std::time::Duration;

use gpui::AppContext as _;
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card, fluent_keycap,
    render_content_dialog_async,
};
use crate::fluent::icons::{DELETE, WARNING, glyph_icon};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, AgentError, Settings, friendly_error_text};
use crate::platform::hotkey_probe;
use crate::views::settings_schema::{
    SHORTCUT_SPECS, ShortcutSpec, hotkey_from_keystroke, shortcut_used_by,
};
use crate::views::update_page::SettingsChangedCallback;

#[derive(Debug, Clone)]
struct RecorderDialogState {
    spec: ShortcutSpec,
    current: String,
    pending: Option<String>,
    message: String,
    can_save: bool,
}

pub struct ShortcutsView {
    agent: Arc<dyn AgentApi>,
    settings: Settings,
    hotkeys_failed: Vec<String>,
    error_message: Option<String>,
    recorder: Option<RecorderDialogState>,
    on_settings_changed: SettingsChangedCallback,
    focus_handle: FocusHandle,
}

impl ShortcutsView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_settings_changed: SettingsChangedCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = agent.settings();
        let hotkeys_failed = agent.status().hotkeys_failed;
        Self {
            agent,
            settings,
            hotkeys_failed,
            error_message: None,
            recorder: None,
            on_settings_changed,
            focus_handle: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn on_settings_loaded(&mut self, cx: &mut Context<Self>) {
        self.settings = self.agent.settings();
        self.hotkeys_failed = self.agent.status().hotkeys_failed;
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.settings = self.agent.settings();
        self.hotkeys_failed = self.agent.status().hotkeys_failed;
        if self.agent.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                let res = cx
                    .background_spawn(async move {
                        let s = agent.refresh_settings();
                        agent.refresh_status();
                        s
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    if let Ok(s) = res {
                        this.settings = s;
                    }
                    this.hotkeys_failed = this.agent.status().hotkeys_failed;
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn open_recorder(&mut self, spec: ShortcutSpec, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.settings.hotkeys.get(spec.action).to_string();
        self.recorder = Some(RecorderDialogState {
            spec,
            current,
            pending: None,
            message: tr("Press the new key combination.").to_string(),
            can_save: false,
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub fn drop_prompts(&mut self, cx: &mut Context<Self>) {
        if self.recorder.take().is_some() {
            cx.notify();
        }
    }

    fn save_shortcut(
        &mut self,
        spec: ShortcutSpec,
        combo: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recorder = None;
        let frees_replay = hidden_replay_has(&self.settings, spec.action, &combo);
        if self.agent.is_live() {
            self.save_shortcut_live(spec, combo, frees_replay, window, cx);
            return;
        }
        match store_shortcut(self.agent.as_ref(), spec, combo, frees_replay) {
            Ok(updated) => {
                self.settings = updated;
                self.hotkeys_failed = self.agent.status().hotkeys_failed;
                self.error_message = None;
                (self.on_settings_changed)(window, cx);
            }
            Err(err) => {
                self.error_message = Some(err.message);
            }
        }
        cx.notify();
    }

    fn save_shortcut_live(
        &mut self,
        spec: ShortcutSpec,
        combo: String,
        frees_replay: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let agent = agent.clone();
                    async move { store_shortcut(agent.as_ref(), spec, combo, frees_replay) }
                })
                .await;
            let saved = weak
                .update_in(cx, |this, window, cx| {
                    let ok = match res {
                        Ok(updated) => {
                            this.settings = updated;
                            this.error_message = None;
                            (this.on_settings_changed)(window, cx);
                            true
                        }
                        Err(err) => {
                            this.error_message =
                                Some(friendly_error_text(err.kind, Some(&err.message)));
                            false
                        }
                    };
                    cx.notify();
                    ok
                })
                .unwrap_or(false);
            if !saved {
                return;
            }
            cx.background_executor().timer(Duration::from_millis(300)).await;
            cx.background_spawn(async move { agent.refresh_status() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.hotkeys_failed = this.agent.status().hotkeys_failed;
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ref mut rec) = self.recorder else {
            return;
        };
        let ks = &ev.keystroke;
        let has_mod = ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform;
        if !has_mod && ks.key == "escape" {
            self.recorder = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if !has_mod && ks.key == "tab" {
            return;
        }
        if !has_mod && ks.key == "enter" {
            if rec.can_save
                && let Some(combo) = rec.pending.clone()
            {
                let spec = rec.spec;
                self.save_shortcut(spec, combo, window, cx);
                cx.stop_propagation();
            }
            return;
        }

        cx.stop_propagation();
        let Some(combo) = hotkey_from_keystroke(ks) else {
            let k = ks.key.as_str();
            if !matches!(
                k,
                "control" | "alt" | "shift" | "platform" | "meta" | "super"
            ) {
                rec.message = no_combo_hint(&ks.modifiers).to_string();
                rec.can_save = false;
                cx.notify();
            }
            return;
        };

        rec.pending = Some(combo.clone());
        if combo.eq_ignore_ascii_case(&rec.current) {
            rec.message = tr("This is the current shortcut.").to_string();
            rec.can_save = false;
        } else if let Some(other) = shortcut_used_by(&self.settings, rec.spec.action, &combo, |a| {
            shortcut_shown(
                a,
                crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &self.settings),
            )
        }) {
            rec.message = trf("Already used by {0}. Remove it there first.", &[&tr(other.label)]);
            rec.can_save = false;
        } else if self.agent.is_live() && !hotkey_probe::hotkey_free(&combo) {
            rec.message = tr("Windows or another app already uses this combination.").to_string();
            rec.can_save = false;
        } else {
            rec.message = tr("Available.").to_string();
            rec.can_save = true;
        }
        cx.notify();
    }

    fn render_chips(keys: &str, t: &FluentTheme) -> AnyElement {
        if keys.is_empty() {
            return body(tr("Not set"))
                .text_color(t.text_secondary)
                .into_any_element();
        }
        h_flex()
            .gap(px(4.0))
            .items_center()
            .children(keys.split('+').map(|part| fluent_keycap(part.to_string(), t)))
            .into_any_element()
    }

    fn render_recorder_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rec = self.recorder.as_ref()?;
        let shown_keys = rec.pending.as_deref().unwrap_or(rec.current.as_str());
        let spec = rec.spec;
        let pending = rec.pending.clone();
        let can_save = rec.can_save;

        let body_el = v_flex()
            .min_w(px(360.0))
            .gap(px(12.0))
            .child(
                div()
                    .w_full()
                    .min_h(px(64.0))
                    .rounded(px(4.0))
                    .bg(t.control_fill_default)
                    .border_1()
                    .border_color(t.accent_fill_default)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Self::render_chips(shown_keys, t)),
            )
            .child(caption(rec.message.clone()).text_color(t.text_secondary))
            .into_any_element();

        Some(render_content_dialog_async(
            "shortcuts-recorder-dlg",
            trf("Shortcut for {0}", &[&tr(spec.label)]),
            body_el,
            tr("Save"),
            tr("Cancel"),
            false,
            !can_save,
            t,
            cx.listener(move |this, _, window, cx| {
                if let Some(ref combo) = pending {
                    this.save_shortcut(spec, combo.clone(), window, cx);
                }
            }),
            cx.listener(|this, _, _, cx| {
                this.recorder = None;
                cx.notify();
            }),
        ))
    }
}

fn hidden_replay_has(s: &Settings, action: &str, combo: &str) -> bool {
    !crate::views::edition::is_on(br_contracts::Feature::InstantReplay, s)
        && shortcut_used_by(s, action, combo, |a| a == "replay").is_some()
}

fn store_shortcut(agent: &dyn AgentApi, spec: ShortcutSpec, combo: String, frees_replay: bool) -> Result<Settings, AgentError> {
    if !frees_replay {
        return agent.set_string_setting(spec.key, combo);
    }
    let mut next = agent.settings();
    let h = &mut next.hotkeys;
    let own = match spec.action {
        "search" => &mut h.search,
        "pause" => &mut h.pause,
        "panic" => &mut h.panic,
        "timeline" => &mut h.timeline,
        "home" => &mut h.home,
        "lock" => &mut h.lock,
        _ => return agent.set_string_setting(spec.key, combo),
    };
    *own = combo;
    h.replay.clear();
    agent.apply_settings(next)
}

fn no_combo_hint(m: &gpui::Modifiers) -> &'static str {
    if m.control || m.alt || m.platform {
        tr("This key can't be used. Press another one.")
    } else {
        tr("Add Ctrl, Alt or Win.")
    }
}

impl Render for ShortcutsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        let replays_on =
            crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &self.settings);
        let rows: Vec<AnyElement> = SHORTCUT_SPECS
            .iter()
            .filter(|spec| shortcut_shown(spec.action, replays_on))
            .enumerate()
            .map(|(i, &spec)| {
                let keys = self.settings.hotkeys.get(spec.action).to_string();
                let has_keys = !keys.is_empty();
                let is_failed =
                    has_keys && self.hotkeys_failed.iter().any(|a| a == spec.action);

                h_flex()
                    .id(("shortcut-row", i))
                    .w_full()
                    .min_h(px(56.0))
                    .py(px(8.0))
                    .gap(px(12.0))
                    .items_center()
                    .when(i > 0, |d| {
                        d.border_t_1().border_color(t.card_stroke_default)
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(body(tr(spec.label)).text_color(t.text_primary))
                            .child(caption(crate::views::edition::shortcut_text(&spec, &self.settings)).text_color(t.text_secondary))
                            .when(is_failed, |d| {
                                d.child(
                                    h_flex()
                                        .mt(px(2.0))
                                        .gap(px(6.0))
                                        .items_center()
                                        .child(
                                            glyph_icon(WARNING, 14.0)
                                                .text_color(t.system_caution),
                                        )
                                        .child(
                                            caption(
                                                tr("Not working: Windows or another app took this combination. Pick another."),
                                            )
                                            .text_color(t.text_secondary),
                                        ),
                                )
                            }),
                    )
                    .child(Self::render_chips(&keys, &t))
                    .child(
                        FluentButton::new(("shortcut-change", i))
                            .label(tr("Change"))
                            .min_w(px(72.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_recorder(spec, window, cx);
                            })),
                    )
                    .child(
                        FluentButton::new(("shortcut-remove", i))
                .accessible_name(tr("Remove shortcut"))
                            .size(px(38.0), px(27.0))
                            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                            .disabled(!has_keys)
                            .content(glyph_icon(DELETE, 14.0))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_shortcut(spec, String::new(), window, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        let dialog_overlay = self.render_recorder_dialog(&t, cx);

        div()
            .id("shortcuts-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(
                crate::fluent::controls::page_scroll("shortcuts-scroll", v_flex()
                    .id("shortcuts-scroll")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_x_hidden()
                    .child(
                        page_column()
                            .gap(px(12.0))
                            .child(
                                body(
                                    tr("Global shortcuts work in any app while BetterRecall runs. A shortcut needs Ctrl, Alt or Win."),
                                )
                                .w_full()
                                .min_w_0()
                                .text_color(t.text_secondary),
                            )
                            .when_some(self.error_message.clone(), |d, err| {
                                d.child(
                                    FluentInfoBar::new(
                                        "shortcuts-err-bar",
                                        InfoBarSeverity::Warning,
                                        "",
                                        err,
                                    )
                                    .closable(true)
                                    .on_close(cx.listener(|this, _, _, cx| {
                                        this.error_message = None;
                                        cx.notify();
                                    })),
                                )
                            })
                            .child(
                                fluent_card(&t)
                                    .w_full()
                                    .px(px(16.0))
                                    .py(px(4.0))
                                    .when(self.error_message.is_none(), |c| c.mt(px(12.0)))
                                    .child(v_flex().w_full().children(rows)),
                            ),
                    )),
            )
            .when_some(dialog_overlay, |d, el| d.child(el))
    }
}

pub fn shortcut_shown(action: &str, replays_on: bool) -> bool {
    action != "replay" || replays_on
}

#[cfg(test)]
mod tests {
    use super::shortcut_shown;

    #[test]
    fn the_hidden_replay_shortcut_gives_its_keys_away_in_lite_s26_e6() {
        let _why = br_testwhy::why!("sweep 26 E6: in Lite a combination held by the hidden replay shortcut could not be used, and nothing showed who had it; it moves to the new action and the replay shortcut is emptied in the same save");
        use crate::mock::{AgentApi as _, MockAgent, MockOptions};
        let agent = MockAgent::new(MockOptions { edition: Some("lite".to_string()), ..MockOptions::default() });
        let combo = agent.settings().hotkeys.replay;
        assert!(!combo.is_empty());
        let spec = *super::SHORTCUT_SPECS.iter().find(|s| s.action == "search").unwrap();
        let frees = super::hidden_replay_has(&agent.settings(), "search", &combo);
        assert!(frees);
        super::store_shortcut(&agent, spec, combo.clone(), frees).unwrap();
        let keys = agent.settings().hotkeys;
        assert_eq!((combo.as_str(), ""), (keys.search.as_str(), keys.replay.as_str()));
        assert!(!super::hidden_replay_has(&MockAgent::new(MockOptions::default()).settings(), "search", &combo), "in Full the replay shortcut is in use");
    }

    #[test]
    fn lite_hides_the_replay_shortcut_v25() {
        let _why = br_testwhy::why!("V25 (7048818): BetterRecall Lite still showed the replay shortcut row; shortcut_shown must hide replay when replay is unavailable");
        assert!(!shortcut_shown("replay", false));
        assert!(shortcut_shown("replay", true));
        assert!(shortcut_shown("search", false));
    }
}

#[cfg(test)]
mod hint_tests {
    use super::no_combo_hint;

    #[test]
    fn unusable_key_gets_its_own_hint_h15() {
        let _why = br_testwhy::why!("s21 H15: Ctrl+Enter answered Add Ctrl, Alt or Win although Ctrl was held; a held modifier now says that the key can't be used");
        assert!(no_combo_hint(&gpui::Modifiers { control: true, ..Default::default() }).contains("doesn't work here"));
        assert_eq!(no_combo_hint(&gpui::Modifiers { shift: true, ..Default::default() }), "Add Ctrl, Alt or Win.");
    }
}
