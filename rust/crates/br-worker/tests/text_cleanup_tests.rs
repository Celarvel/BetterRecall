// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! What the text reading puts right after the model: letters of the wrong script, icons, lost spaces.

use br_contracts::OcrLine;
use br_worker::models::ocr::icons;
use br_worker::models::ocr::look_alikes::one_script;
use br_worker::models::ocr::ocr_math::{CtcResult, OcrMath};

#[test]
fn look_alike_letters_follow_their_word() {
    let _why = br_testwhy::why!("D-113: OCR 2.0 wrote Cyrillic letters into Latin words, so a search for Mara or KB found nothing; look-alikes take the script of their word, real Russian and Greek stay");
    for (from, to) in [
        ("М\u{430}r\u{430}", "Mara"),
        ("Ty\u{440}e", "Type"),
        ("936 K\u{412}", "936 KB"),
        ("Мосkва", "Москва"),
        ("Позвоните Ивану c утра", "Позвоните Ивану с утра"),
    ] {
        assert_eq!(one_script(from.to_string()), to);
    }
    for same in ["Привет PDF в Word", "Ελλάδα και Word", "10 kΩ", "с 9 до 18", "Plain text", "сор на Word"] {
        assert_eq!(one_script(same.to_string()), same);
    }
}

fn read(text: &str, confidence: f32) -> Option<OcrLine> {
    Some(OcrLine {
        text: text.to_string(),
        x: 0,
        y: 0,
        w: if text.chars().count() > 3 { 200 } else { 20 },
        h: 20,
        confidence,
        cuts: Vec::new(),
        edges: Vec::new(),
        entities: None,
        icon_chars: 0,
    })
}

#[test]
fn only_icons_are_marked_never_a_real_single_letter() {
    let _why = br_testwhy::why!("D-115: icons are read as stray characters; real letters can score as low as 0.36, so a low score alone is no proof and a letter of a script used on the page stays");
    let mut lines = [
        read("Settings and files", 0.99),
        read("E", 0.44),
        read("7", 0.5),
        read("✓", 0.45),
        read("\u{410}", 0.45),
        read("ค", 0.59),
        read("≡", 0.88),
        read("早", 0.03),
    ];
    icons::mark_alone(&mut lines);
    let marked: Vec<&str> = lines.iter().flatten().filter(|l| l.icon_chars > 0).map(|l| l.text.as_str()).collect();
    assert_eq!(marked, ["ค", "≡", "早"]);
    assert_eq!(lines[4].as_ref().map(|l| l.text.as_str()), Some("A"));
    let mut alone = [read("E", 0.44), read("ж", 0.36)];
    icons::mark_alone(&mut alone);
    assert!(alone.iter().flatten().all(|l| l.icon_chars == 0), "no other text on the page, no proof");
}

#[test]
fn an_icon_before_a_word_needs_two_signs() {
    let _why = br_testwhy::why!("D-115: an icon beside a label was read as part of it (수 Send); it is left out when the model is unsure of it, sure of the label, and it does not belong to the label");
    let cuts = |lead: i32| [0, lead, lead + 5, lead + 15, lead + 25, lead + 35, lead + 45];
    let sure = |first: f32| [first, 0.9, 0.99, 0.98, 0.99, 0.97];
    assert_eq!(icons::joined("수 Send", &sure(0.1), &cuts(18), 20), 2);
    assert_eq!(icons::joined("수 Send", &sure(0.9), &cuts(18), 20), 0, "sure of it");
    assert_eq!(icons::joined("A Send", &sure(0.4), &cuts(12), 20), 0, "a letter as wide as a letter");
}

#[test]
fn a_lost_space_between_two_words_comes_back() {
    let _why = br_testwhy::why!("D-113: a name and the time beside it were read as one word (JonasToday), so a search for the name missed it; a wide gap before a capital gets its space back, camelCase stays");
    let ctc = |gap: i32| {
        let text = "JonasToday";
        let start: Vec<i32> = (0..10).map(|i| i * 2 + if i >= 5 { gap } else { 0 }).collect();
        CtcResult { text: text.to_string(), confidence: 0.9, step_end: start.clone(), step_start: start, sure: vec![0.9; 10] }
    };
    let mut wide = ctc(3);
    OcrMath::add_lost_spaces(&mut wide, 0.15);
    assert_eq!(wide.text, "Jonas Today");
    assert_eq!((wide.step_start.len(), wide.step_end.len(), wide.sure.len()), (11, 11, 11));
    let mut close = ctc(0);
    OcrMath::add_lost_spaces(&mut close, 0.15);
    assert_eq!(close.text, "JonasToday");
}
