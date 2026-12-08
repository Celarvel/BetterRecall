// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! In-app copy of the installed version's release notes (0.4.6 S9): `RELEASE-NOTES.md` bundled
//! by `Scripts/release_layout.py`, shown as plain text (headings, bullets, paragraphs).

use std::path::{Path, PathBuf};

/// Name of the bundled notes file in the install folder.
pub const RELEASE_NOTES_FILE: &str = "RELEASE-NOTES.md";
/// Larger files are cut at this size.
pub const MAX_NOTES_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotesLine {
    Heading(String),
    Bullet { depth: usize, text: String },
    Text(String),
    Blank,
}

/// Where the notes file can be: the install root (release layout) or next to the UI exe.
fn candidates(ui_exe_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(2);
    if let Some(parent) = ui_exe_dir.parent() {
        out.push(parent.join(RELEASE_NOTES_FILE));
    }
    out.push(ui_exe_dir.join(RELEASE_NOTES_FILE));
    out
}

/// Reads the bundled notes (capped at [`MAX_NOTES_BYTES`]); `None` when the install has none.
pub fn load_notes(ui_exe_dir: Option<&Path>) -> Option<String> {
    let dir = ui_exe_dir?;
    for path in candidates(dir) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let cut = &bytes[..bytes.len().min(MAX_NOTES_BYTES)];
        let text = String::from_utf8_lossy(cut).into_owned();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

/// Lines to show: the bundled notes parsed, or one line saying the install has none.
pub fn notes_lines(ui_exe_dir: Option<&Path>, not_included: &str) -> Vec<NotesLine> {
    match load_notes(ui_exe_dir) {
        Some(text) => markdown_lines(&text),
        None => vec![NotesLine::Text(not_included.to_string())],
    }
}

/// Minimal Markdown to text: `#` headings, `-`/`*` bullets (indent = depth), `**x**` and
/// backticks stripped, `[text](url)` shown as `text (url)`. Repeated blank lines collapse.
pub fn markdown_lines(md: &str) -> Vec<NotesLine> {
    let mut out: Vec<NotesLine> = Vec::new();
    for raw in md.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            if !matches!(out.last(), None | Some(NotesLine::Blank)) {
                out.push(NotesLine::Blank);
            }
            continue;
        }
        if trimmed.starts_with('#') {
            let text = trimmed.trim_start_matches('#').trim();
            out.push(NotesLine::Heading(inline_text(text)));
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let indent = line.len() - trimmed.len();
            out.push(NotesLine::Bullet {
                depth: indent / 2,
                text: inline_text(rest.trim()),
            });
            continue;
        }
        if trimmed.chars().all(|c| c == '-' || c == '*' || c == '_') {
            continue; // horizontal rule
        }
        out.push(NotesLine::Text(inline_text(trimmed)));
    }
    while matches!(out.last(), Some(NotesLine::Blank)) {
        out.pop();
    }
    out
}

fn inline_text(s: &str) -> String {
    let s = s.replace("**", "").replace("__", "").replace('`', "");
    // [text](url) -> text (url)
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else {
            break;
        };
        let tail = &after[close + 2..];
        let Some(end) = tail.find(')') else {
            break;
        };
        out.push_str(&rest[..open]);
        let text = &after[..close];
        let url = &tail[..end];
        out.push_str(text);
        if !url.is_empty() && url != text {
            out.push_str(" (");
            out.push_str(url);
            out.push(')');
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_lines_map_headings_and_bullets() {
        let md = "# BetterRecall 0.4.6\r\n\r\n\r\n## Fixes\n- **Bold** fix with `code`\n  * nested [link](https://example.test)\nPlain text.\n---\n";
        assert_eq!(
            markdown_lines(md),
            vec![
                NotesLine::Heading("BetterRecall 0.4.6".into()),
                NotesLine::Blank,
                NotesLine::Heading("Fixes".into()),
                NotesLine::Bullet { depth: 0, text: "Bold fix with code".into() },
                NotesLine::Bullet { depth: 1, text: "nested link (https://example.test)".into() },
                NotesLine::Text("Plain text.".into()),
            ]
        );
    }

    #[test]
    fn missing_file_shows_not_included() {
        let msg = "Release notes are not included in this install.";
        assert_eq!(notes_lines(None, msg), vec![NotesLine::Text(msg.into())]);
        let dir = std::env::temp_dir().join("br-ui-release-notes-missing-test").join("ui");
        assert_eq!(notes_lines(Some(&dir), msg), vec![NotesLine::Text(msg.into())]);
    }

    #[test]
    fn notes_found_in_install_root_and_capped() {
        let root = std::env::temp_dir().join(format!("br-ui-release-notes-{}", std::process::id()));
        let ui = root.join("ui");
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::write(root.join(RELEASE_NOTES_FILE), "x".repeat(MAX_NOTES_BYTES + 10)).unwrap();
        let text = load_notes(Some(&ui)).unwrap();
        assert_eq!(text.len(), MAX_NOTES_BYTES);
        let _ = std::fs::remove_dir_all(&root);
    }
}
