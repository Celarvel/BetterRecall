// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Shared `confirm-presence` (Windows Hello / unlock password) retry helper used by Settings
//! and About pages so privacy-weakening saves follow one flow without duplicating UI or logic.

use gpui::{
    AnyElement, ClickEvent, Context, Entity, IntoElement, ParentElement as _, Styled as _, Window,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{input::InputState, v_flex};

use crate::fluent::controls::{render_content_dialog_async, render_fluent_text_box};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::tr;
use crate::mock::{
    AgentApi, AgentError, AgentErrors, EffectiveUnlockMode, effective_unlock_mode,
};
use crate::views::bypass::error_is_one_of;

/// Status bar / banner message shown when the user cancels a presence confirmation prompt.
pub const PRESENCE_CANCEL_TEXT: &str =
    "Not saved: lowering privacy protection needs you to confirm it is you.";

/// First step after a settings save returns `ERR_PRESENCE_REQUIRED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceStart {
    /// Unlock password is the active mode: prompt for the unlock password directly.
    NeedsPassword,
    /// Try Windows Hello (`confirm_presence(None)`).
    RunHello,
}

/// Decides whether to prompt for the unlock password or invoke Windows Hello first.
pub fn decide_presence_start(agent: &dyn AgentApi) -> PresenceStart {
    if effective_unlock_mode(agent) == EffectiveUnlockMode::Password {
        PresenceStart::NeedsPassword
    } else {
        PresenceStart::RunHello
    }
}

/// Classification of the `confirm_presence(None)` (Windows Hello) result.
pub enum HelloPresenceOutcome {
    Confirmed,
    FallbackToPassword,
    Cancelled,
}

/// Classifies the result of `agent.confirm_presence(None)`.
pub fn classify_hello_presence(
    res: Result<(), AgentError>,
    password_set: bool,
) -> HelloPresenceOutcome {
    match res {
        Ok(()) => HelloPresenceOutcome::Confirmed,
        Err(e) if error_is_one_of(&e.message, &[AgentErrors::HELLO_MISSING]) && password_set => {
            HelloPresenceOutcome::FallbackToPassword
        }
        Err(_) => HelloPresenceOutcome::Cancelled,
    }
}

/// Renders the shared "Confirm it is you" unlock-password modal dialog.
#[allow(clippy::too_many_arguments)]
pub fn render_presence_password_dialog<V: 'static>(
    id: &'static str,
    input_id: &'static str,
    input: &Entity<InputState>,
    error: Option<String>,
    t: &FluentTheme,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let body_el = v_flex()
        .min_w(px(320.0))
        .gap(px(8.0))
        .child(
            body(tr("Lowering privacy protection needs your unlock password."))
                .text_color(t.text_primary),
        )
        .child(render_fluent_text_box(
            input_id,
            input,
            false,
            true,
            None,
            window,
            cx,
        ))
        .when_some(error, |col, e| {
            col.child(caption(e).text_color(t.system_critical))
        })
        .into_any_element();

    render_content_dialog_async(
        id,
        tr("Confirm it is you"),
        body_el,
        tr("Continue"),
        tr("Cancel"),
        true,
        false,
        t,
        on_confirm,
        on_cancel,
    )
}

/// Pure retry-after-presence helper: runs `save()`; if it fails with `ERR_PRESENCE_REQUIRED`,
/// calls `confirm()`, and on `Ok(())` retries `save()` once. Returns `Err((err, true))` when
/// `confirm()` itself failed/was cancelled.
#[cfg(test)]
pub fn run_with_presence_retry<T>(
    mut save: impl FnMut() -> Result<T, AgentError>,
    confirm: impl FnOnce() -> Result<(), AgentError>,
) -> Result<T, (AgentError, bool)> {
    match save() {
        Ok(val) => Ok(val),
        Err(err) if AgentErrors::is_presence_required(&err.message) => match confirm() {
            Ok(()) => save().map_err(|e| (e, false)),
            Err(e) => Err((e, true)),
        },
        Err(err) => Err((err, false)),
    }
}
