// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Segoe Fluent Icons codepoints matching `MainWindow.xaml` and `HomePage.xaml(.cs)`.

use gpui::{Div, ParentElement as _, SharedString, Styled, div, px};

use super::typography::FONT_ICON;

// Window chrome & NavigationView
pub const GLOBAL_NAV: &str = "\u{E700}";
pub const CHROME_MINIMIZE: &str = "\u{E921}";
pub const CHROME_MAXIMIZE: &str = "\u{E922}";
pub const CHROME_RESTORE: &str = "\u{E923}";
pub const CHROME_CLOSE: &str = "\u{E8BB}";
pub const ACCEPT: &str = "\u{E8FB}";
pub const DISMISS: &str = "\u{E711}";

// MainWindow NavigationView items
pub const HOME: &str = "\u{E80F}";
pub const HISTORY: &str = "\u{E81C}"; // App icon, Timeline nav item & quick access
pub const CHAT: &str = "\u{E8BD}"; // Ask
pub const VIDEO: &str = "\u{E714}"; // Replays & Instant replay feature
pub const SPEED_HIGH: &str = "\u{EC4A}"; // Benchmark
pub const WARNING: &str = "\u{E7BA}"; // Danger zone
pub const DIAGNOSTIC: &str = "\u{E9D9}"; // Audit log
pub const KEYBOARD: &str = "\u{E765}"; // Shortcuts
pub const SETTINGS: &str = "\u{E713}"; // Settings footer & quick access
pub const HELP: &str = "\u{E897}"; // Help nav item
pub const INFO: &str = "\u{E946}"; // About nav item
pub const FEEDBACK: &str = "\u{ED15}"; // 0.4.6 Settings > Diagnostic & Feedback
pub const BACK: &str = "\u{E72B}"; // 0.4.6 Settings Back (NavigationView back glyph)
pub const OPEN_IN_NEW: &str = "\u{E8A7}"; // 0.4.6 a Settings card that opens a page outside Settings

// HomePage Quick access & Features
pub const SEARCH: &str = "\u{E721}";
pub const MONITOR: &str = "\u{E7F4}"; // capture.enabled
pub const PHOTO: &str = "\u{EB9F}"; // keyframes.enabled
pub const VOLUME: &str = "\u{E767}"; // audio.system
pub const MICROPHONE: &str = "\u{E720}"; // audio.mic
pub const SHIELD: &str = "\u{EA18}"; // privacy.nsfwFilter
pub const HIDE: &str = "\u{ED1A}"; // Settings > Redaction
pub const FILTER: &str = "\u{E71C}"; // Settings > Explicit images
pub const CODE_PROMPT: &str = "\u{E943}"; // ipc.enabled
pub const ROBOT: &str = "\u{E99A}"; // mcp.enabled
pub const CHEVRON_LEFT: &str = "\u{E76B}";
pub const CHEVRON_RIGHT: &str = "\u{E76C}";
pub const CHEVRON_DOWN: &str = "\u{E70D}";
pub const CHEVRON_UP: &str = "\u{E70E}";
pub const CHEVRON_UP_DOWN: &str = "\u{EC8F}"; // NumberBox compact spin indicator (generic.xaml)
pub const CALENDAR: &str = "\u{E787}";
pub const DELETE: &str = "\u{E74D}";
pub const MORE: &str = "\u{E712}";
pub const COPY: &str = "\u{E8C8}";
pub const SAVE_AS: &str = "\u{E792}";
pub const GLOBE: &str = "\u{E774}";
pub const ADD: &str = "\u{E710}";
pub const SEND: &str = "\u{E724}";
pub const STOP: &str = "\u{E71A}";

// SettingsShellPage group icons
pub const COLOR_PALETTE: &str = "\u{E790}"; // appearance
pub const FONT_SIZE: &str = "\u{E8D2}"; // ocr
pub const LIGHTNING: &str = "\u{E945}"; // inference
pub const STOPWATCH: &str = "\u{E916}"; // governance
pub const LOCK: &str = "\u{E72E}"; // security
pub const LINK: &str = "\u{E71B}"; // ipc
pub const STORAGE: &str = "\u{EDA2}"; // storage
pub const DOCUMENT: &str = "\u{E8A5}"; // log
pub const CLOUD: &str = "\u{E753}"; // ai
pub const DOWNLOAD: &str = "\u{E896}"; // models
#[allow(dead_code)]
pub const SYNC: &str = "\u{E777}"; // update

// MediaTransportControls (WinUI 3 MediaPlayerElement)
pub const PLAY: &str = "\u{E768}";
pub const PAUSE: &str = "\u{E769}";
pub const MUTE: &str = "\u{E74F}";
pub const FULL_SCREEN: &str = "\u{E740}";
pub const BACK_TO_WINDOW: &str = "\u{E73F}";
pub const SKIP_BACK: &str = "\u{ED3C}";
pub const SKIP_FORWARD: &str = "\u{ED3D}";

// Check box tick
pub const CHECKMARK_GLYPH: &str = "\u{E73E}";

// WinUI InfoBar icon layers (InfoBar.xaml IconBackground + Icon): the outer circle in the severity colour, the
// status glyph on top in the inverse text colour. Both are 16 px and line up by design.
pub const STATUS_CIRCLE_OUTER: &str = "\u{F136}";
pub const STATUS_CIRCLE_INFO: &str = "\u{F13F}";
pub const STATUS_CIRCLE_CHECKMARK: &str = "\u{F13E}";
pub const STATUS_CIRCLE_EXCLAMATION: &str = "\u{F13C}";
pub const STATUS_CIRCLE_ERROR_X: &str = "\u{F13D}";

/// Render a Segoe Fluent Icons glyph centered inside a square `size x size` box.
pub fn glyph_icon(glyph: &'static str, size_px: f32) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(size_px))
        .h(px(size_px))
        .font_family(SharedString::new_static(FONT_ICON))
        .text_size(px(size_px))
        .line_height(px(size_px))
        .child(glyph)
}
