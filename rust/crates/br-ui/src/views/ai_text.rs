// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Formatted text written by an AI: bold, lists, tables and code, never pictures or links, except [S1], which opens that source.

use gpui::{App, Div, ElementId, ParentElement as _, Styled as _, Window, div, px};
use gpui_component::text::TextView;

use crate::fluent::tokens::FluentTheme;

const SOURCE: &str = "#s";

pub fn ai_text(id: impl Into<ElementId>, text: &str, t: &FluentTheme) -> Div {
    ai_text_with_sources(id, text, &[], |_, _, _| {}, t)
}

pub fn ai_text_with_sources(
    id: impl Into<ElementId>,
    text: &str,
    sources: &[i32],
    open: impl Fn(i32, &mut Window, &mut App) + Send + Sync + 'static,
    t: &FluentTheme,
) -> Div {
    // PRIVACY: a link or a remote picture chosen by the AI could carry captured text away, so the only links are the ones made here from [S1], and they open a capture.
    div().w_full().min_w_0().text_size(px(14.0)).line_height(px(20.0)).text_color(t.text_primary).child(
        TextView::markdown(id, inert(text, sources))
            .style(crate::views::gate_editor::docs_text_style(t))
            .selectable(true)
            .on_link_click(move |url, _, window, cx| {
                if let Some(num) = url.strip_prefix(SOURCE).and_then(|n| n.parse().ok()) {
                    open(num, window, cx);
                }
            }),
    )
}

fn inert(text: &str, sources: &[i32]) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let start = line.trim_start();
        let mark = start.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = mark.map_or(0, |m| start.chars().take_while(|c| *c == m).count());
        match fence {
            Some((m, n)) => {
                if mark == Some(m) && run >= n && start[run..].trim().is_empty() {
                    fence = None;
                }
                out.push_str(line);
            }
            None if run >= 3 && !(mark == Some('`') && start[run..].contains('`')) => {
                fence = mark.map(|m| (m, run));
                out.push_str(line);
            }
            None => inert_line(line, sources, &mut out),
        }
    }
    out
}

fn cited(rest: &str) -> Option<(usize, Vec<i32>)> {
    let inner = rest.strip_prefix('[')?;
    let end = inner.find(']')?;
    let nums = inner[..end]
        .split([',', ';'])
        .map(|part| part.trim().strip_prefix('S')?.parse().ok())
        .collect::<Option<Vec<i32>>>()?;
    Some((end + 2, nums))
}

fn inert_line(line: &str, sources: &[i32], out: &mut String) {
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            let run = rest.chars().take_while(|c| *c == '`').count();
            let end = code_end(&rest[run..], run).map_or(run, |e| run + e);
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if c == '\\' {
            let n = 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            out.push_str(&rest[..n]);
            rest = &rest[n..];
            continue;
        }
        if c == '['
            && !out.ends_with('!')
            && let Some((len, nums)) = cited(rest)
            && nums.iter().any(|n| sources.contains(n))
        {
            let links: Vec<String> = nums
                .iter()
                .map(|n| if sources.contains(n) { format!("[\\[S{n}\\]]({SOURCE}{n})") } else { format!("\\[S{n}\\]") })
                .collect();
            out.push_str(&links.join(" "));
            rest = &rest[len..];
            continue;
        }
        let after_word = |w: &str| rest.get(..w.len()).is_some_and(|s| s.eq_ignore_ascii_case(w));
        let opens = matches!(c, '<' | '@')
            || c == '[' && out.ends_with('!')
            || matches!(c, '(' | ':') && out.ends_with(']')
            || after_word("://");
        if opens {
            out.push('\\');
        } else if after_word("www.") {
            out.push_str(&rest[..3]);
            out.push('\\');
            rest = &rest[3..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
}

fn code_end(text: &str, run: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(i) = text[at..].find('`') {
        let from = at + i;
        let n = text[from..].chars().take_while(|c| *c == '`').count();
        if n == run {
            return Some(from + n);
        }
        at = from + n;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::inert;

    #[test]
    fn ai_text_keeps_no_link_picture_or_html() {
        let _why = br_testwhy::why!("D-98: AI answers are drawn with formatting; a link or remote picture the AI writes could carry captured text away, so they stay plain text, and code keeps its characters");
        for (text, want) in [
            ("**[S1]**: a `x` *b*", "**[S1]**: a `x` *b*"),
            ("[S3]: Chrome", "[S3]\\: Chrome"),
            ("[a](https://x.example/?q=1)", "[a]\\(https\\://x.example/?q=1)"),
            ("![p](https://x.example/p.png)", "!\\[p]\\(https\\://x.example/p.png)"),
            ("<img src=x> <https://x.example>", "\\<img src=x> \\<https\\://x.example>"),
            ("WWW.x.example a@b.example", "WWW\\.x.example a\\@b.example"),
            ("`<a>[b](c)` <d>", "`<a>[b](c)` \\<d>"),
            ("`open <a>", "`open \\<a>"),
            ("```\n<a>[b](c)\n```\n<d>", "```\n<a>[b](c)\n```\n\\<d>"),
            ("\\[a](b) é", "\\[a]\\(b) é"),
        ] {
            assert_eq!(want, inert(text, &[]), "{text}");
        }
    }

    #[test]
    fn a_cited_source_is_the_only_link() {
        let _why = br_testwhy::why!("D-99: [S1] in an AI answer opens that capture; only numbers of real sources become links, and an address the AI writes next to one stays plain text");
        for (text, want) in [
            ("**[S1]**: a", "**[\\[S1\\]](#s1)**: a"),
            ("[S1][S2]", "[\\[S1\\]](#s1)[\\[S2\\]](#s2)"),
            ("[S1, S2, S9]", "[\\[S1\\]](#s1) [\\[S2\\]](#s2) \\[S9\\]"),
            ("[S9] `[S1]`", "[S9] `[S1]`"),
            ("[S1](https://x.example)", "[\\[S1\\]](#s1)(https\\://x.example)"),
            ("![S1](x)", "!\\[S1]\\(x)"),
            ("[a](#s1)", "[a]\\(#s1)"),
        ] {
            assert_eq!(want, inert(text, &[1, 2]), "{text}");
        }
    }
}
