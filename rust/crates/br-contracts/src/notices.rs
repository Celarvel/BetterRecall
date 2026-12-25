// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ids in ui.noticesHidden that the window writes and the agent takes out again.

pub const NAMES_READABLE: &str = "namesReadable";

pub fn without(hidden: &str, id: &str) -> Option<String> {
    let ids = || hidden.split(',').map(str::trim);
    ids().any(|x| x == id).then(|| ids().filter(|x| *x != id).collect::<Vec<_>>().join(","))
}
