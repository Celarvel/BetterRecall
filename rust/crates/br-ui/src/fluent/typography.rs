// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 Typography Ramp:
//! - Caption:     12 / 16 Regular, Segoe UI Variable Text
//! - Body:        14 / 20 Regular, Segoe UI Variable Text
//! - BodyStrong:  14 / 20 SemiBold, Segoe UI Variable Text
//! - BodyLarge:   18 / 24 Regular, Segoe UI Variable Text
//! - Subtitle:    20 / 28 SemiBold, Segoe UI Variable Text
//! - Title:       28 / 36 SemiBold, Segoe UI Variable Display
//! - TitleLarge:  40 / 52 SemiBold, Segoe UI Variable Display
//! - Display:     68 / 92 SemiBold, Segoe UI Variable Display

use gpui::{Div, FontWeight, ParentElement as _, SharedString, Styled, div, px};

pub const FONT_TEXT: &str = "Segoe UI Variable Text";
pub const FONT_DISPLAY: &str = "Segoe UI Variable Display";
pub const FONT_ICON: &str = "Segoe Fluent Icons";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeStyle {
    Caption,
    Body,
    BodyStrong,
    Subtitle,
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeSpec {
    pub size_px: f32,
    pub line_height_px: f32,
    pub weight: FontWeight,
    pub font_family: &'static str,
}

impl TypeStyle {
    /// WinUI 3 Typography Ramp matching measured DirectWrite line heights on Windows 11
    /// (`BodyTextBlockStyle` 14px natural line height = 19px, `Caption` 12px = 16px,
    /// `Subtitle` 20px = 27px, `Title` 28px = 38px).
    pub const fn spec(self) -> TypeSpec {
        match self {
            Self::Caption => TypeSpec {
                size_px: 12.0,
                line_height_px: 16.0,
                weight: FontWeight::NORMAL,
                font_family: FONT_TEXT,
            },
            Self::Body => TypeSpec {
                size_px: 14.0,
                line_height_px: 19.0,
                weight: FontWeight::NORMAL,
                font_family: FONT_TEXT,
            },
            Self::BodyStrong => TypeSpec {
                size_px: 14.0,
                line_height_px: 19.0,
                weight: FontWeight::SEMIBOLD,
                font_family: FONT_TEXT,
            },
            Self::Subtitle => TypeSpec {
                size_px: 20.0,
                line_height_px: 27.0,
                weight: FontWeight::SEMIBOLD,
                font_family: FONT_TEXT,
            },
            Self::Title => TypeSpec {
                size_px: 28.0,
                line_height_px: 38.0,
                weight: FontWeight::SEMIBOLD,
                font_family: FONT_DISPLAY,
            },
        }
    }
}

/// Apply a WinUI 3 typography ramp style to any GPUI styled element.
pub fn apply_type_style<E: Styled>(el: E, style: TypeStyle) -> E {
    let s = style.spec();
    el.font_family(SharedString::new_static(s.font_family))
        .text_size(px(s.size_px))
        .line_height(px(s.line_height_px))
        .font_weight(s.weight)
}

pub fn text_div(style: TypeStyle) -> Div {
    apply_type_style(div(), style)
}

pub fn caption(text: impl Into<SharedString>) -> Div {
    text_div(TypeStyle::Caption).child(text.into())
}

pub fn body(text: impl Into<SharedString>) -> Div {
    text_div(TypeStyle::Body).child(text.into())
}

pub fn body_strong(text: impl Into<SharedString>) -> Div {
    text_div(TypeStyle::BodyStrong).child(text.into())
}

pub fn subtitle(text: impl Into<SharedString>) -> Div {
    text_div(TypeStyle::Subtitle).child(text.into())
}

pub fn title(text: impl Into<SharedString>) -> Div {
    text_div(TypeStyle::Title).child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramp_matches_winui3_metrics() {
        let cases = [
            (TypeStyle::Caption, 12.0, 16.0, FONT_TEXT),
            (TypeStyle::Body, 14.0, 19.0, FONT_TEXT),
            (TypeStyle::BodyStrong, 14.0, 19.0, FONT_TEXT),
            (TypeStyle::Subtitle, 20.0, 27.0, FONT_TEXT),
            (TypeStyle::Title, 28.0, 38.0, FONT_DISPLAY),
        ];
        for (style, size, lh, family) in cases {
            let spec = style.spec();
            assert_eq!(spec.size_px, size);
            assert_eq!(spec.line_height_px, lh);
            assert_eq!(spec.font_family, family);
            assert!(spec.line_height_px > spec.size_px);
        }
    }
}
