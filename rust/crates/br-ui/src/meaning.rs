// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Search by meaning in the settings and the user guide. The vectors of their texts are built in (Scripts/meaning.py makes the file), only the typed words are embedded on this PC.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, TransformationMatrix, canvas, div, px};
use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};

use crate::i18n::tr;
use crate::mock::AgentApi;
use crate::views::settings_schema::{self, SettingsRoute};

pub const MAX_NEAR: usize = 5;
pub const MAX_WORD_HITS: usize = usize::MAX;

const FILE: &[u8] = include_bytes!("meaning.vec");
const MAGIC: &[u8; 4] = b"BRMV";
const MARGIN: f32 = 0.03;
const TYPING_ENDS: Duration = Duration::from_millis(200);
const PATIENCE: Duration = Duration::from_secs(1);
const MIN_CHARS: usize = 2;
const MAX_CHARS: usize = 200;

const OFF_TOPIC: &str = include_str!("meaning_off_topic.txt");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Setting(SettingsRoute),
    Guide { page: &'static str, section: usize },
    OffTopic,
}

fn joined(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().map(|p| p.trim().trim_end_matches('.')).filter(|p| !p.is_empty()).collect();
    parts.join(". ")
}

fn rows() -> Vec<(Target, String)> {
    let mut out = Vec::new();
    for t in settings_schema::search_targets() {
        let target = Target::Setting(t.route);
        let extra = match t.route {
            SettingsRoute::Setting { key, .. } if key != "ui.language" => settings_schema::ALL_SETTINGS
                .iter()
                .find(|d| d.key == key)
                .map(|d| d.choices.iter().map(|c| c.label).collect::<Vec<_>>().join(", "))
                .unwrap_or_default(),
            SettingsRoute::Sub(_) => t.words.to_string(),
            _ => String::new(),
        };
        let path = settings_schema::search_path(t.route, &|en| en);
        out.push((target, t.label.to_string()));
        out.push((target, joined(&[&path, t.label, t.description, &extra])));
    }
    for p in br_wiki::pages() {
        for (section, s) in p.sections.iter().enumerate() {
            let about = if s.heading.is_empty() { p.summary } else { &s.heading };
            out.push((Target::Guide { page: p.id, section }, joined(&[p.title, about])));
        }
    }
    out.extend(OFF_TOPIC.lines().map(|t| (Target::OffTopic, t.to_string())));
    out
}

fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

struct Index {
    dim: usize,
    targets: Vec<Target>,
    vectors: &'static [i8],
}

fn number(at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(FILE.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn load(rows: &[(Target, String)]) -> Option<Index> {
    let (dim, count) = (number(8)?, number(12)?);
    let own = FILE.starts_with(MAGIC) && number(4)? as i32 == br_contracts::embedding_models::INDEX_VERSION;
    let hashes = FILE.get(48..48 + count * 8)?;
    let vectors = FILE.get(48 + count * 8..)?;
    let fits = rows.iter().map(|(_, text)| hash(text).to_le_bytes()).eq(hashes.chunks_exact(8).map(|h| <[u8; 8]>::try_from(h).unwrap_or_default()));
    if !own || !fits || vectors.len() != count * dim {
        return None;
    }
    // SAFETY: i8 and u8 have the same size and alignment, and every bit pattern is a valid i8.
    let vectors = unsafe { std::slice::from_raw_parts(vectors.as_ptr().cast::<i8>(), vectors.len()) };
    Some(Index { dim, targets: rows.iter().map(|(t, _)| *t).collect(), vectors })
}

fn index() -> Option<&'static Index> {
    static INDEX: OnceLock<Option<Index>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            let index = load(&rows());
            if index.is_none() {
                log::warn!("search by meaning is off: its vectors don't fit the texts of this program");
            }
            index
        })
        .as_ref()
}

fn near(typed: &[i8]) -> Vec<Target> {
    let Some(index) = index() else {
        return Vec::new();
    };
    let dim = index.dim.min(typed.len());
    let length = |v: &[i8]| v.iter().map(|x| f32::from(*x) * f32::from(*x)).sum::<f32>().sqrt();
    let typed = &typed[..dim];
    let own = length(typed);
    if own == 0.0 {
        return Vec::new();
    }
    let mut limit = f32::MIN;
    let mut found: Vec<(f32, Target)> = Vec::new();
    for (row, target) in index.vectors.chunks_exact(index.dim).zip(&index.targets) {
        let row = &row[..dim];
        let score = row.iter().zip(typed).map(|(a, b)| f32::from(*a) * f32::from(*b)).sum::<f32>() / (own * length(row)).max(1.0);
        if *target == Target::OffTopic {
            limit = limit.max(score + MARGIN);
        } else if let Some(same) = found.iter_mut().find(|(_, t)| t == target) {
            same.0 = same.0.max(score);
        } else {
            found.push((score, *target));
        }
    }
    found.retain(|(score, _)| *score > limit);
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.into_iter().map(|(_, t)| t).collect()
}

pub struct MeaningBox {
    agent: Arc<dyn AgentApi>,
    ready: bool,
    asking: bool,
    checking: bool,
    text: String,
    changed: Instant,
    found: Vec<Target>,
    answered: bool,
}

impl MeaningBox {
    pub fn new(agent: Arc<dyn AgentApi>) -> Self {
        Self {
            agent,
            ready: false,
            asking: false,
            checking: false,
            text: String::new(),
            changed: Instant::now(),
            found: Vec::new(),
            answered: true,
        }
    }

    pub fn ready(&self) -> bool {
        self.ready
    }

    pub fn found(&self) -> &[Target] {
        &self.found
    }

    pub fn settled(&self) -> bool {
        self.answered || self.changed.elapsed() >= PATIENCE
    }

    pub fn check(&mut self, cx: &mut Context<Self>) {
        if self.checking || self.asking {
            return;
        }
        self.checking = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let ready = cx.background_spawn(async move { index().is_some() && agent.embed_words("").is_ok_and(|r| r.ready) }).await;
            let _ = weak.update(cx, |this, cx| {
                this.checking = false;
                if this.ready != ready {
                    this.ready = ready;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_CHARS).collect();
        if text == self.text {
            return;
        }
        self.text = text;
        self.changed = Instant::now();
        self.found.clear();
        let ask = self.text.chars().count() >= MIN_CHARS;
        self.answered = !ask || !self.ready;
        if !ask {
            return;
        }
        if self.ready {
            let asked = self.changed;
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(PATIENCE).await;
                let _ = weak.update(cx, |this, cx| {
                    if this.changed == asked && !this.answered {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        if !self.asking {
            self.asking = true;
            cx.spawn(async move |weak, cx| while Self::ask(&weak, cx).await {}).detach();
        }
    }

    async fn ask(weak: &gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp) -> bool {
        loop {
            let Ok(quiet) = weak.update(cx, |this, _| this.changed.elapsed()) else {
                return false;
            };
            match TYPING_ENDS.checked_sub(quiet) {
                Some(rest) if !rest.is_zero() => cx.background_executor().timer(rest).await,
                _ => break,
            }
        }
        let Ok((agent, text)) = weak.update(cx, |this, _| (this.agent.clone(), this.text.clone())) else {
            return false;
        };
        let sent = text.clone();
        let answer = cx
            .background_spawn(async move {
                if sent.chars().count() < MIN_CHARS || index().is_none() {
                    return None;
                }
                agent.embed_words(&sent).ok().map(|r| (r.ready, near(&r.vector)))
            })
            .await;
        weak.update(cx, |this, cx| {
            if let Some((ready, _)) = answer {
                this.ready = ready;
            }
            let current = this.text == text;
            if current {
                this.found = answer.map(|(_, found)| found).unwrap_or_default();
                this.answered = true;
                this.asking = false;
            }
            cx.notify();
            !current
        })
        .unwrap_or(false)
    }
}

const LENS: &[u8] = include_bytes!("search_by_meaning.svg");

fn lens_with_star(size: f32, color: gpui::Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let bounds = window.pixel_snap_bounds(bounds);
            let _ = window.paint_svg(bounds, "search-by-meaning".into(), Some(LENS), TransformationMatrix::unit(), color, cx);
        },
    )
    .size(px(size))
}

pub fn search_icon(id: &'static str, ready: bool, color: gpui::Hsla) -> gpui::AnyElement {
    let area = div().id(id).flex().flex_none().items_center().justify_center().size(px(20.0));
    if ready {
        let name = tr("Also finds similar words");
        area.role(gpui::Role::Image)
            .aria_label(name)
            .tooltip(move |_, cx| cx.new(|_| crate::views::help::FullName(name.into())).into())
            .child(lens_with_star(16.0, color))
            .into_any_element()
    } else {
        area.child(crate::fluent::icons::glyph_icon(crate::fluent::icons::SEARCH, 14.0).text_color(color)).into_any_element()
    }
}

// PRIVACY: the address is fixed; the typed words never go into it.
pub fn feature_request_line(
    id: &'static str,
    focus: gpui::FocusHandle,
    color: gpui::Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let (label, opens) = (tr("Send a feature request on GitHub"), tr("Opens your web browser"));
    div()
        .id(id)
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(4.0))
        .tooltip(move |_, cx| cx.new(|_| crate::views::help::FullName(opens.into())).into())
        .child(crate::fluent::typography::body(tr("Still nothing?")).text_color(color))
        .child(
            crate::fluent::controls::FluentHyperlinkButton::new("feature-request-link", label)
                .accessible_name(format!("{label}. {opens}"))
                .focus_handle(focus)
                .padding(px(2.0), px(3.0), px(2.0), px(3.0))
                .on_click(on_click),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Scripts/meaning.py runs it: writes the texts to the file named in BR_MEANING_TEXTS"]
    fn write_texts() {
        let rows: Vec<_> = rows()
            .into_iter()
            .map(|(t, text)| serde_json::json!({ "hash": format!("{:016x}", hash(&text)), "text": text, "target": format!("{t:?}") }))
            .collect();
        let out = serde_json::json!({ "indexVersion": br_contracts::embedding_models::INDEX_VERSION, "rows": rows });
        std::fs::write(std::env::var("BR_MEANING_TEXTS").unwrap(), serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
}
