// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Bypass Permissions (plan 0.4.2 item 7.2), shared by the Chat, MCP and Settings pages:
//! the confirm dialog (Windows Hello or the unlock password), the red card border, and the red
//! banner with **Turn off** shown while it is on.

use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, IntoElement, ParentElement, Styled, Window,
    FocusHandle, InteractiveElement as _, div, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::v_flex;

use crate::fluent::controls::{
    FluentInfoBar, InfoBarSeverity, fluent_card, render_content_dialog_async, render_fluent_text_box,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::tr;
use crate::mock::{
    AgentApi, AgentError, AgentErrors, EffectiveUnlockMode, Settings, effective_unlock_mode,
};
use crate::views::presence::{DialogEpoch, DialogTicket};

pub const AI_KEY: &str = "ai.bypassPermissions";
pub const MCP_KEY: &str = "mcp.bypassPermissions";

pub fn card_text(key: &str) -> &'static str {
    if key == MCP_KEY {
        tr("BetterRecall will not ask before an MCP client saves an instant replay. Tools that only read text never ask, even when this is off. Image tools, pausing capture, changing settings, and changing or running Recall Gate rules still ask, except running rules that you allowed to run without asking.")
    } else {
        tr("BetterRecall will not ask before sharing your history with the AI in chat. Images still ask.")
    }
}

fn banner_text(key: &str) -> &'static str {
    if key == MCP_KEY {
        tr("MCP clients can save an instant replay without asking. Image tools, pausing capture, changing settings and changing Recall Gate rules still ask.")
    } else {
        tr("Chat sends captures to the AI without asking. Images still ask.")
    }
}

pub fn red_card(t: &FluentTheme, on: bool) -> Div {
    let card = fluent_card(t).px(px(16.0)).py(px(12.0));
    if on {
        card.border_color(t.system_critical)
    } else {
        card
    }
}

pub fn banner(
    id: &'static str,
    key: &'static str,
    width_px: f32,
    on_turn_off: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> FluentInfoBar {
    FluentInfoBar::new(
        id,
        InfoBarSeverity::Error,
        tr("Bypass Permissions is on"),
        banner_text(key),
    )
    .closable(false)
    .available_width(width_px)
    .action(tr("Turn off"), on_turn_off)
}

pub fn page_frame(t: &FluentTheme, on: bool, child: impl IntoElement) -> Div {
    let d = div().size_full().rounded(px(8.0)).border_2();
    let d = if on {
        d.border_color(t.system_critical)
    } else {
        d.border_color(gpui::transparent_black())
    };
    d.child(child)
}

pub struct BypassFlow {
    pub key: Option<&'static str>,
    pub pass_input: Entity<InputState>,
    pub show_pass: bool,
    pub busy: bool,
    pub error: Option<String>,
    pub no_method: bool,
    epoch: DialogEpoch,
    focus: FocusHandle,
    last_lang: &'static str,
}

impl BypassFlow {
    pub fn new<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Self {
        let pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("Unlock password"))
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
            epoch: DialogEpoch::default(),
            focus: cx.focus_handle(),
            last_lang: crate::i18n::current(),
        }
    }

    pub fn open(&mut self, key: &'static str, agent: &dyn AgentApi) {
        self.key = Some(key);
        self.busy = false;
        (self.show_pass, self.no_method) = confirm_way(agent);
        self.error = self.no_method.then(|| tr(NO_METHOD_TEXT).to_string());
    }

    pub fn refresh_after_open<V: 'static>(
        agent: Arc<dyn AgentApi>,
        flow: fn(&mut V) -> &mut BypassFlow,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            let a = agent.clone();
            cx.background_spawn(async move {
                a.refresh_password_status();
                a.refresh_status();
            })
            .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let f = flow(this);
                if let Some(key) = f.key
                    && !f.busy
                {
                    f.open(key, agent.as_ref());
                    f.focus_first(window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn focus_first(&mut self, window: &mut Window, cx: &mut gpui::App) {
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            self.pass_input
                .update(cx, |i, cx| i.set_placeholder(tr("Unlock password"), window, cx));
        }
        if self.show_pass {
            self.pass_input.update(cx, |i, cx| i.focus(window, cx));
        } else {
            window.focus(&self.focus, cx);
        }
    }

    // PRIVACY: Clear the password field and pending state whenever the bypass dialog closes.
    pub fn close(&mut self, window: &mut Window, cx: &mut gpui::App) {
        self.epoch.close();
        self.key = None;
        self.busy = false;
        self.error = None;
        self.no_method = false;
        self.pass_input
            .update(cx, |i, cx| i.set_value(String::new(), window, cx));
    }

    fn secret(&self, cx: &gpui::App) -> Option<String> {
        let v = self.pass_input.read(cx).value().to_string();
        (self.show_pass && !v.is_empty()).then_some(v)
    }

    pub fn confirm<V: 'static>(
        flow: fn(&mut V) -> &mut BypassFlow,
        agent: Arc<dyn AgentApi>,
        done: fn(&mut V, Settings, &mut Window, &mut Context<V>),
        view: &mut V,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let f = flow(view);
        let Some(key) = f.key.filter(|_| !f.busy) else {
            return;
        };
        let secret = f.secret(cx);
        if f.no_method || (f.show_pass && secret.is_none()) {
            return;
        }
        f.busy = true;
        let ticket = f.epoch.ticket();
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let (agent, ticket) = (agent.clone(), ticket.clone());
                    async move { turn_on(&agent, key, secret.as_deref(), &ticket) }
                })
                .await;
            let turned_on = matches!(res, Ok(Some(_)));
            let shown = weak
                .update_in(cx, |this, window, cx| {
                    if !ticket.is_open() {
                        return false;
                    }
                    match res {
                        Ok(Some(fresh)) => {
                            flow(this).close(window, cx);
                            done(this, fresh, window, cx);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            let f = flow(this);
                            f.failed(&e);
                            f.focus_first(window, cx);
                        }
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            // PRIVACY: The dialog was closed while the switch was being saved, so it goes back off.
            if turned_on && !shown {
                let _ = cx
                    .background_spawn(async move { agent.set_bool_setting(key, false) })
                    .await;
                let _ = weak.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    fn failed(&mut self, e: &AgentError) {
        self.busy = false;
        if error_is_one_of(
            &e.message,
            &[
                AgentErrors::UNLOCK_REQUIRED,
                AgentErrors::PRESENCE_REQUIRED,
                AgentErrors::HELLO_MISSING,
            ],
        ) {
            self.show_pass = true;
        }
        if error_is_one_of(
            &e.message,
            &[
                AgentErrors::NO_PASSWORD,
                AgentErrors::HELLO_NOT_CONFIGURED,
                AgentErrors::HELLO_DISABLED_BY_POLICY,
            ],
        ) {
            self.no_method = true;
            self.error = Some(tr(NO_METHOD_TEXT).to_string());
            return;
        }
        self.error = Some(e.message.clone());
    }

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
            tr("MCP clients such as Claude Desktop will save an instant replay without asking you first. Nothing else changes: tools that only read text never ask.")
        } else {
            tr("The chat will send captures to the AI without showing you the approval card first.")
        };
        let pass_empty = self.pass_input.read(cx).value().is_empty();
        let body_el = v_flex()
            .min_w(px(320.0))
            .max_w(px(480.0))
            .gap(px(8.0))
            .child(body(what).text_color(t.text_primary))
            .child(
                body(if key == MCP_KEY {
                    tr("Still asked: image tools, pausing capture, changing settings, and changing or running Recall Gate rules, except running rules that you allowed to run without asking. Never bypassed: lock, redaction, excluded apps and tool switches. Every skipped prompt is written to the audit log.")
                } else {
                    tr("Still asked: images. Never bypassed: lock, redaction, excluded apps, the share level and daily limits. Every skipped approval is written to the audit log.")
                })
                .text_color(t.text_secondary),
            )
            .when(!self.no_method, |d| {
                d.child(
                    caption(if self.show_pass {
                        tr("Enter your unlock password to turn it on.")
                    } else {
                        tr("Windows Hello confirms it is you.")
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
        let on_cancel: crate::fluent::controls::DialogHandler = Rc::new(on_cancel);
        let cancel_click = on_cancel.clone();
        let dialog = render_content_dialog_async(
            id,
            tr("Turn on Bypass Permissions?"),
            body_el,
            if self.busy { tr("Waiting...") } else { tr("Turn on") },
            tr("Cancel"),
            true,
            self.busy || self.no_method || (self.show_pass && pass_empty),
            t,
            on_confirm,
            move |ev, window, cx| cancel_click(ev, window, cx),
        );
        let dialog = div()
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .child(dialog)
            .into_any_element();
        Some(crate::views::presence::escape_cancels(dialog, on_cancel))
    }
}

pub(crate) fn error_is_one_of(message: &str, raw: &[&str]) -> bool {
    raw.iter().any(|r| {
        message.contains(r) || message == crate::mock::friendly_server_error(Some(r))
    })
}

// PRIVACY: Fail closed when neither Windows Hello nor an unlock password exists; bypass requires authentication.
fn confirm_way(agent: &dyn AgentApi) -> (bool, bool) {
    let pw = agent.password_status();
    if !pw.hello_available && !pw.set {
        return (false, true);
    }
    (effective_unlock_mode(agent) != EffectiveUnlockMode::Hello, false)
}

const NO_METHOD_TEXT: &str =
    "This needs an unlock password. Set one in Settings > Privacy & Security > Security, then try again.";

// PRIVACY: Prove authentication via unlock before enabling Bypass Permissions so approval gates cannot be lowered silently.
fn turn_on(
    agent: &Arc<dyn AgentApi>,
    key: &str,
    secret: Option<&str>,
    ticket: &DialogTicket,
) -> Result<Option<Settings>, AgentError> {
    agent.unlock(secret)?;
    if !ticket.is_open() {
        return Ok(None);
    }
    agent.set_bool_setting(key, true).map(Some)
}

#[cfg(test)]
mod tests {
    use super::error_is_one_of;
    use crate::mock::{AgentErrors, friendly_server_error};

    #[test]
    fn mcp_texts_name_what_the_switch_really_skips() {
        let _why = br_testwhy::why!("0.7.1 Optiplex: the MCP texts said that BetterRecall stops asking before it shares the history, but tools that read text never ask and the switch acts on save_replay only; a new tool that it covers needs new texts");
        use br_contracts::mcp_tools::{MCP_TOOLS, McpApproval};
        let skipped: Vec<&str> = MCP_TOOLS.iter().filter(|d| d.approval.bypassable()).map(|d| d.name).collect();
        assert_eq!(vec!["save_replay"], skipped);
        assert!(MCP_TOOLS.iter().filter(|d| d.group == "read").all(|d| d.approval == McpApproval::None));
        for text in [super::card_text(super::MCP_KEY), super::banner_text(super::MCP_KEY)] {
            assert!(text.contains("instant replay") && !text.contains("history"), "{text}");
        }
    }

    #[test]
    fn no_password_left_means_no_password_box_v11() {
        let _why = br_testwhy::why!("V11 (8f057d5): without Hello and after removing password, Bypass dialog still showed a password box; must show no-password guidance (agents.md 3.12, 5)");
        use super::confirm_way;
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let agent = MockAgent::new(MockOptions {
            password_unlock: true,
            ..Default::default()
        });
        assert_eq!(confirm_way(&agent), (true, false));
        agent
            .set_string_setting("security.unlockMethod", "hello".into())
            .unwrap();
        agent.password_clear("secret1").unwrap();
        assert_eq!(confirm_way(&agent), (false, true));
    }

    #[test]
    fn cancel_during_the_check_leaves_bypass_off_s20_h7() {
        let _why = br_testwhy::why!("s20 H7/D14: Cancel while the password or Windows Hello was checked closed the dialog but Bypass Permissions was turned on; a closed ticket stops the switch");
        use super::{MCP_KEY, turn_on};
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        use crate::views::presence::DialogEpoch;
        let agent: std::sync::Arc<dyn AgentApi> = std::sync::Arc::new(MockAgent::new(MockOptions {
            password_unlock: true,
            ..Default::default()
        }));
        let epoch = DialogEpoch::default();
        let cancelled = epoch.ticket();
        epoch.close();
        assert!(turn_on(&agent, MCP_KEY, Some("secret1"), &cancelled).unwrap().is_none());
        assert!(!agent.settings().mcp.bypass_permissions);
        assert!(turn_on(&agent, MCP_KEY, Some("secret1"), &epoch.ticket()).unwrap().is_some());
        assert!(agent.settings().mcp.bypass_permissions);
    }

    #[test]
    fn friendly_and_wire_errors_both_match() {
        let _why = br_testwhy::why!("Dc14 (86e9aac): Bypass matched only raw wire errors; error_is_one_of must match both friendly translated messages and raw wire codes (agents.md 5)");
        let friendly = friendly_server_error(Some(AgentErrors::HELLO_MISSING));
        assert!(error_is_one_of(&friendly, &[AgentErrors::HELLO_MISSING]));
        assert!(error_is_one_of(AgentErrors::HELLO_MISSING, &[AgentErrors::HELLO_MISSING]));
        assert!(error_is_one_of("Windows Hello is disabled by policy.", &[AgentErrors::HELLO_DISABLED_BY_POLICY]));
        assert!(!error_is_one_of("Wrong password.", &[AgentErrors::HELLO_MISSING, AgentErrors::NO_PASSWORD]));
    }
}
