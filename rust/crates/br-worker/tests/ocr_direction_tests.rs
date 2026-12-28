// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Reading order of right-to-left lines that BetterRecall OCR 2.0 returns from left to right.

use br_worker::models::ocr::direction::reading_order;

#[test]
fn a_number_with_hyphens_keeps_its_order_beside_brackets_s25_a1() {
    let _why = br_testwhy::why!("sweep 25 A1: brackets are mirrored in right-to-left text, but the check of the order compared them unmirrored, so a line with brackets kept its card number backwards and the number was not hidden");
    let r = reading_order("0366-1283-0151-4532 :(\u{627}\u{632}\u{64a}\u{641}) \u{629}\u{642}\u{627}\u{637}\u{628}").unwrap();
    assert_eq!("\u{628}\u{637}\u{627}\u{642}\u{629} (\u{641}\u{64a}\u{632}\u{627}): 4532-0151-1283-0366", r.text);
}

#[test]
fn lines_come_back_in_the_order_they_are_read() {
    let _why = br_testwhy::why!("0.8.0 OCR 2.0: the model returns Arabic, Persian and Urdu from left to right as drawn; the line is put into reading order with numbers, addresses and brackets intact, checked on 3,680 drawn lines");
    for (screen, read) in [
        ("\u{627}\u{62f}\u{63a} 0901234567 \u{641}\u{62a}\u{627}\u{647}", "\u{647}\u{627}\u{62a}\u{641} 0901234567 \u{63a}\u{62f}\u{627}"),
        ("\u{641}\u{62a}\u{627}\u{647} 456-123-090 \u{645}\u{642}\u{631}", "\u{631}\u{642}\u{645} 090-123-456 \u{647}\u{627}\u{62a}\u{641}"),
        ("\u{646}\u{622}\u{644}\u{627} user@example.com :\u{62f}\u{64a}\u{631}\u{628}", "\u{628}\u{631}\u{64a}\u{62f}: user@example.com \u{627}\u{644}\u{622}\u{646}"),
        ("(\u{62f}\u{62c})\u{628}\u{627}", "\u{627}\u{628}(\u{62c}\u{62f})"),
    ] {
        let r = reading_order(screen).expect("a right-to-left line");
        assert_eq!(read, r.text);
        let mut from = r.from.clone();
        from.sort_unstable();
        assert_eq!((0..screen.chars().count()).collect::<Vec<_>>(), from, "every character keeps its place on the screen");
    }
    assert!(reading_order("Invoice 2026-118 \u{4f1a}\u{8bae}").is_none());
}
