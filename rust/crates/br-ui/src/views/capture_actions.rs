// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Copy, save, delete, describe and the capture viewer, shared by the Timeline and the search window.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{AnyElement, App, AppContext as _, Context, Window};

use crate::fluent::controls::InfoBarSeverity;
use crate::fluent::tokens::FluentTheme;
use crate::i18n::{tr, trf};
use crate::mock::{
    AgentApi, AgentError, CaptureItem, DescribePreview, FreshPurge, PURGE_CONFIRM_ROUNDS, PurgeScope,
    friendly_error_text, provider_display_name, purge_confirm_fresh,
};
use crate::platform::{self, clipboard};
use crate::views::detail_pane::{DescribeBanner, DetailCallbacks, DetailState};
use crate::views::templates::{
    SharedImage, ThumbnailCache, capture_png_bytes, decode_wire_image, flush_retired_images_later,
    wire_image_to_png,
};
use crate::views::viewer::{
    ViewerAction, ViewerCallbacks, ViewerInput, ViewerKey, ViewerState, render_capture_viewer,
};

pub struct HostParts<'a> {
    pub agent: &'a Arc<dyn AgentApi>,
    pub assets_dir: &'a Option<PathBuf>,
    pub detail: &'a mut DetailState,
    pub viewer: &'a mut Option<ViewerState>,
    pub thumbs: &'a mut ThumbnailCache,
    pub save_picker_open: &'a mut bool,
    pub epoch: u64,
}

#[derive(Debug, Clone)]
pub struct DeleteAsk {
    pub scope: PurgeScope,
    pub label: String,
    pub rows: usize,
    pub round: u8,
}

impl DeleteAsk {
    pub fn one(item: &CaptureItem) -> (PurgeScope, String) {
        (PurgeScope::Id(item.id.clone()), item.name_lines())
    }

    pub fn app(item: &CaptureItem) -> (PurgeScope, String) {
        (PurgeScope::App(item.app.clone()), br_contracts::app_names::label(&item.app).to_string())
    }

    pub fn site(item: &CaptureItem) -> (PurgeScope, String) {
        (PurgeScope::Site(item.site.clone()), item.site.clone())
    }
}

pub trait CaptureHost: Sized + 'static {
    fn parts(&mut self) -> HostParts<'_>;
    fn show_result(&mut self, severity: InfoBarSeverity, message: String);
    fn results_rev(&self) -> u64 {
        0
    }
    fn save_target(&self, item: &CaptureItem) -> (PathBuf, String);
    fn moved_off(&self, id: &str) -> bool;
    fn before_delete(&mut self) {}
    fn ask_delete(&mut self, ask: DeleteAsk);
    fn after_delete(
        &mut self,
        ask: &DeleteAsk,
        res: Result<usize, AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn ask_describe(&mut self, preview: DescribePreview, image: Option<SharedImage>);

    fn viewer_item(&self) -> Option<CaptureItem>;
    fn viewer_pos(&self) -> (usize, usize);
    fn viewer_can_save(&self, item: &CaptureItem) -> bool;
    fn viewer_escape(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn viewer_go(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>);
    fn viewer_toggle_full(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn viewer_os_fullscreen(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn open_replay_at(this: &gpui::WeakEntity<Self>, target: String, window: &mut Window, cx: &mut App);
}

fn locked_text() -> String {
    tr("BetterRecall locked before it was done, so nothing was written.").to_string()
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub(crate) fn copy_result(res: Result<(), String>) -> (InfoBarSeverity, String) {
    match res {
        Ok(()) => (
            InfoBarSeverity::Success,
            tr("Copied. It stays out of clipboard history.").to_string(),
        ),
        Err(e) => (InfoBarSeverity::Error, trf("Copy failed: {0}", &[&e])),
    }
}

fn first_text(candidates: impl IntoIterator<Item = String>) -> String {
    candidates.into_iter().find(|t| !t.trim().is_empty()).unwrap_or_default()
}

pub fn copy_item<H: CaptureHost>(host: &mut H, item: &CaptureItem, cx: &mut Context<H>) {
    enum Payload {
        Text(String),
        Png(Option<Vec<u8>>),
    }
    let rev = host.results_rev();
    let parts = host.parts();
    let cached = (parts.detail.item.as_ref().is_some_and(|cur| cur.id == item.id))
        .then(|| parts.detail.text().to_string());
    let assets_dir = parts.assets_dir.clone();
    let agent = parts.agent.clone();
    let item = item.clone();
    cx.spawn(async move |weak, cx| {
        let payload = cx
            .background_spawn(async move {
                if !item.has_image() {
                    let text = match cached.filter(|t| !t.is_empty()) {
                        Some(t) => t,
                        None => first_text([
                            agent.get_capture(&item.id).map(|d| d.text).unwrap_or_default(),
                            item.snippet.clone(),
                            item.display_title().to_string(),
                        ]),
                    };
                    Payload::Text(text)
                } else if agent.is_live() {
                    let raw = agent.keyframe(&item.id).ok().flatten();
                    Payload::Png(raw.and_then(|raw| wire_image_to_png(&raw)))
                } else {
                    Payload::Png(Some(capture_png_bytes(
                        assets_dir.as_deref(),
                        &item.id,
                        &item.app,
                        &item.title,
                    )))
                }
            })
            .await;
        let _ = weak.update(cx, |this, cx| {
            // PRIVACY: nothing reaches the clipboard after a lock or after the results moved on.
            let (severity, message) = if this.parts().agent.status().locked {
                (InfoBarSeverity::Error, locked_text())
            } else if this.results_rev() != rev {
                (
                    InfoBarSeverity::Error,
                    tr("The results changed before the copy finished, so nothing was copied.").to_string(),
                )
            } else {
                copy_result(match payload {
                    Payload::Text(text) => clipboard::copy_text_excluded(&text),
                    Payload::Png(Some(png)) => clipboard::copy_png_excluded(&png),
                    Payload::Png(None) => Err(tr("No image available for this capture.").to_string()),
                })
            };
            this.show_result(severity, message);
            cx.notify();
        });
    })
    .detach();
}

pub fn copy_shown_text<H: CaptureHost>(host: &mut H, cx: &mut Context<H>) {
    let text = host.parts().detail.text().to_string();
    if text.trim().is_empty() {
        return;
    }
    let (severity, message) = copy_result(clipboard::copy_text_excluded(&text));
    host.show_result(severity, message);
    cx.notify();
}

pub fn save_item<H: CaptureHost>(host: &mut H, item: &CaptureItem, cx: &mut Context<H>) {
    let Some(hold) = platform::claim_file_dialog() else {
        return;
    };
    let ext = if item.has_image() { "png" } else { "txt" };
    let (dir, name) = host.save_target(item);
    let picked = cx.prompt_for_new_path(&dir, Some(&name));
    let parts = host.parts();
    *parts.save_picker_open = true;
    let assets_dir = parts.assets_dir.clone();
    let agent = parts.agent.clone();
    let item = item.clone();
    cx.spawn(async move |weak, cx| {
        let picked = picked.await;
        drop(hold);
        let _ = weak.update(cx, |this, _| *this.parts().save_picker_open = false);
        let refuse = |message: String, cx: &mut gpui::AsyncApp| {
            let _ = weak.update(cx, |this, cx| {
                this.show_result(InfoBarSeverity::Error, message);
                cx.notify();
            });
        };
        let mut path = match picked {
            Ok(Ok(Some(p))) => p,
            Ok(Err(e)) => return refuse(trf("Could not open the save dialog: {0}", &[&e]), cx),
            _ => return,
        };
        if path.extension().is_none() {
            path.set_extension(ext);
            if path.exists() {
                let shown = file_name(&path);
                return refuse(trf("{0} already exists. Nothing was saved.", &[&shown]), cx);
            }
        }
        let shown = file_name(&path);
        let res = cx
            .background_spawn(async move { write_capture(&*agent, &item, assets_dir.as_deref(), &path) })
            .await;
        let _ = weak.update(cx, |this, cx| {
            let (severity, message) = match res {
                Ok(()) => (
                    InfoBarSeverity::Success,
                    trf("Saved {0}. The file is not encrypted.", &[&shown]),
                ),
                Err(e) => (InfoBarSeverity::Error, trf("Could not save {0}: {1}", &[&shown, &e])),
            };
            this.show_result(severity, message);
            cx.notify();
        });
    })
    .detach();
}

fn write_capture(
    agent: &dyn AgentApi,
    item: &CaptureItem,
    assets_dir: Option<&std::path::Path>,
    path: &std::path::Path,
) -> Result<(), String> {
    let friendly = |e: AgentError| friendly_error_text(e.kind, Some(&e.message));
    let data = if !item.has_image() {
        agent.get_capture(&item.id).map_err(friendly)?.text.into_bytes()
    } else if agent.is_live() {
        let raw = agent
            .keyframe(&item.id)
            .map_err(friendly)?
            .ok_or_else(|| tr("Image unavailable.").to_string())?;
        wire_image_to_png(&raw).ok_or_else(|| tr("Could not decode image.").to_string())?
    } else {
        capture_png_bytes(assets_dir, &item.id, &item.app, &item.title)
    };
    // PRIVACY: a lock between the picked name and this point leaves no file behind.
    if agent.status().locked {
        return Err(locked_text());
    }
    std::fs::write(path, data).map_err(|e| e.to_string())
}

// PRIVACY: a delete question that arrives after a lock or hide, or after the user moved to another capture, is dropped.
fn delete_reply_stale<H: CaptureHost>(host: &mut H, epoch: u64, scope: &PurgeScope) -> bool {
    let parts = host.parts();
    parts.epoch != epoch
        || parts.agent.status().locked
        || matches!(scope, PurgeScope::Id(id) if host.moved_off(id))
}

pub fn request_delete<H: CaptureHost>(
    host: &mut H,
    (scope, label): (PurgeScope, String),
    cx: &mut Context<H>,
) {
    host.before_delete();
    let parts = host.parts();
    let agent = parts.agent.clone();
    let epoch = parts.epoch;
    cx.spawn(async move |weak, cx| {
        let asked = scope.clone();
        let res = cx
            .background_spawn(async move { agent.purge_preview(asked) })
            .await;
        let _ = weak.update(cx, |this, cx| {
            if delete_reply_stale(this, epoch, &scope) {
                return;
            }
            match res.map(|r| r.rows.unwrap_or(1)) {
                Ok(0) => this.show_result(
                    InfoBarSeverity::Informational,
                    tr("That item no longer exists.").to_string(),
                ),
                Ok(rows) => this.ask_delete(DeleteAsk { scope, label, rows, round: 1 }),
                Err(e) => this.show_result(InfoBarSeverity::Error, e.message),
            }
            cx.notify();
        });
    })
    .detach();
}

pub fn confirm_delete<H: CaptureHost>(
    host: &mut H,
    ask: DeleteAsk,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let parts = host.parts();
    let agent = parts.agent.clone();
    let epoch = parts.epoch;
    let api_scope = ask.scope.clone();
    let shown = ask.rows;
    cx.spawn_in(window, async move |weak, cx| {
        let fresh = cx
            .background_spawn(async move { purge_confirm_fresh(&*agent, api_scope, shown) })
            .await;
        let _ = weak.update_in(cx, |this, window, cx| {
            match fresh {
                FreshPurge::Done(res) => this.after_delete(&ask, res, window, cx),
                FreshPurge::More(_) if delete_reply_stale(this, epoch, &ask.scope) => return,
                FreshPurge::More(rows) if ask.round < PURGE_CONFIRM_ROUNDS => {
                    this.ask_delete(DeleteAsk { rows, round: ask.round + 1, ..ask });
                }
                FreshPurge::More(_) => this.show_result(
                    InfoBarSeverity::Warning,
                    tr("More captures keep arriving. Pause capture and try again.").to_string(),
                ),
            }
            cx.notify();
        });
    })
    .detach();
}

fn describe_failed(capture_id: String, message: String) -> DescribeBanner {
    DescribeBanner {
        capture_id,
        severity: InfoBarSeverity::Error,
        title: tr("Describe failed").to_string(),
        message,
    }
}

pub fn request_describe<H: CaptureHost>(host: &mut H, capture_id: String, cx: &mut Context<H>) {
    let parts = host.parts();
    if !parts.detail.start_describe(&capture_id) {
        return;
    }
    let agent = parts.agent.clone();
    let epoch = parts.epoch;
    cx.notify();
    cx.spawn(async move |weak, cx| {
        let id = capture_id.clone();
        let res = cx
            .background_spawn(async move {
                agent.describe_preview(&id).map(|preview| {
                    let image = preview.bytes.as_deref().and_then(decode_wire_image).map(|(img, _)| img);
                    (preview, image)
                })
            })
            .await;
        let _ = weak.update(cx, |this, cx| {
            let parts = this.parts();
            match res {
                Ok((preview, image)) => {
                    let wanted = parts.detail.end_describe(&capture_id, None);
                    if !wanted || parts.epoch != epoch || parts.agent.status().locked {
                        parts.agent.describe_cancel(&preview.token);
                        return;
                    }
                    this.ask_describe(preview, image);
                }
                Err(e) => {
                    let banner = describe_failed(capture_id.clone(), e.message);
                    parts.detail.end_describe(&capture_id, Some(banner));
                }
            }
            cx.notify();
        });
    })
    .detach();
}

pub fn confirm_describe<H: CaptureHost>(host: &mut H, preview: &DescribePreview, cx: &mut Context<H>) {
    flush_retired_images_later(cx);
    let parts = host.parts();
    let agent = parts.agent.clone();
    let epoch = parts.epoch;
    let capture_id = preview.capture_id.clone();
    let token = preview.token.clone();
    parts.detail.start_describe(&capture_id);
    cx.notify();
    cx.spawn(async move |weak, cx| {
        let res = cx
            .background_spawn(async move { agent.describe_send(&token) })
            .await;
        let _ = weak.update(cx, |this, cx| {
            let parts = this.parts();
            // PRIVACY: a description that arrives after the view dropped its data is not kept.
            if parts.epoch != epoch {
                return;
            }
            let banner = match res {
                Ok(res) => DescribeBanner {
                    capture_id: capture_id.clone(),
                    severity: InfoBarSeverity::Informational,
                    title: format!("{} ({})", provider_display_name(&res.provider), res.model),
                    message: res.text,
                },
                Err(e) => describe_failed(capture_id.clone(), e.message),
            };
            parts.detail.end_describe(&capture_id, Some(banner));
            cx.notify();
        });
    })
    .detach();
}

const READ_AGAIN_TRIES: usize = 30;

pub fn read_for_picking<H: CaptureHost>(host: &mut H, cx: &mut Context<H>) {
    let parts = host.parts();
    let Some(id) = parts.detail.item.as_ref().filter(|i| i.has_image()).map(|i| i.id.clone()) else {
        return;
    };
    let agent = parts.agent.clone();
    host.show_result(InfoBarSeverity::Informational, tr("Reading the text on this screen…").to_string());
    cx.notify();
    cx.spawn(async move |weak, cx| {
        let (asked, api) = (id.clone(), agent.clone());
        let started = cx.background_spawn(async move { api.read_again(&asked) }).await;
        let mut found = None;
        if started.is_ok() {
            for _ in 0..READ_AGAIN_TRIES {
                cx.background_executor().timer(std::time::Duration::from_millis(700)).await;
                let still = weak.update(cx, |this, _| {
                    this.parts().viewer.is_some() && this.parts().detail.item.as_ref().is_some_and(|i| i.id == id)
                });
                if !still.unwrap_or(false) {
                    return;
                }
                let (asked, api) = (id.clone(), agent.clone());
                let got = cx.background_spawn(async move { api.get_capture(&asked) }).await;
                if let Some(d) = got.ok().filter(|d| !d.places.is_empty()) {
                    found = Some(d);
                    break;
                }
            }
        }
        let _ = weak.update(cx, |this, cx| {
            if this.parts().detail.item.as_ref().is_none_or(|i| i.id != id) {
                return;
            }
            let (severity, message) = match (found, started) {
                (Some(d), _) => {
                    let empty = d.text.trim().is_empty();
                    let detail = this.parts().detail;
                    detail.set_text(d.text);
                    detail.set_places(&d.places);
                    if empty {
                        (InfoBarSeverity::Informational, tr("No text was found on this screen.").to_string())
                    } else {
                        (InfoBarSeverity::Success, tr("You can select the text on the picture now.").to_string())
                    }
                }
                (None, Err(e)) => (InfoBarSeverity::Error, friendly_error_text(e.kind, Some(&e.message))),
                (None, Ok(())) => (
                    InfoBarSeverity::Informational,
                    tr("BetterRecall reads this screen as soon as your PC has time. Open it again later to select its text.").to_string(),
                ),
            };
            this.show_result(severity, message);
            cx.notify();
        });
    })
    .detach();
}

pub fn fetch_viewer_info<H: CaptureHost>(host: &mut H, cx: &mut Context<H>) {
    let parts = host.parts();
    let Some(id) = parts.detail.item.as_ref().map(|i| i.id.clone()) else {
        return;
    };
    let Some(v) = parts.viewer.as_mut() else {
        return;
    };
    v.info_seq = v.info_seq.wrapping_add(1);
    v.info = None;
    let seq = v.info_seq;
    let agent = parts.agent.clone();
    cx.spawn(async move |weak, cx| {
        let res = cx
            .background_spawn(async move { agent.capture_info(&id) })
            .await;
        let _ = weak.update(cx, |this, cx| {
            if let Some(v) = this.parts().viewer.as_mut()
                && v.info_seq == seq
            {
                v.info = res.ok().flatten();
                cx.notify();
            }
        });
    })
    .detach();
}

fn copy_picked<H: CaptureHost>(host: &mut H, cx: &mut Context<H>) -> bool {
    let Some(text) = host.parts().viewer.as_ref().and_then(|v| v.pick.text()) else {
        return false;
    };
    let (severity, message) = copy_result(clipboard::copy_text_excluded(&text));
    host.show_result(severity, message);
    cx.notify();
    true
}

pub fn viewer_key_action<H: CaptureHost>(
    host: &mut H,
    k: ViewerKey,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    match k {
        ViewerKey::Escape => {
            if host.parts().viewer.as_ref().is_some_and(|v| v.pick.clear()) {
                cx.notify();
            } else {
                host.viewer_escape(window, cx);
            }
        }
        ViewerKey::Step(key) => host.viewer_go(key, window, cx),
        ViewerKey::ToggleFull => host.viewer_toggle_full(window, cx),
        ViewerKey::OsFullscreen => host.viewer_os_fullscreen(window, cx),
        ViewerKey::ToggleDetails => {
            if let Some(v) = host.parts().viewer.as_mut() {
                v.details_open = !v.details_open;
                cx.notify();
            }
        }
        ViewerKey::Copy => {
            if !copy_picked(host, cx) {
                viewer_key_action(host, ViewerKey::CopyImage, window, cx);
            }
        }
        ViewerKey::SelectAll => {
            if host.parts().viewer.as_ref().is_some_and(|v| v.pick.select_all()) {
                cx.notify();
            }
        }
        ViewerKey::CopyImage => {
            if let Some(item) = host.viewer_item() {
                copy_item(host, &item, cx);
            }
        }
        ViewerKey::CopyText => copy_shown_text(host, cx),
        ViewerKey::Save => {
            if let Some(item) = host.viewer_item().filter(|i| host.viewer_can_save(i)) {
                save_item(host, &item, cx);
            }
        }
        ViewerKey::Delete => {
            if let Some(item) = host.viewer_item() {
                request_delete(host, DeleteAsk::one(&item), cx);
            }
        }
        ViewerKey::Swallow => {}
    }
}

pub fn render_viewer<H: CaptureHost>(
    host: &mut H,
    viewport: (f32, f32),
    window: &mut Window,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    let pos = host.viewer_pos();
    let parts = host.parts();
    let state = parts.viewer.as_ref()?;
    let t = FluentTheme::of(cx);
    let is_live = parts.agent.is_live();
    let shown = parts.detail.item.as_ref();
    let image = shown.filter(|i| i.has_image()).and_then(|i| {
        parts.thumbs.resolve_keyframe_nonblocking(
            is_live,
            parts.assets_dir.as_deref(),
            &i.id,
            &i.app,
            &i.title,
        )
    });
    let image_failed =
        image.is_none() && is_live && shown.is_some_and(|i| parts.thumbs.keyframe_failed(&i.id));
    let weak = cx.entity().downgrade();
    let act = |f: fn(&mut H, &mut Window, &mut Context<H>)| -> ViewerAction {
        let weak = weak.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| f(this, window, cx));
        })
    };
    let weak_replay = weak.clone();
    let weak_desc = weak.clone();
    let weak_close_desc = weak.clone();
    let cb = ViewerCallbacks {
        on_close: act(|this, window, cx| this.close_viewer(window, cx)),
        on_prev: act(|this, window, cx| this.viewer_go("left", window, cx)),
        on_next: act(|this, window, cx| this.viewer_go("right", window, cx)),
        on_toggle_full: act(|this, window, cx| this.viewer_toggle_full(window, cx)),
        on_toggle_details: act(|this, window, cx| viewer_key_action(this, ViewerKey::ToggleDetails, window, cx)),
        on_toggle_actual: act(|this, _window, cx| {
            if let Some(v) = this.parts().viewer.as_mut() {
                v.actual_size = !v.actual_size;
                cx.notify();
            }
        }),
        on_copy_image: act(|this, window, cx| viewer_key_action(this, ViewerKey::CopyImage, window, cx)),
        on_copy_text: act(|this, window, cx| viewer_key_action(this, ViewerKey::CopyText, window, cx)),
        on_copy_picked: act(|this, _window, cx| {
            copy_picked(this, cx);
        }),
        on_select_all: act(|this, window, cx| viewer_key_action(this, ViewerKey::SelectAll, window, cx)),
        on_changed: act(|_, _, cx| cx.notify()),
        on_read_again: act(|this, _window, cx| read_for_picking(this, cx)),
        on_save: act(|this, window, cx| viewer_key_action(this, ViewerKey::Save, window, cx)),
        on_delete: act(|this, window, cx| viewer_key_action(this, ViewerKey::Delete, window, cx)),
        on_close_result: act(|this, _window, cx| {
            if let Some(v) = this.parts().viewer.as_mut() {
                v.result = None;
                cx.notify();
            }
        }),
        detail: DetailCallbacks {
            on_open_replay: Rc::new(move |replay_id, offset_ms, window, cx| {
                let _ = weak_replay.update(cx, |this, cx| this.close_viewer(window, cx));
                H::open_replay_at(&weak_replay, format!("{replay_id}@{offset_ms}"), window, cx);
            }),
            on_describe: Rc::new(move |capture_id, _window, cx| {
                let _ = weak_desc.update(cx, |this, cx| request_describe(this, capture_id, cx));
            }),
            on_close_describe: Rc::new(move |_, _window, cx| {
                let _ = weak_close_desc.update(cx, |this, cx| {
                    this.parts().detail.close_describe();
                    cx.notify();
                });
            }),
        },
    };
    let input = ViewerInput {
        state,
        detail: parts.detail,
        image,
        image_failed,
        pos,
        ai_enabled: parts.agent.settings().ai.enabled,
        viewport,
        scale: window.scale_factor(),
        can_save: true,
    };
    Some(render_capture_viewer(input, &t, cb, window))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    #[test]
    fn a_lock_during_save_leaves_no_file_h24() {
        let _why = br_testwhy::why!("H24: Save as in the Timeline wrote the unencrypted image although BetterRecall locked while the dialog was open; both views use one save that checks the lock before the write");
        let open = MockAgent::new(MockOptions::default());
        let now = open.now();
        let meta = open.timeline(now - chrono::Duration::days(7), now, 1).unwrap().remove(0);
        let mut item = CaptureItem::from_meta(&meta, now);
        item.kind = crate::mock::CaptureKind::Screen;
        item.has_thumb = true;
        let base = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("save-h24-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let locked = MockAgent::new(MockOptions { start_locked: true, ..Default::default() });
        assert_eq!(Err(locked_text()), write_capture(&locked, &item, None, &path));
        assert!(!path.exists());

        assert_eq!(Ok(()), write_capture(&open, &item, None, &path));
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn copied_text_falls_back_to_the_first_filled_source_h24() {
        let _why = br_testwhy::why!("H24: copying a sound capture without a transcript put an empty text on the clipboard from the Timeline; the shared copy takes the first source with text");
        assert_eq!("snippet", first_text(["  ".into(), "snippet".into(), "title".into()]));
        assert_eq!("title", first_text([String::new(), String::new(), "title".into()]));
    }
}
