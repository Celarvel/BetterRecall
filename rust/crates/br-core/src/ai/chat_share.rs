// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Conservative text redactor and `ChatShareGate` (`ChatShare.cs`).

use br_contracts::{
    AiShare, CaptureDetail, CaptureKind, ChatApprovalItem, ChatSource, SearchHit, ThumbData,
};
use std::sync::OnceLock;

use chrono::Local;
use fancy_regex::Regex;
use serde_json::Value;

use crate::ai::cloud_describer::{DescribeRedactor, OutgoingImage};
use crate::cancel::CancelToken;
use crate::log::Log;
use crate::text_redaction::{
    LabelHits, RedactionOptions, char_byte_map, label_spans, merge, string_spans,
};

pub trait TextRedactor: Send + Sync {
    fn redact(&self, text: &str) -> String;

    fn spans(&self, text: &str) -> Vec<(usize, usize)>;
}

pub struct BasicTextRedactor;

impl BasicTextRedactor {
    pub const MASK: &'static str = "[redacted]";

    const SHARED: RedactionOptions = RedactionOptions {
        emails: false,
        names: false,
        addresses: false,
        ..RedactionOptions::ALL
    };

    // PRIVACY: the last check before text leaves the PC uses every capture pattern whatever the user's switches are, plus URL paths and user info, all e-mails, long digit runs and token shapes.
    fn all_spans(text: &str) -> Vec<(usize, usize)> {
        let p = patterns();
        let mut hits = Self::shared_spans(text);
        for c in p.labelled.captures_iter(text).flatten() {
            if let (Some(label), Some(all)) = (c.get(1), c.get(0)) {
                hits.push((label.end(), all.end()));
            }
        }
        for c in p.url.captures_iter(text).flatten() {
            if let Some(head) = c.get(1)
                && let Some(at) = head.as_str().find("://")
                && let Some(host_at) = head.as_str()[at + 3..].rfind('@')
            {
                let from = head.start() + at + 3;
                hits.push((from, from + host_at));
            }
            if let Some(tail) = c.get(2)
                && tail.as_str().chars().count() > 1
            {
                hits.push((tail.start() + 1, tail.end()));
            }
        }
        let mut hits = merge(&hits, text.len());
        let emails = RedactionOptions {
            emails: true,
            ..RedactionOptions::NONE
        };
        Self::add_in_gaps(text, &mut hits, |gap| byte_spans(gap, &string_spans(gap, emails)));
        Self::add_in_gaps(text, &mut hits, |gap| found(&p.iban, gap));
        Self::add_in_gaps(text, &mut hits, |gap| {
            found(&p.digits, gap)
                .into_iter()
                .filter(|&(s, e)| {
                    let m = &gap[s..e];
                    let hour = gap[e..].starts_with(':').then(|| m.rsplit_once(' ')).flatten();
                    !is_date(p, m)
                        && !hour.is_some_and(|(day, h)| h.len() <= 2 && is_date(p, day)) && m.chars().filter(|c| c.is_numeric()).count() >= 8
                })
                .collect()
        });
        Self::add_in_gaps(text, &mut hits, |gap| found(&p.token_like, gap));
        hits
    }

    fn shared_spans(text: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = 0usize;
        let mut label = LabelHits::default();
        for raw in text.split_inclusive('\n') {
            let line = raw.trim_end_matches(['\n', '\r']);
            if !line.trim().is_empty() {
                let mut spans = string_spans(line, Self::SHARED);
                spans.extend(label.next_spans(line));
                label = label_spans(line, Self::SHARED);
                spans.extend_from_slice(&label.spans);
                out.extend(
                    byte_spans(line, &spans)
                        .into_iter()
                        .filter(|&(s, _)| !line[s..].starts_with(Self::MASK))
                        .map(|(s, e)| (at + s, at + e)),
                );
            }
            at += raw.len();
        }
        out
    }

    fn add_in_gaps(
        text: &str,
        hits: &mut Vec<(usize, usize)>,
        find: impl Fn(&str) -> Vec<(usize, usize)>,
    ) {
        let mut more = Vec::new();
        let mut at = 0usize;
        for &(s, e) in hits.iter().chain(&[(text.len(), text.len())]) {
            if s > at {
                more.extend(find(&text[at..s]).into_iter().map(|(a, b)| (at + a, at + b)));
            }
            at = e;
        }
        hits.extend(more);
        *hits = merge(hits, text.len());
    }
}

impl TextRedactor for BasicTextRedactor {
    fn redact(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut at = 0usize;
        for (s, e) in Self::all_spans(text) {
            out.push_str(&text[at..s]);
            out.push_str(Self::MASK);
            at = e;
        }
        out.push_str(&text[at..]);
        patterns().bare_slash.replace_all(&out, "$1").into_owned()
    }

    fn spans(&self, text: &str) -> Vec<(usize, usize)> {
        Self::all_spans(text)
    }
}

impl BasicTextRedactor {
    // PRIVACY: hides what `checked` hides for AI Ask, also a value split over two lines, but keeps the line breaks of the text.
    fn share_spans(text: &str) -> Vec<(usize, usize)> {
        let first = Self::all_spans(text);
        let mut joined = String::with_capacity(text.len());
        let mut parts: Vec<(usize, usize, usize)> = Vec::with_capacity(text.len());
        let mut hidden = first.iter().peekable();
        let mut skip_to = 0;
        let mut in_space = false;
        for (at, c) in text.char_indices() {
            if at < skip_to {
                continue;
            }
            let end = at + c.len_utf8();
            if let Some(&(_, e)) = hidden.next_if(|&&(s, _)| s <= at) {
                parts.push((joined.len(), at, e));
                joined.push_str(Self::MASK);
                skip_to = e;
                in_space = false;
            } else if c.is_whitespace() {
                match parts.last_mut() {
                    Some(p) if in_space => p.2 = end,
                    _ => {
                        parts.push((joined.len(), at, end));
                        joined.push(' ');
                    }
                }
                in_space = true;
            } else {
                parts.push((joined.len(), at, end));
                joined.push(c);
                in_space = false;
            }
        }
        let mut all = first;
        for (s, e) in Self::all_spans(&joined) {
            let from = parts.partition_point(|p| p.0 <= s).saturating_sub(1);
            let to = parts.partition_point(|p| p.0 < e);
            if from < to {
                all.push((parts[from].1, parts[to - 1].2));
            }
        }
        merge(&all, text.len())
    }

    pub fn mask(text: &str) -> String {
        Self::mask_part(text, 0, text.len())
    }

    // PRIVACY: a part is checked together with the text around it, so a cut that drops the label or half of a number hides the rest too.
    pub fn mask_part(text: &str, from: usize, to: usize) -> String {
        let mut out = String::with_capacity(to - from);
        let mut at = from;
        for (s, e) in Self::share_spans(text) {
            let (s, e) = (s.max(from), e.min(to));
            if s < e {
                out.push_str(&text[at..s]);
                out.push_str(Self::MASK);
                at = e;
            }
        }
        out.push_str(&text[at..to]);
        out
    }
}

fn byte_spans(text: &str, spans: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let c2b = char_byte_map(text);
    spans.iter().map(|&(s, e)| (c2b[s], c2b[e])).collect()
}

fn found(r: &Regex, text: &str) -> Vec<(usize, usize)> {
    r.find_iter(text)
        .flatten()
        .map(|m| (m.start(), m.end()))
        .collect()
}

struct Patterns {
    labelled: Regex,
    url: Regex,
    bare_slash: Regex,
    iban: Regex,
    digits: Regex,
    date_like: Regex,
    token_like: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let r = |s: &str| Regex::new(s).expect("static redactor pattern");
        Patterns {
            labelled: r(
                r"(?i)\b((?:pass(?:word|code|phrase)?|pwd|pin|otp|cvv|cvc|token|secret|api[ _-]?key)\s*[:=]\s*)\S+",
            ),
            url: r(r"(?i)\b((?:https?|ftp)://[^\s/?#]+)([/?#][^\s]*)?"),
            bare_slash: r(r"(?i)\b((?:https?|ftp)://[^\s/?#]+)/(?=\s|$)"),
            iban: r(r"\b[A-Z]{2}\d{2}(?:[ ]?[A-Z0-9]{4}){2,7}(?:[ ]?[A-Z0-9]{1,4})?\b"),
            digits: r(r"\+?\(?\d(?:[\d]|[ \-./()](?=\d))*\d"),
            date_like: r(r"^(?:\d{4}[-./]\d{1,2}[-./]\d{1,2}|\d{1,2}[-./]\d{1,2}[-./]\d{4})$"),
            token_like: r(r"\b(?=[A-Za-z0-9_\-]*\d)(?=[A-Za-z0-9_\-]*[A-Za-z])[A-Za-z0-9_\-]{24,}\b"),
        }
    })
}

fn is_date(p: &Patterns, s: &str) -> bool {
    p.date_like.is_match(s.trim()).unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct SharedHit {
    pub ref_id: String,
    pub hit: SearchHit,
    pub text: String,
    pub image: Option<OutgoingImage>,
}

#[derive(Debug, Clone)]
pub struct SharePlan {
    pub share: String,
    pub hits: Vec<SharedHit>,
    pub images_unavailable: bool,
}

pub struct ShareGateInput<'a> {
    pub hits: &'a [SearchHit],
    pub share: &'a str,
    pub max_hits: i32,
    pub max_images: i32,
    pub detail: &'a dyn Fn(&str) -> Option<CaptureDetail>,
    pub thumb: &'a dyn Fn(&str, i32, &CancelToken) -> Option<ThumbData>,
    pub image_redactor: Option<&'a dyn DescribeRedactor>,
    pub text_redactor: &'a dyn TextRedactor,
    pub ct: &'a CancelToken,
}

pub struct ChatShareGate;

const SHARED_PREFIX: &str = "Captures from the user's history (share level ";

fn scan_shared(v: &Value, rank: &mut i32, image: &mut bool) {
    match v {
        Value::String(s) => {
            if let Some((level, rest)) = s.strip_prefix(SHARED_PREFIX).and_then(|s| s.split_once(')'))
                && rest.contains("\n[S")
            {
                *rank = (*rank).max(AiShare::rank(Some(level)));
            }
        }
        Value::Array(a) => a.iter().for_each(|x| scan_shared(x, rank, image)),
        Value::Object(o) => {
            *image |= ["inlineData", "image_url", "images"].iter().any(|k| o.contains_key(*k))
                || o.get("type").and_then(Value::as_str) == Some("image");
            o.values().for_each(|x| scan_shared(x, rank, image));
        }
        _ => {}
    }
}

impl ChatShareGate {
    pub const SNIPPET_CHARS: usize = 400;
    pub const MAX_HITS: i32 = 20;
    pub const IMAGE_WIDTH: i32 = 768;
    pub const IMAGES_UNAVAILABLE_NOTE: &'static str = "Some images were not shared: images are sent only after on-screen text reading has checked them, and it is off, not installed or failed. Only text was sent for those captures. Turn on on-screen text reading (Settings > OCR) to share images.";

    pub fn build(input: ShareGateInput<'_>) -> SharePlan {
        let rank = AiShare::rank(Some(input.share)).max(0);
        let level = AiShare::ALL
            .into_iter()
            .find(|&a| AiShare::rank(Some(a)) == rank)
            .unwrap_or(AiShare::METADATA);
        let want_images = rank >= 2 && input.max_images > 0;
        // PRIVACY: never send an image to cloud AI unless the image redactor is enabled and confirms redacted == true; failures fail closed to text-only.
        let can_images =
            want_images && input.image_redactor.is_some_and(|r| r.redacts_images());
        let mut list = Vec::new();
        let mut images = 0i32;
        let mut unchecked = want_images && !can_images;

        let take = input.max_hits.clamp(1, Self::MAX_HITS) as usize;
        for h in input.hits.iter().take(take) {
            if input.ct.is_cancelled() {
                break;
            }
            let ref_id = format!("S{}", list.len() + 1);
            let d = if rank >= 1 { (input.detail)(&h.id) } else { None };
            let text = Self::describe(&ref_id, h, d.as_ref(), rank, input.text_redactor);
            let mut image = None;
            if can_images && images < input.max_images && h.kind != CaptureKind::Audio
                && let Some(t) = (input.thumb)(&h.id, Self::IMAGE_WIDTH, input.ct)
                    && !t.bytes.is_empty()
                {
                    let red = input.image_redactor.and_then(|r| {
                        match r.redact(
                            &h.id,
                            OutgoingImage {
                                bytes: t.bytes,
                                mime: t.mime,
                                width: t.width,
                                height: t.height,
                                redacted: false,
                            },
                            input.ct,
                        ) {
                            Ok(img) => Some(img),
                            Err(e) => {
                                Log::warn(&format!(
                                    "chat image redaction failed, sending text only ({e})"
                                ));
                                None
                            }
                        }
                    });
                    if let Some(img) = red
                        && img.redacted
                    {
                        image = Some(img);
                        images += 1;
                    } else {
                        unchecked = true;
                    }
                }
            list.push(SharedHit {
                ref_id,
                hit: h.clone(),
                text,
                image,
            });
        }

        SharePlan {
            share: level.to_string(),
            hits: list,
            images_unavailable: unchecked,
        }
    }

    pub fn describe(
        ref_id: &str,
        h: &SearchHit,
        d: Option<&CaptureDetail>,
        rank: i32,
        r: &dyn TextRedactor,
    ) -> String {
        let local = h.ts.with_timezone(&Local);
        let mut sb = format!(
            "[{ref_id}] {} | {} | app: {}",
            local.format("%Y-%m-%d %H:%M %:z"),
            kind_name(h.kind),
            br_contracts::app_names::label_with_program(&h.app)
        );
        if !h.site.is_empty() {
            sb.push_str(" | site: ");
            sb.push_str(&h.site);
        }
        if let Some(off) = h.replay_offset_ms {
            let total_s = (off.max(0) as i64) / 1000;
            let mins = total_s / 60;
            let secs = total_s % 60;
            sb.push_str(&format!(" | replay at {mins}:{secs:02}"));
        }
        // PRIVACY: redact window titles and captured text before including them in outbound cloud AI payloads.
        if rank >= 1 {
            let title = checked(r, &h.title);
            if !title.is_empty() {
                sb.push_str("\n  title: ");
                sb.push_str(&cut(&title, 200));
            }
            let body_raw = match d {
                Some(det) if !det.text.is_empty() && det.text != h.title => det.text.as_str(),
                _ => h.snippet.as_str(),
            };
            let body = checked(r, body_raw);
            if !body.is_empty() {
                sb.push_str("\n  text: ");
                sb.push_str(&cut(&body, Self::SNIPPET_CHARS));
            }
        }
        sb
    }

    pub fn shared_level(transcript: &[Value]) -> Option<&'static str> {
        let (mut rank, mut image) = (-1, false);
        for v in transcript {
            scan_shared(v, &mut rank, &mut image);
        }
        if rank == AiShare::rank(Some(AiShare::TEXT_IMAGES)) && !image {
            rank = AiShare::rank(Some(AiShare::TEXT));
        }
        AiShare::ALL.into_iter().find(|&a| AiShare::rank(Some(a)) == rank)
    }

    // PRIVACY: a local model without images gets no picture from earlier in the chat either; the kept chat is not changed.
    pub fn sent_transcript(transcript: &[Value], sends_images: bool) -> Vec<Value> {
        transcript
            .iter()
            .filter(|v| {
                let (mut rank, mut image) = (-1, false);
                if !sends_images && v.get("role").and_then(Value::as_str) == Some("user") {
                    scan_shared(v, &mut rank, &mut image);
                }
                !image
            })
            .cloned()
            .collect()
    }

    pub fn tool_text(plan: &SharePlan, declined: bool) -> String {
        if declined {
            return "The user did not allow sharing captures for this question. Answer without them, or say what you would need.".to_string();
        }
        if plan.hits.is_empty() {
            return "No matching captures were found (or none were shared).".to_string();
        }
        let mut sb = format!(
            "{SHARED_PREFIX}{}). Cite them as [S1], [S2]:\n",
            plan.share
        );
        for h in &plan.hits {
            sb.push_str(&h.text);
            sb.push('\n');
        }
        if plan.images_unavailable {
            sb.push_str(Self::IMAGES_UNAVAILABLE_NOTE);
            sb.push('\n');
        }
        sb.trim_end().to_string()
    }

    pub fn source(h: &SearchHit) -> ChatSource {
        ChatSource {
            id: h.id.clone(),
            ts: h.ts,
            kind: h.kind,
            app: h.app.clone(),
            title: h.title.clone(),
            site: h.site.clone(),
            replay_id: h.replay_id.clone(),
            replay_offset_ms: h.replay_offset_ms,
            num: None,
        }
    }

    pub fn item(s: &SharedHit, rank: i32, r: &dyn TextRedactor) -> ChatApprovalItem {
        ChatApprovalItem {
            id: s.hit.id.clone(),
            ts: s.hit.ts,
            kind: s.hit.kind,
            app: s.hit.app.clone(),
            title: if rank >= 1 {
                checked(r, &s.hit.title)
            } else {
                String::new()
            },
            site: s.hit.site.clone(),
            text: s.text.clone(),
            image_mime: s.image.as_ref().map(|i| i.mime.clone()),
            image: s.image.as_ref().map(|i| i.bytes.clone()),
        }
    }
}

fn kind_name(k: CaptureKind) -> &'static str {
    match k {
        CaptureKind::Audio => "speech transcript",
        CaptureKind::Replay => "replay frame",
        CaptureKind::Screen => "screen",
    }
}

// PRIVACY: checked line by line first, so a password line is masked to its end, then again joined, so a value split over two lines is found.
fn checked(r: &dyn TextRedactor, s: &str) -> String {
    r.redact(&clean(&r.redact(s)))
}

fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(n).collect();
        format!("{}...", prefix.trim_end())
    }
}
