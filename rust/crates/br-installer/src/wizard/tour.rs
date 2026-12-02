// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Feature tour on the Progress page while models download (plan 0.4.2 item 3).
//!
//! The slides are data: `tour/tour.json` plus one GIF per slide inside the payload zip, so they
//! can be added or reordered without code changes. This module holds the deck format and the
//! timing state; `tour_player` draws it.

use serde::Deserialize;

/// Payload folder of the tour.
pub const TOUR_DIR: &str = "tour";
pub const TOUR_JSON: &str = "tour/tour.json";

const MAX_SLIDES: usize = 20;
const MAX_TITLE: usize = 60;
const MAX_TEXT: usize = 240;
/// Time a slide without animation (no GIF, or Limited Motion) stays up.
pub const DEFAULT_SLIDE_MS: u32 = 7000;
/// Plan 0.4.4 item 5: an animated slide moves on after its GIF has played this many times.
pub const PLAYS_PER_SLIDE: u32 = 2;
/// Frame time of the recorded GIFs (10 fps).
pub const FRAME_MS: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TourSlide {
    pub id: String,
    pub title: String,
    pub text: String,
    /// GIF file name inside `tour/`; may be missing from the payload (text only then).
    pub image: String,
    /// Screen-reader description of the animation.
    pub alt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TourDeck {
    pub version: u32,
    #[serde(default = "default_slide_ms")]
    pub slide_ms: u32,
    pub slides: Vec<TourSlide>,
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

/// Parses and checks `tour.json`. A deck that fails a check is not shown at all.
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
        if s.alt.trim().is_empty() {
            return Err(format!("tour.json: slide '{}' needs alt text", s.id));
        }
        if !safe_file_name(&s.image) {
            return Err(format!("tour.json: slide '{}' image name", s.id));
        }
    }
    Ok(deck)
}

/// What a timer tick changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tick {
    pub frame: bool,
    pub slide: bool,
}

/// Slide and frame position. `still` (Limited Motion or Windows animations off) keeps frame 0.
/// An animated slide plays its GIF `PLAYS_PER_SLIDE` times, then the next slide starts; a slide
/// with one frame stays up for `slide_ms`. There are no Back and Next buttons (plan 0.4.4 item 5).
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

    /// Called every `FRAME_MS`.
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

    /// The next slide, wrapping after the last.
    pub fn next(&mut self) {
        self.index = (self.index + 1) % self.slides;
        self.frame = 0;
        self.frames = 1;
        self.elapsed_ms = 0;
        self.plays = 0;
    }

    /// "3 of 12".
    pub fn counter(&self) -> String {
        format!("{} of {}", self.index + 1, self.slides)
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
    fn parses_a_valid_deck() {
        let d = parse_tour(&deck_json(ONE)).unwrap();
        assert_eq!(1, d.slides.len());
        assert_eq!(7000, d.slide_ms);
    }

    #[test]
    fn rejects_bad_decks() {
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
        let json = include_str!("../../../../../assets/tour/tour.json");
        let d = parse_tour(json).unwrap();
        let ids: Vec<&str> = d.slides.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            vec![
                "search", "timeline", "replay", "audio", "ask", "privacy", "security",
                "os-integrity", "local-ai", "mcp", "ipc"
            ],
            ids
        );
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
        let mut s = TourState::new(3, 1000, false);
        s.frames = 4;
        // First play: frames 1, 2, 3, then back to 0.
        for want in [1, 2, 3, 0] {
            assert_eq!(FRAME, s.tick(100));
            assert_eq!(want, s.frame);
        }
        assert_eq!(1, s.plays);
        // Second play ends on the next slide, whatever slide_ms says.
        for _ in 0..3 {
            assert_eq!(FRAME, s.tick(100));
        }
        assert_eq!(SLIDE, s.tick(100));
        assert_eq!((1, 0, 0), (s.index, s.frame, s.plays));
    }

    #[test]
    fn a_slide_without_animation_stays_for_slide_ms_and_the_deck_wraps() {
        let mut s = TourState::new(2, 1000, false);
        for _ in 0..9 {
            assert_eq!(Tick::default(), s.tick(100));
        }
        assert_eq!(SLIDE, s.tick(100));
        assert_eq!(1, s.index);
        for _ in 0..9 {
            s.tick(100);
        }
        assert_eq!(SLIDE, s.tick(100));
        assert_eq!(0, s.index, "wraps after the last slide");
        assert_eq!("1 of 2", s.counter());
    }

    #[test]
    fn still_mode_never_animates() {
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
