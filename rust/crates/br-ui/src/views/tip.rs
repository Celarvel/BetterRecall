// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use gpui::{App, ClickEvent, IntoElement, Window};

use crate::fluent::controls::{FluentInfoBar, InfoBarSeverity};

/// Reusable first-visit tip banner (Fluent InfoBar), drawn at the top of a page's content.
pub fn render_tip(
    dismiss_id: &'static str,
    title: &'static str,
    message: &'static str,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    _cx: &App,
) -> impl IntoElement {
    FluentInfoBar::new(dismiss_id, InfoBarSeverity::Informational, title, message)
        .closable(false)
        .action("Got it", on_dismiss)
}
