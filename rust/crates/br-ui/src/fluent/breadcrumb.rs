// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.6 Y1.3: the Windows 11 Settings breadcrumb header ("Privacy & Security > Redaction").
//! The last item is the page name (a level-1 heading, not clickable); earlier items are links.
//! On a narrow page the earlier items ellipsize first.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, ElementId, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::h_flex;

use super::controls::focus_visual_shadows;
use super::icons::{CHEVRON_RIGHT, glyph_icon};
use super::tokens::FluentTheme;
use super::typography::{TypeStyle, apply_type_style};
use crate::motion;

pub type CrumbHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Header row height (TitleTextBlock line height).
pub const BREADCRUMB_H: f32 = 38.0;
/// Space under the header row.
pub const BREADCRUMB_MB: f32 = 12.0;

/// What one breadcrumb item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrumbKind {
    /// An earlier item with a target: text_secondary, clickable, `Role::Link`.
    Link,
    /// An earlier item without a target.
    Text,
    /// The current page: text_primary, `Role::Heading` level 1, never clickable.
    Heading,
}

pub fn crumb_kind(index: usize, len: usize, has_handler: bool) -> CrumbKind {
    if index + 1 >= len {
        CrumbKind::Heading
    } else if has_handler {
        CrumbKind::Link
    } else {
        CrumbKind::Text
    }
}

#[derive(IntoElement)]
pub struct FluentBreadcrumb {
    id: ElementId,
    aria_label: SharedString,
    items: Vec<(SharedString, Option<CrumbHandler>)>,
    heading_focus: Option<FocusHandle>,
}

impl FluentBreadcrumb {
    pub fn new(id: impl Into<ElementId>, aria_label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            items: Vec::new(),
            heading_focus: None,
        }
    }

    pub fn item(mut self, label: impl Into<SharedString>, on_click: Option<CrumbHandler>) -> Self {
        self.items.push((label.into(), on_click));
        self
    }

    /// Focus target of the heading, so the page can move focus there after a route change
    /// (a screen reader then reads the new page name).
    pub fn heading_focus(mut self, handle: FocusHandle) -> Self {
        self.heading_focus = Some(handle);
        self
    }
}

impl RenderOnce for FluentBreadcrumb {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let len = self.items.len();
        let parent = Arc::new(self.id.clone());
        let mut row = h_flex()
            .id(self.id)
            .role(Role::Navigation)
            .aria_label(self.aria_label)
            .w_full()
            .min_w_0()
            .h(px(BREADCRUMB_H))
            .flex_shrink_0()
            .mb(px(BREADCRUMB_MB))
            .items_center()
            .overflow_hidden();
        for (i, (label, on_click)) in self.items.into_iter().enumerate() {
            let kind = crumb_kind(i, len, on_click.is_some());
            if i > 0 {
                row = row.child(
                    div()
                        .id(ElementId::NamedChild(parent.clone(), format!("sep-{i}").into()))
                        .aria_hidden()
                        .flex_none()
                        .px(px(8.0))
                        .text_color(t.text_secondary)
                        .child(glyph_icon(CHEVRON_RIGHT, 16.0)),
                );
            }
            let item_id = ElementId::NamedChild(parent.clone(), format!("crumb-{i}").into());
            let text = apply_type_style(div(), TypeStyle::Title)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label.clone());
            let item = div().id(item_id.clone()).aria_label(label).min_w_0().rounded(px(4.0));
            let item = match kind {
                CrumbKind::Heading => item
                    .role(Role::Heading)
                    .aria_level(1)
                    .flex_none()
                    .max_w_full()
                    .text_color(t.text_primary)
                    .when_some(self.heading_focus.clone(), |d, h| d.track_focus(&h)),
                CrumbKind::Text => item.flex_shrink(1.0).text_color(t.text_secondary),
                CrumbKind::Link => {
                    let focus = window
                        .use_keyed_state(
                            ElementId::NamedChild(Arc::new(item_id), "crumb-focus".into()),
                            cx,
                            |_, cx| cx.focus_handle().tab_stop(true),
                        )
                        .read(cx)
                        .clone();
                    let shadows = focus_visual_shadows(&t);
                    let hover_fg = t.text_primary;
                    let cb_mouse = on_click.clone();
                    let cb_key = on_click;
                    item.role(Role::Link)
                        .flex_shrink(1.0)
                        .text_color(t.text_secondary)
                        .cursor_pointer()
                        .track_focus(&focus)
                        .focus_visible(move |s| s.shadow(shadows.clone()))
                        .transitions(motion::brushes)
                        .hover(move |s| s.text_color(hover_fg))
                        .when_some(cb_mouse, |d, cb| {
                            d.on_click(move |ev, window, cx| {
                                if !ev.is_keyboard() {
                                    cb(window, cx);
                                }
                            })
                        })
                        .when_some(cb_key, |d, cb| {
                            d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                    cb(window, cx);
                                    cx.stop_propagation();
                                }
                            })
                        })
                }
            };
            row = row.child(item.child(text));
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_item_is_heading_not_link() {
        assert_eq!(CrumbKind::Heading, crumb_kind(1, 2, true));
        assert_eq!(CrumbKind::Heading, crumb_kind(0, 1, true));
        assert_eq!(CrumbKind::Heading, crumb_kind(0, 1, false));
    }

    #[test]
    fn earlier_items_are_links_with_callbacks() {
        assert_eq!(CrumbKind::Link, crumb_kind(0, 2, true));
        assert_eq!(CrumbKind::Text, crumb_kind(0, 2, false));
        assert_eq!(CrumbKind::Link, crumb_kind(1, 3, true));
    }
}
