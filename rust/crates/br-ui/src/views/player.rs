// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `MediaPlayerElement` / `MediaTransportControls` replay player view.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, AppContext as _, ColorExt as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ObjectFit, ParentElement as _, Render, RenderImage, Styled as _, StyledImage as _, Window,
    div, img, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentSlider};
use crate::fluent::icons::{
    BACK_TO_WINDOW, FULL_SCREEN, MUTE, PAUSE, PLAY, SKIP_BACK, SKIP_FORWARD, VIDEO, VOLUME,
    glyph_icon,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::tr;
use crate::mock::format_duration;
use crate::platform;
use crate::platform::video::{MediaPlayer, PlayerSnapshot};
use crate::views::templates::CaptureImageSource;
use crate::views::tip::render_tip;

pub type FullWindowCallback = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub type PlayerCloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;

struct MockPlayback {
    title: String,
    duration_ms: i64,
    position_ms: i64,
    playing: bool,
    last_tick: Instant,
    preview: Option<CaptureImageSource>,
}

const PLAYER_TICK: Duration = Duration::from_millis(16);

pub struct PlayerView {
    player: Option<MediaPlayer>,
    video_path: Option<PathBuf>,
    initial_offset_ms: u64,
    clip_title: Option<String>,
    mock_play: Option<MockPlayback>,
    current_frame: Option<Arc<RenderImage>>,
    snapshot: PlayerSnapshot,
    dragging_slider: bool,
    drag_slider_val: f32,
    volume: f32,
    muted: bool,
    full_window: bool,
    embedded: bool,
    show_stats: bool,
    stats_to_stderr: bool,
    tip_visible: bool,
    shown_frames_window: u32,
    shown_fps: f32,
    fps_window_start: Instant,
    last_stderr_log: Instant,
    on_full_window: Option<FullWindowCallback>,
    on_close_request: Option<PlayerCloseCallback>,
    focus_handle: FocusHandle,
    parked: bool,
    window: AnyWindowHandle,
    ticking: bool,
}

fn player_needs_tick(stats: bool, parked: bool, idle: bool) -> bool {
    !idle || (stats && !parked)
}

fn stands_at_end(s: &PlayerSnapshot) -> bool {
    !s.eof && s.duration_ms > 0 && s.position_ms >= s.duration_ms
}

fn reopen_at(s: &PlayerSnapshot) -> i64 {
    if s.eof { 0 } else { s.position_ms }
}

impl PlayerView {
    pub fn new(
        video_path: Option<PathBuf>,
        offset_ms: u64,
        stats_to_stderr: bool,
        show_tip: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);

        Self {
            player: None,
            video_path,
            initial_offset_ms: offset_ms,
            clip_title: None,
            mock_play: None,
            current_frame: None,
            snapshot: PlayerSnapshot::default(),
            dragging_slider: false,
            drag_slider_val: 0.0,
            volume: 1.0,
            muted: false,
            full_window: false,
            embedded: false,
            show_stats: stats_to_stderr,
            stats_to_stderr,
            tip_visible: show_tip,
            shown_frames_window: 0,
            shown_fps: 0.0,
            fps_window_start: Instant::now(),
            last_stderr_log: Instant::now(),
            on_full_window: None,
            on_close_request: None,
            focus_handle,
            parked: false,
            window: window.window_handle(),
            ticking: false,
        }
    }

    fn needs_tick(&self) -> bool {
        match (&self.player, &self.mock_play) {
            (Some(p), _) => player_needs_tick(self.show_stats || self.stats_to_stderr, self.parked, p.is_idle(&self.snapshot)),
            (None, Some(mock)) => mock.playing,
            (None, None) => false,
        }
    }

    fn start_ticking(&mut self, cx: &mut Context<Self>) {
        if self.ticking || !self.needs_tick() {
            return;
        }
        self.ticking = true;
        self.shown_frames_window = 0;
        self.fps_window_start = Instant::now();
        let window = self.window;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(PLAYER_TICK).await;
                let more = cx.update_window(window, |_, window, cx| {
                    weak.update(cx, |this, cx| {
                        this.tick(window, cx);
                        this.ticking = this.needs_tick();
                        this.ticking
                    })
                    .unwrap_or(false)
                });
                match more {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => {
                        let _ = weak.update(cx, |this, _| this.ticking = false);
                        break;
                    }
                }
            }
        })
        .detach();
    }

    pub fn set_embedded(&mut self, embedded: bool) {
        self.embedded = embedded;
    }

    pub fn set_on_full_window(&mut self, cb: FullWindowCallback) {
        self.on_full_window = Some(cb);
    }

    pub fn set_on_close_request(&mut self, cb: PlayerCloseCallback) {
        self.on_close_request = Some(cb);
    }

    pub fn is_full_window(&self) -> bool {
        self.full_window
    }

    pub fn exit_full_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.full_window {
            self.full_window = false;
            if let Some(ref cb) = self.on_full_window {
                cb(false, window, cx);
            }
            cx.notify();
        }
    }

    pub fn open_replay(
        &mut self,
        path: Option<PathBuf>,
        title: String,
        offset_ms: u64,
        duration_ms: i64,
        preview: Option<CaptureImageSource>,
        cx: &mut Context<Self>,
    ) {
        self.player = None;
        self.mock_play = None;
        self.parked = false;
        if let Some(old) = self.current_frame.take() {
            crate::views::templates::retire_render_image(old);
            crate::views::templates::flush_retired_images_later(cx);
        }
        self.clip_title = Some(title.clone());
        self.initial_offset_ms = offset_ms;
        self.dragging_slider = false;

        if let Some(p) = path
            && p.is_file()
        {
            self.video_path = Some(p.clone());
            let player = MediaPlayer::open(p, offset_ms);
            player.set_volume(self.volume);
            player.set_muted(self.muted);
            self.snapshot = player.snapshot();
            self.player = Some(player);
        } else {
            self.video_path = None;
            let dur = duration_ms.max(1_000);
            let pos = (offset_ms as i64).clamp(0, dur);
            self.snapshot = PlayerSnapshot {
                position_ms: pos,
                duration_ms: dur,
                playing: true,
                eof: false,
                has_audio: true,
                ..Default::default()
            };
            self.mock_play = Some(MockPlayback {
                title,
                duration_ms: dur,
                position_ms: pos,
                playing: true,
                last_tick: Instant::now(),
                preview,
            });
        }
        self.start_ticking(cx);
        cx.notify();
    }

    pub fn stop_and_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref p) = self.player {
            p.pause();
        }
        self.player = None;
        self.mock_play = None;
        if let Some(old) = self.current_frame.take() {
            let _ = window.drop_image(old);
        }
        self.snapshot = PlayerSnapshot::default();
        if self.full_window {
            self.full_window = false;
            if let Some(ref cb) = self.on_full_window {
                cb(false, window, cx);
            }
        }
        cx.notify();
    }

    pub fn on_enter(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.parked)
            && let Some(ref player) = self.player
        {
            player.seek_ms(reopen_at(&self.snapshot));
            self.start_ticking(cx);
            cx.notify();
        }
        if self.player.is_none()
            && self.mock_play.is_none()
            && let Some(path) = self.video_path.clone()
        {
            let player = MediaPlayer::open(path, self.initial_offset_ms);
            player.set_volume(self.volume);
            player.set_muted(self.muted);
            self.snapshot = player.snapshot();
            self.player = Some(player);
            self.start_ticking(cx);
            cx.notify();
        }
    }

    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        if let Some(ref player) = self.player {
            player.pause();
            player.release();
            self.parked = true;
            self.snapshot.playing = false;
            if let Some(old) = self.current_frame.take() {
                crate::views::templates::retire_render_image(old);
                crate::views::templates::flush_retired_images_later(cx);
            }
            self.start_ticking(cx);
            cx.notify();
        } else if let Some(ref mut mock) = self.mock_play {
            mock.playing = false;
            self.snapshot.playing = false;
            cx.notify();
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn seek_to_ms(&mut self, target_ms: i64, cx: &mut Context<Self>) {
        let clamped = crate::platform::video::clamp_offset_ms(target_ms, self.snapshot.duration_ms);
        if let Some(ref player) = self.player {
            player.seek_ms(clamped);
            self.parked = false;
            self.snapshot.position_ms = clamped;
            self.start_ticking(cx);
            cx.notify();
        } else if let Some(ref mut mock) = self.mock_play {
            mock.position_ms = clamped;
            mock.last_tick = Instant::now();
            self.snapshot.position_ms = clamped;
            self.snapshot.eof = false;
            cx.notify();
        }
    }

    fn seek_relative(&mut self, delta_ms: i64, cx: &mut Context<Self>) {
        if self.player.is_none() && self.mock_play.is_none() {
            return;
        }
        let target = self.snapshot.position_ms.saturating_add(delta_ms);
        self.seek_to_ms(target, cx);
    }

    fn set_volume(&mut self, vol: f32, cx: &mut Context<Self>) {
        let v = vol.clamp(0.0, 1.0);
        self.volume = v;
        if v > 0.0 && self.muted {
            self.muted = false;
        }
        if let Some(ref player) = self.player {
            player.set_volume(self.volume);
            player.set_muted(self.muted);
        }
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        if let Some(ref player) = self.player {
            player.set_muted(self.muted);
        }
        cx.notify();
    }

    fn toggle_full_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.full_window = !self.full_window;
        if let Some(ref cb) = self.on_full_window {
            cb(self.full_window, window, cx);
        }
        cx.notify();
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ref mut mock) = self.mock_play {
            let now = Instant::now();
            if mock.playing {
                let dt = now.duration_since(mock.last_tick).as_millis() as i64;
                if dt > 0 {
                    mock.last_tick = now;
                    mock.position_ms = (mock.position_ms + dt).min(mock.duration_ms);
                    if mock.position_ms >= mock.duration_ms {
                        mock.playing = false;
                        self.snapshot.eof = true;
                    }
                    self.snapshot.position_ms = mock.position_ms;
                    self.snapshot.playing = mock.playing;
                    cx.notify();
                }
            } else {
                mock.last_tick = now;
            }
            return;
        }

        let Some(ref player) = self.player else {
            return;
        };

        let snap = player.snapshot();
        let mut changed = snap.position_ms != self.snapshot.position_ms
            || snap.duration_ms != self.snapshot.duration_ms
            || snap.playing != self.snapshot.playing
            || snap.notice != self.snapshot.notice
            || snap.error != self.snapshot.error;
        self.snapshot = snap;

        if !self.parked
            && let Some(frame) = player.take_due_frame()
        {
            if let Some(old) = self.current_frame.replace(frame.image) {
                let _ = window.drop_image(old);
            }
            self.shown_frames_window += 1;
            changed = true;
        }

        let elapsed = self.fps_window_start.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.shown_fps = self.shown_frames_window as f32 / elapsed;
            self.shown_frames_window = 0;
            self.fps_window_start = Instant::now();
            changed |= self.show_stats;
        }

        if self.stats_to_stderr && self.last_stderr_log.elapsed() >= Duration::from_secs(1) {
            self.last_stderr_log = Instant::now();
            let ws_mb = platform::working_set_mb();
            eprintln!(
                "stats fps={:.1} shown={:.1} dropped={} ws_mb={:.1}",
                self.snapshot.decoded_fps, self.shown_fps, self.snapshot.dropped_frames, ws_mb
            );
        }

        if changed {
            cx.notify();
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(ref player) = self.player {
            if self.snapshot.playing {
                player.pause();
            } else {
                if stands_at_end(&self.snapshot) {
                    player.seek_ms(0);
                }
                player.play();
                self.parked = false;
            }
            self.start_ticking(cx);
            cx.notify();
        } else if let Some(ref mut mock) = self.mock_play {
            if mock.playing {
                mock.playing = false;
            } else {
                if mock.position_ms >= mock.duration_ms {
                    mock.position_ms = 0;
                }
                mock.playing = true;
                mock.last_tick = Instant::now();
            }
            self.snapshot.playing = mock.playing;
            self.snapshot.position_ms = mock.position_ms;
            self.snapshot.eof = false;
            self.start_ticking(cx);
            cx.notify();
        }
    }

    fn toggle_stats(&mut self, cx: &mut Context<Self>) {
        self.show_stats = !self.show_stats;
        self.start_ticking(cx);
        cx.notify();
    }
}

impl Render for PlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.snapshot.playing {
            self.tick(window, cx);
            window.request_animation_frame();
        }

        let t = FluentTheme::of(cx);
        let ws_mb = if self.show_stats {
            platform::working_set_mb()
        } else {
            0.0
        };

        let dur = self.snapshot.duration_ms.max(0);
        let pos = self.snapshot.position_ms.clamp(0, dur.max(1));
        let slider_val = if self.dragging_slider {
            self.drag_slider_val
        } else if dur > 0 {
            ((pos as f32 / dur as f32) * 1000.0).clamp(0.0, 1000.0)
        } else {
            0.0
        };
        let shown_pos_ms = if self.dragging_slider && dur > 0 {
            ((self.drag_slider_val / 1000.0) * dur as f32) as i64
        } else {
            pos
        };
        let can_control = self.player.is_some() || self.mock_play.is_some();

        let viewport_content = if let Some(ref err) = self.snapshot.error {
            div()
                .max_w(gpui::relative(0.9))
                .px(px(16.0))
                .py(px(10.0))
                .rounded(px(4.0))
                .bg(t.system_critical_bg)
                .border_1()
                .border_color(t.system_critical)
                .child(body(err.clone()).text_color(t.text_primary))
                .into_any_element()
        } else if let Some(ref frame) = self.current_frame {
            img(frame.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else if let Some(ref mock) = self.mock_play {
            let mut box_el = div()
                .relative()
                .size_full()
                .flex()
                .items_center()
                .justify_center();
            if let Some(ref src) = mock.preview {
                box_el = box_el.child(src.clone().into_img_element(ObjectFit::Contain).size_full());
            } else {
                box_el = box_el.child(
                    v_flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(glyph_icon(VIDEO, 36.0).text_color(gpui::white().opacity(0.75)))
                        .child(
                            body(mock.title.clone()).text_color(gpui::white().opacity(0.85)),
                        ),
                );
            }
            box_el
                .child(
                    div()
                        .absolute()
                        .top(px(10.0))
                        .right(px(10.0))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .bg(gpui::black().opacity(0.65))
                        .child(
                            caption(format!(
                                "Mock preview · {}",
                                format_duration(shown_pos_ms as i32)
                            ))
                            .text_color(gpui::white().opacity(0.9)),
                        ),
                )
                .into_any_element()
        } else if self.video_path.is_none() {
            v_flex()
                .items_center()
                .gap(px(8.0))
                .child(glyph_icon(VIDEO, 32.0).text_color(gpui::white().opacity(0.55)))
                .child(
                    body("Pass --video <path> [--offset-ms <n>] [--stats] to play a replay.")
                        .text_color(gpui::white().opacity(0.75)),
                )
                .into_any_element()
        } else {
            body(tr("Opening video stream..."))
                .text_color(gpui::white().opacity(0.75))
                .into_any_element()
        };

        let effective_vol = if self.muted { 0.0 } else { self.volume };
        let vol_glyph = if self.muted || self.volume <= 0.001 {
            MUTE
        } else {
            VOLUME
        };
        let full_glyph = if self.full_window {
            BACK_TO_WINDOW
        } else {
            FULL_SCREEN
        };

        let transport_bar = v_flex()
            .w_full()
            .px(px(12.0))
            .pt(px(8.0))
            .pb(px(6.0))
            .gap(px(4.0))
            .bg(t.solid_bg_tertiary)
            .border_t_1()
            .border_color(t.card_stroke_default)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.0))
                    .items_center()
                    .child(
                        caption(format_duration(shown_pos_ms as i32))
                            .text_color(t.text_primary)
                            .min_w(px(38.0))
                            .whitespace_nowrap(),
                    )
                    .child(
                        div().flex_1().min_w_0().child({
                            let weak_chg = cx.entity().downgrade();
                            let weak_rel = cx.entity().downgrade();
                            FluentSlider::new("player-seek-slider", 0.0, 1000.0, slider_val)
                                .disabled(!can_control || dur <= 0)
                                .height(24.0)
                                .on_change(move |v, _, cx| {
                                    let _ = weak_chg.update(cx, |this, cx| {
                                        this.dragging_slider = true;
                                        this.drag_slider_val = v;
                                        cx.notify();
                                    });
                                })
                                .on_release(move |v, _, cx| {
                                    let _ = weak_rel.update(cx, |this, cx| {
                                        this.dragging_slider = false;
                                        let dur = this.snapshot.duration_ms;
                                        if dur > 0 {
                                            let target = ((v / 1000.0) * dur as f32) as i64;
                                            this.seek_to_ms(target, cx);
                                        }
                                    });
                                })
                        }),
                    )
                    .child(
                        caption(format_duration(dur as i32))
                            .text_color(t.text_secondary)
                            .min_w(px(38.0))
                            .text_right()
                            .whitespace_nowrap(),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .gap(px(4.0))
                            .items_center()
                            .child(
                                FluentButton::new("player-skip-back")
                .accessible_name(tr("Back 10 seconds"))
                                    .subtle()
                                    .size(px(36.0), px(36.0))
                                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                    .disabled(!can_control)
                                    .content(glyph_icon(SKIP_BACK, 16.0).text_color(
                                        if can_control {
                                            t.text_primary
                                        } else {
                                            t.text_disabled
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.seek_relative(-10_000, cx);
                                    })),
                            )
                            .child(
                                FluentButton::new("player-play-pause")
                .accessible_name(tr("Play or pause"))
                                    .subtle()
                                    .size(px(40.0), px(36.0))
                                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                    .disabled(!can_control)
                                    .content(
                                        glyph_icon(
                                            if self.snapshot.playing { PAUSE } else { PLAY },
                                            16.0,
                                        )
                                        .text_color(if can_control {
                                            t.text_primary
                                        } else {
                                            t.text_disabled
                                        }),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_play(cx);
                                    })),
                            )
                            .child(
                                FluentButton::new("player-skip-forward")
                .accessible_name(tr("Forward 30 seconds"))
                                    .subtle()
                                    .size(px(36.0), px(36.0))
                                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                    .disabled(!can_control)
                                    .content(glyph_icon(SKIP_FORWARD, 16.0).text_color(
                                        if can_control {
                                            t.text_primary
                                        } else {
                                            t.text_disabled
                                        },
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.seek_relative(30_000, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when_some(self.snapshot.notice.clone(), |d, notice| {
                                d.child(
                                    caption(notice)
                                        .text_color(t.text_secondary)
                                        .whitespace_nowrap(),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap(px(4.0))
                            .items_center()
                            .child(
                                FluentButton::new("player-mute-btn")
                .accessible_name(tr("Mute"))
                                    .subtle()
                                    .size(px(36.0), px(36.0))
                                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                    .content(glyph_icon(vol_glyph, 16.0).text_color(t.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_mute(cx);
                                    })),
                            )
                            .child(div().w(px(84.0)).child({
                                let weak_vol = cx.entity().downgrade();
                                FluentSlider::new("player-vol-slider", 0.0, 1.0, effective_vol)
                                    .height(24.0)
                                    .on_change(move |v, _, cx| {
                                        let _ = weak_vol.update(cx, |this, cx| {
                                            this.set_volume(v, cx);
                                        });
                                    })
                            }))
                            .when(!self.embedded, |d| {
                                d.child(
                                    FluentButton::new("player-stats-toggle")
                                        .subtle()
                                        .label(if self.show_stats {
                                            tr("Hide stats")
                                        } else {
                                            tr("Stats")
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_stats(cx))),
                                )
                            })
                            .child(
                                FluentButton::new("player-full-window")
                .accessible_name(tr("Full window"))
                                    .subtle()
                                    .size(px(36.0), px(36.0))
                                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                    .content(glyph_icon(full_glyph, 15.0).text_color(t.text_primary))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_full_window(window, cx);
                                    })),
                            ),
                    ),
            );

        let frame_padding = if self.embedded || self.full_window {
            px(0.0)
        } else {
            px(16.0)
        };

        v_flex()
            .id("player-root")
            .size_full()
            .p(frame_padding)
            .gap(if self.embedded || self.full_window {
                px(0.0)
            } else {
                px(12.0)
            })
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "space" | "m" | "M" | "f" | "F" | "f2" if ev.is_held => cx.stop_propagation(),
                    "escape" => {
                        if this.full_window {
                            this.exit_full_window(window, cx);
                            cx.stop_propagation();
                        } else if this.tip_visible {
                            this.tip_visible = false;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                            cx.stop_propagation();
                        } else if this.embedded
                            && let Some(ref cb) = this.on_close_request
                        {
                            cb(window, cx);
                            cx.stop_propagation();
                        }
                    }
                    "space" => {
                        this.toggle_play(cx);
                        cx.stop_propagation();
                    }
                    "left" => {
                        this.seek_relative(-5_000, cx);
                        cx.stop_propagation();
                    }
                    "right" => {
                        this.seek_relative(5_000, cx);
                        cx.stop_propagation();
                    }
                    "m" | "M" => {
                        this.toggle_mute(cx);
                        cx.stop_propagation();
                    }
                    "f" | "F" => {
                        this.toggle_full_window(window, cx);
                        cx.stop_propagation();
                    }
                    "f2" => {
                        this.toggle_stats(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .children((self.tip_visible && !self.embedded && !self.full_window).then(|| {
                render_tip(
                    "player-tip-dismiss",
                    "Replay player",
                    "Replays play here, from the moment you picked.",
                    cx.listener(|this, _, window, cx| {
                        this.tip_visible = false;
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }),
                    cx,
                )
            }))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(if self.full_window { px(0.0) } else { px(8.0) })
                    .border_1()
                    .border_color(if self.full_window {
                        t.subtle_fill_transparent
                    } else {
                        t.card_stroke_default
                    })
                    .overflow_hidden()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .bg(gpui::black())
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, _, cx| {
                                if this.player.is_some() || this.mock_play.is_some() {
                                    this.toggle_play(cx);
                                }
                            }))
                            .child(viewport_content)
                            .children(self.show_stats.then(|| {
                                v_flex()
                                    .absolute()
                                    .top(px(12.0))
                                    .left(px(12.0))
                                    .p(px(8.0))
                                    .gap(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(gpui::black().opacity(0.72))
                                    .child(
                                        caption(format!(
                                            "decoded fps: {:.1}",
                                            self.snapshot.decoded_fps
                                        ))
                                        .text_color(gpui::white()),
                                    )
                                    .child(
                                        caption(format!("shown fps:   {:.1}", self.shown_fps))
                                            .text_color(gpui::white()),
                                    )
                                    .child(
                                        caption(format!(
                                            "dropped:     {}",
                                            self.snapshot.dropped_frames
                                        ))
                                        .text_color(gpui::white()),
                                    )
                                    .child(
                                        caption(format!("queue len:   {}", self.snapshot.queue_len))
                                            .text_color(gpui::white()),
                                    )
                                    .child(
                                        caption(format!("working set: {:.1} MB", ws_mb))
                                            .text_color(gpui::white()),
                                    )
                            })),
                    )
                    .child(transport_bar),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_left_at_its_end_starts_over_with_one_press_s21_g11() {
        let _why = br_testwhy::why!("s21 G11 review: a replay left at its end came back paused at the end, so the first Play only reached the end again; reopen_at goes to the start");
        let mut s = PlayerSnapshot { position_ms: 4_200, duration_ms: 9_000, ..Default::default() };
        assert_eq!(4_200, reopen_at(&s));
        s.position_ms = 9_000;
        s.eof = true;
        assert_eq!(0, reopen_at(&s));
    }

    #[test]
    fn statistics_do_not_keep_the_timer_of_a_left_clip_s22_u4() {
        let _why = br_testwhy::why!("s22 U4: with the statistics shown the 16 ms timer ran on after the page was left or the window went to the tray; a parked clip ticks only until it is idle");
        assert!(player_needs_tick(true, false, true));
        assert!(player_needs_tick(true, true, false));
        assert!(!player_needs_tick(true, true, true));
        assert!(!player_needs_tick(false, false, true));
    }

    #[test]
    fn play_at_the_very_end_starts_over() {
        let _why = br_testwhy::why!("B15: a clip left at its last position came back paused there; Play ran into the end at once and seemed to do nothing");
        let mut s = PlayerSnapshot { position_ms: 9_000, duration_ms: 9_000, ..Default::default() };
        assert!(stands_at_end(&s));
        s.position_ms = 8_900;
        assert!(!stands_at_end(&s));
        s = PlayerSnapshot { position_ms: 0, duration_ms: 0, ..Default::default() };
        assert!(!stands_at_end(&s));
    }
}
