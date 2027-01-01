// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Explicit text check: what the agent sends for each window, the scores that come back and the limits. At the lower
//! limit 3 of 1,000 harmless texts are wrongly found, at the higher one 1 of 1,000.

use serde::{Deserialize, Serialize};

pub const MODEL_DIR: &str = "adult-text";
pub const MODEL_FILE: &str = "model.onnx";
pub const MODEL_SIZE: u64 = 4_356_475;
pub const MODEL_SHA256: &str = "afbc481c94ab78177f9c661839226ed10ef61d3f87d792f7c5e04d4a0ecfa54a";
pub const OP: &str = "explicit_text";

pub const TEXT_ALONE: f32 = 3.2;
pub const TEXT_WITH_TITLE: f32 = 1.8;
pub const TITLE: f32 = 1.51;
pub const TEXT_WORTH_A_LOOK: f32 = 0.49;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitItem {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExplicitScore {
    pub title: Option<f32>,
    pub text: Option<f32>,
}

impl ExplicitScore {
    pub fn from_floats(f: &[f32]) -> Vec<Self> {
        let known = |v: f32| (!v.is_nan()).then_some(v);
        f.as_chunks::<2>().0.iter().map(|&[title, text]| Self { title: known(title), text: known(text) }).collect()
    }

    pub fn is_explicit(&self) -> bool {
        self.text.is_some_and(|t| t >= TEXT_ALONE || (t >= TEXT_WITH_TITLE && self.title.is_some_and(|x| x >= TITLE)))
    }

    pub fn worth_a_look(&self) -> bool {
        self.is_explicit() || self.text.is_some_and(|t| t >= TEXT_WORTH_A_LOOK) || self.title.is_some_and(|t| t >= TITLE)
    }
}
