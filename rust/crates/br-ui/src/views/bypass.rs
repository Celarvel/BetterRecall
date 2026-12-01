// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Bypass Permissions (plan 0.4.2 item 7.2), shared by the Chat, MCP and Settings pages:
//! the confirm dialog (Windows Hello or the unlock password), the red card border, and the red
//! banner with **Turn off** shown while it is on.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, IntoElement, ParentElement, Styled, Window,
    div, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::v_flex;

use crate::fluent::controls::{
    FluentInfoBar, InfoBarSeverity, fluent_card, render_content_dialog, render_fluent_text_box,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::mock::{
    AgentApi, AgentError, AgentErrors, EffectiveUnlockMode, Settings, effective_unlock_mode,
};

pub const AI_KEY: &str = "ai.bypassPermissions";
pub const MCP_KEY: &str = "mcp.bypassPermissions";

/// Card text (plan 7.2) for each key.
pub fn card_text(key: &str) -> &'static str {
    if key == MCP_KEY {
        "BetterRecall will not ask before sharing your history or running actions. Image tools, pause and settings changes still ask."
    } else {
        "BetterRecall will not ask before sharing your history with the AI in chat. Images still ask."
    }
}

fn banner_text(key: &str) -> &'static str {
    if key == MCP_KEY {
        "MCP clients can read your history and run actions without asking. Image tools, pause and settings changes still ask."
    } else {
        "Chat sends captures to the AI without asking. Images still ask."
    }
}

/// A settings card with the red border Bypass uses while it is on.
pub fn red_card(t: &FluentTheme, on: bool) -> Div {
    let card = fluent_card(t).px(px(16.0)).py(px(12.0));
    if on {
        card.border_color(t.system_critical)
    } else {
        card
    }
}

/// The red banner with **Turn off** that the Chat and MCP pages show while Bypass is on.
pub fn banner(
    id: &'static str,
    key: &'static str,
    width_px: f32,
    on_turn_off: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> FluentInfoBar {
    FluentInfoBar::new(
        id,
        InfoBarSeverity::Error,
        "Bypass Permissions is on",
        banner_text(key),
    )
    .closable(false)
    .available_width(width_px)
    .action("Turn off", on_turn_off)
}

/// Page frame: a 2 px red border around the page content while Bypass is on.
pub fn page_frame(t: &FluentTheme, on: bool, child: impl IntoElement) -> Div {
    let d = div().size_full().rounded(px(8.0)).border_2();
    let d = if on {
        d.border_color(t.system_critical)
    } else {
        d.border_color(gpui::transparent_black())
    };
    d.child(child)
}

/// State of the turn-on confirm dialog.
pub struct BypassFlow {
    /// The key the dialog is open for.
    pub key: Option<&'static str>,
    pub pass_input: Entity<InputState>,
    pub show_pass: bool,
    pub busy: bool,
    pub error: Option<String>,
    /// Sweep 11: neither Hello nor a password can confirm; the Hello/password line is hidden.
    pub no_method: bool,
}

impl BypassFlow {
    pub fn new<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Self {
        let pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Unlock password")
        });
        cx.subscribe_in(&pass_input, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        Self {
            key: None,
            pass_input,
            show_pass: false,
            busy: false,
            error: None,
            no_method: false,
        }
    }

    pub fn open(&mut self, key: &'static str, agent: &dyn AgentApi) {
        self.key = Some(key);
        self.show_pass = effective_unlock_mode(agent) != EffectiveUnlockMode::Hello;
        self.busy = false;
        self.error = None;
        self.no_method = false;
        // U14: no Hello and no password: say so at once instead of "Windows Hello confirms it is you."
        let pw = agent.password_status();
        if !pw.hello_available && !pw.set {
            self.show_pass = false;
            self.no_method = true;
            self.error = Some(NO_METHOD_TEXT.to_string());
        }
    }

    /// U7: typing right after the dialog opens goes into the password box.
    pub fn focus_first(&self, window: &mut Window, cx: &mut gpui::App) {
        if self.show_pass {
            self.pass_input.update(cx, |i, cx| i.focus(window, cx));
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut gpui::App) {
        self.key = None;
        self.busy = false;
        self.error = None;
        self.no_method = false;
        self.pass_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
    }

    /// The typed password, `None` for Windows Hello.
    pub fn secret(&self, cx: &gpui::App) -> Option<String> {
        let v = self.pass_input.read(cx).value().to_string();
        (self.show_pass && !v.is_empty()).then_some(v)
    }

    /// After a failed unlock: Hello could not verify, so ask for the password next time.
    pub fn failed(&mut self, e: &AgentError) {
        self.busy = false;
        // Sweep 12 Dc14: live errors carry the friendly text; match it and the wire string.
        if error_is_one_of(&e.message, &[AgentErrors::UNLOCK_REQUIRED, AgentErrors::HELLO_MISSING]) {
            self.show_pass = true;
        }
        // Sweep 10 L7: no Hello and no password is a dead end; say how to get out of it.
        if error_is_one_of(
            &e.message,
            &[
                AgentErrors::NO_PASSWORD,
                AgentErrors::HELLO_NOT_CONFIGURED,
                AgentErrors::HELLO_DISABLED_BY_POLICY,
            ],
        ) {
            self.no_method = true;
            self.error = Some(NO_METHOD_TEXT.to_string());
            return;
        }
        self.error = Some(e.message.clone());
    }

    /// The dialog, when open. `on_confirm` runs [`turn_on`] off the UI thread.
    pub fn render(
        &self,
        id: &'static str,
        t: &FluentTheme,
        window: &Window,
        cx: &gpui::App,
        on_confirm: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        on_cancel: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> Option<AnyElement> {
        let key = self.key?;
        let what = if key == MCP_KEY {
            "MCP clients such as Claude Desktop will read your history and run actions without asking you first."
        } else {
            "The chat will send captures to the AI without showing you the approval card first."
        };
        let pass_empty = self.pass_input.read(cx).value().is_empty();
        let body_el = v_flex()
            .min_w(px(320.0))
            .max_w(px(480.0))
            .gap(px(8.0))
            .child(body(what).text_color(t.text_primary))
            .child(
                body(if key == MCP_KEY {
                    "Still asked: image tools, pause capture and settings changes. Never bypassed: lock, redaction, excluded apps, tool switches and daily limits. Every skipped prompt is written to the audit log."
                } else {
                    "Still asked: images. Never bypassed: lock, redaction, excluded apps, the share level and daily limits. Every skipped approval is written to the audit log."
                })
                .text_color(t.text_secondary),
            )
            .when(!self.no_method, |d| {
                d.child(
                    caption(if self.show_pass {
                        "Enter your unlock password to turn it on."
                    } else {
                        "Windows Hello confirms it is you."
                    })
                    .text_color(t.text_secondary),
                )
            })
            .when(self.show_pass, |d| {
                d.child(render_fluent_text_box(
                    (id, 9usize),
                    &self.pass_input,
                    self.busy,
                    true,
                    Some(280.0),
                    window,
                    cx,
                ))
            })
            .when_some(self.error.clone(), |d, e| {
                d.child(caption(e).text_color(t.system_critical))
            })
            .into_any_element();
        Some(render_content_dialog(
            id,
            "Turn on Bypass Permissions?",
            body_el,
            if self.busy { "Waiting..." } else { "Turn on" },
            "Cancel",
            true,
            self.busy || (self.show_pass && pass_empty),
            t,
            on_confirm,
            on_cancel,
        ))
    }
}

/// `message` is one of the wire errors `raw`, as sent or as its friendly text.
fn error_is_one_of(message: &str, raw: &[&str]) -> bool {
    raw.iter().any(|r| {
        message.contains(r) || message == crate::mock::friendly_server_error(Some(r))
    })
}

const NO_METHOD_TEXT: &str = "This needs Windows Hello or an unlock password. Set an unlock password in Settings > Security, then try again.";

/// Confirms it is the user (Hello, or the password when given), then turns `key` on. The agent
/// refuses the change without an unlock in the last 60 s.
pub fn turn_on(
    agent: &Arc<dyn AgentApi>,
    key: &str,
    secret: Option<&str>,
) -> Result<Settings, AgentError> {
    agent.unlock(secret)?;
    agent.set_bool_setting(key, true)
}

#[cfg(test)]
mod tests {
    use super::error_is_one_of;
    use crate::mock::{AgentErrors, friendly_server_error};

    #[test]
    fn friendly_and_wire_errors_both_match() {
        let friendly = friendly_server_error(Some(AgentErrors::HELLO_MISSING));
        assert!(error_is_one_of(&friendly, &[AgentErrors::HELLO_MISSING]));
        assert!(error_is_one_of(AgentErrors::HELLO_MISSING, &[AgentErrors::HELLO_MISSING]));
        assert!(error_is_one_of("Windows Hello is disabled by policy.", &[AgentErrors::HELLO_DISABLED_BY_POLICY]));
        assert!(!error_is_one_of("Wrong password.", &[AgentErrors::HELLO_MISSING, AgentErrors::NO_PASSWORD]));
    }
}
