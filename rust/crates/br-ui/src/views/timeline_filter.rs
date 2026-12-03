// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.4 item 6: filters on the Timeline page (type, app, website, text), applied to the loaded
//! day before the hour filter, so the histogram, the count line and the grid all follow them.

use crate::i18n::{tr, trf};
use crate::mock::CaptureKind;

use crate::mock::CaptureItem;

/// Type filter of the Timeline (the search window's kinds plus replays).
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

/// The Timeline's filters. Empty `app`, `site` and `text` mean "any".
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

    /// Whether `item` passes every filter. The text is matched, case-insensitively, against
    /// the title, app, website and text snippet; each word must appear. Pure.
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
        let hay = format!(
            "{}\n{}\n{}\n{}",
            item.title, item.app, item.site, item.snippet
        )
        .to_lowercase();
        text.to_lowercase()
            .split_whitespace()
            .all(|w| hay.contains(w))
    }

    pub fn apply(&self, items: &[CaptureItem]) -> Vec<CaptureItem> {
        if !self.is_active() {
            return items.to_vec();
        }
        items.iter().filter(|i| self.matches(i)).cloned().collect()
    }
}

/// ComboBox choices for a field: "All ..." first, then the values of `items` with their
/// counts, most frequent first; the current value stays offered even when the day lacks it.
/// Returns (label, value). Pure.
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

/// "84 of 727 captures match the filters". Pure.
pub fn filtered_count_text(shown: usize, total: usize) -> String {
    let n = |v: usize| crate::mock::format_int_commas(v as i64);
    trf("{0} of {1} captures match the filters", &[&n(shown), &n(total)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn item(kind: CaptureKind, app: &str, site: &str, title: &str) -> CaptureItem {
        CaptureItem {
            id: format!("{app}-{title}"),
            ts: Utc::now(),
            kind,
            app: app.into(),
            title: title.into(),
            snippet: String::new(),
            has_thumb: false,
            duration_s: None,
            is_weak: false,
            site: site.into(),
            replay_id: None,
            replay_offset_ms: None,
            text_match: false,
            query: String::new(),
            ago: String::new(),
        }
    }

    fn day() -> Vec<CaptureItem> {
        vec![
            item(CaptureKind::Screen, "brave", "youtube.com", "Epic dumped Unreal Engine"),
            item(CaptureKind::Screen, "brave", "github.com", "Celarvel/BetterRecall"),
            item(CaptureKind::Audio, "brave", "", "System audio"),
            item(CaptureKind::Screen, "Code", "", "timeline.rs - BetterRecall"),
            item(CaptureKind::Replay, "", "", "Replay"),
        ]
    }

    #[test]
    fn no_filter_keeps_everything() {
        let f = TimelineFilter::default();
        assert!(!f.is_active());
        assert_eq!(5, f.apply(&day()).len());
    }

    #[test]
    fn filters_combine_type_app_site_and_words() {
        let mut f = TimelineFilter {
            kind: TypeFilter::Screen,
            app: "BRAVE".into(),
            ..Default::default()
        };
        assert_eq!(2, f.apply(&day()).len());
        f.site = "youtube.com".into();
        assert_eq!(1, f.apply(&day()).len());
        f.site.clear();
        f.text = "  betterrecall   celarvel ".into();
        let got = f.apply(&day());
        assert_eq!(1, got.len());
        assert_eq!("Celarvel/BetterRecall", got[0].title);
        let audio = TimelineFilter { kind: TypeFilter::Audio, ..Default::default() };
        assert_eq!(1, audio.apply(&day()).len());
        let replay = TimelineFilter { kind: TypeFilter::Replay, ..Default::default() };
        assert_eq!(1, replay.apply(&day()).len());
        // Text also matches the app name.
        let code = TimelineFilter { text: "code".into(), ..Default::default() };
        assert_eq!(1, code.apply(&day()).len());
    }

    #[test]
    fn facet_options_count_and_keep_the_current_value() {
        let opts = facet_options(&day(), |i| i.app.as_str(), "All apps", "", |s| s.to_string());
        assert_eq!(("All apps".to_string(), String::new()), opts[0]);
        assert_eq!(("brave (3)".to_string(), "brave".to_string()), opts[1]);
        assert_eq!(("Code (1)".to_string(), "Code".to_string()), opts[2]);
        assert_eq!(3, opts.len());
        let kept = facet_options(&day(), |i| i.site.as_str(), "All websites", "x.org", |s| s.to_string());
        assert_eq!(("x.org".to_string(), "x.org".to_string()), *kept.last().unwrap());
    }

    #[test]
    fn count_text_reads_n_of_total() {
        assert_eq!("84 of 1,727 captures match the filters", filtered_count_text(84, 1727));
        assert_eq!("All types", TypeFilter::from_index(9).label());
    }
}
