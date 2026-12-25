// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide in the window: its search with the names of settings, and the "Learn more" links. The pages are in br-wiki.

use std::rc::Rc;

use gpui::{AnyElement, App, Global, IntoElement as _, ParentElement as _, Styled as _, Window, div, px};
use gpui_component::h_flex;

use crate::fluent::controls::FluentHyperlinkButton;
use crate::i18n::tr;
use crate::views::settings_schema::{self, SettingsRoute};

pub use br_wiki::{WikiHit, WikiPage, page, pages, page_of_nav, page_of_settings, target};

#[derive(Default)]
pub struct Found {
    pub hits: Vec<WikiHit>,
    pub loose: Vec<WikiHit>,
}

fn once_per_page(hits: &mut Vec<WikiHit>) {
    let mut seen = Vec::new();
    hits.retain(|h| !seen.contains(&h.page) && { seen.push(h.page); true });
}

pub fn search(query: &str) -> Found {
    if query.trim().is_empty() {
        return Found::default();
    }
    let br_wiki::WikiSearch { mut hits, whole, .. } = br_wiki::find(query);
    let mut loose = hits.split_off(whole);
    add_settings(&mut hits, settings_schema::search_settings(&query.trim().to_lowercase(), usize::MAX));
    once_per_page(&mut hits);
    once_per_page(&mut loose);
    loose.retain(|l| !hits.iter().any(|h| h.page == l.page));
    Found { hits, loose }
}

pub fn search_whole_word(word: &str) -> Found {
    let mut hits = br_wiki::find(word).hits;
    hits.retain(|h| page(h.page).is_some_and(|p| settings_schema::is_whole_word(p.title, &word.to_lowercase())));
    add_settings(&mut hits, settings_schema::search_whole_word(word));
    once_per_page(&mut hits);
    Found { hits, loose: Vec::new() }
}

fn add_settings(hits: &mut Vec<WikiHit>, found: Vec<settings_schema::SearchHit>) {
    for hit in found {
        let found = match hit.route {
            SettingsRoute::Setting { key, .. } => br_wiki::page_of_key(key),
            SettingsRoute::Sub(sub) => page_of_settings(sub),
            SettingsRoute::Category(_) => None,
        };
        if let Some(page) = found.filter(|p| !hits.iter().any(|h| h.page == p.id)) {
            hits.push(WikiHit { page: page.id, section: 0, title: page.title.to_string(), text: hit.label, score: u32::from(hit.score) });
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
}

pub fn place_hit(page: &'static str, section: usize) -> Option<WikiHit> {
    let p = br_wiki::page(page)?;
    let s = p.sections.get(section)?;
    let text: String = if s.heading.is_empty() || s.body.is_empty() { p.summary.to_string() } else { br_wiki::start_of(&s.body) };
    Some(WikiHit { page, section, title: p.hit_title(section), text, score: 0 })
}

type OpenPage = Rc<dyn Fn(&str, &mut Window, &mut App)>;

pub struct WikiOpener(pub OpenPage);

impl Global for WikiOpener {}

pub fn learn_more(button: &'static str, page: Option<&'static WikiPage>, cx: &App) -> Option<AnyElement> {
    let id = page?.id;
    let open = cx.try_global::<WikiOpener>()?.0.clone();
    Some(
        FluentHyperlinkButton::new(button, tr("Learn more"))
            .on_click(move |_, window, cx| open(id, window, cx))
            .into_any_element(),
    )
}

pub fn titled(title: gpui::Div, nav: &'static str, cx: &App) -> gpui::Div {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .items_start()
        .justify_between()
        .gap(px(12.0))
        .child(div().min_w_0().child(title))
        .children(learn_more("page-learn-more", page_of_nav(nav), cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_matches_stand_apart_from_loose_ones_d79() {
        let _why = br_testwhy::why!("D-79: pages with only some of the typed words stood in front of the pages found by meaning; the search now returns them apart, and no page twice");
        for one in ["panic", "storage", "backup"] {
            let found = search(one);
            assert!(!found.hits.is_empty() && found.loose.is_empty(), "a single word is always a whole match: {one}");
        }
        let found = search("get this junk off my computer");
        assert!(found.hits.is_empty() && !found.loose.is_empty());
        let found = search("where are the logs of my rules");
        assert_eq!("feedback", found.hits[0].page, "the feedback words lead, the rest stays apart");
        for q in ["panic", "where are the logs of my rules", "get this junk off my computer"] {
            let found = search(q);
            let mut pages: Vec<_> = found.hits.iter().chain(&found.loose).map(|h| h.page).collect();
            let all = pages.len();
            pages.sort_unstable();
            pages.dedup();
            assert_eq!(all, pages.len(), "{q}");
        }
    }
}
