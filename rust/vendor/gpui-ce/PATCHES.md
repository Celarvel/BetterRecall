# BetterRecall patches to gpui-ce 0.3.0

This folder is gpui-ce 0.3.0 from crates.io (commit "chore(vendor): gpui-ce 0.3.0 ..."), wired in with `[patch.crates-io]` in `rust/Cargo.toml`. `git diff` against that commit shows every change. Drop the folder and the patch entry once upstream fixes the issue below.

## 1. Wrapped text painted unwrapped (0.4.5)

File: `src/elements/text.rs` (`TextLayoutState`, the measure closure in `TextLayout::layout`, `TextLayout::prepaint`).

Symptom: a card description on the MCP page ran past the card on one line after an expander opened, about half the time.

Cause: the text element keeps only the layout from its last measure call and paints that. Taffy keeps a cache per measured node across frames, so it can answer the final size (wrapped at the box width) from the cache, while a later max-content probe of the same node calls measure again and replaces the stored layout with an unwrapped one. Paint then draws the probe's single line inside the wrapped box.

Fix: when a probe (no definite width) replaces a layout measured at a definite width, that layout is kept in `wrapped`. In prepaint, if the stored layout is a probe wider than the box and `wrapped` was measured at the box's width (within 1 px), the two are swapped and the wrapped one is painted.

## 2. "RefCell already borrowed" crash on re-entrant messages (0.6.1)

Files: `src/app.rs` (`AppCell` borrow counter, `app_borrowed`, `wake_after_app_borrow`), `src/executor.rs` (`DeferWhileAppBorrowed` around `ForegroundExecutor::spawn` and `spawn_with_priority`), `src/window.rs` (`on_display_changed`, `on_close`).

Symptom: the UI aborted with "RefCell already borrowed" (`async_context.rs` `update` / `update_entity`) when a Win32 call made inside an app update pumped messages: `ShellExecuteW` opening a link, or Windhawk mods (Win32 Modernizer, Slick Window Arrangement) sending window messages back synchronously.

Cause: the nested message pump dispatched `WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD` and window callbacks while the outer update still held the `App` borrow. Foreground tasks and the display-changed and close callbacks then called `AsyncApp::update`, which panics when the app is borrowed, inside a no-unwind window procedure.

Fix: `AppCell` counts live borrows per thread. A foreground future polled while the count is above zero registers its waker and returns `Pending`; the outermost borrow's drop wakes it. The display-changed and close callbacks spawn their update as a task when the app is borrowed.

## 3. Wrapped text painted at another width (0.7.0)

File: `src/elements/text.rs` (`TextLayoutState::source`, `TextLayout::layout`, `TextLayout::prepaint`).

Symptom: the Diagnostics card description in Settings ran on one line under the Export logs and Copy diagnostics buttons; the card kept the height of the wrapped text.

Cause: same cache split as patch 1, but the layout left in `layout` came from a definite measure at a wider width (a flex pass before the buttons took their space), not from an unbounded probe, so patch 1 did not apply.

Fix: `layout` stores the text, runs, font size and whether the style wraps. In prepaint, after patch 1, if the stored layout is still wider than the box, is not truncated and was not wrapped at the box's width (within 1 px), and the style wraps, the text is shaped again at the box's width and that layout is painted.

## 4. Wrapped paragraph painted at another width (0.7.1)

File: `src/elements/div/inline.rs` (`InlineParagraph::source`, `InlineParagraph::fit_to_box`, `InlineDivFrameState::prepare_layout`).

Symptom: on Settings > OS Integrity and Security, descriptions ran out of the card on one line in some openings; the card kept the height of the wrapped text.

Cause: same cache split as the two text patches above, in the second text path. A block element with text in it (`body`, `caption`) lays its text out as an inline paragraph, which keeps only the layout of the last measure call. When a page is laid out again after its width settled (end of the pane animation), Taffy measures at the max-content width and then answers the real width from its cache, so the one-line layout stays.

Fix: in `prepare_layout`, a layout that is wider than its box and was not made for the width of the box (within 1 px) is laid out again at that width, if the style wraps or has an ellipsis. The width is the parent-relative one, as in the patches above: the window-relative one can be a pixel too small and would wrap a line that fits. The line limit and the ellipsis are applied again.

Known limit: a kept layout that is not wider than its box stays. If the last measure was at a narrower width, the lines stay that narrow; centred or right-aligned text that fits stays at the left. Laying those out again is not safe with this check, because a box that is as wide as its text can be rounded below the text width.

## 5. Kept page views render again while a dialog is shown (0.5.0)

File: `src/window.rs` (`Window::rerender_retained_views`, called by the shell in br-ui `views/shell.rs`).

Symptom: the dim behind a dialog flashed when only the status bar was drawn again.

Cause: gpui-ce keeps the output of page views between frames. In a frame where only the shell renders, the page with the dialog is skipped, so the shell read "no dialog" for that frame.

Fix: a new method marks every kept view to render again in the frame being drawn, without scheduling another frame. The shell calls it when a modal dialog was shown in the last frame, while the window shows a question of its own, and once when the full-window viewer or player opens.

## 6. Only the image formats BetterRecall uses (0.8.0)

File: `Cargo.toml` (`default` features, `[dependencies.image]`).

Symptom: the UI linked an AVIF encoder and the EXR, TIFF, DDS, HDR, PNM, QOI, TGA, farbfeld, BMP and ICO codecs.

Cause: `image-default-formats` is in gpui-ce's default features, and gpui_ce_components also asks for those defaults, so br-ui cannot turn it off.

Fix: `image-default-formats` is no longer a default feature, and the `image` dependency names GIF, JPEG, PNG and WebP. An image in another format fails to decode with an error.

## 7. A dialog card may leave the area its parents clip to (0.8.0)

File: `src/window.rs` (new `Window::with_window_content_mask`).

Symptom: page dialogs are centred on the window, but the part of a card over the open navigation pane was not drawn and not clickable.

Cause: the page area clips its children, and `with_content_mask` can only make a mask smaller. `gpui::deferred` drops the clip, but it draws above the questions of the window.

Fix: the new function runs a closure with the whole window as content mask. `WindowCentered` in `br-ui/src/fluent/controls.rs` uses it.

## 8. Text follows the hover style when content moves under a still pointer (0.8.0)

File: `src/elements/div.rs` (mouse listeners of `Interactivity`).

Symptom: in high contrast a card that was scrolled under the mouse had the highlight background with the normal text color: white on cyan.

Cause: the background of a hover style comes from the hit test while the frame is painted. The text color is used earlier, when the text is laid out, and there it comes from a stored flag that only a mouse move changes. After a scroll, or when a page opens under the pointer, there is no mouse move.

Fix: while painting, the stored flag is compared with the hit test. If they differ, the flag is set and one more frame is requested. Keyboard and touch input and drags keep the old behavior.

## 9. A page scrolls the focused control into view (0.8.0)

Files: `src/window.rs` (new `Window::take_focused_bounds`), `src/elements/div.rs` (`Interactivity::prepaint`).

Symptom: Tab moved the focus to a control below the visible part of a settings page, and the page did not follow.

Cause: gpui-ce knows which element has the focus, but not where it is, unless a screen reader is active.

Fix: the focused element leaves its bounds in the window when it is laid out. `PageArea` in `br-ui/src/fluent/controls.rs` takes them after its content and moves the page.

## 10. A view that changes late in a frame gets its new size (0.8.0)

Files: `src/taffy.rs` (`outdate_island_parents`), `src/window.rs` (same name), `src/view.rs` (`ViewElement::prepaint`).

Symptom: in AI Ask, a new answer was drawn over its own source buttons and could not be scrolled. Reopening the chat fixed it.

Cause: a view keeps its layout between frames. If it moves, it is rendered again during prepaint, after its parents were laid out. If its content changed as well, the parents kept the old size, and in the next frame the changed mark was already gone, so the old size stayed for good.

Fix: when such a render changed the content, the kept layouts of the parents are cleared and one more frame is requested.
