// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! `betterrecall wiki`: the user guide as plain text. It is part of the program, so it needs neither the agent nor the pipe.

use std::io::Write;

use br_wiki::{ascii, find_page};

use crate::USAGE;

pub fn run_wiki_cli<W1: Write, W2: Write>(args: &[String], width: usize, stdout: &mut W1, stderr: &mut W2) -> i32 {
    let (text, code) = match answer(args, width) {
        Ok(text) => (text, 0),
        Err(text) => (text, 1),
    };
    let _ = if code == 0 { stdout.write_all(text.as_bytes()) } else { stderr.write_all(text.as_bytes()) };
    code
}

fn answer(args: &[String], width: usize) -> Result<String, String> {
    let Some(first) = args.first() else {
        return Ok(ascii::contents_text(width));
    };
    let words = args[1..].join(" ");
    if first.eq_ignore_ascii_case("--search") {
        if words.trim().is_empty() {
            return Err(format!("{USAGE}\n"));
        }
        return ascii::search_text(&words, width)
            .ok_or_else(|| format!("The user guide has nothing about \"{}\".\nAll pages: {}\n", ascii::ascii(words.trim()), ascii::COMMAND));
    }
    if first.starts_with('-') {
        return Err(format!("{USAGE}\n"));
    }
    if let Some(page) = find_page(&args.join(" ")) {
        return Ok(ascii::page_text(page, None, width));
    }
    let Some(page) = find_page(first) else {
        return Err(ascii::unknown_page_text(&args.join(" ")));
    };
    match page.section(&words) {
        Some(section) => Ok(ascii::page_text(page, Some(section), width)),
        None => Err(ascii::unknown_section_text(page, &words)),
    }
}
