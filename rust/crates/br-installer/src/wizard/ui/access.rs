// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Setup window for screen readers: the painted scene as a UI Automation tree (accesskit),
//! its change events, and requests from screen readers run on the window's own thread.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use accesskit::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId,
    Orientation, Rect, Role, Toggled, Tree, TreeId, TreeUpdate,
};
use accesskit_windows::{Adapter, QueuedEvents};
use br_contracts::languages::LANGUAGES;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::UiaReturnRawElementProvider;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, PostMessageW, WM_APP};

use super::{ControlId, FluentApp, PageId, RectF, app_from, lang, log_line, strings, t};
use crate::wizard::fluent::Painter;

pub(super) const WM_APP_ACCESS: u32 = WM_APP + 5;

const ROOT: NodeId = NodeId(1);
const LOCAL_CONTROL: u32 = 0x100;
const LOCAL_LANGUAGE: u32 = 0x200;
const LOCAL_TEXT: u32 = 0x1000;
const LOCAL_LIST: u32 = 0x2000;
const LOCAL_SCROLLBAR: u32 = 0x2001;
const LOCAL_GROUP: u32 = 0x2002;
const LOCAL_PROGRESS: u32 = 0x2003;
const LOCAL_RUN: u32 = 0x1_0000;
const RUN_CHARS: usize = 255;
const MAX_REQUESTS: usize = 64;
const DETAIL_EVERY: Duration = Duration::from_secs(5);

const PLAIN_CONTROLS: [ControlId; 23] = [
    ControlId::Back,
    ControlId::Next,
    ControlId::Finish,
    ControlId::Cancel,
    ControlId::ThemeToggle,
    ControlId::LangBox,
    ControlId::StartUpgrade,
    ControlId::StartFull,
    ControlId::StartUninstall,
    ControlId::LicenceScroll,
    ControlId::LicenceAccept,
    ControlId::EditionFull,
    ControlId::EditionLite,
    ControlId::SyscheckScroll,
    ControlId::ModelsFull,
    ControlId::ModelsMinimal,
    ControlId::ModelsLater,
    ControlId::ReadyStart,
    ControlId::UninstallKeep,
    ControlId::UninstallKeepModels,
    ControlId::UninstallDelete,
    ControlId::UninstallUnderstand,
    ControlId::FinishScroll,
];

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextKey {
    Title,
    Step,
    Intro,
    Note,
    Warning,
    Row0,
    Row1,
    Row2,
    Status,
    Detail,
    SlideTitle,
    SlideText,
    SlideCounter,
    SlideImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Speech {
    Quiet,
    WithPage,
    Change,
    Alert,
}

pub(super) enum Item {
    Text { key: TextKey, rect: RectF, text: String, speech: Speech },
    Button { id: ControlId, rect: RectF, name: String, enabled: bool },
    Radio { id: ControlId, rect: RectF, name: String, desc: String, checked: bool, enabled: bool },
    Check { id: ControlId, rect: RectF, name: String, checked: bool, enabled: bool },
    Languages { rect: RectF, name: String },
    Language { index: u8, rect: RectF },
    Progress { rect: RectF, percent: Option<u32> },
    Document { id: ControlId, rect: RectF, view: RectF, track: RectF, name: String, text: String, max_scroll: i32, spoken: bool },
}

impl Item {
    fn control(&self) -> Option<ControlId> {
        match self {
            Item::Button { id, .. }
            | Item::Radio { id, .. }
            | Item::Check { id, .. }
            | Item::Document { id, .. } => Some(*id),
            Item::Languages { .. } => Some(ControlId::LangBox),
            Item::Language { index, .. } => Some(ControlId::LangItem(*index)),
            Item::Text { .. } | Item::Progress { .. } => None,
        }
    }
}

type Requests = Arc<Mutex<VecDeque<ActionRequest>>>;

struct Forward {
    hwnd: isize,
    requests: Requests,
}

impl ActionHandler for Forward {
    fn do_action(&mut self, request: ActionRequest) {
        {
            let mut queue = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.len() >= MAX_REQUESTS {
                return;
            }
            queue.push_back(request);
        }
        // SAFETY: PostMessageW is thread-safe and carries no pointers; a closed window only makes it fail.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut c_void)),
                WM_APP_ACCESS,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

struct FirstTree(HWND);

impl ActivationHandler for FirstTree {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // SAFETY: called inside get_object on the UI thread, which holds no borrow of FluentApp at this point.
        let app = unsafe { app_from(self.0) }?;
        app.access.active = true;
        Some(app.access_update(true))
    }
}

struct Shown {
    percent: Option<u32>,
    detail: String,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Access {
    adapter: Option<Adapter>,
    active: bool,
    dirty: Cell<bool>,
    requests: Requests,
    sent: HashMap<NodeId, Node>,
    run_lines: Vec<usize>,
    shown: Option<Shown>,
}

impl Access {
    pub(super) fn connect(&mut self, hwnd: HWND) {
        self.adapter = Some(Adapter::new(
            hwnd,
            false,
            Forward {
                hwnd: hwnd.0 as isize,
                requests: Arc::clone(&self.requests),
            },
        ));
    }

    pub(super) fn active(&self) -> bool {
        self.active
    }

    pub(super) fn changed(&self) {
        self.dirty.set(true);
    }
}

fn node_id(page: PageId, local: u32) -> NodeId {
    NodeId(((page as u64 + 1) << 32) | u64::from(local))
}

fn control_local(id: ControlId) -> u32 {
    match id {
        ControlId::LangItem(i) => LOCAL_LANGUAGE + u32::from(i),
        _ => LOCAL_CONTROL
            + PLAIN_CONTROLS.iter().position(|&c| c == id).map_or(0xff, |p| p as u32),
    }
}

fn bounds(r: RectF) -> Rect {
    Rect::new(
        f64::from(r.x),
        f64::from(r.y),
        f64::from(r.x + r.w),
        f64::from(r.y + r.h),
    )
}

fn control_node(role: Role, id: ControlId, rect: RectF, name: &str, enabled: bool) -> Node {
    let mut n = Node::new(role);
    n.set_bounds(bounds(rect));
    n.set_label(name);
    n.set_author_id(format!("{id:?}"));
    if enabled {
        n.add_action(Action::Focus);
    } else {
        n.set_disabled();
    }
    n
}

fn text_run(chars: &[char], rect: RectF) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_bounds(bounds(rect));
    n.set_value(chars.iter().collect::<String>());
    n.set_character_lengths(chars.iter().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    n.set_word_starts(
        (0..chars.len())
            .filter(|&i| !chars[i].is_whitespace() && (i == 0 || chars[i - 1].is_whitespace()))
            .map(|i| i as u8)
            .collect::<Vec<_>>(),
    );
    n.add_action(Action::ScrollIntoView);
    n
}

impl FluentApp {
    fn client_size(&self) -> (i32, i32) {
        let mut rc = RECT::default();
        // SAFETY: self.hwnd is the live Setup window and rc is a valid stack out-pointer.
        let minimized = unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
            IsIconic(self.hwnd).as_bool()
        };
        if minimized || rc.right <= 0 || rc.bottom <= 0 {
            return (
                self.px(super::BASE_W_DIP).round() as i32,
                self.px(super::BASE_H_DIP).round() as i32,
            );
        }
        (rc.right, rc.bottom)
    }

    fn refresh_scene(&mut self) {
        if self.fonts.is_none() {
            self.rebuild_fonts();
        }
        let (w, h) = self.client_size();
        self.scene = self.build_scene(w, h, &mut Painter::default());
    }

    fn access_tree(&mut self) -> (Vec<(NodeId, Node)>, NodeId) {
        let page = self.page();
        self.throttle_progress();
        let mut out: Vec<(NodeId, Node)> = Vec::with_capacity(self.scene.items.len() + 3);
        let mut children: Vec<NodeId> = Vec::new();
        let mut spoken: Vec<&str> = Vec::new();
        let mut group: Option<(NodeId, Node, Vec<NodeId>, RectF)> = None;
        let mut run_lines = Vec::new();

        for item in &self.scene.items {
            if let Item::Radio { id, rect, name, desc, checked, enabled } = item {
                let nid = node_id(page, control_local(*id));
                let mut n = control_node(Role::RadioButton, *id, *rect, name, *enabled);
                if !desc.is_empty() {
                    n.set_description(desc.as_str());
                }
                n.set_toggled(Toggled::from(*checked));
                n.set_selected(*checked);
                n.add_action(Action::Click);
                let (_, _, members, area) = group.get_or_insert_with(|| {
                    (node_id(page, LOCAL_GROUP), Node::new(Role::RadioGroup), Vec::new(), *rect)
                });
                n.set_position_in_set(members.len());
                area.h = rect.y + rect.h - area.y;
                members.push(nid);
                out.push((nid, n));
                continue;
            }
            if let Some(done) = group.take() {
                children.push(close_group(done, &mut out));
            }
            match item {
                Item::Radio { .. } | Item::Language { .. } => {}
                Item::Text { key, rect, text, speech } => {
                    let nid = node_id(page, LOCAL_TEXT + *key as u32);
                    let role = match key {
                        TextKey::Title => Role::Heading,
                        TextKey::SlideImage => Role::Image,
                        _ => Role::Label,
                    };
                    let mut n = Node::new(role);
                    n.set_bounds(bounds(*rect));
                    n.set_author_id(format!("{key:?}"));
                    if role != Role::Label {
                        n.set_label(text.as_str());
                    } else {
                        n.set_value(text.as_str());
                    }
                    match speech {
                        Speech::Quiet => {}
                        Speech::WithPage => spoken.push(text),
                        Speech::Change => n.set_live(Live::Polite),
                        Speech::Alert => n.set_live(Live::Assertive),
                    }
                    children.push(nid);
                    out.push((nid, n));
                }
                Item::Button { id, rect, name, enabled } => {
                    let nid = node_id(page, control_local(*id));
                    let mut n = control_node(Role::Button, *id, *rect, name, *enabled);
                    n.add_action(Action::Click);
                    children.push(nid);
                    out.push((nid, n));
                }
                Item::Check { id, rect, name, checked, enabled } => {
                    let nid = node_id(page, control_local(*id));
                    let mut n = control_node(Role::CheckBox, *id, *rect, name, *enabled);
                    n.set_toggled(Toggled::from(*checked));
                    n.add_action(Action::Click);
                    children.push(nid);
                    out.push((nid, n));
                }
                Item::Languages { rect, name } => {
                    let nid = node_id(page, control_local(ControlId::LangBox));
                    let mut n = control_node(Role::ComboBox, ControlId::LangBox, *rect, name, true);
                    n.set_value(LANGUAGES[lang::current()].1);
                    n.set_expanded(self.lang_open);
                    n.add_action(Action::Expand);
                    n.add_action(Action::Collapse);
                    n.add_action(Action::SetValue);
                    if self.lang_open {
                        n.set_children(vec![self.language_list(page, name, &mut out)]);
                    }
                    children.push(nid);
                    out.push((nid, n));
                }
                Item::Progress { rect, percent } => {
                    let nid = node_id(page, LOCAL_PROGRESS);
                    let mut n = Node::new(Role::ProgressIndicator);
                    n.set_bounds(bounds(*rect));
                    n.set_label(t(self.header_text()));
                    n.set_author_id("ProgressBar");
                    if let Some(p) = percent {
                        n.set_min_numeric_value(0.0);
                        n.set_max_numeric_value(100.0);
                        n.set_numeric_value(f64::from(*p));
                    }
                    children.push(nid);
                    out.push((nid, n));
                }
                Item::Document { id, rect, view, track, name, text, max_scroll, spoken: aloud } => {
                    if *aloud {
                        spoken.push(text);
                    }
                    let nid = node_id(page, control_local(*id));
                    let mut n = control_node(Role::Document, *id, *rect, name, true);
                    n.set_read_only();
                    n.set_children(self.text_runs(page, *view, &mut run_lines, &mut out));
                    children.push(nid);
                    out.push((nid, n));
                    if *max_scroll > 0 {
                        let bar = node_id(page, LOCAL_SCROLLBAR);
                        let mut n = Node::new(Role::ScrollBar);
                        n.set_bounds(bounds(*track));
                        n.set_label(name.as_str());
                        n.set_author_id("Scroll");
                        n.set_orientation(Orientation::Vertical);
                        n.set_min_numeric_value(0.0);
                        n.set_max_numeric_value(f64::from(*max_scroll));
                        n.set_numeric_value(f64::from(self.scroll_y));
                        children.push(bar);
                        out.push((bar, n));
                    }
                }
            }
        }
        if let Some(done) = group.take() {
            children.push(close_group(done, &mut out));
        }

        let (w, h) = self.client_size();
        let area = Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
        let page_id = node_id(page, 0);
        let mut n = Node::new(Role::Group);
        n.set_bounds(area);
        n.set_label(t(self.header_text()));
        n.set_author_id(format!("{page:?}"));
        if !spoken.is_empty() {
            n.set_description(spoken.join("\n"));
        }
        n.set_children(children);
        out.push((page_id, n));

        let mut root = Node::new(Role::Window);
        root.set_bounds(area);
        root.set_label(strings::window_title());
        root.set_language(LANGUAGES[lang::current()].0);
        root.set_children(vec![page_id]);
        out.push((ROOT, root));

        let focused = if self.lang_open {
            Some(ControlId::LangItem(self.lang_hot as u8))
        } else {
            self.focus
        };
        let focus = focused
            .filter(|id| self.scene.items.iter().any(|i| i.control() == Some(*id)))
            .map_or(page_id, |id| node_id(page, control_local(id)));
        self.access.run_lines = run_lines;
        (out, focus)
    }

    fn language_list(&self, page: PageId, name: &str, out: &mut Vec<(NodeId, Node)>) -> NodeId {
        let mut options = Vec::with_capacity(LANGUAGES.len());
        for item in &self.scene.items {
            let Item::Language { index, rect } = item else {
                continue;
            };
            let i = usize::from(*index);
            let id = ControlId::LangItem(*index);
            let mut n = control_node(Role::ListBoxOption, id, *rect, LANGUAGES[i].1, true);
            n.set_language(LANGUAGES[i].0);
            n.set_selected(i == lang::current());
            n.set_position_in_set(i);
            n.add_action(Action::Click);
            let nid = node_id(page, control_local(id));
            options.push(nid);
            out.push((nid, n));
        }
        let nid = node_id(page, LOCAL_LIST);
        let mut n = Node::new(Role::ListBox);
        n.set_label(name);
        n.set_size_of_set(options.len());
        n.set_children(options);
        out.push((nid, n));
        nid
    }

    fn text_runs(
        &self,
        page: PageId,
        view: RectF,
        run_lines: &mut Vec<usize>,
        out: &mut Vec<(NodeId, Node)>,
    ) -> Vec<NodeId> {
        let Some(cache) = self.wrapped.as_ref() else {
            return Vec::new();
        };
        let last = cache.lines.len().saturating_sub(1);
        let mut ids = Vec::with_capacity(cache.lines.len());
        for (i, line) in cache.lines.iter().enumerate() {
            let mut chars: Vec<char> = String::from_utf16_lossy(line).chars().collect();
            if i < last {
                chars.push('\n');
            }
            let y = view.y + (i as f32 * cache.line_h as f32) - self.scroll_y as f32;
            let rect = RectF::new(view.x, y, view.w, cache.line_h as f32);
            let parts = chars.chunks(RUN_CHARS).count();
            for (part, piece) in chars.chunks(RUN_CHARS).enumerate() {
                let nid = node_id(page, LOCAL_RUN + run_lines.len() as u32);
                let mut n = text_run(piece, rect);
                if part > 0 {
                    n.set_previous_on_line(NodeId(nid.0 - 1));
                }
                if part + 1 < parts {
                    n.set_next_on_line(NodeId(nid.0 + 1));
                }
                run_lines.push(i);
                ids.push(nid);
                out.push((nid, n));
            }
        }
        ids
    }

    fn throttle_progress(&mut self) {
        if self.page() != PageId::Progress {
            return;
        }
        let mut now = None;
        for item in &mut self.scene.items {
            match item {
                Item::Progress { percent, .. } => now = *percent,
                Item::Text { key: TextKey::Detail, text, .. } => {
                    let shown = self.access.shown.as_ref().filter(|s| {
                        s.percent == now && !s.detail.is_empty() && s.at.elapsed() < DETAIL_EVERY
                    });
                    if let Some(shown) = shown {
                        text.clone_from(&shown.detail);
                    } else {
                        self.access.shown = Some(Shown {
                            percent: now,
                            detail: text.clone(),
                            at: Instant::now(),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn access_update(&mut self, first: bool) -> TreeUpdate {
        self.access.dirty.set(false);
        self.refresh_scene();
        let (nodes, focus) = self.access_tree();
        let sent = std::mem::take(&mut self.access.sent);
        let changed = nodes
            .iter()
            .filter(|(id, n)| first || sent.get(id) != Some(n))
            .cloned()
            .collect();
        self.access.sent = nodes.into_iter().collect();
        let mut tree = Tree::new(ROOT);
        tree.toolkit_name = Some(strings::WINDOW_TITLE.into());
        TreeUpdate {
            nodes: changed,
            tree: first.then_some(tree),
            tree_id: TreeId::ROOT,
            focus,
        }
    }

    fn access_changes(&mut self) -> Option<QueuedEvents> {
        if !self.access.active || !self.access.dirty.get() {
            return None;
        }
        let mut adapter = self.access.adapter.take()?;
        let events = adapter.update_if_active(|| self.access_update(false));
        self.access.adapter = Some(adapter);
        events
    }

    pub(super) fn run_access_requests(&mut self) {
        loop {
            let next = self
                .access
                .requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            let Some(request) = next else {
                return;
            };
            if self.run_access_request(&request) {
                return;
            }
        }
    }

    fn run_access_request(&mut self, request: &ActionRequest) -> bool {
        let local = request.target_node.0 as u32;
        if request.target_node != node_id(self.page(), local) {
            return false;
        }
        self.refresh_scene();
        if local >= LOCAL_RUN {
            if request.action == Action::ScrollIntoView {
                self.show_line((local - LOCAL_RUN) as usize);
            }
            return false;
        }
        let Some(id) = self
            .scene
            .items
            .iter()
            .filter_map(Item::control)
            .find(|&id| control_local(id) == local)
        else {
            return false;
        };
        match request.action {
            Action::Focus => self.focus_from_access(id),
            Action::Click => return self.click_from_access(id),
            Action::Expand if id == ControlId::LangBox && !self.lang_open => {
                self.focus = Some(id);
                self.activate(id);
            }
            Action::Collapse if id == ControlId::LangBox => self.close_languages(),
            Action::SetValue if id == ControlId::LangBox => {
                if let Some(ActionData::Value(v)) = request.data.as_ref()
                    && let Some(i) = LANGUAGES.iter().position(|(_, name)| **name == **v)
                {
                    self.activate(ControlId::LangItem(i as u8));
                }
            }
            _ => {}
        }
        false
    }

    fn focus_from_access(&mut self, id: ControlId) {
        match id {
            ControlId::LangItem(i) if self.lang_open => self.lang_hot = usize::from(i),
            ControlId::LangItem(_) => return,
            _ => {
                self.close_languages();
                self.refresh_scene();
                if !self.is_enabled(id) {
                    return;
                }
                self.focus = Some(id);
                self.show_focus = true;
            }
        }
        self.invalidate();
    }

    fn click_from_access(&mut self, id: ControlId) -> bool {
        if !matches!(id, ControlId::LangItem(_)) {
            self.close_languages();
            self.refresh_scene();
        }
        if !self.is_enabled(id) {
            return false;
        }
        if !matches!(id, ControlId::LangItem(_)) {
            self.focus = Some(id);
            self.show_focus = true;
        }
        self.activate(id);
        self.invalidate();
        self.access.adapter.is_none()
    }

    fn show_line(&mut self, run: usize) {
        let (Some(&line), Some(cache), Some(scroll)) = (
            self.access.run_lines.get(run),
            self.wrapped.as_ref(),
            self.scene.scroll,
        ) else {
            return;
        };
        let top = line as i32 * cache.line_h;
        let below = top + cache.line_h - scroll.viewport.h.floor() as i32;
        let to = if top < self.scroll_y {
            top
        } else {
            self.scroll_y.max(below)
        };
        self.scroll_by(to - self.scroll_y);
    }
}

fn close_group(
    (id, mut group, members, area): (NodeId, Node, Vec<NodeId>, RectF),
    out: &mut Vec<(NodeId, Node)>,
) -> NodeId {
    group.set_bounds(bounds(area));
    group.set_size_of_set(members.len());
    group.set_children(members);
    out.push((id, group));
    id
}

pub(super) fn enter() {
    DEPTH.set(DEPTH.get() + 1);
}

pub(super) fn leave(hwnd: HWND) {
    let depth = DEPTH.get() - 1;
    DEPTH.set(depth);
    if depth == 0 {
        // SAFETY: called on the UI thread after the message's own borrow of FluentApp has ended.
        let events = unsafe { app_from(hwnd) }.and_then(FluentApp::access_changes);
        raise(hwnd, events);
    }
}

pub(super) fn window_focus(hwnd: HWND, focused: bool) {
    // SAFETY: called on the UI thread before the message handler borrows FluentApp; the borrow ends in this statement.
    let events = unsafe { app_from(hwnd) }
        .and_then(|app| app.access.adapter.as_mut())
        .and_then(|a| a.update_window_focus_state(focused));
    raise(hwnd, events);
}

fn raise(hwnd: HWND, events: Option<QueuedEvents>) {
    let Some(events) = events else {
        return;
    };
    if std::panic::catch_unwind(AssertUnwindSafe(|| events.raise())).is_err() {
        // SAFETY: called on the UI thread with no other borrow of FluentApp in this frame.
        if let Some(app) = unsafe { app_from(hwnd) } {
            log_line(&app.ctx.home, "a screen reader event could not be sent");
        }
    }
}

pub(super) fn get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // SAFETY: called on the UI thread before the message handler borrows FluentApp; the borrow ends in this statement.
    let mut adapter = unsafe { app_from(hwnd) }?.access.adapter.take()?;
    let answer = adapter.handle_wm_getobject(wparam, lparam, &mut FirstTree(hwnd));
    // SAFETY: as above; the first tree has been built and its borrow has ended.
    if let Some(app) = unsafe { app_from(hwnd) } {
        app.access.adapter = Some(adapter);
    }
    answer.map(Into::into)
}

pub(super) fn disconnect(hwnd: HWND, app: &mut FluentApp) {
    app.access.active = false;
    app.access.sent.clear();
    drop(app.access.adapter.take());
    // SAFETY: hwnd is being destroyed on its own thread; a null provider tells UI Automation to let go of the window.
    unsafe {
        UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};

    use br_contracts::Edition;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE, VK_TAB};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, EVENT_OBJECT_FOCUS, GetMessageW, IsWindowVisible, MSG,
        PM_REMOVE, PeekMessageW, SendMessageW, WINEVENT_OUTOFCONTEXT,
        WINDOW_EX_STYLE, WM_CLOSE, WM_KEYDOWN, WM_SETFOCUS, WM_SYSKEYDOWN, WS_POPUP,
    };
    use windows::core::{BSTR, Interface, Ref, implement, w};

    use super::super::{CLASS_NAME, WM_APP_BYTES, WM_APP_DONE, WM_APP_STEP, register_class, tests::app};
    use super::*;
    use crate::cli::Action as Setup;
    use crate::error::InstallError;
    use crate::install::Outcome;
    use crate::progress::Step;

    const CHILD: &str = "BR_ACCESS_CHILD";
    const WM_FAIL: u32 = WM_APP + 0x100;

    #[test]
    #[ignore = "window process of the screen reader tests, started by them"]
    fn child_window() {
        let _why = br_testwhy::why!("tool: the screen reader tests start it as the process with the window");
        let Ok(kind) = std::env::var(CHILD) else {
            return;
        };
        let uninstall = kind == "uninstall";
        let mut a = Box::new(app(if uninstall { Setup::Uninstall } else { Setup::Install }, PageId::Language));
        a.page_ids = if uninstall {
            vec![PageId::UninstallConfirm, PageId::Progress, PageId::Finish]
        } else {
            vec![
                PageId::Language,
                PageId::Licence,
                PageId::SystemCheck,
                PageId::Models,
                PageId::Ready,
                PageId::Progress,
                PageId::Finish,
            ]
        };
        a.page_index = 0;
        a.worker_started = true;
        a.model.licence_found = true;
        a.model.edition = Edition::Full;
        a.licence_text = (0..300).map(|i| format!("Clause {i} of the licence")).collect::<Vec<_>>().join("\r\n");
        a.focus = a.default_focus();
        let hinstance = register_class().expect("class");
        let app_ptr = std::ptr::from_mut(&mut *a) as *const c_void;
        // SAFETY: the class is registered, the boxed app outlives the loop below, and the window is never shown.
        let hwnd = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), CLASS_NAME, w!("BetterRecall Setup"), WS_POPUP, -3000, -3000, 680, 500, None, None, Some(hinstance), Some(app_ptr))
        }
        .expect("window");
        a.hwnd = hwnd;
        a.access.connect(hwnd);
        // SAFETY: hwnd is live on this thread.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        println!("\nhwnd={}", hwnd.0 as isize);
        let mut msg = MSG::default();
        // SAFETY: a plain message loop on the thread that owns the window.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            if msg.message == WM_FAIL {
                let result: Result<Outcome, InstallError> = Err(InstallError::AlreadyRunning);
                let ptr = Box::into_raw(Box::new(result));
                // SAFETY: WM_APP_DONE takes ownership of the boxed result, as from the worker.
                unsafe { SendMessageW(hwnd, WM_APP_DONE, None, Some(LPARAM(ptr as isize))) };
                continue;
            }
            // SAFETY: msg came from GetMessageW above.
            unsafe { DispatchMessageW(&msg) };
        }
        assert!(a.access.adapter.is_none(), "the provider is let go with the window");
        println!("closed");
    }

    static FOCUSED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn on_focus(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
        FOCUSED.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn a_new_focus_is_announced() {
        let _why = br_testwhy::why!("0.8.0 Setup with a screen reader: moving the focus with Tab sent no event, so a screen reader stayed silent");
        let r = Reader::open("install");
        r.page("Language");
        r.send(WM_SETFOCUS, 0);
        // SAFETY: the callback is a static function; the hook only covers the test's own window process.
        let hook = unsafe {
            SetWinEventHook(EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS, None, Some(on_focus), r.child.id(), 0, WINEVENT_OUTOFCONTEXT)
        };
        assert!(!hook.is_invalid());
        for n in 1..=3 {
            r.key(VK_TAB.0);
            until("focus event", || {
                let mut msg = MSG::default();
                // SAFETY: drains this thread's own queue so that the hook callback runs.
                unsafe { let _ = PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE); }
                (FOCUSED.load(Ordering::Relaxed) >= n).then_some(())
            });
        }
        // SAFETY: hook was returned by SetWinEventHook on this thread.
        let _ = unsafe { UnhookWinEvent(hook) };
        r.close();
    }

    #[implement(IUIAutomationEventHandler)]
    struct Listener(Sender<String>);

    impl IUIAutomationEventHandler_Impl for Listener_Impl {
        fn HandleAutomationEvent(&self, e: Ref<IUIAutomationElement>, _: UIA_EVENT_ID) -> windows::core::Result<()> {
            // SAFETY: e is a live element passed by UI Automation for the length of this call.
            let (id, name) = unsafe { (e.ok()?.CurrentAutomationId()?, e.ok()?.CurrentName()?) };
            let _ = self.0.send(format!("live {id}: {name}"));
            Ok(())
        }
    }

    struct Reader {
        uia: IUIAutomation,
        root: IUIAutomationElement,
        hwnd: HWND,
        child: Child,
        out: BufReader<std::process::ChildStdout>,
        events: Receiver<String>,
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(start.elapsed() < Duration::from_secs(15), "no {what} within 15 s");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    impl Reader {
        fn open(kind: &str) -> Self {
            let mut child = Command::new(std::env::current_exe().expect("exe"))
                .args(["--exact", "wizard::ui::access::tests::child_window", "--ignored", "--nocapture"])
                .env(CHILD, kind)
                .stdout(Stdio::piped())
                .spawn()
                .expect("child");
            let mut out = BufReader::new(child.stdout.take().expect("stdout"));
            let mut hwnd = 0isize;
            while hwnd == 0 {
                let mut line = String::new();
                assert!(out.read_line(&mut line).expect("line") > 0, "the window process ended");
                if let Some(v) = line.trim().strip_prefix("hwnd=") {
                    hwnd = v.parse().expect("handle");
                }
            }
            let hwnd = HWND(hwnd as *mut c_void);
            let (tx, events) = channel();
            // SAFETY: standard COM calls on this thread; every interface pointer is owned by a wrapper.
            let (uia, root) = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).expect("uia");
                let root = until("root", || uia.ElementFromHandle(hwnd).ok());
                let live: IUIAutomationEventHandler = Listener(tx).into();
                uia.AddAutomationEventHandler(UIA_LiveRegionChangedEventId, &root, TreeScope_Subtree, None, &live).expect("live events");
                (uia, root)
            };
            Self { uia, root, hwnd, child, out, events }
        }

        fn all(&self) -> Vec<(String, String, UIA_CONTROLTYPE_ID)> {
            // SAFETY: read-only calls on owned interface pointers.
            unsafe {
                let list = self.root.FindAll(TreeScope_Descendants, &self.uia.ControlViewCondition().expect("cond")).expect("all");
                (0..list.Length().expect("len"))
                    .filter_map(|i| {
                        let e = list.GetElement(i).ok()?;
                        Some((e.CurrentAutomationId().ok()?.to_string(), e.CurrentName().ok()?.to_string(), e.CurrentControlType().ok()?))
                    })
                    .collect()
            }
        }

        fn try_find(&self, id: &str) -> Option<IUIAutomationElement> {
            // SAFETY: read-only calls on owned interface pointers.
            unsafe {
                let cond = self.uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &BSTR::from(id).into()).ok()?;
                self.root.FindFirst(TreeScope_Descendants, &cond).ok()
            }
        }

        fn find(&self, id: &str) -> IUIAutomationElement {
            until(id, || self.try_find(id))
        }

        fn name(&self, id: &str) -> String {
            // SAFETY: read-only call on an owned interface pointer.
            unsafe { self.find(id).CurrentName() }.map(|s| s.to_string()).unwrap_or_default()
        }

        fn enabled(&self, id: &str) -> bool {
            // SAFETY: read-only call on an owned interface pointer.
            unsafe { self.find(id).CurrentIsEnabled() }.is_ok_and(|b| b.as_bool())
        }

        fn pattern<T: Interface>(&self, id: &str, pattern: UIA_PATTERN_ID) -> T {
            // SAFETY: T is the interface documented for the pattern id at each call.
            unsafe { self.find(id).GetCurrentPatternAs(pattern) }.unwrap_or_else(|e| panic!("{id}: {e}"))
        }

        fn invoke(&self, id: &str) -> windows::core::Result<()> {
            // SAFETY: call on an owned interface pointer.
            unsafe { self.pattern::<IUIAutomationInvokePattern>(id, UIA_InvokePatternId).Invoke() }
        }

        fn select(&self, id: &str) {
            // SAFETY: calls on an owned interface pointer.
            unsafe {
                self.pattern::<IUIAutomationSelectionItemPattern>(id, UIA_SelectionItemPatternId).Select().expect("select");
            }
            until(id, || self.selected(id).then_some(()));
        }

        fn selected(&self, id: &str) -> bool {
            // SAFETY: read-only call on an owned interface pointer.
            unsafe {
                self.pattern::<IUIAutomationSelectionItemPattern>(id, UIA_SelectionItemPatternId).CurrentIsSelected()
            }
            .is_ok_and(|b| b.as_bool())
        }

        fn toggled(&self, id: &str) -> bool {
            // SAFETY: read-only call on an owned interface pointer.
            unsafe { self.pattern::<IUIAutomationTogglePattern>(id, UIA_TogglePatternId).CurrentToggleState() }
                .is_ok_and(|s| s == ToggleState_On)
        }

        fn toggle(&self, id: &str) {
            let before = self.toggled(id);
            // SAFETY: call on an owned interface pointer.
            unsafe { self.pattern::<IUIAutomationTogglePattern>(id, UIA_TogglePatternId).Toggle() }.expect("toggle");
            until(id, || (self.toggled(id) != before).then_some(()));
        }

        fn page(&self, page: &str) {
            until(page, || self.try_find(page));
            until(page, || self.try_find("Title").is_some().then_some(()));
        }

        fn send(&self, msg: u32, w: usize) {
            // SAFETY: plain messages without pointers to the test's own window.
            unsafe { SendMessageW(self.hwnd, msg, Some(WPARAM(w)), None) };
        }

        fn post(&self, msg: u32) {
            // SAFETY: a plain message without pointers to the test's own window.
            unsafe { PostMessageW(Some(self.hwnd), msg, WPARAM(0), LPARAM(0)) }.expect("post");
        }

        fn wait_event(&self, wanted: &str) {
            let mut seen = Vec::new();
            until(wanted, || {
                seen.extend(self.events.try_iter());
                if seen.iter().any(|e| e.starts_with(wanted)) {
                    return Some(());
                }
                None
            });
        }

        fn close(mut self) {
            self.post(WM_CLOSE);
            let start = Instant::now();
            let status = until("end of the window process", || self.child.try_wait().expect("wait"));
            assert!(status.success(), "{status}");
            assert!(start.elapsed() < Duration::from_secs(10));
            let mut rest = String::new();
            while self.out.read_line(&mut rest).is_ok_and(|n| n > 0) {}
            assert!(rest.contains("closed"), "{rest}");
        }

        fn everything_has_a_name(&self) {
            for (id, name, kind) in self.all() {
                if kind != UIA_GroupControlTypeId || !id.is_empty() {
                    assert!(!name.is_empty(), "{id} {kind:?} has no name");
                }
            }
        }
    }

    #[test]
    fn a_screen_reader_can_run_setup_from_start_to_error() {
        let _why = br_testwhy::why!("0.8.0 Setup with a screen reader: the window drew its own controls and UI Automation saw one empty window; every page has named controls with states, and actions pass the same checks as the mouse");
        let r = Reader::open("install");
        r.send(WM_SETFOCUS, 0);
        r.page("Language");
        r.everything_has_a_name();
        // SAFETY: calls on owned interface pointers.
        unsafe {
            let list: IUIAutomationExpandCollapsePattern = r.pattern("LangBox", UIA_ExpandCollapsePatternId);
            let value: IUIAutomationValuePattern = r.pattern("LangBox", UIA_ValuePatternId);
            assert_eq!("English", value.CurrentValue().expect("value").to_string());
            list.Expand().expect("expand");
            r.find("LangItem(3)");
            until("focus in the list", || (r.focused() == "LangItem(0)").then_some(()));
            r.everything_has_a_name();
            r.select_language("LangItem(3)");
            until("German", || (value.CurrentValue().ok()? == "Deutsch").then_some(()));
            assert_ne!("Next", r.name("Next"));
            value.SetValue(&BSTR::from("English")).expect("set");
            until("English", || (r.name("Next") == "Next").then_some(()));
        }
        r.invoke("ThemeToggle").expect("theme");

        r.invoke("Next").expect("next");
        r.page("Licence");
        r.everything_has_a_name();
        assert!(!r.enabled("Next"));
        assert!(r.invoke("Next").is_err(), "a disabled button refuses");
        // SAFETY: calls on owned interface pointers.
        unsafe {
            let text: IUIAutomationTextPattern = r.pattern("LicenceScroll", UIA_TextPatternId);
            let all = text.DocumentRange().expect("range").GetText(-1).expect("text").to_string();
            assert!(all.contains("Clause 0 of") && all.contains("Clause 299 of"));
            let bar: IUIAutomationRangeValuePattern = r.pattern("Scroll", UIA_RangeValuePatternId);
            let max = bar.CurrentMaximum().expect("max");
            assert!(max > 0.0);
            let last = text.DocumentRange().expect("range");
            last.MoveEndpointByRange(TextPatternRangeEndpoint_Start, &last, TextPatternRangeEndpoint_End).expect("end");
            last.ScrollIntoView(false).expect("into view");
            until("last line", || (bar.CurrentValue().ok()? == max).then_some(()));
            let first = text.DocumentRange().expect("range");
            first.MoveEndpointByRange(TextPatternRangeEndpoint_End, &first, TextPatternRangeEndpoint_Start).expect("start");
            first.ScrollIntoView(true).expect("into view");
            until("first line", || (bar.CurrentValue().ok()? == 0.0).then_some(()));
        }
        r.toggle("LicenceAccept");
        until("Next on", || r.enabled("Next").then_some(()));

        r.invoke("Next").expect("next");
        r.page("SystemCheck");
        r.everything_has_a_name();
        r.select("EditionLite");
        assert!(!r.selected("EditionFull"));
        r.select("EditionFull");
        r.invoke("Next").expect("next");
        r.page("Models");
        r.everything_has_a_name();
        r.select("ModelsLater");
        r.invoke("Next").expect("next");
        r.page("Ready");
        r.everything_has_a_name();
        r.toggle("ReadyStart");
        r.invoke("Next").expect("next");

        r.page("Progress");
        r.everything_has_a_name();
        for _ in r.events.try_iter() {}
        r.send(WM_APP_STEP, Step::DownloadingModels as usize);
        for pos in 0..=1000 {
            r.send(WM_APP_BYTES, pos);
        }
        // SAFETY: calls on owned interface pointers.
        unsafe {
            let bar: IUIAutomationRangeValuePattern = r.pattern("ProgressBar", UIA_RangeValuePatternId);
            until("full bar", || (bar.CurrentValue().ok()? == 100.0).then_some(()));
        }
        r.wait_event("live Status");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(0, r.events.try_iter().filter(|e| e.starts_with("live")).count(), "progress is not read out step by step");

        r.post(WM_FAIL);
        r.page("Finish");
        r.wait_event("live Status");
        r.everything_has_a_name();
        assert_eq!(strings::FINISH_HEADER_ERROR, r.name("Title"));
        r.close();
    }

    impl Reader {
        fn select_language(&self, id: &str) {
            // SAFETY: call on an owned interface pointer.
            unsafe { self.pattern::<IUIAutomationSelectionItemPattern>(id, UIA_SelectionItemPatternId).Select() }.expect("select");
        }

        fn focused(&self) -> String {
            let find = || -> windows::core::Result<String> {
                // SAFETY: read-only calls on owned interface pointers.
                unsafe {
                    let cond = self.uia.CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &true.into())?;
                    Ok(self.root.FindFirst(TreeScope_Descendants, &cond)?.CurrentAutomationId()?.to_string())
                }
            };
            find().unwrap_or_default()
        }

        fn key(&self, vk: u16) {
            self.send(WM_KEYDOWN, usize::from(vk));
        }
    }

    #[test]
    fn deleting_data_needs_the_tick_from_a_screen_reader_too() {
        let _why = br_testwhy::why!("0.8.0 Setup with a screen reader: requests run on the window's thread through the same checks as mouse and keyboard, so data cannot be deleted without the tick, and the warning is announced");
        let r = Reader::open("uninstall");
        r.page("UninstallConfirm");
        r.everything_has_a_name();
        assert!(r.enabled("Next"));
        r.select("UninstallDelete");
        r.wait_event("live Warning");
        until("Next off", || (!r.enabled("Next")).then_some(()));
        assert!(r.invoke("Next").is_err());
        assert!(!r.toggled("UninstallUnderstand"));
        r.toggle("UninstallUnderstand");
        until("Next on", || r.enabled("Next").then_some(()));
        r.toggle("UninstallUnderstand");
        let stale = r.pattern::<IUIAutomationInvokePattern>("Next", UIA_InvokePatternId);
        // SAFETY: call on an owned interface pointer.
        assert!(unsafe { stale.Invoke() }.is_err());
        assert!(r.try_find("Progress").is_none());
        r.close();
    }

    #[test]
    fn every_control_is_reached_with_the_keyboard() {
        let _why = br_testwhy::why!("0.8.0 Setup with a screen reader: Tab reaches every enabled control of a page, Alt+Down opens the language list, and the focus a screen reader sees follows the keys");
        let r = Reader::open("install");
        r.send(WM_SETFOCUS, 0);
        r.page("Language");
        assert_eq!("LangBox", r.focused());
        r.send(WM_SYSKEYDOWN, usize::from(super::super::VK_DOWN.0));
        r.find("LangItem(0)");
        r.key(super::super::VK_ESCAPE.0);
        until("closed list", || r.try_find("LangItem(0)").is_none().then_some(()));
        for page in ["Language", "Licence", "SystemCheck", "Models", "Ready"] {
            r.page(page);
            if page == "Licence" {
                assert_eq!("LicenceAccept", r.focused());
                r.key(VK_SPACE.0);
            }
            // SAFETY: read-only calls on owned interface pointers.
            let wanted: Vec<String> = unsafe {
                let on = r.uia.CreatePropertyCondition(UIA_IsKeyboardFocusablePropertyId, &true.into()).expect("cond");
                let list = r.root.FindAll(TreeScope_Descendants, &on).expect("all");
                (0..list.Length().expect("len")).map(|i| list.GetElement(i).expect("e").CurrentAutomationId().expect("id").to_string()).collect()
            };
            assert!(wanted.len() >= 3, "{wanted:?}");
            let mut seen = Vec::new();
            for _ in &wanted {
                r.key(VK_TAB.0);
                seen.push(r.focused());
            }
            for id in &wanted {
                assert!(seen.contains(id), "{id} is not reached on {page}: {seen:?}");
            }
            while r.focused() != "Next" {
                r.key(VK_TAB.0);
            }
            if page != "Ready" {
                r.key(VK_RETURN.0);
            }
        }
        r.close();
    }

    #[test]
    fn closing_the_window_while_a_reader_walks_it_is_safe() {
        let _why = br_testwhy::why!("0.8.0 Setup with a screen reader: requests come from other threads while pages change and the window closes; no deadlock, no crash, and an old element says that it is gone");
        for _ in 0..5 {
            let r = Reader::open("install");
            r.page("Language");
            let stop = Arc::new(AtomicBool::new(false));
            let read = Arc::new(AtomicUsize::new(0));
            let hwnd = r.hwnd.0 as isize;
            let walkers: Vec<_> = (0..3)
                .map(|_| {
                    let (stop, read) = (Arc::clone(&stop), Arc::clone(&read));
                    std::thread::spawn(move || {
                        // SAFETY: COM calls on interface pointers owned by this thread; errors are expected once the window is gone.
                        unsafe {
                            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).expect("uia");
                            let cond = uia.ControlViewCondition().expect("cond");
                            while !stop.load(Ordering::Relaxed) {
                                if let Ok(root) = uia.ElementFromHandle(HWND(hwnd as *mut c_void))
                                    && let Ok(list) = root.FindAll(TreeScope_Descendants, &cond)
                                {
                                    for i in 0..list.Length().unwrap_or(0) {
                                        if list.GetElement(i).and_then(|e| e.CurrentName()).is_ok() {
                                            read.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                }
                            }
                        }
                    })
                })
                .collect();
            let old = r.find("Next");
            for _ in 0..10 {
                r.send(WM_KEYDOWN, usize::from(VK_TAB.0));
                r.send(WM_KEYDOWN, usize::from(super::super::VK_DOWN.0));
            }
            until("names", || (read.load(Ordering::Relaxed) > 100).then_some(()));
            r.close();
            stop.store(true, Ordering::Relaxed);
            for w in walkers {
                w.join().expect("walker");
            }
            // SAFETY: a call on an owned interface pointer whose window is gone.
            assert!(unsafe { old.CurrentName() }.is_err());
        }
    }

    #[test]
    fn the_picture_of_the_tour_has_its_description_s26_d9() {
        let _why = br_testwhy::why!("sweep 26 D9: the tour shown during an installation has a description for each picture, but a screen reader never got it; the picture is an image with that text");
        let mut a = app(Setup::Install, PageId::Progress);
        let tour = crate::wizard::tour_player::TourPlayer::for_test();
        let alt = t(&tour.slide().alt).to_string();
        assert!(!alt.trim().is_empty());
        a.tour = Some(tour);
        a.access.active = true;
        a.refresh_scene();
        let (nodes, _) = a.access_tree();
        let image = nodes.iter().find(|n| n.1.role() == Role::Image).expect("an image");
        assert_eq!(Some(alt.as_str()), image.1.label());
    }
}
