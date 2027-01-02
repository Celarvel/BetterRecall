// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `ReplaysPage` port (`src/BetterRecall.UI/Views/ReplaysPage.xaml(.cs)`):
//! Instant replays toolbar ("Save replay now", "Refresh"), in-app player, unencrypted-export
//! dialog, closable result/replay-match InfoBar, 57px replay rows with icon,

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Point, Render,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressRing, InfoBarSeverity, MenuFlyoutEntry,
    flyout_shadows, measure_text_px, menu_action, render_content_dialog, render_context_menu, render_menu_flyout,
};
use crate::fluent::icons::{DELETE, PLAY, SAVE_AS, VIDEO, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf};
use crate::mock::{
    AgentApi, AgentError, AgentErrorKind, ReplayClip, format_duration,
    format_full_date_time_f, friendly_error_text, parse_replay_link,
};
use crate::platform::clip::Clip;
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
    CancelExport,
}

#[derive(Debug, Clone)]
struct ReplayMenuState {
    clip: ReplayClip,
    anchor: Point<gpui::Pixels>,
}

#[derive(Debug, Clone)]
enum ReplayDialog {
    ExportWarn {
        clip: ReplayClip,
    },
    DeleteConfirm {
        clip: ReplayClip,
    },
    InAppPlayer {
        title: String,
        clip: ReplayClip,
    },
}

pub type ReplaysUnlockCb = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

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
    load_seq: u64,
    export_cancel: Option<(u64, br_core::CancelSource)>,
    export_seq: u64,
    save_picker_open: bool,
    on_unlock: Option<ReplaysUnlockCb>,
    away: bool,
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
            let weak_for_export = weak_self.clone();
            p.set_on_export(Rc::new(move |window, cx| {
                let _ = weak_for_export.update(cx, |this, cx| this.export_from_player(window, cx));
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
            load_seq: 0,
            export_cancel: None,
            export_seq: 0,
            save_picker_open: false,
            on_unlock: None,
            away: false,
            focus_handle,
        };
        view.load(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn set_on_unlock(&mut self, cb: ReplaysUnlockCb) {
        self.on_unlock = Some(cb);
    }

    pub fn player_fills_window(&self, cx: &gpui::App) -> bool {
        matches!(self.dialog, Some(ReplayDialog::InAppPlayer { .. })) && self.in_app_player.read(cx).is_full_window()
    }

    pub fn set_link(&mut self, link: Option<String>, cx: &mut Context<Self>) {
        self.pending_link = link.as_deref().and_then(parse_replay_link);
        self.away = false;
        if matches!(self.dialog, Some(ReplayDialog::InAppPlayer { .. })) {
            self.in_app_player.update(cx, |p, cx| p.on_enter(cx));
        }
        self.load(cx);
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.away = false;
        if matches!(self.dialog, Some(ReplayDialog::InAppPlayer { .. })) {
            self.in_app_player.update(cx, |p, cx| p.on_enter(cx));
        }
        self.load(cx);
        cx.notify();
    }

    pub fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.in_app_player.update(cx, |p, cx| p.on_leave(cx));
        self.away = true;
        if !matches!(self.dialog, Some(ReplayDialog::InAppPlayer { .. })) {
            self.dialog = None;
        }
    }

    // PRIVACY: stop active video playback, cancel exports, and drop replay metadata as soon as history locks.
    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_app_player
            .update(cx, |p, cx| p.stop_and_clear(window, cx));
        self.cancel_export();
        self.dialog = None;
        self.row_menu = None;
        self.banner = None;
        self.busy = false;
        self.locked = true;
        self.load_seq = self.load_seq.wrapping_add(1);
        self.replays = Vec::new();
        cx.notify();
    }

    // PRIVACY: delete everything takes the saved replays too, so none stays listed or keeps playing from memory. The notice comes before the files are deleted, so the list is emptied here and not read again.
    pub fn on_removed(&mut self, ev: &br_contracts::RemovedEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.reason != "all" {
            return;
        }
        self.cancel_export();
        if matches!(self.dialog, Some(ReplayDialog::InAppPlayer { .. })) && !self.away {
            self.close_in_app_player(window, cx);
        } else {
            self.in_app_player
                .update(cx, |p, cx| p.stop_and_clear(window, cx));
        }
        self.dialog = None;
        self.row_menu = None;
        self.banner = None;
        self.pending_link = None;
        self.busy = false;
        self.load_seq = self.load_seq.wrapping_add(1);
        self.replays = Vec::new();
        cx.notify();
    }

    fn cancel_export(&mut self) {
        if let Some((_, source)) = &self.export_cancel {
            source.cancel();
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.row_menu = None;
        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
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
                if seq != this.load_seq {
                    return;
                }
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
                if this.agent.status().locked {
                    cx.notify();
                    return;
                }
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

    // PRIVACY: a saved replay plays from pieces the agent decrypts into memory; no unencrypted file is written.
    fn play(&mut self, clip: ReplayClip, offset_ms: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.row_menu = None;
        if self.agent.status().locked {
            cx.notify();
            return;
        }
        let source = if self.agent.is_live() {
            let (agent, id) = (self.agent.clone(), clip.id.clone());
            Some(Clip::parts(move |offset| {
                agent.replay_part(&id, offset).map_err(|e| friendly_error_text(e.kind, Some(&e.message)))
            }))
        } else {
            self.fallback_video.clone().filter(|v| v.is_file()).map(Clip::File)
        };
        self.open_in_app_player(clip, offset_ms, source, window, cx);
    }

    fn start_export_flow(&mut self, clip: ReplayClip, cx: &mut Context<Self>) {
        self.row_menu = None;
        self.dialog = Some(ReplayDialog::ExportWarn { clip });
        cx.notify();
    }

    fn confirm_export(&mut self, clip: ReplayClip, window: &mut Window, cx: &mut Context<Self>) {
        let suggested_name = format!(
            "BetterRecall-{}.mp4",
            clip.ts.with_timezone(&chrono::Local).format("%Y%m%d-%H%M%S")
        );
        self.dialog = None;
        cx.notify();
        if self.agent.is_live() {
            self.start_live_export(clip, suggested_name, window, cx);
        } else {
            let path = crate::platform::save_dialog_dir(crate::platform::videos_dir()).join(&suggested_name);
            self.run_live_export(clip, path, window, cx);
        }
    }

    fn start_live_export(
        &mut self,
        clip: ReplayClip,
        suggested_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.save_picker_open || self.agent.status().locked || self.export_already_running(cx) {
            return;
        }
        self.save_picker_open = true;
        let start_dir = crate::platform::save_dialog_dir(crate::platform::videos_dir());
        let picked = cx.prompt_for_new_path(&start_dir, Some(&suggested_name));
        cx.spawn_in(window, async move |weak, cx| {
            let picked = picked.await;
            let _ = weak.update(cx, |this, _| this.save_picker_open = false);
            let mut path = match picked {
                Ok(Ok(Some(p))) => p,
                Ok(Err(err)) => {
                    let _ = weak.update(cx, |this, cx| {
                        this.banner = Some(ReplayBanner {
                            severity: InfoBarSeverity::Error,
                            title: String::new(),
                            message: trf("Could not open the save dialog: {0}", &[&err]),
                            action: None,
                        });
                        cx.notify();
                    });
                    return;
                }
                _ => return,
            };
            if path.extension().is_none() {
                path.set_extension("mp4");
            }
            let _ = weak.update_in(cx, |this, window, cx| {
                this.run_live_export(clip, path, window, cx);
            });
        })
        .detach();
    }

    fn run_live_export(
        &mut self,
        clip: ReplayClip,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent.status().locked || self.export_already_running(cx) {
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.export_seq += 1;
        let seq = self.export_seq;
        self.export_cancel = Some((seq, source));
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
            let _ = weak.update(cx, |this, cx| {
                this.finish_live_export(seq, res, ct.is_cancelled(), clip, path_str, cx);
            });
        })
        .detach();
    }

    fn export_already_running(&mut self, cx: &mut Context<Self>) -> bool {
        if self.export_cancel.is_none() {
            return false;
        }
        self.banner = Some(ReplayBanner {
            severity: InfoBarSeverity::Informational,
            title: String::new(),
            message: tr("An export is already running.").to_string(),
            action: Some(ReplayBannerAction::CancelExport),
        });
        cx.notify();
        true
    }

    fn finish_live_export(
        &mut self,
        seq: u64,
        res: Result<(), AgentError>,
        cancelled: bool,
        clip: ReplayClip,
        path: String,
        cx: &mut Context<Self>,
    ) {
        if self.export_cancel.as_ref().is_some_and(|(s, _)| *s == seq) {
            self.export_cancel = None;
        }
        if self.agent.status().locked {
            self.banner = None;
            cx.notify();
            return;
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
        let exists = Path::new(&path).is_file();
        self.banner = Some(ReplayBanner {
            severity: InfoBarSeverity::Success,
            title: tr("Exported").to_string(),
            message: trf("Saved to {0}. This copy is not encrypted.", &[&path]),
            action: exists.then_some(ReplayBannerAction::OpenExported {
                clip,
                path,
            }),
        });
        cx.notify();
    }

    fn open_in_app_player(
        &mut self,
        clip: ReplayClip,
        offset_ms: i32,
        source: Option<Clip>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let when = format_full_date_time_f(clip.ts);
        let title_str = if offset_ms > 0 {
            trf("Replay of {0} from {1}", &[&when, &format_duration(offset_ms)])
        } else {
            trf("Replay of {0}", &[&when])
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
            p.open_replay(source, title_str.clone(), start_ms, dur_ms, preview, cx);
        });
        let player_focus = self.in_app_player.read(cx).focus_handle();
        window.focus(&player_focus, cx);

        self.dialog = Some(ReplayDialog::InAppPlayer {
            title: title_str,
            clip,
        });
        cx.notify();
    }

    fn close_in_app_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_app_player
            .update(cx, |p, cx| p.stop_and_clear(window, cx));
        self.dialog = None;
        let back = crate::fluent::controls::take_return_focus(window).unwrap_or_else(|| self.focus_handle.clone());
        window.focus(&back, cx);
        cx.notify();
    }

    fn export_from_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ReplayDialog::InAppPlayer { clip, .. }) = &self.dialog else {
            return;
        };
        let clip = clip.clone();
        self.close_in_app_player(window, cx);
        self.start_export_flow(clip, cx);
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
                if let Err(err) = res
                    && !this.agent.status().locked
                {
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
        let clip_export = menu.clip.clone();
        let weak_play = cx.entity().downgrade();
        let clip_del = menu.clip.clone();
        let entries = vec![
            MenuFlyoutEntry::Item {
                id: "replay-menu-play",
                label: tr("Play").into(),
                glyph: PLAY,
                accelerator: None,
                on_click: Rc::new(move |window, cx| {
                    let _ = weak_play.update(cx, |this, cx| this.play(clip_play.clone(), 0, window, cx));
                }),
            },
            MenuFlyoutEntry::Item {
                id: "replay-menu-export",
                label: tr("Export video").into(),
                glyph: SAVE_AS,
                accelerator: None,
                on_click: menu_action(cx, move |this, cx| {
                    this.start_export_flow(clip_export.clone(), cx);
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
        let weak = cx.entity().downgrade();
        Some(render_context_menu("replay-menu-backdrop", menu.anchor, flyout, move |cx| {
            let _ = weak.update(cx, |this, cx| {
                this.row_menu = None;
                cx.notify();
            });
        }))
    }

    fn render_dialog(
        &self,
        window: &Window,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            ReplayDialog::ExportWarn { clip } => {
                let clip = clip.clone();
                Some(render_content_dialog(
                    "replay-export-warn",
                    tr("Export an unencrypted copy?"),
                    body(
                        tr("BetterRecall writes a normal MP4 to the place you choose next. That copy is not encrypted: anyone who can open the folder can watch it. It stays until you delete it."),
                    )
                    .text_color(t.text_primary)
                    .into_any_element(),
                    tr("Choose where to save"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.confirm_export(clip.clone(), window, cx);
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
                title: dlg_title, ..
            } => {
                let full_win = self.in_app_player.read(cx).is_full_window();
                if full_win {
                    crate::fluent::controls::note_dialog();
                    return Some(
                        crate::fluent::controls::dialog_focus_trap(
                            div()
                                .id("replay-inapp-full")
                                .absolute()
                                .inset_0()
                                .bg(gpui::black())
                                .child(self.in_app_player.clone()),
                            "replay-inapp-full",
                        )
                        .into_any_element(),
                    );
                }

                let vp = window.viewport_size();
                let (player_w, player_h) =
                    inapp_player_size(f32::from(vp.width), f32::from(vp.height));
                let player_w = player_w.max(PLAYER_CONTROLS_W.min(inapp_player_room(f32::from(vp.width))));

                crate::fluent::controls::note_modal();
                Some(
                    crate::fluent::controls::over_window(crate::fluent::controls::dialog_focus_trap(div()
                        .id("replay-inapp-backdrop")
                        .absolute()
                        .inset_0()
                        .child(crate::fluent::controls::window_smoke(t))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(crate::fluent::controls::dialog_place(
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
                                            FluentButton::new("replay-player-export")
                                                .label(tr("Export video"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.export_from_player(window, cx);
                                                })),
                                        )
                                        .child(
                                            FluentButton::new("replay-player-close")
                                                .accent()
                                                .label(tr("Close"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.close_in_app_player(window, cx);
                                                })),
                                        ),
                                ))), "replay-inapp-backdrop")),
                )
            }
        }
    }
}

const PLAYER_CONTROLS_W: f32 = 420.0;

fn inapp_player_room(vp_w: f32) -> f32 {
    (vp_w - 48.0 - 2.0 * 24.0).max(160.0)
}

pub fn inapp_player_size(vp_w: f32, vp_h: f32) -> (f32, f32) {
    let fit_w = inapp_player_room(vp_w);
    let w = (vp_w - 160.0).clamp(480.0, 960.0).min(fit_w);
    let h = (w * 9.0 / 16.0).min(520.0);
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
                    crate::wiki::titled(title(tr("Instant replays"))
                        .text_color(t.text_primary)
                        .min_h(px(38.0))
                        .mb(px(12.0)), "replays", cx),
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
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(cb) = this.on_unlock.clone() {
                                        cb(window, cx);
                                    }
                                })),
                        ),
                )
                .into_any_element();
        }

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
                            cx.listener(move |this, _, window, cx| {
                                this.play(clip.clone(), offset_ms, window, cx);
                            }),
                        );
                    }
                    ReplayBannerAction::OpenExported { clip, path } => {
                        bar = bar.action(
                            tr("Open"),
                            cx.listener(move |this, _, window, cx| {
                                if this.agent.is_live() && (this.agent.status().locked || crate::platform::shell::has_video_app()) {
                                    if !this.agent.status().locked {
                                        cx.open_with_system(Path::new(&path));
                                    }
                                    return;
                                }
                                this.open_in_app_player(
                                    clip.clone(),
                                    0,
                                    Path::new(&path).is_file().then(|| Clip::File(PathBuf::from(&path))),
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

        let row_w = f32::from(window.viewport_size().width) - crate::views::settings::nav_inset() - 48.0;
        let passive_hover = t.passive_fill(t.subtle_fill_secondary);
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
                        crate::views::settings_schema::format_size(clip.bytes)
                    );
                    let clip_play = clip.clone();
                    let clip_export = clip.clone();
                    let clip_del = clip.clone();
                    let clip_ctx = clip.clone();

                    let buttons_w: f32 = [tr("Play"), tr("Export video"), tr("Delete")]
                        .into_iter()
                        .map(|l| measure_text_px(&l.into(), gpui::FontWeight::NORMAL, window) + 24.0)
                        .sum::<f32>()
                        + 33.0;
                    let when = gpui::SharedString::from(when);
                    let text_w = measure_text_px(&when, gpui::FontWeight::SEMIBOLD, window)
                        .max(measure_text_px(&details.clone().into(), gpui::FontWeight::NORMAL, window));
                    let stacked = 36.0 + 22.0 + 32.0 + text_w + buttons_w > row_w;
                    let buttons = h_flex()
                        .flex_shrink_0()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            FluentButton::new(("replay-play-btn", i))
                                .label(tr("Play"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.play(clip_play.clone(), 0, window, cx);
                                })),
                        )
                        .child(
                            FluentButton::new(("replay-export-btn", i))
                                .label(tr("Export video"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_export_flow(clip_export.clone(), cx);
                                })),
                        )
                        .child(div().w(px(1.0)).h(px(20.0)).mx(px(4.0)).bg(t.divider_stroke_default))
                        .child(
                            FluentButton::new(("replay-delete-btn", i))
                                .danger()
                                .label(tr("Delete"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.start_delete_flow(clip_del.clone(), cx);
                                })),
                        );
                    let (below, beside) = if stacked { (Some(buttons.mt(px(8.0))), None) } else { (None, Some(buttons)) };

                    let enter_id = gpui::ElementId::Name(format!("replay-enter-{}", clip.id).into());
                    crate::motion::enter(
                        h_flex()
                            .id(("replay-row", i))
                        .bg(crate::motion::clear_of(passive_hover))
                        .w_full()
                        .min_h(px(57.0))
                        .pl(px(20.0))
                        .pr(px(16.0))
                        .py(px(10.0))
                        .gap(px(16.0))
                        .items_center()
                        .rounded(px(4.0))
                        .transitions(crate::motion::brushes)
                        .hover(move |s| s.bg(passive_hover))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                                window.focus(&this.focus_handle, cx);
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
                                        .text_ellipsis()
                                        .whitespace_nowrap(),
                                )
                                .child(
                                    caption(details)
                                        .text_color(t.text_secondary)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap(),
                                )
                                .children(below),
                        )
                        .children(beside),
                        enter_id,
                        crate::motion::LIST_ITEM_DY,
                        crate::motion::FAST,
                    )
                    .into_any_element()
                })
                .collect();

            div()
                .id("replays-list-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .scroll_y().page_line()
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
                } else if ev.keystroke.key.as_str() == "delete"
                    && this.dialog.is_none()
                    && let Some(menu) = this.row_menu.take()
                {
                    this.start_delete_flow(menu.clip, cx);
                    cx.stop_propagation();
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
                        crate::wiki::titled(title(tr("Instant replays"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(12.0)), "replays", cx),
                    )
                    .child(toolbar)
                    .when_some(result_bar, |d, bar| d.child(bar))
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

    fn a_clip() -> ReplayClip {
        ReplayClip {
            id: "r1".to_string(),
            ts: chrono::Utc::now(),
            duration_ms: 1000,
            bytes: 1,
            encrypted: true,
            path: String::new(),
        }
    }

    #[test]
    fn delete_everything_empties_the_replays_page_sweep26_f4() {
        let _why = br_testwhy::why!("sweep 26 F4: after Delete everything the Replays page still listed the deleted replays and kept playing the open one; the notice empties the page, closes the player and stops a running export");
        let mut cx = gpui::TestAppContext::single();
        cx.update(gpui_component::init);
        let agent: Arc<dyn AgentApi> = Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default()));
        let cx = cx.add_empty_window();
        let view = cx.update(|window, cx| cx.new(|cx| ReplaysView::new(agent, None, None, None, window, cx)));
        cx.run_until_parked();
        let export = br_core::CancelSource::new();
        let removed = |reason: &str| br_contracts::RemovedEvent {
            event: "removed".to_string(),
            reason: reason.to_string(),
            ids: Vec::new(),
            from: None,
            to: None,
            truncated: false,
        };
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.replays = vec![a_clip()];
                v.dialog = Some(ReplayDialog::InAppPlayer { title: String::new(), clip: a_clip() });
                v.export_cancel = Some((1, export));
                v.on_removed(&removed("retention"), window, cx);
                assert_eq!(1, v.replays.len(), "only Delete everything takes the replays");
                v.on_removed(&removed("all"), window, cx);
                assert!(v.replays.is_empty() && v.dialog.is_none());
                assert!(v.export_cancel.as_ref().is_none_or(|(_, c)| c.is_cancelled()));
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(view.read(cx).replays.is_empty(), "the notice comes before the files are deleted, so the list must not be read again"));
    }

    #[test]
    fn nothing_is_said_about_replays_while_locked_sweep26_f7() {
        let _why = br_testwhy::why!("sweep 26 F7: an export, save or delete that ended after the lock put its message with the file name on the locked Replays page; while locked no message is set");
        let mut cx = gpui::TestAppContext::single();
        cx.update(gpui_component::init);
        let agent: Arc<dyn AgentApi> = Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default()));
        let for_view = agent.clone();
        let cx = cx.add_empty_window();
        let view = cx.update(|window, cx| cx.new(|cx| ReplaysView::new(for_view, None, None, None, window, cx)));
        cx.run_until_parked();
        assert!(agent.lock().is_ok());
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.banner = None;
                v.finish_live_export(1, Ok(()), false, a_clip(), "replay.mp4".to_string(), cx);
                assert!(v.banner.is_none(), "export done");
                v.finish_live_export(1, Ok(()), true, a_clip(), "replay.mp4".to_string(), cx);
                assert!(v.banner.is_none(), "export cancelled by the lock");
                v.save_now(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                assert!(v.banner.is_none(), "save");
                v.confirm_delete("no such replay", cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(view.read(cx).banner.is_none(), "delete"));
    }

    #[test]
    fn inapp_player_fits_the_window_height() {
        let _why = br_testwhy::why!("2d7583e: in-app replay player overflowed short windows; inapp_player_size must fit window height bounds while preserving 16:9 aspect ratio");
        assert_eq!((960.0, 520.0), inapp_player_size(1600.0, 1200.0));
        assert_eq!((480.0, 270.0), inapp_player_size(600.0, 900.0));
        let (w, h) = inapp_player_size(1280.0, 720.0);
        assert!(h <= 720.0 - 390.0 + 0.01, "{h}");
        assert!((w / h - 16.0 / 9.0).abs() < 0.01);
        assert_eq!(150.0, inapp_player_size(1280.0, 400.0).1);
        let (w, _) = inapp_player_size(500.0, 900.0);
        assert!(w + 48.0 <= 500.0 - 48.0, "{w}");
    }
}
