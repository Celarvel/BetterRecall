// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Worker execution lanes: screen reads run beside embedding and audio work; every other op runs alone.

pub const PARALLEL_LANES: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExecLane {
    Ocr,
    Main,
    Exclusive,
}

impl ExecLane {
    pub fn of(op: &str) -> Self {
        match op {
            "ocr" => Self::Ocr,
            "embed_image" | "embed_text" | "nsfw_check" | "transcribe" => Self::Main,
            _ => Self::Exclusive,
        }
    }

    pub fn shares_with(self, other: Self) -> bool {
        self == other || self == Self::Exclusive || other == Self::Exclusive
    }
}
