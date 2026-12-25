// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Writes the command line text of the user guide for `Scripts/wiki.py`: one page, or every page after a line `@@ <page>`.

use br_wiki::{ascii, page, pages};

fn main() {
    match std::env::args().nth(1) {
        Some(id) => match page(&id) {
            Some(p) => print!("{}", ascii::page_text(p, None, ascii::DEFAULT_WIDTH)),
            None => {
                eprint!("{}", ascii::unknown_page_text(&id));
                std::process::exit(1);
            }
        },
        None => {
            for p in pages() {
                print!("@@ {}\n{}", p.id, ascii::page_text(p, None, ascii::DEFAULT_WIDTH));
            }
        }
    }
}
