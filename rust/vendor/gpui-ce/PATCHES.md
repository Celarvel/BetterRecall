# BetterRecall patches to gpui-ce 0.3.0

This folder is gpui-ce 0.3.0 from crates.io (commit "chore(vendor): gpui-ce 0.3.0 ..."), wired in with `[patch.crates-io]` in `rust/Cargo.toml`. `git diff` against that commit shows every change. Drop the folder and the patch entry once upstream fixes the issue below.

## 1. Wrapped text painted unwrapped (0.4.5)

File: `src/elements/text.rs` (`TextLayoutState`, the measure closure in `TextLayout::layout`, `TextLayout::prepaint`).

Symptom: a card description on the MCP page ran past the card on one line after an expander opened, about half the time.

Cause: the text element keeps only the layout from its last measure call and paints that. Taffy keeps a cache per measured node across frames, so it can answer the final size (wrapped at the box width) from the cache, while a later max-content probe of the same node calls measure again and replaces the stored layout with an unwrapped one. Paint then draws the probe's single line inside the wrapped box.

Fix: when a probe (no definite width) replaces a layout measured at a definite width, that layout is kept in `wrapped`. In prepaint, if the stored layout is a probe wider than the box and `wrapped` was measured at the box's width (within 1 px), the two are swapped and the wrapped one is painted.
