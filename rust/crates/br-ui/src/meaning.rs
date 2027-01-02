// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Search by meaning in the settings, the user guide and the docs of the Recall Gate Editor. The vectors of their texts are built in (Scripts/meaning.py makes the file), only the typed words are embedded on this PC.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, TransformationMatrix, canvas, div, px};
use gpui::{InteractiveElement as _, StatefulInteractiveElement as _};

use crate::i18n::tr;
use crate::mock::AgentApi;
use crate::short_search::is_ideograph;
use crate::views::gate_editor::docs::Doc;
use crate::views::settings_schema::{self, SettingsRoute};

pub const MAX_NEAR: usize = 5;
pub const MAX_WORD_HITS: usize = usize::MAX;

const FILE: &[u8] = include_bytes!("meaning.vec");
const MAGIC: &[u8; 4] = b"BRMV";
const MARGIN: f32 = 0.03;
const EXAMPLE_MARGIN: f32 = 0.05;
const TYPING_ENDS: Duration = Duration::from_millis(200);
const PATIENCE: Duration = Duration::from_secs(1);
const LOOK_AGAIN: Duration = Duration::from_secs(2);
const LOOK_FOR: Duration = Duration::from_secs(60);
const MIN_CHARS: usize = 2;
const MAX_CHARS: usize = 200;

const OFF_TOPIC: &str = include_str!("meaning_off_topic.txt");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Setting(SettingsRoute),
    Guide { page: &'static str, section: usize },
    Docs { doc: Doc, place: usize },
    OffTopic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    App,
    Docs,
}

impl Scope {
    fn asks(self, text: &str) -> bool {
        text.chars().count() >= MIN_CHARS || (self == Scope::Docs && text.chars().any(is_ideograph))
    }
}

impl Target {
    fn is_in(self, scope: Scope) -> bool {
        match self {
            Target::Setting(_) | Target::Guide { .. } => scope == Scope::App,
            Target::Docs { .. } => scope == Scope::Docs,
            Target::OffTopic => true,
        }
    }
}

fn joined(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().map(|p| p.trim().trim_end_matches('.')).filter(|p| !p.is_empty()).collect();
    parts.join(". ")
}

struct Row {
    target: Target,
    text: String,
    margin: f32,
}

fn rows() -> Vec<Row> {
    let mut out = Vec::new();
    let row = |target, text| Row { target, text, margin: MARGIN };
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
        out.push(row(target, t.label.to_string()));
        out.push(row(target, joined(&[&path, t.label, t.description, &extra])));
    }
    for p in br_wiki::pages() {
        for (section, s) in p.sections.iter().enumerate() {
            let about = if s.heading.is_empty() { p.summary } else { &s.heading };
            out.push(row(Target::Guide { page: p.id, section }, joined(&[p.title, about])));
        }
        out.extend(p.asks.iter().map(|(section, question)| Row {
            target: Target::Guide { page: p.id, section: *section },
            text: question.to_string(),
            margin: EXAMPLE_MARGIN,
        }));
    }
    out.extend(OFF_TOPIC.lines().map(|t| row(Target::OffTopic, t.to_string())));
    for doc in Doc::ALL {
        for (place, p) in doc.parts().places.iter().enumerate() {
            out.extend(p.meant.iter().map(|text| row(Target::Docs { doc, place }, text.clone())));
        }
    }
    out
}

fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

struct Index {
    dim: usize,
    targets: Vec<(Target, f32)>,
    vectors: &'static [i8],
}

fn number(at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(FILE.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn load(rows: &[Row]) -> Option<Index> {
    let (dim, count) = (number(8)?, number(12)?);
    let own = FILE.starts_with(MAGIC) && number(4)? as i32 == br_contracts::embedding_models::INDEX_VERSION;
    let hashes = FILE.get(48..48 + count * 8)?;
    let vectors = FILE.get(48 + count * 8..)?;
    let fits = rows.iter().map(|r| hash(&r.text).to_le_bytes()).eq(hashes.as_chunks::<8>().0.iter().copied());
    if !own || !fits || vectors.len() != count * dim {
        return None;
    }
    // SAFETY: i8 and u8 have the same size and alignment, and every bit pattern is a valid i8.
    let vectors = unsafe { std::slice::from_raw_parts(vectors.as_ptr().cast::<i8>(), vectors.len()) };
    Some(Index { dim, targets: rows.iter().map(|r| (r.target, r.margin)).collect(), vectors })
}

fn index() -> Option<&'static Index> {
    static INDEX: OnceLock<Option<Index>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            let index = load(&rows());
            if index.is_none() {
                br_core::Log::warn("search by meaning is off: its vectors don't fit the texts of this program");
            }
            index
        })
        .as_ref()
}

fn near(typed: &[i8], scope: Scope) -> Vec<Target> {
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
    let scored: Vec<(f32, Target, f32)> = index
        .vectors
        .chunks_exact(index.dim)
        .zip(&index.targets)
        .filter(|(_, (target, _))| target.is_in(scope))
        .map(|(row, (target, margin))| {
            let row = &row[..dim];
            let score = row.iter().zip(typed).map(|(a, b)| f32::from(*a) * f32::from(*b)).sum::<f32>() / (own * length(row)).max(1.0);
            (score, *target, *margin)
        })
        .collect();
    let limit = scored.iter().filter(|(_, t, _)| *t == Target::OffTopic).map(|(s, ..)| *s).fold(f32::MIN, f32::max);
    let mut found: Vec<(f32, Target)> = Vec::new();
    for (score, target, margin) in scored {
        if target == Target::OffTopic || score <= limit + margin {
            continue;
        }
        match found.iter_mut().find(|(_, t)| *t == target) {
            Some(same) => same.0 = same.0.max(score),
            None => found.push((score, target)),
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.into_iter().map(|(_, t)| t).collect()
}

pub struct MeaningBox {
    agent: Arc<dyn AgentApi>,
    scope: Scope,
    ready: bool,
    asking: bool,
    checking: bool,
    text: String,
    changed: Instant,
    found: Vec<Target>,
    answered: bool,
    had_answer: bool,
    looking: bool,
}

impl MeaningBox {
    pub fn new(agent: Arc<dyn AgentApi>) -> Self {
        Self::of(agent, Scope::App)
    }

    pub fn for_docs(agent: Arc<dyn AgentApi>) -> Self {
        Self::of(agent, Scope::Docs)
    }

    fn of(agent: Arc<dyn AgentApi>, scope: Scope) -> Self {
        Self {
            agent,
            scope,
            ready: false,
            asking: false,
            checking: false,
            text: String::new(),
            changed: Instant::now(),
            found: Vec::new(),
            answered: true,
            had_answer: false,
            looking: false,
        }
    }

    pub fn ready(&self) -> bool {
        self.ready
    }

    pub fn found(&self) -> &[Target] {
        &self.found
    }

    pub fn found_nothing(&self) -> bool {
        self.ready && self.answered && self.found.is_empty()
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
                let unanswered = this.scope.asks(&this.text) && this.found.is_empty() && !this.had_answer;
                if unanswered && !this.asking {
                    if ready {
                        this.answered = false;
                        this.asking = true;
                        cx.spawn(async move |weak, cx| while Self::ask(&weak, cx).await {}).detach();
                    } else {
                        this.look_again(cx);
                    }
                }
            });
        })
        .detach();
    }

    fn look_again(&mut self, cx: &mut Context<Self>) {
        if self.looking || self.changed.elapsed() >= LOOK_FOR {
            return;
        }
        self.looking = true;
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(LOOK_AGAIN).await;
            let _ = weak.update(cx, |this, cx| {
                this.looking = false;
                if !this.ready && this.scope.asks(&this.text) {
                    this.check(cx);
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
        self.had_answer = false;
        let ask = self.scope.asks(&self.text);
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
        let Ok((agent, scope, text)) = weak.update(cx, |this, _| (this.agent.clone(), this.scope, this.text.clone())) else {
            return false;
        };
        let sent = text.clone();
        let answer = cx
            .background_spawn(async move {
                if !scope.asks(&sent) || index().is_none() {
                    return None;
                }
                agent.embed_words(&sent).ok().map(|r| (r.ready && !r.vector.is_empty(), near(&r.vector, scope)))
            })
            .await;
        weak.update(cx, |this, cx| {
            if this.scope.asks(&text) {
                this.ready = answer.as_ref().is_some_and(|(ready, _)| *ready);
            }
            let current = this.text == text;
            if current {
                this.found = answer.map(|(_, found)| found).unwrap_or_default();
                this.answered = true;
                this.asking = false;
                this.had_answer = this.ready;
                if !this.ready && this.scope.asks(&text) {
                    this.look_again(cx);
                }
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

pub const FEEDBACK_PAGE: &str = "feedback";

pub fn feedback_line(
    id: &'static str,
    focus: gpui::FocusHandle,
    color: gpui::Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(4.0))
        .child(crate::fluent::typography::body(tr("Still nothing?")).text_color(color))
        .child(
            crate::fluent::controls::FluentHyperlinkButton::new(id, tr("Send feedback"))
                .focus_handle(focus)
                .padding(px(2.0), px(3.0), px(2.0), px(3.0))
                .on_click(on_click),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vectors_fit_the_texts_u8() {
        let _why = br_testwhy::why!("U8 review 3: an edited name, description or example question switched the search by meaning off and only the log said so. Rebuild: python Scripts/meaning.py build --model <folder of the search model>");
        assert!(index().is_some(), "meaning.vec does not fit the texts; run: python Scripts/meaning.py build --model <folder of the search model>");
    }

    #[test]
    fn the_docs_of_the_rule_editor_stay_out_of_the_other_searches() {
        let _why = br_testwhy::why!("measured 2026-12-26 with 362 texts: Settings and guide give the same results as before the docs of the rule editor joined the index, and the docs give only their own places");
        let index = index().unwrap();
        let mut found = [0, 0];
        for typed in index.vectors.chunks_exact(index.dim).step_by(19) {
            for (at, scope) in [Scope::App, Scope::Docs].into_iter().enumerate() {
                let near = near(typed, scope);
                assert!(near.iter().all(|t| matches!(t, Target::Docs { .. }) == (scope == Scope::Docs)));
                found[at] += near.len();
            }
        }
        assert!(found.iter().all(|n| *n > 0));
    }

    #[test]
    fn one_ideograph_is_enough_in_the_docs_only() {
        let _why = br_testwhy::why!("98db797f review 4: one Chinese character passed the word search but was never sent to the search by meaning, and the docs said that nothing matches; one ideograph is enough there, Settings and guide keep 2 characters");
        assert!(Scope::Docs.asks("\u{9501}"));
        assert!(!Scope::Docs.asks("a"));
        assert!(!Scope::App.asks("\u{9501}"));
        assert!(Scope::App.asks("ab"));
    }

    #[test]
    #[ignore = "Scripts/meaning.py runs it: writes the texts to the file named in BR_MEANING_TEXTS"]
    fn write_texts() {
        let _why = br_testwhy::why!("tool: Scripts/meaning.py gets the texts for the search by meaning from it");
        let rows: Vec<_> = rows()
            .into_iter()
            .map(|r| serde_json::json!({ "hash": format!("{:016x}", hash(&r.text)), "text": r.text, "target": format!("{:?}", r.target) }))
            .collect();
        let out = serde_json::json!({ "indexVersion": br_contracts::embedding_models::INDEX_VERSION, "rows": rows });
        std::fs::write(std::env::var("BR_MEANING_TEXTS").unwrap(), serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
}
