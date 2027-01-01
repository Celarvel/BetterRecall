// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Order of the saved on-screen text, its places on the picture, and icons read as letters.

use br_agent::privacy::{RedactionOptions, Redactor, text_blocks::TextBlocks};
use br_contracts::OcrLine;
use br_contracts::text_places::TextPlaces;

fn line(text: &str, x: i32, y: i32, w: i32) -> OcrLine {
    let n = text.chars().count() as i32;
    OcrLine {
        text: text.to_string(),
        x,
        y,
        w,
        h: 20,
        confidence: 0.99,
        cuts: (0..=n).map(|i| x + w * i / n).collect(),
        edges: Vec::new(),
        entities: None,
        icon_chars: 0,
    }
}

fn read(lines: &[OcrLine]) -> Vec<Vec<&str>> {
    TextBlocks::order(lines).into_iter().map(|b| b.into_iter().map(|i| lines[i].text.as_str()).collect()).collect()
}

#[test]
fn a_chat_reads_message_by_message_before_the_side_columns() {
    let _why = br_testwhy::why!("D-113: a chat screen was saved row by row, channel names and member names mixed into the messages; text is split into blocks first, the one with the most text comes first");
    let mut lines = Vec::new();
    for (i, ch) in ["# general", "# help", "# releases", "# off-topic"].iter().enumerate() {
        lines.push(line(ch, 20, 20 + 32 * i as i32, 90));
    }
    for (i, who) in ["Mara", "Jonas", "Linh", "Petra"].iter().enumerate() {
        lines.push(line(who, 1200, 24 + 40 * i as i32, 60));
    }
    for i in 0..4 {
        lines.push(line(&format!("Name {i} Today at 14:1{i}"), 300, 20 + 56 * i, 160));
        lines.push(line(&format!("Message {i} with enough words to be the main part of this screen"), 300, 42 + 56 * i, 700));
    }
    let blocks = read(&lines);
    let flat: Vec<&str> = blocks.iter().flatten().copied().collect();
    assert_eq!(flat.len(), lines.len(), "no line may get lost");
    for i in 0..4 {
        assert!(flat[2 * i].starts_with(&format!("Name {i}")) && flat[2 * i + 1].starts_with(&format!("Message {i}")), "{flat:?}");
    }
    assert_eq!(&flat[8..12], ["# general", "# help", "# releases", "# off-topic"]);
}

#[test]
fn a_file_list_reads_row_by_row() {
    let _why = br_testwhy::why!("D-113: a table read by columns tears each file name from its date and size; lines in three or more matching columns are read row by row");
    let mut lines = Vec::new();
    for i in 0..6 {
        let y = 40 + 32 * i;
        lines.push(line(&format!("{} KB", 10 + i), 900, y, 50));
        lines.push(line(&format!("report {i}.docx"), 260, y, 120));
        lines.push(line(&format!("0{i}/01/2027"), 600, y, 90));
    }
    let flat: Vec<&str> = read(&lines).into_iter().flatten().collect();
    assert_eq!(&flat[..3], ["report 0.docx", "00/01/2027", "10 KB"], "{flat:?}");
    assert_eq!(&flat[3..6], ["report 1.docx", "01/01/2027", "11 KB"], "{flat:?}");
}

#[test]
fn places_follow_the_saved_text_and_leave_hidden_parts_out() {
    let _why = br_testwhy::why!("D-113: the places of the text are saved for selecting it on the picture; a hidden mail address may leave neither its characters nor their places, and each line must match its text");
    let mail = "Write to someone@example.com today";
    let lines = [line(mail, 100, 50, 340), line("Second line", 100, 76, 110)];
    let r = Redactor::apply(&lines, &[], RedactionOptions { emails: true, ..RedactionOptions::NONE }, "");
    let p = TextPlaces::decode(&r.places_on(1000, 500)).expect("places");
    let text: Vec<&str> = r.text.split('\n').filter(|t| !t.is_empty()).collect();
    assert_eq!(text, ["Write to today", "Second line"]);
    assert_eq!((p.width, p.height, p.lines.len()), (1000, 500, 2));
    for (t, l) in text.iter().zip(&p.lines) {
        assert_eq!(t.chars().count(), l.chars.len());
    }
    let (from, to) = (100 + 90, 100 + 280);
    assert!(p.lines[0].chars.iter().all(|c| c[1] <= from || c[0] >= to - 10), "{:?}", p.lines[0].chars);
    assert_eq!(p.lines[0].chars.last(), Some(&[430, 440]));
}

#[test]
fn damaged_places_are_refused_and_never_panic() {
    let _why = br_testwhy::why!("D-113: places come back from the database and go to the window; cut or foreign bytes must read as nothing, not crash it");
    let whole = Redactor::apply(&[line("Some words here", 5, 9, 150), line("مرحبا", 400, 90, 60)], &[], RedactionOptions::NONE, "").places_on(800, 600);
    assert!(TextPlaces::decode(&whole).is_some());
    for n in 0..whole.len() {
        let _ = TextPlaces::decode(&whole[..n]);
    }
    assert!(TextPlaces::decode(&[]).is_none() && TextPlaces::decode(&[9, 1, 1]).is_none());
    assert!(TextPlaces::decode(&[1, 2, 2, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x0f]).is_none());
}

#[test]
fn a_marked_icon_leaves_the_text_but_not_the_redaction() {
    let _why = br_testwhy::why!("D-115: icons were saved as stray letters; they leave the saved text, but a line still goes through redaction as a whole so nothing secret stays in the picture");
    let mut icon = line("Q", 40, 20, 20);
    icon.icon_chars = 1;
    let mut joined = line("O someone@example.com", 40, 60, 210);
    joined.icon_chars = 2;
    let r = Redactor::apply(&[icon, joined, line("Files", 40, 100, 50)], &[], RedactionOptions { emails: true, ..RedactionOptions::NONE }, "");
    assert_eq!(r.text.split_whitespace().collect::<Vec<_>>(), ["Files"]);
    assert!(r.boxes.iter().any(|b| b.y <= 60 && b.x <= 62 && b.x + b.w >= 248), "{:?}", r.boxes);
}
