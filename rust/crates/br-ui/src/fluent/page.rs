// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! V8 / V33: one content column for every page, main pages and Settings pages alike.

use gpui::{Div, Styled as _, px};
use gpui_component::v_flex;

pub const PAGE_PAD_X: f32 = 24.0;
pub const PAGE_PAD_TOP: f32 = 8.0;
pub const PAGE_PAD_BOTTOM: f32 = 24.0;

pub fn page_column() -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .pt(px(PAGE_PAD_TOP))
        .px(px(PAGE_PAD_X))
        .pb(px(PAGE_PAD_BOTTOM))
}

pub fn row_width(area_w: f32) -> f32 {
    (area_w - 2.0 * PAGE_PAD_X).max(240.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_fill_the_area_less_the_side_padding() {
        let _why = br_testwhy::why!("V8/V33 (0d7ac6e): page content column widths varied across views; shared row_width must fill available width minus padding with a 240 px floor");
        assert_eq!(row_width(1000.0), 952.0);
        assert_eq!(row_width(100.0), 240.0);
    }
}
