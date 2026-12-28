// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.6 Y1.3: the Windows 11 Settings breadcrumb header ("Privacy & Security > Redaction").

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

pub const BREADCRUMB_H: f32 = 38.0;
pub const BREADCRUMB_MB: f32 = 12.0;
const PARENT_SHRINK: f32 = 1_000_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrumbKind {
    Link,
    Text,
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
            let enter_label = label.clone();
            let item = div().id(item_id.clone()).aria_label(label).min_w_0().rounded(px(4.0));
            let item = match kind {
                CrumbKind::Heading => item
                    .role(Role::Heading)
                    .aria_level(1)
                    .flex_shrink(1.0)
                    .max_w_full()
                    .text_color(t.text_primary)
                    .when_some(self.heading_focus.clone(), |d, h| d.track_focus(&h)),
                CrumbKind::Text => item.flex_shrink(PARENT_SHRINK).min_w(px(28.0)).text_color(t.text_secondary),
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
                        .flex_shrink(PARENT_SHRINK)
                        .min_w(px(28.0))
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
            let item = item.child(text);
            if kind == CrumbKind::Heading && len > 1 {
                row = row.child(motion::slide_in(
                    item,
                    ElementId::NamedChild(parent.clone(), format!("crumb-enter-{i}-{enter_label}").into()),
                    motion::LIST_ITEM_DY,
                    0.0,
                    motion::FAST,
                ));
            } else {
                row = row.child(item);
            }
        }
        row
    }
}

