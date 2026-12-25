// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide in the window: its search with the names of settings, and the "Learn more" links. The pages are in br-wiki.

use std::rc::Rc;

use gpui::{AnyElement, App, Global, IntoElement as _, ParentElement as _, Styled as _, Window, div, px};
use gpui_component::h_flex;

use crate::fluent::controls::FluentHyperlinkButton;
use crate::i18n::tr;
use crate::views::settings_schema::{self, SettingsRoute};

pub use br_wiki::{WikiHit, WikiPage, page, page_of_nav, page_of_settings, target};

const NAMED: u32 = 10_000;

pub struct Found {
    pub hits: Vec<WikiHit>,
    pub sure: bool,
}

pub fn search(query: &str, max: usize) -> Found {
    if query.trim().is_empty() {
        return Found { hits: Vec::new(), sure: true };
    }
    let br_wiki::WikiSearch { mut hits, all_words } = br_wiki::find(query);
    let mut sure = all_words;
    for hit in settings_schema::search_settings(&query.trim().to_lowercase(), usize::MAX) {
        let found = match hit.route {
            SettingsRoute::Setting { key, .. } => br_wiki::page_of_key(key),
            SettingsRoute::Sub(sub) => page_of_settings(sub),
            SettingsRoute::Category(_) => None,
        };
        sure |= found.is_some();
        if let Some(page) = found.filter(|p| !hits.iter().any(|h| h.page == p.id)) {
            hits.push(WikiHit {
                page: page.id,
                section: 0,
                title: page.title.to_string(),
                text: hit.label,
                score: u32::from(hit.score) + if all_words { 0 } else { NAMED },
            });
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    hits.truncate(max);
    Found { hits, sure }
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
