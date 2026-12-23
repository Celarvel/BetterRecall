// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.4 item 6: filters on the Timeline page (type, app, website, text), applied to the loaded
//! day before the hour filter, so the histogram, the count line and the grid all follow them.

use chrono::Timelike as _;
use unicode_normalization::UnicodeNormalization;
use crate::i18n::{tr, trf};
use crate::mock::CaptureKind;
use br_contracts::Feature;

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

    pub fn offered(current: Self, items: &[CaptureItem], on: impl Fn(Feature) -> bool) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|k| {
                let feature = match k {
                    Self::All | Self::Screen => return true,
                    Self::Audio => Feature::Audio,
                    Self::Replay => Feature::InstantReplay,
                };
                *k == current || on(feature) || items.iter().any(|i| k.matches(i.kind))
            })
            .collect()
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

    fn words(&self) -> Vec<String> {
        fold(&self.text).split_whitespace().map(str::to_string).collect()
    }

    #[cfg(test)]
    fn matches(&self, item: &CaptureItem) -> bool {
        self.matches_key(item, &ItemKey::of(item), &self.words())
    }

    fn matches_key(&self, item: &CaptureItem, key: &ItemKey, words: &[String]) -> bool {
        if !self.kind.matches(item.kind) {
            return false;
        }
        if !self.app.is_empty() && !item.app.eq_ignore_ascii_case(&self.app) {
            return false;
        }
        if !self.site.is_empty() && !item.site.eq_ignore_ascii_case(&self.site) {
            return false;
        }
        words.iter().all(|w| key.text.contains(w.as_str()))
    }

    pub fn scan(&self, items: &[CaptureItem], keys: &[ItemKey], hour: Option<u32>) -> DayScan {
        let words = self.words();
        let mut out = DayScan::default();
        for (i, (item, key)) in items.iter().zip(keys).enumerate() {
            let in_hour = hour.is_none_or(|h| h == u32::from(key.hour));
            out.period_total += usize::from(in_hour);
            if !self.matches_key(item, key, &words) {
                continue;
            }
            if let Some(n) = out.hour_counts.get_mut(usize::from(key.hour)) {
                *n += 1;
            }
            if in_hour {
                out.visible.push(i);
            }
        }
        out
    }
}

pub struct ItemKey {
    hour: u8,
    text: Box<str>,
}

impl ItemKey {
    pub fn of(item: &CaptureItem) -> Self {
        Self {
            hour: item.ts.with_timezone(&chrono::Local).hour() as u8,
            text: fold(&format!("{}\n{}\n{}\n{}", item.title, item.app, item.site, item.snippet)).into(),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DayScan {
    pub visible: Vec<usize>,
    pub hour_counts: [usize; 24],
    pub period_total: usize,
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

    #[test]
    fn lite_offers_only_types_it_can_have_w2() {
        let _why = br_testwhy::why!("L80-16: the Timeline filter of BetterRecall Lite offered Audio and Replays, which it never saves; they are offered only when the edition has them or the day still holds some");
        let agent = crate::mock::MockAgent::new(crate::mock::MockOptions::default());
        let now = crate::mock::AgentApi::now(&agent);
        let meta = crate::mock::AgentApi::timeline(&agent, now - chrono::Duration::days(7), now, 1).unwrap().remove(0);
        let mut old = CaptureItem::from_meta(&meta, now);
        old.kind = CaptureKind::Audio;
        use TypeFilter::*;
        assert_eq!(vec![All, Screen], TypeFilter::offered(All, &[], |_| false));
        assert_eq!(vec![All, Screen, Audio], TypeFilter::offered(All, &[old], |_| false));
        assert_eq!(vec![All, Screen, Replay], TypeFilter::offered(Replay, &[], |_| false));
        assert_eq!(TypeFilter::ALL.to_vec(), TypeFilter::offered(All, &[], |_| true));
    }

    #[test]
    fn one_scan_gives_tiles_hours_and_total_d6() {
        let _why = br_testwhy::why!("D6: each key press in the Timeline filter copied the whole day three times; one scan returns the shown captures as positions, the hour counts of the filter and the total of the chosen hour");
        use chrono::TimeZone as _;
        let agent = crate::mock::MockAgent::new(crate::mock::MockOptions::default());
        let now = crate::mock::AgentApi::now(&agent);
        let meta = crate::mock::AgentApi::timeline(&agent, now - chrono::Duration::days(7), now, 1).unwrap().remove(0);
        let mk = |title: &str, hour: u32| {
            let mut it = CaptureItem::from_meta(&meta, now);
            it.title = title.into();
            it.ts = chrono::Local.with_ymd_and_hms(2026, 7, 1, hour, 30, 0).unwrap().to_utc();
            it
        };
        let items = [mk("Invoice", 9), mk("Mail", 9), mk("invoice draft", 14)];
        let keys: Vec<ItemKey> = items.iter().map(ItemKey::of).collect();
        let f = TimelineFilter { text: " INVOICE ".into(), ..Default::default() };

        let all = f.scan(&items, &keys, None);
        assert_eq!((vec![0, 2], 3), (all.visible, all.period_total));
        assert_eq!((1, 1), (all.hour_counts[9], all.hour_counts[14]));

        let nine = f.scan(&items, &keys, Some(9));
        assert_eq!((vec![0], 2), (nine.visible, nine.period_total));
        assert_eq!(1, nine.hour_counts[14], "the histogram keeps the other hours");

        assert_eq!(vec![0, 1, 2], TimelineFilter::default().scan(&items, &keys, None).visible);
    }
}
