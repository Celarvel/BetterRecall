// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Atomic file replacement, and the variant for key and secret files that leaves no second temp file behind after a crash.

use std::io;
use std::path::Path;

use br_contracts::atomic_file::{with_suffix, write_with};
pub use br_contracts::atomic_file::{write, write_unsynced};

pub fn write_secret(
    path: &Path,
    bytes: &[u8],
    fsync: bool,
    publish: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    write_with(path, &with_suffix(path, ".tmp"), bytes, fsync, publish)
}
