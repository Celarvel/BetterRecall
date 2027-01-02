// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Embeds the version information of `betterrecall.exe`.

#[path = "../version_info.rs"]
mod version_info;

fn main() {
    version_info::embed("betterrecall", "BetterRecall command line");
}
