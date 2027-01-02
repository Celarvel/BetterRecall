// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `ChatPage.xaml(.cs)` port:
//! 3-column Ask page with saved chats sidebar (260px, 200px below 900px),
//! `"AI Ask"` title + shared `ChatView`, and collapsible right-hand `DetailPane` (380px).

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, MenuFlyoutEntry, render_content_dialog, render_fluent_text_box,
    keyboard_target, list_step, render_context_menu, render_menu_flyout,
};
use crate::fluent::icons::{ADD, DELETE, DISMISS, glyph_icon};
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::fluent::controls::{FluentInfoBar, InfoBarSeverity};
use crate::mock::{
    AgentApi, AgentError, AgentErrorKind, AgentErrors, CaptureItem, ChatSource, ChatSummary,
    DescribePreview, format_date_time_g, friendly_server_error,
};
use crate::views::templates::{
    CaptureImageSource, LiveImage, SharedImage, decode_wire_image, flush_retired_images_later,
    spawn_live_image_fetch,
};
use crate::views::chat_view::ChatView;
use crate::i18n::{tr, trf};
use crate::views::detail_pane::{DescribeBanner, DetailCallbacks, DetailState, render_detail_pane};
use crate::views::settings::SettingsNavigateCb;
use crate::views::templates::ThumbnailCache;

fn is_not_found(err: &AgentError) -> bool {
    matches!(err.kind, AgentErrorKind::Server | AgentErrorKind::None)
        && (err.message == AgentErrors::NOT_FOUND
            || err.message == friendly_server_error(Some(AgentErrors::NOT_FOUND)))
}

#[derive(Debug, Clone, Copy)]
enum ListError {
    Delete,
    Rename,
    Load,
}

#[derive(Debug, Clone)]
enum ChatDialog {
    Rename { id: String },
    DeleteOne { id: String },
    DeleteAll,
    DescribeConfirm { preview: Box<DescribePreview>, image: Option<SharedImage> },
}

#[derive(Debug, Clone)]
struct ChatContextMenu {
    summary: ChatSummary,
    at: gpui::Point<gpui::Pixels>,
}

const CHAT_DETAIL_OVERLAY_W: f32 = 900.0;

pub struct ChatPageView {
    agent: Arc<dyn AgentApi>,
    assets_dir: Option<PathBuf>,
    on_navigate: SettingsNavigateCb,
    chat_view: Entity<ChatView>,
    saved: Vec<ChatSummary>,
    selected_id: Option<String>,
    detail: DetailState,
    detail_open: bool,
    thumbs: ThumbnailCache,
    context_menu: Option<ChatContextMenu>,
    dialog: Option<ChatDialog>,
    describe_seq: u64,
    rename_input: Entity<InputState>,
    focus_handle: FocusHandle,
    row_focus: std::collections::HashMap<String, FocusHandle>,
    list_scroll: gpui::ScrollHandle,
    list_error: Option<(ListError, String)>,
    list_seq: u64,
}

impl ChatPageView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        assets_dir: Option<PathBuf>,
        on_navigate: SettingsNavigateCb,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let nav_for_settings = on_navigate.clone();
        let weak_for_source = cx.entity().downgrade();
        let weak_for_turn = cx.entity().downgrade();
        let chat_view = cx.new(|cx| {
            ChatView::new(
                agent.clone(),
                Rc::new(move |window, cx| {
                    nav_for_settings(Page::Settings, Some("ai".to_string()), window, cx);
                }),
                Some(Rc::new(move |source: ChatSource, _window, cx| {
                    let _ = weak_for_source.update(cx, |this, cx| {
                        this.open_source_detail(source, cx);
                    });
                })),
                Some(Rc::new(move |_window, cx| {
                    let _ = weak_for_turn.update(cx, |this, cx| {
                        this.reload_list(cx);
                    });
                })),
                window,
                cx,
            )
            .with_bypass_switch()
        });

        let rename_input = cx.new(|cx| InputState::new(window, cx));
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            assets_dir,
            on_navigate,
            chat_view,
            saved: Vec::new(),
            selected_id: None,
            detail: DetailState::default(),
            detail_open: false,
            thumbs: ThumbnailCache::default(),
            context_menu: None,
            dialog: None,
            describe_seq: 0,
            rename_input,
            focus_handle,
            row_focus: std::collections::HashMap::new(),
            list_scroll: gpui::ScrollHandle::new(),
            list_error: None,
            list_seq: 0,
        };
        view.reload_list(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.chat_view.update(cx, |v, cx| {
            v.refresh_ai_status(cx);
            v.recheck_bypass(cx);
        });
        self.reload_list(cx);
    }

    pub fn on_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_view.update(cx, |v, cx| v.reset(window, cx));
        self.detail.clear();
        self.detail_open = false;
        self.release_detail_keyframe();
        self.selected_id = None;
        self.list_error = None;
        self.context_menu = None;
        self.close_dialog();
        self.rename_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.describe_seq = self.describe_seq.wrapping_add(1);
        flush_retired_images_later(cx);
    }

    pub fn on_pictures_changed(&mut self, cx: &mut Context<Self>) {
        self.thumbs.clear_live();
        flush_retired_images_later(cx);
        cx.notify();
    }

    // PRIVACY: clear saved chats and thumbnails on lock so locked history cannot stay visible.
    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_leave(window, cx);
        self.saved = Vec::new();
        self.list_seq = self.list_seq.wrapping_add(1);
        self.thumbs.clear();
        flush_retired_images_later(cx);
        cx.notify();
    }

    fn close_dialog(&mut self) {
        // PRIVACY: cancel the pending cloud describe ticket when closing the confirmation dialog so no preview stays shareable.
        if let Some(ChatDialog::DescribeConfirm { preview, .. }) = self.dialog.take() {
            self.agent.describe_cancel(&preview.token);
        }
    }

    fn run_then_reload_list(
        &mut self,
        work: impl FnOnce() -> Result<(), crate::mock::AgentError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.list_error = None;
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { work() }).await;
            let _ = weak.update(cx, |this, cx| {
                if this.agent.status().locked {
                    return;
                }
                this.list_error = res.err().map(|e| (ListError::Delete, e.message));
                this.reload_list(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_list(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            let res = self.agent.chats();
            self.apply_list(res, cx);
            return;
        }
        self.list_seq = self.list_seq.wrapping_add(1);
        let seq = self.list_seq;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.chats() }).await;
            let _ = weak.update(cx, |this, cx| {
                if seq == this.list_seq {
                    this.apply_list(res, cx);
                }
            });
        })
        .detach();
    }

    fn apply_list(&mut self, res: Result<Vec<ChatSummary>, crate::mock::AgentError>, cx: &mut Context<Self>) {
        let list = match res {
            Ok(list) => list,
            Err(err) => {
                if !self.agent.is_live() {
                    self.saved.clear();
                    self.selected_id = None;
                }
                if self.list_error.is_none() {
                    self.list_error = Some((ListError::Load, err.message));
                }
                cx.notify();
                return;
            }
        };
        if matches!(self.list_error, Some((ListError::Load, _))) {
            self.list_error = None;
        }
        self.saved = list;
        let active = self.chat_view.read(cx).chat_id().map(str::to_string);
        self.selected_id = active.filter(|id| self.saved.iter().any(|c| &c.id == id));
        cx.notify();
    }

    fn select_chat(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent.settings().ai.enabled {
            return;
        }
        if !self.agent.is_live() {
            if let Ok(detail) = self.agent.chat_detail(id) {
                self.selected_id = Some(id.to_string());
                self.chat_view.update(cx, |v, cx| v.load_detail(detail, window, cx));
                cx.notify();
            }
            return;
        }
        let ticket = self.chat_view.update(cx, |v, _| v.begin_open());
        if self.chat_view.read(cx).chat_id() == Some(id) {
            return;
        }
        let agent = self.agent.clone();
        let id = id.to_string();
        cx.spawn_in(window, async move |weak, cx| {
            let fetch_id = id.clone();
            let res = cx.background_spawn(async move { agent.chat_detail(&fetch_id) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(detail) => {
                        if this
                            .chat_view
                            .update(cx, |v, cx| v.load_detail_if_current(ticket, detail, window, cx))
                        {
                            this.selected_id = Some(id);
                        }
                    }
                    Err(err) if is_not_found(&err) => {
                        if this.chat_view.read(cx).chat_id() == Some(id.as_str()) {
                            this.chat_view.update(cx, |v, cx| v.reset(window, cx));
                        }
                        if this.selected_id.as_deref() == Some(id.as_str()) {
                            this.selected_id = None;
                        }
                        this.reload_list(cx);
                    }
                    Err(_) if this.agent.status().locked || !this.chat_view.read(cx).is_current_open(ticket) => {}
                    Err(err) => this.list_error = Some((ListError::Load, err.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn on_removed(&mut self, e: &br_contracts::RemovedEvent, cx: &mut Context<Self>) {
        let matches = crate::agent::removed_match(e);
        self.detail.forget_removed(e);
        if matches!(&self.dialog, Some(ChatDialog::DescribeConfirm { preview, .. }) if crate::agent::removal_may_hold(e, &preview.capture_id))
        {
            self.close_dialog();
            flush_retired_images_later(cx);
        }
        if self.detail.item.as_ref().is_some_and(|d| {
            e.truncated || e.reason == "all" || matches(&d.id, d.ts)
        }) {
            self.detail.clear();
            self.detail_open = false;
            self.release_detail_keyframe();
        }
        if self.chat_view.update(cx, |v, cx| v.apply_removed(e, cx)) {
            self.selected_id = None;
        }
        cx.notify();
    }

    fn open_describe(&mut self, capture_id: String, cx: &mut Context<Self>) {
        if !self.detail.start_describe(&capture_id) {
            return;
        }
        cx.notify();
        let agent = self.agent.clone();
        let seq = self.describe_seq;
        cx.spawn(async move |weak, cx| {
            let id = capture_id.clone();
            let res = cx
                .background_spawn(async move {
                    agent.describe_preview(&id).map(|preview| {
                        let image = preview
                            .bytes
                            .as_deref()
                            .and_then(decode_wire_image)
                            .map(|(img, _)| img);
                        (preview, image)
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok((preview, image)) => {
                        let wanted = this.detail.end_describe(&capture_id, None);
                        if !wanted || seq != this.describe_seq || this.agent.status().locked {
                            this.agent.describe_cancel(&preview.token);
                            return;
                        }
                        this.close_dialog();
                        this.dialog = Some(ChatDialog::DescribeConfirm {
                            preview: Box::new(preview),
                            image,
                        })
                    }
                    Err(err) => {
                        let banner = DescribeBanner {
                            capture_id: capture_id.clone(),
                            severity: InfoBarSeverity::Warning,
                            title: String::new(),
                            message: err.message,
                        };
                        this.detail.end_describe(&capture_id, Some(banner));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_describe(&mut self, preview: DescribePreview, cx: &mut Context<Self>) {
        self.dialog = None;
        flush_retired_images_later(cx);
        self.detail.start_describe(&preview.capture_id);
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let token = preview.token.clone();
            let res = cx.background_spawn(async move { agent.describe_send(&token) }).await;
            let _ = weak.update(cx, |this, cx| {
                let banner = match res {
                    Ok(r) => DescribeBanner {
                        capture_id: preview.capture_id.clone(),
                        severity: InfoBarSeverity::Informational,
                        title: trf("Description ({0})", &[&r.model]),
                        message: r.text,
                    },
                    Err(err) => DescribeBanner {
                        capture_id: preview.capture_id.clone(),
                        severity: InfoBarSeverity::Warning,
                        title: String::new(),
                        message: err.message,
                    },
                };
                this.detail.end_describe(&preview.capture_id, Some(banner));
                cx.notify();
            });
        })
        .detach();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_id = None;
        self.chat_view.update(cx, |v, cx| {
            v.reset(window, cx);
            v.focus_input(window, cx);
        });
        cx.notify();
    }

    fn release_detail_keyframe(&mut self) {
        self.thumbs.release_keyframes_outside(&std::collections::HashSet::new());
    }

    fn open_source_detail(&mut self, src: ChatSource, cx: &mut Context<Self>) {
        let now = self.agent.now();
        let meta = crate::mock::CaptureMeta {
            id: src.id.clone(),
            ts: src.ts,
            kind: src.kind,
            app: src.app,
            title: src.title,
            monitor: 0,
            duration_ms: 0,
            has_thumb: true,
            embedded: true,
            site: src.site,
            replay_id: src.replay_id,
            replay_offset_ms: src.replay_offset_ms,
        };
        let item = CaptureItem::from_meta(&meta, now);
        if !self.agent.is_live() {
            let (text, fg_app, err) = match self.agent.get_capture(&item.id) {
                Ok(d) => (d.text, d.fg_app, None),
                Err(e) => (String::new(), String::new(), Some(e.message)),
            };
            self.detail.set_item(Some(item), text, err);
            self.detail.fg_app = fg_app;
            self.detail_open = true;
            cx.notify();
            return;
        }
        let id = item.id.clone();
        let keep: std::collections::HashSet<String> =
            [ThumbnailCache::keyframe_key(&id)].into_iter().collect();
        self.thumbs.release_keyframes_outside(&keep);
        if !item.is_audio() {
            spawn_live_image_fetch(
                &self.agent,
                &mut self.thumbs,
                LiveImage::Keyframe,
                id.clone(),
                cx,
                |v: &mut Self| &mut v.thumbs,
            );
        }
        self.detail.set_item(Some(item), String::new(), None);
        self.detail_open = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let fetch_id = id.clone();
            let res = cx.background_spawn(async move { agent.get_capture(&fetch_id) }).await;
            let _ = weak.update(cx, |this, cx| {
                let Some(shown) = this.detail.item.clone().filter(|i| i.id == id) else {
                    return;
                };
                let (text, fg_app, err) = match res {
                    Ok(d) => (d.text, d.fg_app, None),
                    Err(e) => (String::new(), String::new(), Some(e.message)),
                };
                this.detail.set_item(Some(shown), text, err);
                this.detail.fg_app = fg_app;

                cx.notify();
            });
        })
        .detach();
    }

    fn start_rename(&mut self, summary: &ChatSummary, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.rename_input.update(cx, |inp, cx| {
            inp.set_value(summary.title.clone(), window, cx);
            inp.focus(window, cx);
        });
        self.dialog = Some(ChatDialog::Rename {
            id: summary.id.clone(),
        });
        cx.notify();
    }

    fn render_dialog(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            ChatDialog::Rename { id } => {
                let id = id.clone();
                let body_el = div()
                    .min_w(px(280.0))
                    .child(render_fluent_text_box(
                        "chat-rename-input",
                        &self.rename_input,
                        false,
                        false,
                        Some(280.0),
                        window,
                        cx,
                    ))
                    .into_any_element();
                Some(render_content_dialog(
                    "chat-rename-dlg",
                    tr("Rename chat"),
                    body_el,
                    tr("Rename"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        let next = this.rename_input.read(cx).value().trim().to_string();
                        this.dialog = None;
                        cx.notify();
                        if next.is_empty() {
                            return;
                        }
                        let agent = this.agent.clone();
                        let id = id.clone();
                        cx.spawn(async move |weak, cx| {
                            let (rid, rnext) = (id.clone(), next.clone());
                            let res = cx
                                .background_spawn(async move { agent.chat_rename(&rid, &rnext) })
                                .await;
                            let _ = weak.update(cx, |this, cx| {
                                match res {
                                    Ok(_) => {
                                        this.list_error = None;
                                        if this.chat_view.read(cx).chat_id() == Some(id.as_str()) {
                                            this.chat_view.update(cx, |v, cx| v.set_title(next, cx));
                                        }
                                        this.reload_list(cx);
                                    }
                                    Err(err) => this.list_error = Some((ListError::Rename, err.message)),
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            ChatDialog::DeleteOne { id } => {
                let id = id.clone();
                Some(render_content_dialog(
                    "chat-del-one-dlg",
                    tr("Delete"),
                    body(tr("Delete this chat? This cannot be undone."))
                        .text_color(t.text_primary)
                        .into_any_element(),
                    tr("Delete"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        if this.chat_view.read(cx).chat_id() == Some(id.as_str()) {
                            this.chat_view.update(cx, |v, cx| v.reset(window, cx));
                        }
                        this.dialog = None;
                        cx.notify();
                        let agent = this.agent.clone();
                        let id = id.clone();
                        this.run_then_reload_list(move || agent.chat_delete(&id), cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            ChatDialog::DeleteAll => Some(render_content_dialog(
                "chat-del-all-dlg",
                tr("Delete all chats"),
                body(tr("Delete all chats? This cannot be undone."))
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr("Delete all chats"),
                tr("Cancel"),
                true,
                false,
                t,
                cx.listener(|this, _, window, cx| {
                    this.chat_view.update(cx, |v, cx| v.reset(window, cx));
                    this.dialog = None;
                    cx.notify();
                    let agent = this.agent.clone();
                    this.run_then_reload_list(move || agent.chat_clear(), cx);
                }),
                cx.listener(|this, _, _, cx| {
                    this.dialog = None;
                    cx.notify();
                }),
            )),
            ChatDialog::DescribeConfirm { preview, image } => {
                let send_preview = preview.clone();
                let (title, question) = crate::views::detail_pane::describe_question(&preview.provider, &preview.model, &self.agent.settings().ai);
                let mut info = v_flex().gap(px(8.0)).child(
                    body(question).text_color(t.text_primary),
                );
                info = info
                    .child(
                        caption(crate::views::detail_pane::redaction_note(preview.redacted, preview.redaction))
                            .text_color(t.text_secondary),
                    )
                    .child(
                        caption(trf("Endpoint: {0}", &[&preview.endpoint])).text_color(t.text_secondary),
                    );
                if let Some(img) = image.clone() {
                    info = info.child(
                        div()
                            .w_full()
                            .h(px(180.0))
                            .rounded(px(6.0))
                            .bg(t.passive_fill(t.subtle_fill_secondary))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                CaptureImageSource::Fallback(img)
                                    .into_img_element(gpui::ObjectFit::Contain)
                                    .size_full(),
                            ),
                    );
                }
                Some(render_content_dialog(
                    "chat-desc-dlg",
                    title,
                    info.into_any_element(),
                    tr("Send"),
                    tr("Cancel"),
                    false,
                    false,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_describe((*send_preview).clone(), cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.close_dialog();
                        flush_retired_images_later(cx);
                        cx.notify();
                    }),
                ))
            }
        }
    }
}

impl Render for ChatPageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let narrow = viewport_w < 1160.0;
        let sidebar_w = if narrow { 200.0 } else { 260.0 };
        let detail_overlay = viewport_w < CHAT_DETAIL_OVERLAY_W;
        let detail_w = if detail_overlay {
            (viewport_w - 24.0).clamp(260.0, 380.0)
        } else {
            380.0
        };
        let ai_on = crate::views::chat_view::ask_block_reason(&self.agent.settings().ai, &self.agent.ai_status()).is_none();
        let hover_bg = t.subtle_fill_secondary;
        let hover = t.fill(hover_bg, if ai_on { t.text_primary } else { t.text_disabled });

        self.row_focus.retain(|id, _| self.saved.iter().any(|c| c.id == *id));
        for c in &self.saved {
            if !self.row_focus.contains_key(&c.id) {
                self.row_focus.insert(c.id.clone(), cx.focus_handle());
            }
        }
        let tab_row = self
            .saved
            .iter()
            .position(|c| self.row_focus[&c.id].is_focused(window))
            .or_else(|| self.saved.iter().position(|c| self.selected_id.as_deref() == Some(c.id.as_str())))
            .unwrap_or(0);

        let saved_items: Vec<AnyElement> = self
            .saved
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let is_sel = self.selected_id.as_deref() == Some(c.id.as_str());
                let id_click = c.id.clone();
                let summary_ctx = c.clone();
                let row_focus = self.row_focus[&c.id].clone().tab_stop(i == tab_row);
                let summary_key = c.clone();
                let name = format!("{}, {}", c.title, format_date_time_g(c.updated));
                keyboard_target(v_flex().id(("chat-saved-item", i)), &row_focus, gpui::Role::ListBoxOption, name, &t)
                    .aria_selected(is_sel)
                    .flex_none()
                    .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                        if ev.keystroke.modifiers.modified() {
                            return;
                        }
                        match ev.keystroke.key.as_str() {
                            "f2" => this.start_rename(&summary_key, window, cx),
                            "delete" => {
                                this.dialog = Some(ChatDialog::DeleteOne { id: summary_key.id.clone() });
                                cx.notify();
                            }
                            key => {
                                let Some(to) = list_step(key, Some(i), this.saved.len(), 8) else {
                                    return;
                                };
                                if let Some(f) = this.saved.get(to).and_then(|c| this.row_focus.get(&c.id)) {
                                    window.focus(f, cx);
                                    this.list_scroll.scroll_to_item(to);
                                    cx.notify();
                                }
                            }
                        }
                        cx.stop_propagation();
                    }))
                    .painted(t.fill(crate::motion::clear_of(hover_bg), hover.fg))
                    .relative()
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.0))
                    .gap(px(2.0))
                    .rounded(px(4.0))
                    .when(is_sel, |r| r.painted(hover))
                    .when(ai_on, |r| {
                        r.cursor_pointer()
                            .transitions(crate::motion::brushes)
                            .hover(move |s| s.painted(hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_chat(&id_click, window, cx);
                            }))
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.context_menu = Some(ChatContextMenu {
                                summary: summary_ctx.clone(),
                                at: ev.position,
                            });
                            cx.notify();
                        }),
                    )
                    .when(is_sel, |r| {
                        r.child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .top(px(12.0))
                                .w(px(3.0))
                                .h(px(18.0))
                                .rounded(px(1.5))
                                .bg(t.accent_fill_default),
                        )
                    })
                    .child(
                        body_strong(c.title.clone())
                            .w_full()
                            .min_w_0()
                            .text_in_fill(&t, if ai_on {
                                t.text_primary
                            } else {
                                t.text_disabled
                            })
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .child(
                        caption(format_date_time_g(c.updated))
                            .text_in_fill(&t, if ai_on {
                                t.text_secondary
                            } else {
                                t.text_disabled
                            })
                            .overflow_hidden()
                            .whitespace_nowrap(),
                    )
                    .into_any_element()
            })
            .collect();

        let sidebar = v_flex()
            .w(px(sidebar_w))
            .h_full()
            .flex_shrink_0()
            .pt(px(14.0))
            .px(px(12.0))
            .pb(px(12.0))
            .gap(px(10.0))
            .bg(t.layer_fill_default)
            .border_r_1()
            .border_color(t.card_stroke_default)
            .child(
                FluentButton::new("chat-new-btn")
                .accessible_name(tr("New chat"))
                    .disabled(!ai_on)
                    .size(px(sidebar_w - 24.0), px(32.0))
                    .content(
                        h_flex()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(glyph_icon(ADD, 14.0))
                            .child(body(tr("New chat")).min_w_0().truncate()),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_chat(window, cx);
                    })),
            )
            .child(
                v_flex()
                    .id("chat-saved-list")
                    .role(gpui::Role::ListBox)
                    .aria_label(tr("Saved chats"))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap(px(2.0))
                    .scroll_y()
                    .track_scroll(&self.list_scroll)
                    .children(saved_items),
            )
            .child(
                FluentButton::new("chat-delete-all-btn")
                .accessible_name(tr("Delete all chats"))
                    .size(px(sidebar_w - 24.0), px(32.0))
                    .content(
                        h_flex()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(glyph_icon(DELETE, 14.0))
                            .child(body(tr("Delete all chats")).min_w_0().truncate()),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = Some(ChatDialog::DeleteAll);
                        cx.notify();
                    })),
            );

        let middle = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div().flex_none().mt(px(8.0)).mx(px(24.0)).child(crate::wiki::titled(
                    title(tr("AI Ask")).text_color(t.text_primary).min_h(px(38.0)),
                    "chat",
                    cx,
                )),
            )
            .child(div().flex_1().min_w_0().min_h_0().child(self.chat_view.clone()));

        let detail_pane = self.detail_open.then(|| {
            let is_live = self.agent.is_live();
            let detail_img = self.detail.item.as_ref().filter(|i| !i.is_audio()).and_then(|item| {
                self.thumbs.resolve_keyframe_nonblocking(
                    is_live,
                    self.assets_dir.as_deref(),
                    &item.id,
                    &item.app,
                    &item.title,
                )
            });
            let on_nav = self.on_navigate.clone();
            let weak_desc = cx.entity().downgrade();
            let weak_close = cx.entity().downgrade();
            let show_describe = self.agent.settings().ai.enabled;
            let callbacks = DetailCallbacks {
                on_open_replay: Rc::new(move |replay_id, offset_ms, window, cx| {
                    on_nav(
                        Page::Replays,
                        Some(format!("{replay_id}@{offset_ms}")),
                        window,
                        cx,
                    );
                }),
                on_describe: Rc::new(move |capture_id, _window, cx| {
                    let _ = weak_desc.update(cx, |this, cx| this.open_describe(capture_id, cx));
                }),
                on_close_describe: Rc::new(move |_, _window, cx| {
                    let _ = weak_close.update(cx, |this, cx| {
                        this.detail.close_describe();
                        cx.notify();
                    });
                }),
            };
            let detail_el = render_detail_pane(
                &self.detail,
                detail_img,
                show_describe,
                detail_w,
                &t,
                callbacks,
            );

            v_flex()
                .w(px(detail_w))
                .h_full()
                .flex_shrink_0()
                .when(detail_overlay, |d| {
                    d.absolute().top(px(0.0)).right(px(0.0)).bottom(px(0.0))
                })
                .bg(t.layer_fill_default)
                .border_l_1()
                .border_color(t.card_stroke_default)
                .child(
                    h_flex().w_full().justify_end().pt(px(8.0)).px(px(8.0)).child(
                        FluentButton::new("chat-close-detail")
                .accessible_name(tr("Close detail"))
                            .subtle()
                            .padding(px(4.0), px(8.0), px(4.0), px(8.0))
                            .content(glyph_icon(DISMISS, 14.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.detail.clear();
                                this.detail_open = false;
                                this.release_detail_keyframe();
                                cx.notify();
                            })),
                    ),
                )
                .child(div().flex_1().min_h_0().w_full().child(detail_el))
        });

        let ctx_overlay = self.context_menu.clone().map(|cm| {
            let weak_ren = cx.entity().downgrade();
            let weak_del = cx.entity().downgrade();
            let sum_ren = cm.summary.clone();
            let id_del = cm.summary.id;
            let entries = vec![
                MenuFlyoutEntry::Item {
                    id: "chat-ctx-rename",
                    label: tr("Rename").into(),
                    glyph: "",
                    accelerator: Some("F2"),
                    on_click: Rc::new(move |window, cx| {
                        let _ = weak_ren.update(cx, |this, cx| {
                            this.start_rename(&sum_ren, window, cx);
                        });
                    }),
                },
                MenuFlyoutEntry::Item {
                    id: "chat-ctx-delete",
                    label: tr("Delete").into(),
                    glyph: DELETE,
                    accelerator: Some("Del"),
                    on_click: Rc::new(move |_window, cx| {
                        let _ = weak_del.update(cx, |this, cx| {
                            this.context_menu = None;
                            this.dialog = Some(ChatDialog::DeleteOne { id: id_del.clone() });
                            cx.notify();
                        });
                    }),
                },
            ];
            let weak = cx.entity().downgrade();
            let flyout = render_menu_flyout(entries, None, false, false, &t);
            render_context_menu("chat-ctx-backdrop", cm.at, flyout, move |cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.context_menu = None;
                    cx.notify();
                });
            })
        });

        let dialog_overlay = self
            .render_dialog(&t, window, cx)
            .or_else(|| self.chat_view.update(cx, |v, cx| v.render_dialogs(&t, window, cx)));
        div()
            .id("chat-page-root")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        if this.dialog.is_some() {
                            this.close_dialog();
                            flush_retired_images_later(cx);
                            cx.notify();
                            cx.stop_propagation();
                        } else if this.context_menu.is_some() {
                            this.context_menu = None;
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }
                    "f2" | "delete" if this.dialog.is_some() => {}
                    "f2" => {
                        if let Some(sel_id) = this.selected_id.clone()
                            && let Some(sum) =
                                this.saved.iter().find(|c| c.id == sel_id).cloned()
                        {
                            this.start_rename(&sum, window, cx);
                            cx.stop_propagation();
                        }
                    }
                    "delete" => {
                        if let Some(sel_id) = this.selected_id.clone() {
                            this.dialog = Some(ChatDialog::DeleteOne { id: sel_id });
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }))
            .child(crate::views::bypass::page_frame(
                &t,
                crate::views::bypass::feature_on(
                    &self.agent.status(),
                    &[br_contracts::bypass::BypassFeature::Ai, br_contracts::bypass::BypassFeature::AiImages],
                ),
                v_flex()
                    .size_full()
                    .min_h_0()
                    .when_some(self.list_error.clone(), |col, (kind, err)| {
                        let weak = cx.entity().downgrade();
                        col.child(
                            div().px(px(16.0)).pt(px(12.0)).child(
                                FluentInfoBar::new(
                                    "chat-delete-err-bar",
                                    InfoBarSeverity::Error,
                                    match kind {
                                        ListError::Delete => tr("Could not delete"),
                                        ListError::Rename => tr("Could not rename"),
                                        ListError::Load => tr("Could not load chats"),
                                    },
                                    err,
                                )
                                .on_close(move |_, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.list_error = None;
                                        cx.notify();
                                    });
                                }),
                            ),
                        )
                    })
                    .child(
                    h_flex()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .child(sidebar)
                        .child(middle)
                        .when_some(detail_pane, |row, pane| row.child(pane)),
                ),
            ))
            .when_some(ctx_overlay, |d, el| d.child(el))
            .when_some(dialog_overlay, |d, el| d.child(el))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    #[test]
    fn leaving_or_locking_keeps_no_chat_title_or_late_error_sweep26_f14() {
        let _why = br_testwhy::why!("sweep 26 F14: the title typed in Rename stayed after the page was left, and an error that came after the lock or for a chat no longer being opened was shown; the field is cleared and such errors are ignored");
        let mut cx = gpui::TestAppContext::single();
        cx.update(gpui_component::init);
        let agent: Arc<dyn AgentApi> = Arc::new(MockAgent::new(MockOptions::default()));
        let for_view = agent.clone();
        let cx = cx.add_empty_window();
        let view = cx.update(|window, cx| cx.new(|cx| ChatPageView::new(for_view, None, Rc::new(|_, _, _, _| {}), window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.rename_input.update(cx, |i, cx| i.set_value("private title", window, cx));
                v.on_leave(window, cx);
                assert_eq!("", v.rename_input.read(cx).value().to_string());

                let (old, new) = v.chat_view.update(cx, |c, _| (c.begin_open(), c.begin_open()));
                assert!(!v.chat_view.read(cx).is_current_open(old) && v.chat_view.read(cx).is_current_open(new));

                v.run_then_reload_list(|| Err(AgentError::from_wire(AgentErrorKind::Server, Some("late"))), cx);
            });
        });
        assert!(agent.lock().is_ok());
        cx.run_until_parked();
        cx.update(|_, cx| assert!(view.read(cx).list_error.is_none(), "an error after the lock"));
    }
}
