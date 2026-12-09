// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! The donation prompt (0.4.4): a note from Celarvel with Donate and Close.

use gpui::{
    AnyElement, App, ClickEvent, FocusHandle, InteractiveElement as _,
    IntoElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};
use gpui_component::v_flex;

use crate::fluent::controls::{FluentCheckBox, render_content_dialog_focused};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::body;
use crate::i18n::tr;

pub const TITLE: &str = "A note from the BetterRecall team at Celarvel";

pub const PARAGRAPHS: [&str; 5] = [
    "Hi! We're Celarvel, a small team of students and developers.",
    "We want to build software you can trust: safe, fast and without bloat. That's why all of BetterRecall is open source, so anyone can see exactly what it does. We treat your data as something to protect, not something to sell.",
    "BetterRecall is Celarvel's first project. It's free to use and will stay free. If you find it useful, please consider donating or sponsoring us. No contribution is too small, every bit helps, and we're truly grateful for your support. \u{1F60A}",
    "If something isn't working, send us feedback from the About section in Settings. We read all of it.",
    "Thank you for using BetterRecall, and for supporting Celarvel! \u{2764}\u{FE0F}",
];

pub const HIDE_LABEL: &str = "Don't show this again";

pub fn should_auto_show(hidden: bool, shown: &str, onboarded: &str, current: &str) -> bool {
    !hidden && !onboarded.is_empty() && shown != current
}

pub struct DonateFocus {
    pub check: FocusHandle,
    pub buttons: (FocusHandle, FocusHandle),
}

impl DonateFocus {
    pub fn new(cx: &mut App) -> Self {
        Self {
            check: cx.focus_handle().tab_stop(true),
            buttons: (
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ),
        }
    }

    pub fn contains(&self, window: &Window) -> bool {
        self.check.is_focused(window)
            || self.buttons.0.is_focused(window)
            || self.buttons.1.is_focused(window)
    }

    pub fn next(&self, window: &Window, back: bool) -> FocusHandle {
        let order = [&self.check, &self.buttons.0, &self.buttons.1];
        let at = order.iter().position(|h| h.is_focused(window));
        let i = match (at, back) {
            (None, _) => 2,
            (Some(i), false) => (i + 1) % 3,
            (Some(i), true) => (i + 2) % 3,
        };
        order[i].clone()
    }
}

pub fn render_donate_dialog(
    hide: bool,
    focus: &DonateFocus,
    t: &FluentTheme,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
    on_donate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut text = v_flex().gap(px(12.0));
    for p in PARAGRAPHS {
        text = text.child(body(tr(p)).text_color(t.text_primary));
    }
    let body_el = v_flex()
        .gap(px(16.0))
        .child(
            div()
                .id("donate-text")
                .max_h(px(360.0))
                .overflow_y_scroll()
                .child(text),
        )
        .child(
            FluentCheckBox::new("donate-hide", hide)
                .label(tr(HIDE_LABEL))
                .focus_handle(focus.check.clone())
                .on_toggle(on_toggle),
        )
        .into_any_element();
    render_content_dialog_focused(
        "donate-dialog",
        tr(TITLE),
        body_el,
        tr("Donate"),
        tr("Close"),
        false,
        false,
        t,
        on_donate,
        on_close,
        &focus.buttons,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_by_itself_once_per_version_after_onboarding() {
        assert!(!should_auto_show(false, "", "", "0.4.4"));
        assert!(should_auto_show(false, "", "0.4.4", "0.4.4"));
        assert!(!should_auto_show(false, "0.4.4", "0.4.4", "0.4.4"));
        assert!(should_auto_show(false, "0.4.3", "0.4.3", "0.4.4"));
        assert!(!should_auto_show(true, "", "0.4.4", "0.4.4"));
        assert!(!should_auto_show(true, "0.4.3", "0.4.3", "0.4.4"));
    }

    #[test]
    fn text_has_no_placeholders() {
        for p in PARAGRAPHS {
            assert!(!p.contains("TODO") && !p.contains("PLACEHOLDER"), "{p}");
        }
        assert!(crate::links::DONATE.starts_with("https://celarvel.com/"));
    }
}
