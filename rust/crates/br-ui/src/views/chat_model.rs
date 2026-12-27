// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of `src/BetterRecall.UI/Logic/ChatViewModel.cs`: one chat's messages, the streamed turn in flight, and the
//! approval card the agent raises before captures leave the PC.

use std::time::{Duration, Instant};

use br_contracts::{AiDefaults, AiShare, ChatApprovalItem, ChatEvent, ChatStep, ChatWork, RemovedEvent};
use chrono::{DateTime, Utc};

use crate::agent::convert::{to_ui_ai_usage, to_ui_chat_source};
use crate::i18n::{tr, trf};
use crate::mock::{AiSettings, Settings, AiUsage, ChatDetail, ChatMessage, format_date_time_g, format_short_time};

#[derive(Clone)]
pub struct ApprovalRow {
    pub item: ChatApprovalItem,
    pub include: bool,
    pub thumb: Option<crate::views::templates::SharedImage>,
}

pub type Route = (String, String, String);

pub fn route(ai: &AiSettings) -> Route {
    let c = br_contracts::AiSettings {
        provider: ai.provider.clone(),
        endpoint: ai.endpoint.clone(),
        model: ai.model.clone(),
        local_api: ai.local_api.clone(),
        ..Default::default()
    };
    (
        AiDefaults::chat_provider(&c).to_string(),
        AiDefaults::effective_model(&c),
        AiDefaults::effective_endpoint(&c),
    )
}

#[derive(Default)]
pub struct ChatModel {
    pub chat_id: Option<String>,
    pub title: String,
    pub messages: Vec<ChatMessage>,
    writing: bool,
    worked: Duration,
    since: Option<Instant>,
    pub bypass: bool,
    pub busy: bool,
    pub approval: Vec<ApprovalRow>,
    pub approval_token: Option<String>,
    pub approval_share: Option<String>,
    pub approval_notice: Option<String>,
    pub warning: Option<String>,
    pub error_text: Option<String>,
    pub error_code: Option<String>,
    pub retry_at: Option<DateTime<Utc>>,
    pub usage: Option<AiUsage>,
    pub last_question: Option<String>,
    pub generation: u64,
    pub shared: Option<String>,
    pub shared_with: Option<Route>,
    open_ticket: u64,
    turn_open: bool,
}

impl ChatModel {
    pub fn sends_more_than_shared_now(&self, s: &Settings) -> bool {
        let ai = &s.ai;
        let rank = |s: &str| AiShare::rank(Some(s));
        let mut now = rank(&ai.share);
        if (ai.provider == AiDefaults::LOCAL && !ai.local_vision)
            || !crate::views::edition::is_on(br_contracts::Feature::ImageTools, s)
        {
            now = now.min(rank(AiShare::TEXT));
        }
        self.shared.as_deref().is_some_and(|s| rank(s) > now)
            && self.shared_with.as_ref().is_none_or(|r| *r == route(ai))
    }

    pub fn bind_route(&mut self, now: Route) {
        self.shared_with = Some(now);
    }

    pub fn route_to_refetch(&mut self, now: Route) -> Option<String> {
        if self.busy || self.has_approval() || self.shared_with.as_ref().is_none_or(|r| *r == now) {
            return None;
        }
        let id = self.chat_id.clone()?;
        self.shared = None;
        self.shared_with = Some(now);
        Some(id)
    }

    pub fn refetched(&mut self, id: &str, asked: &Route, shared: Option<String>, bypass: bool) {
        if !self.busy && self.chat_id.as_deref() == Some(id) && self.shared_with.as_ref() == Some(asked) {
            self.shared = shared;
            self.bypass = bypass;
        }
    }

    pub fn has_approval(&self) -> bool {
        !self.approval.is_empty()
    }

    pub fn can_send(&self) -> bool {
        !self.busy && !self.has_approval()
    }

    pub fn begin_send(&mut self, question: &str) {
        self.open_ticket += 1;
        self.warning = None;
        self.clear_error();
        self.last_question = Some(question.to_string());
        let now = Utc::now();
        self.messages.push(ChatMessage {
            seq: self.messages.len() + 1,
            ts: now,
            role: "user".to_string(),
            text: question.to_string(),
            sources: Vec::new(),
            work: ChatWork::default(),
        });
        self.messages.push(ChatMessage {
            seq: self.messages.len() + 1,
            ts: now,
            role: "assistant".to_string(),
            text: String::new(),
            sources: Vec::new(),
            work: ChatWork::default(),
        });
        self.writing = false;
        self.worked = Duration::ZERO;
        self.since = Some(Instant::now());
        self.turn_open = true;
        self.busy = true;
    }

    fn last_assistant(&mut self) -> Option<&mut ChatMessage> {
        self.messages.iter_mut().rev().find(|m| m.role == "assistant")
    }

    // LOCK: generation fence drops stale streaming chat events from superseded or cancelled turns.
    pub fn handle_at(&mut self, generation: u64, e: &ChatEvent) -> bool {
        if generation != self.generation {
            return false;
        }
        self.handle(e);
        true
    }

    pub fn handle(&mut self, e: &ChatEvent) {
        match e.event_type.as_str() {
            "start" => {
                if let Some(id) = &e.chat_id {
                    self.chat_id = Some(id.clone());
                }
                self.set_shared(e.share.clone());
            }
            "search" | "step" => {
                self.writing = false;
                let step = e.step.clone().unwrap_or_else(|| ChatStep {
                    kind: ChatStep::SEARCH.to_string(),
                    text: e.query.clone().unwrap_or_default(),
                    ..ChatStep::default()
                });
                if let Some(a) = self.last_assistant() {
                    a.work.steps.push(step);
                }
            }
            "found" => {
                if let (Some(step), Some(last)) = (e.step.clone(), self.last_assistant().and_then(|a| a.work.steps.last_mut())) {
                    *last = step;
                }
            }
            "text" => {
                let add = e.text.clone().unwrap_or_default();
                if let Some(a) = self.last_assistant() {
                    a.text.push_str(&add);
                    self.writing = true;
                }
            }
            "warning" => self.warning = e.text.clone(),
            "approval" => {
                self.approval = e
                    .items
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|item| ApprovalRow { item, include: true, thumb: None })
                    .collect();
                self.approval_token = e.token.clone();
                self.approval_share = e.share.clone();
                self.approval_notice = e.text.clone();
                self.pause_timer();
                self.busy = false;
            }
            "sources" => {
                if let Some(srcs) = e.sources.clone()
                    && let Some(a) = self.last_assistant()
                {
                    a.sources.extend(srcs.into_iter().map(to_ui_chat_source));
                }
            }
            "done" => {
                self.shared = e.share.clone();
                self.turn_open = false;
                self.busy = false;
                self.end_timer(e.ms);
                if let Some(u) = e.usage.clone() {
                    self.usage = Some(to_ui_ai_usage(u));
                }
            }
            "error" => {
                self.busy = false;
                self.since = None;
                self.error_text = e.text.clone();
                self.error_code = e.code.clone();
                self.retry_at = e.retry_at;
                self.drop_open_turn();
                self.turn_open = false;
            }
            _ => {}
        }
    }

    fn set_shared(&mut self, level: Option<String>) {
        self.shared = level;
        self.shared_with = None;
    }

    fn drop_open_turn(&mut self) {
        let n = self.messages.len();
        if self.turn_open
            && n >= 2
            && self.messages[n - 1].role == "assistant"
            && self.messages[n - 2].role == "user"
        {
            self.messages.truncate(n - 2);
        }
    }

    pub fn stopped(&mut self) {
        self.busy = false;
        self.turn_open = false;
        self.end_timer(None);
    }

    fn pause_timer(&mut self) {
        self.worked = self.elapsed();
        self.since = None;
    }

    fn end_timer(&mut self, ms: Option<i64>) {
        self.pause_timer();
        let ms = ms.unwrap_or_else(|| i64::try_from(self.worked.as_millis()).unwrap_or(i64::MAX));
        if let Some(a) = self.last_assistant() {
            a.work.ms = ms;
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.worked + self.since.map_or(Duration::ZERO, |t| t.elapsed())
    }

    pub fn activity(&self) -> Option<String> {
        if !self.busy {
            return None;
        }
        let step = self.messages.iter().rev().find(|m| m.role == "assistant").and_then(|m| m.work.steps.last());
        Some(match step.filter(|s| s.found.is_none()) {
            _ if self.writing => tr("Writing the answer").to_string(),
            Some(s) => step_running(s),
            None => tr("Thinking").to_string(),
        })
    }

    pub fn removed_ids(&self) -> Vec<String> {
        self.approval.iter().filter(|r| !r.include).map(|r| r.item.id.clone()).collect()
    }

    pub fn clear_approval(&mut self) {
        self.approval.clear();
        self.approval_token = None;
        self.approval_share = None;
        self.approval_notice = None;
    }

    pub fn clear_error(&mut self) {
        self.error_text = None;
        self.error_code = None;
        self.retry_at = None;
    }

    pub fn load(&mut self, d: ChatDetail) {
        self.generation += 1;
        self.chat_id = Some(d.chat.id);
        self.title = d.chat.title;
        self.messages = d.messages;
        self.set_shared(d.shared);
        self.clear_approval();
        self.warning = None;
        self.clear_error();
        self.bypass = d.bypass;
        self.since = None;
        self.busy = false;
        self.turn_open = false;
    }

    pub fn answer_approval(&mut self) {
        self.open_ticket += 1;
        self.clear_approval();
        self.writing = false;
        self.since = Some(Instant::now());
        self.busy = true;
    }

    pub fn begin_open(&mut self) -> u64 {
        self.open_ticket += 1;
        self.open_ticket
    }

    pub fn is_current_open(&self, ticket: u64) -> bool {
        ticket == self.open_ticket
    }

    pub fn load_if_current(&mut self, ticket: u64, d: ChatDetail) -> bool {
        if !self.is_current_open(ticket) {
            return false;
        }
        self.load(d);
        true
    }

    pub fn reset(&mut self) {
        self.open_ticket += 1;
        self.generation += 1;
        self.chat_id = None;
        self.title.clear();
        self.messages.clear();
        self.set_shared(None);
        self.clear_approval();
        self.warning = None;
        self.clear_error();
        self.bypass = false;
        self.since = None;
        self.busy = false;
        self.turn_open = false;
        self.last_question = None;
    }

    pub fn apply_removed(&mut self, e: &RemovedEvent) -> bool {
        if e.truncated || e.reason == "all" {
            let had = !self.messages.is_empty()
                || self.has_approval()
                || self.chat_id.is_some()
                || self.busy;
            self.reset();
            return had;
        }
        let matches = crate::agent::removed_match(e);
        if self.messages.iter().any(|m| m.sources.iter().any(|s| matches(&s.id, s.ts))) {
            self.reset();
            return true;
        }
        if !self.approval.iter().any(|a| matches(&a.item.id, a.item.ts)) {
            return false;
        }
        self.clear_approval();
        self.drop_open_turn();
        self.turn_open = false;
        self.busy = false;
        true
    }

    pub fn error_display(&self) -> Option<(String, String)> {
        let text = self.error_text.as_deref().filter(|t| !t.is_empty())?;
        let code = self.error_code.as_deref().unwrap_or("").to_ascii_lowercase();
        let title = match code.as_str() {
            "auth" => "Authentication failed",
            "quota" => "Quota exceeded",
            "rate" => "Rate limit reached",
            "overloaded" => "Service overloaded",
            "context" => "Context limit exceeded",
            "model" => "Model error",
            "offline" => "Provider unreachable",
            "timeout" => "Request timed out",
            "budget" => "Daily budget reached",
            "refused" => "Request refused",
            "locked" => "BetterRecall is locked",
            "stopped" => "Answer stopped",
            _ => "Chat error",
        };
        let mut msg = match code.as_str() {
            "locked" => tr("Unlock BetterRecall, then ask again.").to_string(),
            "stopped" => tr("The answer was stopped because BetterRecall was locked, the chat or captures it quoted were deleted, or AI was turned off.").to_string(),
            _ => text.to_string(),
        };
        if let Some(r) = self.retry_at {
            msg.push_str(&trf(" Try again after {0}", &[&format_short_time(r)]));
        }
        Some((tr(title).to_string(), msg))
    }
}

fn step_running(s: &ChatStep) -> String {
    match s.kind.as_str() {
        ChatStep::TIMELINE => tr("Looking at the apps you used").to_string(),
        ChatStep::TRANSCRIPT => tr("Reading what was said").to_string(),
        ChatStep::IMAGES => tr("Looking at screenshots").to_string(),
        _ => trf("Searching your history for \"{0}\"", &[&s.text]),
    }
}

pub fn step_done(s: &ChatStep) -> String {
    let what = match s.kind.as_str() {
        ChatStep::TIMELINE => tr("Apps you used").to_string(),
        ChatStep::TRANSCRIPT => tr("What was said").to_string(),
        ChatStep::IMAGES => tr("Screenshots").to_string(),
        _ => return trf("Searched for \"{0}\"", &[&s.text]),
    };
    let app = Some(s.text.clone()).filter(|a| !a.is_empty());
    let when = s.from.zip(s.to).map(|(a, b)| {
        let same_day = a.with_timezone(&chrono::Local).date_naive() == b.with_timezone(&chrono::Local).date_naive();
        let end = if same_day { format_short_time(b) } else { format_date_time_g(b) };
        format!("{} \u{2013} {end}", format_date_time_g(a))
    });
    std::iter::once(what).chain(app).chain(when).collect::<Vec<_>>().join(" \u{b7} ")
}

pub fn step_found(s: &ChatStep) -> Option<String> {
    s.found.map(|n| if n == 0 { tr("nothing found").to_string() } else { crate::i18n::trn(i64::from(n), "1 found", "{0} found") })
}

pub fn work_title(w: &ChatWork) -> &'static str {
    match w.steps.as_slice() {
        [] => tr("Answered"),
        _ => tr("Looked through your history"),
    }
}

pub fn work_time(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 { trf("{0}s", &[&s]) } else { trf("{0}m {1}s", &[&(s / 60), &(s % 60)]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(t: &str) -> ChatEvent {
        serde_json::from_value(serde_json::json!({ "type": t })).unwrap()
    }

    fn ev_with(t: &str, extra: serde_json::Value) -> ChatEvent {
        let mut v = serde_json::json!({ "type": t });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn streamed_turn_builds_the_answer_and_ends_on_done() {
        let _why = br_testwhy::why!("documented: ChatModel tracks Ask ChatEvent SSE streams (start, search, text, done) and blocks overlapping sends while busy (agents.md 2.2, 3.6)");
        let mut m = ChatModel::default();
        m.begin_send("what did I read?");
        assert!(m.busy && !m.can_send());
        m.handle(&ev_with("start", serde_json::json!({"chatId": "c1"})));
        m.handle(&ev_with("search", serde_json::json!({"query": "invoice"})));
        assert_eq!(m.activity().as_deref(), Some("Searching your history for \"invoice\""));
        m.handle(&ev_with("text", serde_json::json!({"text": "Acme "})));
        m.handle(&ev_with("text", serde_json::json!({"text": "invoice"})));
        assert_eq!(m.activity().as_deref(), Some("Writing the answer"));
        m.handle(&ev("done"));
        assert_eq!(m.chat_id.as_deref(), Some("c1"));
        assert_eq!(m.messages.last().unwrap().text, "Acme invoice");
        assert!(!m.busy && m.can_send());
    }

    #[test]
    fn lower_share_level_is_named_while_older_content_is_sent_d2() {
        let _why = br_testwhy::why!("D-2: after lowering the share level a chat still sent content shared at the higher level without saying so; sends_more_than_shared_now shows the notice");
        let mut s = Settings::default();
        s.ai.share = "textImages".into();
        let mut m = ChatModel::default();
        m.begin_send("q");
        m.handle(&ev("start"));
        m.bind_route(route(&s.ai));
        m.handle(&ev_with("done", serde_json::json!({"share": "text"})));
        assert!(!m.sends_more_than_shared_now(&s));
        s.ai.share = "text".into();
        assert!(!m.sends_more_than_shared_now(&s));
        s.ai.share = "metadata".into();
        assert!(m.sends_more_than_shared_now(&s));
        let mut other = s.clone();
        other.ai.model = "another".into();
        assert!(!m.sends_more_than_shared_now(&other), "another model starts fresh");
        m.handle(&ev("start"));
        assert!(!m.sends_more_than_shared_now(&s));
        m.shared = Some("textImages".into());
        m.shared_with = None;
        let mut local = Settings::default();
        local.ai.provider = "local".into();
        local.ai.share = "textImages".into();
        local.ai.local_vision = false;
        assert!(m.sends_more_than_shared_now(&local));
        m.reset();
        assert!(!m.sends_more_than_shared_now(&local));
    }

    #[test]
    fn share_notice_follows_the_model_the_agent_uses_u3_u4_u5() {
        let _why = br_testwhy::why!("U3-U5: the share notice was missing or false after a model change during an answer, for a default model or endpoint written out, and after a change to Lite; the route follows the rules of the agent and is asked again when it changes");
        let mut s = Settings::default();
        s.ai.share = "metadata".into();
        let mut m = ChatModel { chat_id: Some("c".into()), shared: Some("text".into()), ..ChatModel::default() };
        m.bind_route(route(&s.ai));
        s.ai.model = AiDefaults::model(&s.ai.provider).to_string();
        s.ai.endpoint = format!("{}/", AiDefaults::endpoint(&s.ai.provider));
        assert!(m.sends_more_than_shared_now(&s), "the same model and endpoint, written out");
        assert_eq!(None, m.route_to_refetch(route(&s.ai)));

        let first = route(&s.ai);
        m.begin_send("q");
        m.handle(&ev("start"));
        m.bind_route(first.clone());
        s.ai.model = "another".into();
        let other = route(&s.ai);
        assert_eq!(None, m.route_to_refetch(other.clone()), "not during an answer");
        m.handle(&ev_with("done", serde_json::json!({"share": "text"})));
        assert!(!m.sends_more_than_shared_now(&s));
        assert_eq!(Some("c".to_string()), m.route_to_refetch(other.clone()));
        assert_eq!(None, m.route_to_refetch(other.clone()), "asked once");
        m.refetched("c", &first, Some("text".into()), false);
        assert_eq!(None, m.shared, "an answer for the older model is dropped");
        m.refetched("c", &other, Some("text".into()), false);
        assert!(m.sends_more_than_shared_now(&s));

        s.ai.share = "textImages".into();
        m.shared = Some("textImages".into());
        assert!(!m.sends_more_than_shared_now(&s));
        s.inference.edition = "lite".into();
        assert!(m.sends_more_than_shared_now(&s));
    }

    #[test]
    fn error_drops_the_open_turn_and_keeps_the_question() {
        let _why = br_testwhy::why!("documented: Ask ChatEvent error (locked) drops the open turn, localizes the message, and preserves the user's question (agents.md 2.2)");
        let mut m = ChatModel::default();
        m.begin_send("q");
        m.handle(&ev_with("error", serde_json::json!({"code": "locked", "text": "Store is locked."})));
        assert!(m.messages.is_empty());
        assert_eq!(m.last_question.as_deref(), Some("q"));
        let (title, msg) = m.error_display().unwrap();
        assert_eq!(title, "BetterRecall is locked");
        assert_eq!(msg, "Unlock BetterRecall, then ask again.");
    }

    #[test]
    fn approval_blocks_sending_and_reports_unticked_items() {
        let _why = br_testwhy::why!("documented: cloud Ask share-approval gate blocks sending until confirmed and reports unticked capture IDs to exclude (agents.md 2.2, 3.6)");
        let mut m = ChatModel::default();
        m.begin_send("q");
        let items = serde_json::json!({
            "token": "tok",
            "share": "text",
            "items": [
                {"id": "a", "ts": "2026-11-28T08:00:00Z", "kind": "screen", "app": "x.exe", "title": "t", "site": "", "text": "hello"},
                {"id": "b", "ts": "2026-11-28T08:01:00Z", "kind": "screen", "app": "x.exe", "title": "t", "site": "", "text": "world"}
            ]
        });
        m.handle(&ev_with("approval", items));
        assert!(m.has_approval() && !m.busy && !m.can_send());
        m.approval[1].include = false;
        assert_eq!(m.removed_ids(), vec!["b".to_string()]);
    }

    #[test]
    fn late_events_of_a_reset_chat_are_ignored() {
        let _why = br_testwhy::why!("documented: resetting Ask on lock or purge increments generation so late streaming events cannot repopulate cleared messages (agents.md 3.6)");
        let mut m = ChatModel::default();
        m.begin_send("q");
        let generation = m.generation;
        m.reset();
        assert!(!m.handle_at(generation, &ev_with("text", serde_json::json!({"text": "late"}))));
        assert!(m.messages.is_empty());
    }

    #[test]
    fn asking_again_drops_a_chat_that_is_still_opening() {
        let _why = br_testwhy::why!("D25: a chat that loaded late stopped the running answer; a newer open, a new question or an answered share request makes the older ticket stale");
        let mut m = ChatModel::default();
        let first = m.begin_open();
        let second = m.begin_open();
        assert!(!m.is_current_open(first));
        assert!(m.is_current_open(second));
        m.begin_send("q");
        assert!(!m.is_current_open(second));
        let third = m.begin_open();
        m.answer_approval();
        assert!(!m.is_current_open(third));
        assert!(m.busy);
    }
}
