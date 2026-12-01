// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! V8 / V33: one content column for every page, main pages and Settings pages alike.
//!
//! The column fills the page area: 24 px at the sides, 8 px above the title row, 24 px below,
//! and no maximum width. Pages sit right of panes of different widths (the nav pane, the folded
//! rail, the Settings sub-nav), so only a column that fills its area ends at the same right edge
//! on every page, as in the Windows 11 Settings app. Before, each page capped its own width
//! (689 px Appearance, 833 px Benchmark, 900 px MCP / About / Help, 920 px Models / Update,
//! 1000 px OS Integrity), so right edges differed page to page.

use gpui::{Div, Styled as _, px};
use gpui_component::v_flex;

/// Space left and right of the page content.
pub const PAGE_PAD_X: f32 = 24.0;
/// Space above the page title row.
pub const PAGE_PAD_TOP: f32 = 8.0;
/// Space below the last row.
pub const PAGE_PAD_BOTTOM: f32 = 24.0;

/// The page content column. Callers add their own row gap.
pub fn page_column() -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .pt(px(PAGE_PAD_TOP))
        .px(px(PAGE_PAD_X))
        .pb(px(PAGE_PAD_BOTTOM))
}

/// Width left for a full-width row (an InfoBar) in a page area `area_w` wide.
pub fn row_width(area_w: f32) -> f32 {
    (area_w - 2.0 * PAGE_PAD_X).max(240.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_fill_the_area_less_the_side_padding() {
        assert_eq!(row_width(1000.0), 952.0);
        assert_eq!(row_width(100.0), 240.0);
    }
}
