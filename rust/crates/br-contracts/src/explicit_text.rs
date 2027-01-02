// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Explicit text check: what the agent sends for each window, the scores that come back and the limits. At the lower
//! limit 3 of 1,000 harmless screens are wrongly found, at the higher one 1 of 1,000. The text score of a window is the
//! one of its highest text block. Two other ways to combine the parts of a block are only logged, to compare them. Model: Celarvel-Text-NSFW-Filter 1.0 Lite, int8.

use serde::{Deserialize, Serialize};

pub const MODEL_DIR: &str = "adult-text";
pub const MODEL_FILE: &str = "model.onnx";
pub const MODEL_SIZE: u64 = 4_356_475;
pub const MODEL_SHA256: &str = "ce3f09c75a778096c3267427a074de19f8975f5638d994393ea2637cc00e9528";
pub const OP: &str = "explicit_text";

pub const TEXT_ALONE: f32 = 2.56;
pub const TEXT_WITH_TITLE: f32 = 2.18;
pub const TITLE: f32 = 1.26;
pub const TRIED_HIGHEST: f32 = 2.39;
pub const TRIED_ALL: f32 = 1.80;
pub const TEXT_WORTH_A_LOOK: f32 = 1.07;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitItem {
    pub title: String,
    pub blocks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExplicitScore {
    pub title: Option<f32>,
    pub text: Option<f32>,
    pub highest: Option<f32>,
    pub all: Option<f32>,
}

impl ExplicitScore {
    pub fn from_floats(f: &[f32]) -> Vec<Self> {
        let known = |v: f32| (!v.is_nan()).then_some(v);
        f.as_chunks::<4>()
            .0
            .iter()
            .map(|&[title, text, highest, all]| Self { title: known(title), text: known(text), highest: known(highest), all: known(all) })
            .collect()
    }

    pub fn is_explicit(&self) -> bool {
        self.text.is_some_and(|t| t >= TEXT_ALONE || (t >= TEXT_WITH_TITLE && self.title.is_some_and(|x| x >= TITLE)))
    }

    pub fn worth_a_look(&self) -> bool {
        self.is_explicit()
            || self.highest.is_some_and(|t| t >= TRIED_HIGHEST)
            || self.all.is_some_and(|t| t >= TRIED_ALL)
            || self.text.is_some_and(|t| t >= TEXT_WORTH_A_LOOK) || self.title.is_some_and(|t| t >= TITLE)
    }
}
