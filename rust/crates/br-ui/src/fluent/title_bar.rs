// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Custom 48px-tall WinUI 3 TitleBar matching `MainWindow.xaml` (`TitleBarHeightOption.Tall`)
//! and `WindowHelpers.ApplyTheme` caption button styling.

use gpui::{
    App, InteractiveElement as _, IntoElement, StatefulInteractiveElement as _, ParentElement as _, RenderOnce, SharedString, Styled as _, Window,
    WindowControlArea, div, prelude::FluentBuilder as _, px,
};
use gpui_component::h_flex;

use super::icons::{
    CHROME_CLOSE, CHROME_MAXIMIZE, CHROME_MINIMIZE, CHROME_RESTORE, HISTORY, glyph_icon,
};
use super::tokens::FluentTheme;
use super::typography::caption;
use crate::motion;

/// Exact WinUI 3 `TitleBarHeightOption.Tall` height (48 DIPs).
pub const FLUENT_TITLE_BAR_HEIGHT: f32 = 48.0;

#[derive(IntoElement)]
pub struct FluentTitleBar {
    title: SharedString,
}

impl FluentTitleBar {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
        }
    }
}

impl RenderOnce for FluentTitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let active = window.is_window_active();
        let maximized = window.is_maximized();
        let supported = window.window_controls();

        let title_fg = if active {
            t.text_primary
        } else {
            t.caption_inactive_fg
        };
        let caption_fg = if active {
            t.caption_fg
        } else {
            t.caption_inactive_fg
        };

        let hover_bg = t.caption_hover_bg;
        let pressed_bg = t.caption_pressed_bg;
        let close_hover_bg = t.caption_close_hover_bg;
        let close_pressed_bg = t.caption_close_pressed_bg;
        let close_hover_fg = t.caption_close_hover_fg;
        let caption_fg_hover = if t.is_high_contrast() {
            t.text_on_accent_primary
        } else {
            t.caption_fg
        };

        let caption_btn = |id: &'static str,
                           glyph: &'static str,
                           area: WindowControlArea,
                           is_close: bool| {
            let h_bg = if is_close { close_hover_bg } else { hover_bg };
            let p_bg = if is_close {
                close_pressed_bg
            } else {
                pressed_bg
            };
            let h_fg = if is_close {
                close_hover_fg
            } else {
                caption_fg_hover
            };
            div()
                .id(id)
                .bg(motion::clear_of(h_bg))
                .w(px(48.0))
                .h(px(FLUENT_TITLE_BAR_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(caption_fg)
                .transitions(motion::brushes)
                .hover(move |s| s.bg(h_bg).text_color(h_fg))
                .active(move |s| s.bg(p_bg).text_color(h_fg))
                .window_control_area(area)
                .child(glyph_icon(glyph, 10.0))
        };

        // MainWindow.xaml:
        // <Grid x:Name="TitleBarArea" Padding="16,0,0,0" ColumnSpacing="10">
        //   <FontIcon Glyph="&#xE81C;" FontSize="16" VerticalAlignment="Center" />
        //   <TextBlock x:Name="TitleText" Style="{StaticResource CaptionTextBlockStyle}" />
        // </Grid>
        h_flex()
            .id("fluent-title-bar")
            .w_full()
            .h(px(FLUENT_TITLE_BAR_HEIGHT))
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .when(t.paints_window_bg(), |d| d.bg(t.window_bg))
            .child(
                h_flex()
                    .id("fluent-title-drag")
                    .flex_1()
                    .h_full()
                    .pl(px(16.0))
                    .gap(px(10.0))
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .child(glyph_icon(HISTORY, 16.0).text_color(title_fg))
                    .child(caption(self.title).text_color(title_fg)),
            )
            .child(
                h_flex()
                    .id("fluent-caption-buttons")
                    .h_full()
                    .flex_shrink_0()
                    .items_center()
                    .when(supported.minimize, |d| {
                        d.child(caption_btn(
                            "caption-min",
                            CHROME_MINIMIZE,
                            WindowControlArea::Min,
                            false,
                        ))
                    })
                    .when(supported.maximize, |d| {
                        d.child(caption_btn(
                            "caption-max",
                            if maximized {
                                CHROME_RESTORE
                            } else {
                                CHROME_MAXIMIZE
                            },
                            WindowControlArea::Max,
                            false,
                        ))
                    })
                    .child(caption_btn(
                        "caption-close",
                        CHROME_CLOSE,
                        WindowControlArea::Close,
                        true,
                    )),
            )
    }
}
