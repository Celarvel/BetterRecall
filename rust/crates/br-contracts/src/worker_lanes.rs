// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Worker execution lanes: screen reads, embedding and audio transcription run beside each other; every other op runs alone.

pub const PARALLEL_LANES: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExecLane {
    Ocr,
    Main,
    Audio,
    Exclusive,
}

impl ExecLane {
    pub fn of(op: &str) -> Self {
        match op {
            "ocr" => Self::Ocr,
            "embed_image" | "embed_text" | "nsfw_check" | crate::placement::PLACEMENT_OP => Self::Main,
            "transcribe" => Self::Audio,
            _ => Self::Exclusive,
        }
    }

    pub fn shares_with(self, other: Self) -> bool {
        self == other || self == Self::Exclusive || other == Self::Exclusive
    }
}
