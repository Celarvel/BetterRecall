// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Feature tour on the Progress page while models download (plan 0.4.2 item 3).

use br_contracts::{Edition, edition::EDITIONS};
use serde::Deserialize;

pub const TOUR_DIR: &str = "tour";
pub const TOUR_JSON: &str = "tour/tour.json";

const MAX_SLIDES: usize = 20;
const MAX_TITLE: usize = 60;
const MAX_TEXT: usize = 240;
pub const DEFAULT_SLIDE_MS: u32 = 7000;
pub const PLAYS_PER_SLIDE: u32 = 2;
pub const FRAME_MS: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TourSlide {
    pub id: String,
    pub title: String,
    pub text: String,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    pub editions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TourDeck {
    pub version: u32,
    #[serde(default = "default_slide_ms")]
    pub slide_ms: u32,
    pub slides: Vec<TourSlide>,
}

impl TourDeck {
    pub fn for_edition(mut self, edition: Edition) -> Self {
        self.slides
            .retain(|s| s.editions.is_empty() || s.editions.iter().any(|e| e == edition.as_str()));
        self
    }
}

fn default_slide_ms() -> u32 {
    DEFAULT_SLIDE_MS
}

fn safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.to_ascii_lowercase().ends_with(".gif")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && !name.starts_with('.')
}

pub fn parse_tour(json: &str) -> Result<TourDeck, String> {
    let deck: TourDeck = serde_json::from_str(json).map_err(|e| format!("tour.json: {e}"))?;
    if deck.version != 1 {
        return Err(format!("tour.json: unknown version {}", deck.version));
    }
    if deck.slides.is_empty() || deck.slides.len() > MAX_SLIDES {
        return Err(format!("tour.json: 1 to {MAX_SLIDES} slides"));
    }
    if !(2000..=30_000).contains(&deck.slide_ms) {
        return Err("tour.json: slideMs must be 2000 to 30000".to_string());
    }
    let mut ids = std::collections::HashSet::new();
    for s in &deck.slides {
        if s.id.is_empty() || !ids.insert(s.id.as_str()) {
            return Err(format!("tour.json: slide id '{}' empty or repeated", s.id));
        }
        if s.title.trim().is_empty() || s.title.chars().count() > MAX_TITLE {
            return Err(format!("tour.json: slide '{}' title", s.id));
        }
        if s.text.trim().is_empty() || s.text.chars().count() > MAX_TEXT {
            return Err(format!("tour.json: slide '{}' text", s.id));
        }
        if let Some(image) = &s.image {
            if s.alt.trim().is_empty() {
                return Err(format!("tour.json: slide '{}' needs alt text", s.id));
            }
            if !safe_file_name(image) {
                return Err(format!("tour.json: slide '{}' image name", s.id));
            }
        }
        if s.editions.iter().any(|e| !EDITIONS.contains(&e.as_str())) {
            return Err(format!("tour.json: slide '{}' editions", s.id));
        }
    }
    for edition in EDITIONS {
        if deck.clone().for_edition(Edition::parse(edition)).slides.is_empty() {
            return Err(format!("tour.json: no slide for {edition}"));
        }
    }
    Ok(deck)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tick {
    pub frame: bool,
    pub slide: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TourState {
    pub slides: usize,
    pub slide_ms: u32,
    pub index: usize,
    pub frame: usize,
    pub frames: usize,
    pub elapsed_ms: u32,
    pub plays: u32,
    pub still: bool,
}

impl TourState {
    pub fn new(slides: usize, slide_ms: u32, still: bool) -> Self {
        Self {
            slides: slides.max(1),
            slide_ms,
            index: 0,
            frame: 0,
            frames: 1,
            elapsed_ms: 0,
            plays: 0,
            still,
        }
    }

    fn animated(&self) -> bool {
        !self.still && self.frames > 1
    }

    pub fn tick(&mut self, ms: u32) -> Tick {
        let mut t = Tick::default();
        if self.animated() {
            self.frame += 1;
            if self.frame >= self.frames {
                self.frame = 0;
                self.plays += 1;
                if self.plays >= PLAYS_PER_SLIDE {
                    self.next();
                    t.slide = true;
                    return t;
                }
            }
            t.frame = true;
            return t;
        }
        self.elapsed_ms = self.elapsed_ms.saturating_add(ms);
        if self.elapsed_ms >= self.slide_ms {
            self.next();
            t.slide = true;
        }
        t
    }

    pub fn next(&mut self) {
        self.index = (self.index + 1) % self.slides;
        self.frame = 0;
        self.frames = 1;
        self.elapsed_ms = 0;
        self.plays = 0;
    }

    pub fn counter(&self) -> String {
        crate::strings::tour_counter(self.index + 1, self.slides)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck_json(slides: &str) -> String {
        format!(r#"{{"version":1,"slideMs":7000,"slides":[{slides}]}}"#)
    }

    const ONE: &str = r#"{"id":"search","title":"Search what you saw","text":"Find anything.","image":"01-search.gif","alt":"Typing in the search box"}"#;

    #[test]
    fn rejects_bad_decks() {
        let _why = br_testwhy::why!("documented: tour.json validation rejects empty decks, duplicate IDs, path traversal, non-GIF images, blank alt text, and unknown fields (agents.md 3.9)");
        assert!(parse_tour(&deck_json("")).is_err(), "no slides");
        assert!(
            parse_tour(&deck_json(&format!("{ONE},{ONE}"))).is_err(),
            "repeated id"
        );
        assert!(parse_tour(&deck_json(&ONE.replace("01-search.gif", "../x.gif"))).is_err());
        assert!(parse_tour(&deck_json(&ONE.replace("01-search.gif", "x.exe"))).is_err());
        assert!(parse_tour(&deck_json(&ONE.replace("Typing in the search box", " "))).is_err());
        assert!(parse_tour(&deck_json(&ONE.replace("\"id\"", "\"extra\":1,\"id\""))).is_err());
        assert!(parse_tour(r#"{"version":2,"slides":[]}"#).is_err());
    }

    #[test]
    fn the_shipped_deck_is_valid_and_in_plan_order() {
        let _why = br_testwhy::why!("documented: shipped assets/tour/tour.json must parse cleanly and match the 11-slide feature tour order (agents.md 3.9)");
        let json = include_str!("../../../../../assets/tour/tour.json");
        let d = parse_tour(json).unwrap();
        let d = d.for_edition(Edition::Full);
        let ids: Vec<&str> = d.slides.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            vec![
                "search", "timeline", "replay", "audio", "ask", "privacy", "security",
                "os-integrity", "local-ai", "mcp", "ipc"
            ],
            ids
        );
    }

    #[test]
    fn lite_sees_only_slides_that_are_true_for_lite() {
        let _why = br_testwhy::why!("sandbox F3: Setup's tour with Lite chosen promised instant replay, audio search and search by looks, and the counter said 11");
        let deck = parse_tour(include_str!("../../../../../assets/tour/tour.json")).unwrap().for_edition(Edition::Lite);
        let ids: Vec<&str> = deck.slides.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            vec!["search-lite", "timeline", "ask-lite", "privacy", "security", "os-integrity", "mcp", "ipc"],
            ids
        );
        assert_eq!("1 of 8", TourState::new(deck.slides.len(), deck.slide_ms, true).counter());
        assert!(parse_tour(&deck_json(&ONE.replace("\"id\"", "\"editions\":[\"pro\"],\"id\""))).is_err());
        assert!(parse_tour(&deck_json(&ONE.replace("\"id\"", "\"editions\":[\"full\"],\"id\""))).is_err(), "nothing for Lite");
        for catalog in crate::lang::CATALOGS {
            let words: std::collections::HashMap<String, String> = serde_json::from_str(catalog).unwrap();
            assert!(words.contains_key("{0} of {1}"));
        }
    }

    const FRAME: Tick = Tick {
        frame: true,
        slide: false,
    };
    const SLIDE: Tick = Tick {
        frame: false,
        slide: true,
    };

    #[test]
    fn an_animated_slide_plays_twice_then_moves_on() {
        let _why = br_testwhy::why!("documented: animated feature tour slides advance to the next slide after PLAYS_PER_SLIDE (2) plays (agents.md 3.9)");
        let mut s = TourState::new(3, 1000, false);
        s.frames = 4;
        for want in [1, 2, 3, 0] {
            assert_eq!(FRAME, s.tick(100));
            assert_eq!(want, s.frame);
        }
        assert_eq!(1, s.plays);
        for _ in 0..3 {
            assert_eq!(FRAME, s.tick(100));
        }
        assert_eq!(SLIDE, s.tick(100));
        assert_eq!((1, 0, 0), (s.index, s.frame, s.plays));
    }

    #[test]
    fn still_mode_never_animates() {
        let _why = br_testwhy::why!("documented: when Windows animations are off, tour stays on frame 0 and advances by slide_ms (agents.md 3.9)");
        let mut s = TourState::new(2, 1000, true);
        s.frames = 10;
        assert_eq!(Tick::default(), s.tick(100));
        assert_eq!(0, s.frame);
        for _ in 0..9 {
            s.tick(100);
        }
        assert_eq!(1, s.index, "a still slide moves on after slide_ms");
    }
}
