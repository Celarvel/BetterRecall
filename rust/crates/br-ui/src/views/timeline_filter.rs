// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.4 item 6: filters on the Timeline page (type, app, website, text), applied to the loaded
//! day before the hour filter, so the histogram, the count line and the grid all follow them.

use unicode_normalization::UnicodeNormalization;
use crate::i18n::{tr, trf};
use crate::mock::CaptureKind;

use crate::mock::CaptureItem;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypeFilter {
    #[default]
    All,
    Screen,
    Audio,
    Replay,
}

impl TypeFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Screen, Self::Audio, Self::Replay];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => tr("All types"),
            Self::Screen => tr("Screen"),
            Self::Audio => tr("Audio"),
            Self::Replay => tr("Replays"),
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }

    fn matches(self, kind: CaptureKind) -> bool {
        match self {
            Self::All => true,
            Self::Screen => kind == CaptureKind::Screen,
            Self::Audio => kind == CaptureKind::Audio,
            Self::Replay => kind == CaptureKind::Replay,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TimelineFilter {
    pub kind: TypeFilter,
    pub app: String,
    pub site: String,
    pub text: String,
}

impl TimelineFilter {
    pub fn is_active(&self) -> bool {
        self.kind != TypeFilter::All
            || !self.app.is_empty()
            || !self.site.is_empty()
            || !self.text.trim().is_empty()
    }

    pub fn matches(&self, item: &CaptureItem) -> bool {
        if !self.kind.matches(item.kind) {
            return false;
        }
        if !self.app.is_empty() && !item.app.eq_ignore_ascii_case(&self.app) {
            return false;
        }
        if !self.site.is_empty() && !item.site.eq_ignore_ascii_case(&self.site) {
            return false;
        }
        let text = self.text.trim();
        if text.is_empty() {
            return true;
        }
        let hay = fold(&format!(
            "{}\n{}\n{}\n{}",
            item.title, item.app, item.site, item.snippet
        ));
        fold(text).split_whitespace().all(|w| hay.contains(w))
    }

    pub fn apply(&self, items: &[CaptureItem]) -> Vec<CaptureItem> {
        if !self.is_active() {
            return items.to_vec();
        }
        items.iter().filter(|i| self.matches(i)).cloned().collect()
    }
}

fn fold(text: &str) -> String {
    text.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

pub fn facet_options(
    items: &[CaptureItem],
    field: impl Fn(&CaptureItem) -> &str,
    all_label: &str,
    current: &str,
    show: impl Fn(&str) -> String,
) -> Vec<(String, String)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for it in items {
        let v = field(it);
        if v.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(v)) {
            Some((_, n)) => *n += 1,
            None => counts.push((v.to_string(), 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    let mut out = vec![(all_label.to_string(), String::new())];
    let mut found = current.is_empty();
    for (v, n) in counts {
        if v.eq_ignore_ascii_case(current) {
            found = true;
        }
        out.push((format!("{} ({n})", show(&v)), v));
    }
    if !found {
        out.push((show(current), current.to_string()));
    }
    out
}

pub fn filtered_count_text(shown: usize, total: usize) -> String {
    let n = |v: usize| crate::mock::format_int_commas(v as i64);
    trf("{0} of {1} captures match the filters", &[&n(shown), &n(total)])
}

#[cfg(test)]
mod accent_tests {
    use super::*;

    #[test]
    fn text_filter_ignores_accents_s19_optiplex() {
        let _why = br_testwhy::why!("S19 Optiplex batch 1: Timeline text filter 'Ecrire' found 0 of 926 'Écrire' captures while Search matched; filter folds accents (NFD, marks dropped)");
        let item = CaptureItem {
            id: "1".into(),
            ts: chrono::Utc::now(),
            kind: CaptureKind::Screen,
            app: "Écrire Ñotes 日本語".into(),
            title: String::new(),
            snippet: String::new(),
            has_thumb: false,
            duration_s: None,
            is_weak: false,
            site: String::new(),
            replay_id: None,
            replay_offset_ms: None,
            text_match: false,
            query: String::new(),
            ago: String::new(),
        };
        for q in ["Ecrire", "écrire", "notes", "日本語"] {
            let f = TimelineFilter { text: q.into(), ..Default::default() };
            assert!(f.matches(&item), "{q}");
        }
        let f = TimelineFilter { text: "Ecrira".into(), ..Default::default() };
        assert!(!f.matches(&item));
    }
}
