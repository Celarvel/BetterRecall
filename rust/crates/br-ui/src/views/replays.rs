// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `ReplaysPage` port (`src/BetterRecall.UI/Views/ReplaysPage.xaml(.cs)`):
//! Instant replays toolbar ("Save replay now", "Refresh"), permanent unencrypted-export
//! warning InfoBar, closable result/replay-match InfoBar, 57px replay rows with icon,
//! formatted date/duration/size/encryption details, Play & Delete buttons, right-click
//! context menu, Export & Delete `ContentDialog`s, and the in-app WinUI `MediaPlayerElement`
//! replay dialog (`PlayInAppAsync`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Point, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressRing, InfoBarSeverity, MenuFlyoutEntry,
    flyout_shadows, menu_action, render_content_dialog, render_menu_flyout,
};
use crate::fluent::icons::{DELETE, PLAY, VIDEO, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf};
use crate::mock::{
    AgentApi, AgentError, AgentErrorKind, ReplayClip, format_bytes, format_duration,
    format_full_date_time_f, friendly_error_text, parse_replay_link,
};
use crate::views::player::PlayerView;
use crate::views::templates::{CaptureImageSource, demo_image_path_for_index};

#[derive(Debug, Clone)]
struct ReplayBanner {
    severity: InfoBarSeverity,
    title: String,
    message: String,
    action: Option<ReplayBannerAction>,
}

#[derive(Debug, Clone)]
enum ReplayBannerAction {
    PlayAt {
        clip: ReplayClip,
        offset_ms: i32,
        label: String,
    },
    OpenExported {
        clip: ReplayClip,
        path: String,
    },
    /// Live: "Cancel" while the clip is written (WinUI `Replays_Exporting` bar's stop button).
    CancelExport,
}

#[derive(Debug, Clone)]
struct ReplayMenuState {
    clip: ReplayClip,
    anchor: Point<gpui::Pixels>,
}

#[derive(Debug, Clone)]
enum ReplayDialog {
    /// `offset_ms`: `Some` from a replay match (plays in-app from there), `None` from Play.
    ExportWarn {
        clip: ReplayClip,
        offset_ms: Option<i32>,
    },
    DeleteConfirm {
        clip: ReplayClip,
    },
    InAppPlayer {
        title: String,
        exported_path: String,
    },
}

pub struct ReplaysView {
    agent: Arc<dyn AgentApi>,
    assets_dir: Option<PathBuf>,
    fallback_video: Option<PathBuf>,
    replays: Vec<ReplayClip>,
    locked: bool,
    busy: bool,
    banner: Option<ReplayBanner>,
    pending_link: Option<(String, i32)>,
    row_menu: Option<ReplayMenuState>,
    dialog: Option<ReplayDialog>,
    in_app_player: Entity<PlayerView>,
    /// Live export in flight: its sequence number and Cancel source (WinUI `_exportCts`).
    export_cancel: Option<(u64, br_core::CancelSource)>,
    export_seq: u64,
    focus_handle: FocusHandle,
}

impl ReplaysView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        assets_dir: Option<PathBuf>,
        fallback_video: Option<PathBuf>,
        initial_link: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak_self = cx.entity().downgrade();
        let in_app_player = cx.new(|cx| {
            let mut p = PlayerView::new(None, 0, false, false, window, cx);
            p.set_embedded(true);
            let weak_for_close = weak_self.clone();
            p.set_on_close_request(Rc::new(move |window, cx| {
                let _ = weak_for_close.update(cx, |this, cx| {
                    this.close_in_app_player(window, cx);
                });
            }));
            p
        });

        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            assets_dir,
            fallback_video,
            replays: Vec::new(),
            locked: false,
            busy: false,
            banner: None,
            pending_link: initial_link.as_deref().and_then(parse_replay_link),
            row_menu: None,
            dialog: None,
            in_app_player,
            export_cancel: None,
            export_seq: 0,
            focus_handle,
        };
        view.load(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn set_link(&mut self, link: Option<String>, cx: &mut Context<Self>) {
        self.pending_link = link.as_deref().and_then(parse_replay_link);
        self.load(cx);
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
        cx.notify();
    }

    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.in_app_player.update(cx, |p, cx| p.on_leave(cx));
        self.cancel_export();
    }

    /// B3: Lock or Panic closes the in-app player (WinUI C2: `SensitiveDialogs` hidden, then
    /// `mp.Pause()`), stops a running export and drops the clip list, so no clip keeps playing
    /// (audio included) behind the unlock panel and no dialog comes back after the unlock.
    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_app_player
            .update(cx, |p, cx| p.stop_and_clear(window, cx));
        self.cancel_export();
        self.dialog = None;
        self.row_menu = None;
        self.banner = None;
        self.busy = false;
        self.locked = true;
        self.replays = Vec::new();
        cx.notify();
    }

    /// WinUI `CancelExport`: page unloaded or BetterRecall locked stops a running export.
    fn cancel_export(&mut self) {
        if let Some((_, source)) = &self.export_cancel {
            source.cancel();
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.row_menu = None;
        let st = self.agent.status();
        if st.locked {
            self.busy = false;
            self.locked = true;
            self.replays.clear();
            return;
        }
        self.locked = false;
        self.busy = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.replays() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(list) => {
                        this.replays = list;
                        this.apply_pending_link();
                    }
                    Err(err) => {
                        if err.kind == AgentErrorKind::Locked {
                            this.locked = true;
                        } else {
                            this.banner = Some(ReplayBanner {
                                severity: InfoBarSeverity::Error,
                                title: String::new(),
                                message: err.message,
                                action: None,
                            });
                        }
                        this.replays.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_pending_link(&mut self) {
        let Some((id, offset_ms)) = self.pending_link.take() else {
            return;
        };
        let Some(clip) = self.replays.iter().find(|r| r.id == id).cloned() else {
            self.banner = Some(ReplayBanner {
                severity: InfoBarSeverity::Warning,
                title: String::new(),
                message: tr("That replay no longer exists.").to_string(),
                action: None,
            });
            return;
        };
        let when = format_full_date_time_f(clip.ts);
        let at = format_duration(offset_ms);
        self.banner = Some(ReplayBanner {
            severity: InfoBarSeverity::Informational,
            title: tr("Replay match").to_string(),
            message: trf("Replay of {0}, at {1}.", &[&when, &at]),
            action: Some(ReplayBannerAction::PlayAt {
                clip,
                offset_ms,
                label: trf("Play from {0}", &[&at]),
            }),
        });
    }

    fn save_now(&mut self, cx: &mut Context<Self>) {
        self.row_menu = None;
        self.busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.save_replay() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(clip) => {
                        this.banner = Some(ReplayBanner {
                            severity: InfoBarSeverity::Success,
                            title: String::new(),
                            message: trf("Saved the last {0}.", &[&format_duration(clip.duration_ms)]),
                            action: None,
                        });
                        this.load(cx);
                    }
                    Err(err) => {
                        this.banner = Some(ReplayBanner {
                            severity: InfoBarSeverity::Error,
                            title: String::new(),
                            message: err.message,
                            action: None,
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_play_flow(&mut self, clip: ReplayClip, offset_ms: Option<i32>, cx: &mut Context<Self>) {
        self.row_menu = None;
        self.dialog = Some(ReplayDialog::ExportWarn { clip, offset_ms });
        cx.notify();
    }

    fn confirm_export_and_play(
        &mut self,
        clip: ReplayClip,
        offset_ms: Option<i32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggested_name = format!(
            "BetterRecall-{}.mp4",
            clip.ts.with_timezone(&chrono::Local).format("%Y%m%d-%H%M%S")
        );
        if self.agent.is_live() {
            self.dialog = None;
            cx.notify();
            self.start_live_export(clip, offset_ms, suggested_name, window, cx);
            return;
        }
        let offset_ms = offset_ms.unwrap_or(0);
        let export_path = std::env::var_os("USERPROFILE")
            .map(|p| PathBuf::from(p).join("Videos").join(&suggested_name))
            .unwrap_or_else(|| std::env::temp_dir().join(&suggested_name));
        let export_str = export_path.display().to_string();

        self.dialog = None;
        self.busy = true;
        cx.notify();

        let agent = self.agent.clone();
        let id = clip.id.clone();
        let out = export_str.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.replay_export(&id, &out) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Err(err) = res {
                    this.banner = Some(ReplayBanner {
                        severity: InfoBarSeverity::Error,
                        title: String::new(),
                        message: err.message,
                        action: None,
                    });
                    cx.notify();
                    return;
                }
                this.banner = Some(ReplayBanner {
                    severity: InfoBarSeverity::Success,
                    title: tr("Exported").to_string(),
                    message: trf("Saved to {0}. This copy is not encrypted.", &[&export_str]),
                    action: Some(ReplayBannerAction::OpenExported {
                        clip: clip.clone(),
                        path: export_str.clone(),
                    }),
                });
                this.open_in_app_player(clip, offset_ms, export_str, window, cx);
            });
        })
        .detach();
    }

    /// WinUI `PlayAsync` after the warning: save picker (Videos, suggested name); cancel = nothing.
    fn start_live_export(
        &mut self,
        clip: ReplayClip,
        offset_ms: Option<i32>,
        suggested_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent.status().locked {
            return;
        }
        let start_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join("Videos"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&start_dir, Some(&suggested_name));
        cx.spawn_in(window, async move |weak, cx| {
            let mut path = match picked.await {
                Ok(Ok(Some(p))) => p,
                // Cancelled, or the dialog failed: nothing is written (WinUI `picked is null`).
                _ => return,
            };
            // FileSavePicker's single ".mp4" choice always adds the extension.
            if path.extension().is_none() {
                path.set_extension("mp4");
            }
            let _ = weak.update_in(cx, |this, window, cx| {
                this.run_live_export(clip, offset_ms, path, window, cx);
            });
        })
        .detach();
    }

    /// Export on its own connection with Cancel in the result bar (`Replays_Exporting`).
    fn run_live_export(
        &mut self,
        clip: ReplayClip,
        offset_ms: Option<i32>,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent.status().locked {
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.export_seq += 1;
        let seq = self.export_seq;
        // Sweep 8 S8-3 (recheck): a new export stops the one before it; its cancel source was
        // replaced unseen, so Lock or leaving the page no longer stopped it.
        if let Some((_, old)) = self.export_cancel.replace((seq, source)) {
            old.cancel();
        }
        self.banner = Some(ReplayBanner {
            severity: InfoBarSeverity::Informational,
            title: String::new(),
            message: tr("Saving the clip…").to_string(),
            action: Some(ReplayBannerAction::CancelExport),
        });
        cx.notify();

        let agent = self.agent.clone();
        let id = clip.id.clone();
        let path_str = path.display().to_string();
        let out = path_str.clone();
        let ct_bg = ct.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.replay_export_ct(&id, &out, &ct_bg) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.finish_live_export(
                    seq,
                    res,
                    ct.is_cancelled(),
                    clip,
                    offset_ms,
                    path_str,
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_live_export(
        &mut self,
        seq: u64,
        res: Result<(), AgentError>,
        cancelled: bool,
        clip: ReplayClip,
        offset_ms: Option<i32>,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.export_cancel.as_ref().is_some_and(|(s, _)| *s == seq) {
            self.export_cancel = None;
        }
        if cancelled {
            self.banner = Some(ReplayBanner {
                severity: InfoBarSeverity::Informational,
                title: String::new(),
                message: tr("Saving cancelled. No file was kept.").to_string(),
                action: None,
            });
            cx.notify();
            return;
        }
        if let Err(err) = res {
            self.banner = Some(ReplayBanner {
                severity: InfoBarSeverity::Error,
                title: String::new(),
                message: friendly_error_text(err.kind, Some(&err.message)),
                action: None,
            });
            cx.notify();
            return;
        }
        if self.agent.status().locked {
            // Locked meanwhile: nothing is opened, and the "Saving the clip" bar is stale.
            self.banner = None;
            cx.notify();
            return;
        }
        let exists = Path::new(&path).is_file();
        self.banner = Some(ReplayBanner {
            severity: InfoBarSeverity::Success,
            title: tr("Exported").to_string(),
            message: trf("Saved to {0}. This copy is not encrypted.", &[&path]),
            action: exists.then(|| ReplayBannerAction::OpenExported {
                clip: clip.clone(),
                path: path.clone(),
            }),
        });
        if exists {
            match offset_ms {
                // The default player cannot be told where to start: play in-app from that second.
                Some(at) => self.open_in_app_player(clip, at, path, window, cx),
                None => cx.open_with_system(Path::new(&path)),
            }
        }
        cx.notify();
    }

    fn open_in_app_player(
        &mut self,
        clip: ReplayClip,
        offset_ms: i32,
        exported_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let when = format_full_date_time_f(clip.ts);
        let title_str = if offset_ms > 0 {
            trf("Replay of {0} from {1}", &[&when, &format_duration(offset_ms)])
        } else {
            trf("Replay of {0}", &[&when])
        };

        // Prefer real MP4 path if exported file or --video exists; otherwise show mock demo preview.
        let candidate_path = {
            let p = PathBuf::from(&exported_path);
            if p.is_file() {
                Some(p)
            } else {
                self.fallback_video.clone().filter(|v| v.is_file())
            }
        };
        let preview = self.assets_dir.as_deref().and_then(|dir| {
            let idx = self
                .replays
                .iter()
                .position(|r| r.id == clip.id)
                .unwrap_or(0);
            demo_image_path_for_index(dir, idx).map(CaptureImageSource::File)
        });

        let dur_ms = i64::from(clip.duration_ms);
        let start_ms = offset_ms.max(0) as u64;
        self.in_app_player.update(cx, |p, cx| {
            p.open_replay(candidate_path, title_str.clone(), start_ms, dur_ms, preview, cx);
        });
        let player_focus = self.in_app_player.read(cx).focus_handle();
        window.focus(&player_focus, cx);

        self.dialog = Some(ReplayDialog::InAppPlayer {
            title: title_str,
            exported_path,
        });
        cx.notify();
    }

    fn close_in_app_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_app_player
            .update(cx, |p, cx| p.stop_and_clear(window, cx));
        self.dialog = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn start_delete_flow(&mut self, clip: ReplayClip, cx: &mut Context<Self>) {
        self.row_menu = None;
        self.dialog = Some(ReplayDialog::DeleteConfirm { clip });
        cx.notify();
    }

    fn confirm_delete(&mut self, id: &str, cx: &mut Context<Self>) {
        self.dialog = None;
        let id = id.to_string();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.delete_replay(&id) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Err(err) = res {
                    this.banner = Some(ReplayBanner {
                        severity: InfoBarSeverity::Error,
                        title: String::new(),
                        message: err.message,
                        action: None,
                    });
                }
                this.load(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_row_menu(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.row_menu.as_ref()?;
        let clip_play = menu.clip.clone();
        let clip_del = menu.clip.clone();
        let entries = vec![
            MenuFlyoutEntry::Item {
                id: "replay-menu-play",
                label: tr("Play").into(),
                glyph: PLAY,
                accelerator: None,
                on_click: menu_action(cx, move |this, cx| {
                    this.start_play_flow(clip_play.clone(), None, cx);
                }),
            },
            MenuFlyoutEntry::Separator,
            MenuFlyoutEntry::DangerItem {
                id: "replay-menu-delete",
                label: tr("Delete").into(),
                glyph: DELETE,
                accelerator: Some("Del"),
                on_click: menu_action(cx, move |this, cx| {
                    this.start_delete_flow(clip_del.clone(), cx);
                }),
            },
        ];

        let flyout = render_menu_flyout(entries, None, false, false, t);
        let left_x = f32::from(menu.anchor.x).max(8.0);
        let top_y = f32::from(menu.anchor.y).max(8.0);
        Some(
            div()
                .id("replay-menu-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.row_menu = None;
                        cx.notify();
                    }),
                )
                .child(div().absolute().left(px(left_x)).top(px(top_y)).child(flyout))
                .into_any_element(),
        )
    }

    fn render_dialog(
        &self,
        window: &Window,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            ReplayDialog::ExportWarn { clip, offset_ms } => {
                let clip = clip.clone();
                let offset = *offset_ms;
                Some(render_content_dialog(
                    "replay-export-warn",
                    tr("Export an unencrypted copy?"),
                    body(
                        tr("To play this replay, BetterRecall writes a decrypted MP4 to the place you choose next. That copy is not encrypted and stays until you delete it."),
                    )
                    .text_color(t.text_primary)
                    .into_any_element(),
                    tr("Choose where to save"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.confirm_export_and_play(clip.clone(), offset, window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            ReplayDialog::DeleteConfirm { clip } => {
                let id = clip.id.clone();
                let when = format_full_date_time_f(clip.ts);
                Some(render_content_dialog(
                    "replay-delete-dlg",
                    tr("Delete replay?"),
                    body(trf(
                        "The replay from {0} will be deleted. This cannot be undone.",
                        &[&when],
                    ))
                    .text_color(t.text_primary)
                    .into_any_element(),
                    tr("Delete"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_delete(&id, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            ReplayDialog::InAppPlayer {
                title: dlg_title,
                exported_path,
            } => {
                let full_win = self.in_app_player.read(cx).is_full_window();
                if full_win {
                    return Some(
                        div()
                            .id("replay-inapp-full")
                            .absolute()
                            .inset_0()
                            .bg(gpui::black())
                            .child(self.in_app_player.clone())
                            .into_any_element(),
                    );
                }

                let vp = window.viewport_size();
                let (player_w, player_h) =
                    inapp_player_size(f32::from(vp.width), f32::from(vp.height));
                let path_for_open = exported_path.clone();

                crate::fluent::controls::note_modal();
                Some(
                    div()
                        .id("replay-inapp-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(t.smoke_fill_default)
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            v_flex()
                                .w(px(player_w + 48.0))
                                .max_w(px(1200.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(t.surface_stroke_default)
                                .overflow_hidden()
                                .shadow(flyout_shadows(t))
                                .child(
                                    v_flex()
                                        .w_full()
                                        .bg(t.solid_bg_tertiary)
                                        .p(px(24.0))
                                        .gap(px(12.0))
                                        .child(
                                            subtitle(dlg_title.clone()).text_color(t.text_primary),
                                        )
                                        .child(
                                            div()
                                                .w(px(player_w))
                                                .h(px(player_h + 76.0))
                                                .child(self.in_app_player.clone()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .bg(t.solid_bg_base)
                                        .border_t_1()
                                        .border_color(t.card_stroke_default)
                                        .px(px(24.0))
                                        .py(px(16.0))
                                        .gap(px(8.0))
                                        .justify_end()
                                        .child(
                                            FluentButton::new("replay-player-open-ext")
                                                .accent()
                                                .label(tr("Open in default player"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        if this.agent.is_live() {
                                                            this.close_in_app_player(window, cx);
                                                            if !this.agent.status().locked {
                                                                cx.open_with_system(Path::new(
                                                                    &path_for_open,
                                                                ));
                                                            }
                                                            return;
                                                        }
                                                        this.banner = Some(ReplayBanner {
                                                            severity: InfoBarSeverity::Informational,
                                                            title: "Open in default player"
                                                                .to_string(),
                                                            message: format!(
                                                                "Mock mode: would open {path_for_open}."
                                                            ),
                                                            action: None,
                                                        });
                                                        this.close_in_app_player(window, cx);
                                                    },
                                                )),
                                        )
                                        .child(
                                            FluentButton::new("replay-player-close")
                                                .label(tr("Close"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.close_in_app_player(window, cx);
                                                })),
                                        ),
                                ),
                        )
                        .into_any_element(),
                )
            }
        }
    }
}

/// Video size of the in-app player dialog. Width-based (480-960, 16:9) as before, but the
/// dialog (video + 76 px controls + about 230 px title, padding and footer) also has to fit the
/// window's height above the status bar, or its buttons drew over Pause/Lock/Search (sweep 13
/// GIF run). Below 150 px of video it stops shrinking. Pure.
pub fn inapp_player_size(vp_w: f32, vp_h: f32) -> (f32, f32) {
    let w = (vp_w - 160.0).clamp(480.0, 960.0);
    let h = (w * 9.0 / 16.0).clamp(270.0, 520.0);
    let max_h = (vp_h - 390.0).max(150.0);
    if h <= max_h {
        (w, h)
    } else {
        (max_h * 16.0 / 9.0, max_h)
    }
}

impl Render for ReplaysView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        // WinUI `OnLockedChanged`: locking stops a running export.
        if self.export_cancel.is_some() && self.agent.status().locked {
            self.cancel_export();
        }

        if self.locked {
            return v_flex()
                .id("replays-locked")
                .size_full()
                .pt(px(8.0))
                .px(px(24.0))
                .pb(px(24.0))
                .track_focus(&self.focus_handle)
                .child(
                    title(tr("Instant replays"))
                        .text_color(t.text_primary)
                        .min_h(px(38.0))
                        .mb(px(12.0)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(12.0))
                        .child(body_strong(tr("BetterRecall is locked")).text_color(t.text_primary))
                        .child(
                            body(tr("Unlock BetterRecall to view saved replays."))
                                .text_color(t.text_secondary),
                        )
                        .child(
                            FluentButton::new("replays-unlock-btn")
                                .accent()
                                .label(tr("Unlock"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let agent = this.agent.clone();
                                    // Live: Windows Hello (the agent prompts); mock: fixed secret.
                                    let secret = (!agent.is_live()).then_some("mock");
                                    cx.spawn(async move |weak, cx| {
                                        let res = cx
                                            .background_spawn(async move { agent.unlock(secret) })
                                            .await;
                                        let _ = weak.update(cx, |this, cx| {
                                            if res.is_ok() {
                                                this.load(cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                })),
                        ),
                )
                .into_any_element();
        }

        // Row 1: Toolbar ("Save replay now" Accent + "Refresh" + Busy ring)
        let toolbar = h_flex()
            .w_full()
            .gap(px(8.0))
            .items_center()
            .child(
                FluentButton::new("replays-save-now")
                    .accent()
                    .label(tr("Save replay now"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_now(cx);
                    })),
            )
            .child(
                FluentButton::new("replays-refresh")
                    .label(tr("Refresh"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reload(cx);
                    })),
            )
            .when(self.busy || self.export_cancel.is_some(), |d| {
                d.child(FluentProgressRing::new("replays-busy-ring").size(20.0))
            });

        // Row 2: Permanent export warning InfoBar + optional closable ResultBar
        let warning_bar = FluentInfoBar::new(
            "replays-export-warning",
            InfoBarSeverity::Warning,
            tr("Exported copies are not encrypted"),
            tr("Play writes a decrypted MP4 to a place you pick. Anyone who can open that folder can watch it. Delete the copy when you are done."),
        )
        .closable(false);

        let result_bar = self.banner.clone().map(|b| {
            let mut bar = FluentInfoBar::new("replays-result-bar", b.severity, b.title, b.message)
                .closable(true)
                .on_close(cx.listener(|this, _, _, cx| {
                    this.banner = None;
                    cx.notify();
                }));
            if let Some(action) = b.action {
                match action {
                    ReplayBannerAction::PlayAt {
                        clip,
                        offset_ms,
                        label,
                    } => {
                        bar = bar.action(
                            label,
                            cx.listener(move |this, _, _, cx| {
                                this.start_play_flow(clip.clone(), Some(offset_ms), cx);
                            }),
                        );
                    }
                    ReplayBannerAction::OpenExported { clip, path } => {
                        bar = bar.action(
                            tr("Open"),
                            cx.listener(move |this, _, window, cx| {
                                if this.agent.is_live() {
                                    if !this.agent.status().locked {
                                        cx.open_with_system(Path::new(&path));
                                    }
                                    return;
                                }
                                this.open_in_app_player(
                                    clip.clone(),
                                    0,
                                    path.clone(),
                                    window,
                                    cx,
                                );
                            }),
                        );
                    }
                    ReplayBannerAction::CancelExport => {
                        bar = bar.action(
                            tr("Cancel"),
                            cx.listener(|this, _, _, cx| {
                                this.cancel_export();
                                cx.notify();
                            }),
                        );
                    }
                }
            }
            bar
        });

        let banners = v_flex()
            .w_full()
            .gap(px(8.0))
            .child(warning_bar)
            .when_some(result_bar, |d, bar| d.child(bar));

        // Row 3: ListView of saved replays or empty state
        let hover_bg = t.subtle_fill_secondary;
        let list_body: AnyElement = if self.replays.is_empty() {
            div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    body(tr("No saved replays. Press the replay hotkey or Save replay now."))
                        .text_color(t.text_secondary),
                )
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = self
                .replays
                .iter()
                .enumerate()
                .map(|(i, clip)| {
                    let when = format_full_date_time_f(clip.ts);
                    let enc = if clip.encrypted {
                        tr("encrypted")
                    } else {
                        tr("not encrypted")
                    };
                    let details = format!(
                        "{} · {} · {enc}",
                        format_duration(clip.duration_ms),
                        format_bytes(clip.bytes)
                    );
                    let clip_play = clip.clone();
                    let clip_del = clip.clone();
                    let clip_ctx = clip.clone();

                    h_flex()
                        .id(("replay-row", i))
                        .bg(crate::motion::clear_of(hover_bg))
                        .w_full()
                        .min_h(px(57.0))
                        .pl(px(20.0))
                        .pr(px(16.0))
                        .py(px(10.0))
                        .gap(px(16.0))
                        .items_center()
                        .rounded(px(4.0))
                        .transitions(crate::motion::brushes)
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                this.row_menu = Some(ReplayMenuState {
                                    clip: clip_ctx.clone(),
                                    anchor: ev.position,
                                });
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .child(glyph_icon(VIDEO, 22.0).text_color(t.text_primary))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    body_strong(when)
                                        .text_color(t.text_primary)
                                        .overflow_hidden()
                                        .whitespace_nowrap(),
                                )
                                .child(
                                    caption(details)
                                        .text_color(t.text_secondary)
                                        .overflow_hidden()
                                        .whitespace_nowrap(),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(8.0))
                                .items_center()
                                .child(
                                    FluentButton::new(("replay-play-btn", i))
                                        .label(tr("Play"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_play_flow(clip_play.clone(), None, cx);
                                        })),
                                )
                                // V10: Delete is set apart from Play and looks destructive.
                                .child(
                                    div()
                                        .w(px(1.0))
                                        .h(px(20.0))
                                        .mx(px(4.0))
                                        .bg(t.divider_stroke_default),
                                )
                                .child(
                                    FluentButton::new(("replay-delete-btn", i))
                                        .danger()
                                        .label(tr("Delete"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_delete_flow(clip_del.clone(), cx);
                                        })),
                                ),
                        )
                        .into_any_element()
                })
                .collect();

            div()
                .id("replays-list-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(v_flex().w_full().pt(px(8.0)).children(rows))
                .into_any_element()
        };

        let menu_overlay = self.render_row_menu(&t, cx);
        let dialog_overlay = self.render_dialog(window, &t, cx);

        div()
            .id("replays-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    if this.row_menu.is_some() {
                        this.row_menu = None;
                        cx.notify();
                        cx.stop_propagation();
                    } else if matches!(this.dialog, Some(ReplayDialog::InAppPlayer { .. })) {
                        this.close_in_app_player(window, cx);
                        cx.stop_propagation();
                    } else if this.dialog.is_some() {
                        this.dialog = None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }))
            .child(
                v_flex()
                    .size_full()
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(12.0))
                    .child(
                        title(tr("Instant replays"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(12.0)),
                    )
                    .child(toolbar)
                    .child(banners)
                    .child(list_body),
            )
            .when_some(menu_overlay, |d, el| d.child(el))
            .when_some(dialog_overlay, |d, el| d.child(el))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    #[test]
    fn inapp_player_fits_the_window_height() {
        // Tall window: width decides, 16:9 as before.
        assert_eq!((960.0, 520.0), inapp_player_size(1600.0, 1200.0));
        assert_eq!((480.0, 270.0), inapp_player_size(600.0, 900.0));
        // Short window: the video shrinks so the dialog (video + about 300 px) stays above the
        // status bar.
        let (w, h) = inapp_player_size(1280.0, 720.0);
        assert!(h <= 720.0 - 390.0 + 0.01, "{h}");
        assert!((w / h - 16.0 / 9.0).abs() < 0.01);
        // Never below 150 px of video.
        assert_eq!(150.0, inapp_player_size(1280.0, 400.0).1);
    }

    #[test]
    fn mock_replays_save_export_delete_lifecycle() {
        let agent = MockAgent::new(MockOptions::default());
        let initial = agent.replays().unwrap();
        assert!(!initial.is_empty());

        let saved = agent.save_replay().unwrap();
        let after_save = agent.replays().unwrap();
        assert_eq!(after_save.len(), initial.len() + 1);
        assert_eq!(after_save[0].id, saved.id);

        agent
            .replay_export(&saved.id, r"C:\Temp\out.mp4")
            .expect("export succeeds for existing replay");
        assert!(agent.replay_export("r_missing", r"C:\Temp\out.mp4").is_err());

        agent.delete_replay(&saved.id).unwrap();
        assert_eq!(agent.replays().unwrap().len(), initial.len());
    }
}
