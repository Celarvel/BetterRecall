// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate rule names: the one rule for what a name may be, and how a name shares a request line with its JSON payload.

use serde::de::IgnoredAny;

pub const GATE_RULE_NAME_MAX_BYTES: usize = 128;
pub const GATE_RULE_NAME_ERROR: &str = "Rule names are text without line breaks, up to 128 bytes.";

pub fn gate_rule_name_ok(name: &str) -> bool {
    (1..=GATE_RULE_NAME_MAX_BYTES).contains(&name.len())
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
}

pub fn is_hidden_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

const NAME_SHOWN_CHARS: usize = 60;

pub fn gate_name_shown(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            out.push(' ');
        } else if is_hidden_char(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() <= NAME_SHOWN_CHARS {
        return out;
    }
    let head: String = out.chars().take(NAME_SHOWN_CHARS - 1).collect();
    format!("{head}\u{2026}")
}

pub fn gate_rule_wire(name: &str) -> String {
    serde_json::Value::from(name).to_string()
}

pub fn gate_rule_arg(rest: &str) -> Option<String> {
    let rest = rest.trim();
    let name = match serde_json::from_str::<String>(rest) {
        Ok(name) if rest.starts_with('"') => name,
        _ => rest.to_string(),
    };
    gate_rule_name_ok(&name).then_some(name)
}

pub fn gate_rule_and_payload(rest: &str) -> Option<(String, &str)> {
    let rest = rest.trim();
    let (name, payload) = if rest.starts_with('"') {
        let mut it = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let name = it.next()?.ok()?;
        let tail = &rest[it.byte_offset()..];
        if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
            return None;
        }
        (name, tail.trim_start())
    } else {
        let (name, payload) = split_bare(rest);
        (name.to_string(), payload)
    };
    gate_rule_name_ok(&name).then_some((name, payload))
}

pub fn ends_with_json(text: &str) -> bool {
    json_cuts(text).any(|i| is_json(text[i..].trim_start()))
}

fn split_bare(rest: &str) -> (&str, &str) {
    let Some(first) = rest.find(char::is_whitespace) else {
        return (rest, "");
    };
    let cut = |i: usize| (rest[..i].trim_end(), rest[i..].trim_start());
    if is_json(cut(first).1) {
        return cut(first);
    }
    json_cuts(rest)
        .find(|i| is_json(cut(*i).1))
        .or_else(|| json_cuts(rest).next())
        .map_or((rest, ""), cut)
}

fn json_cuts(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.char_indices()
        .take_while(|(i, _)| *i <= GATE_RULE_NAME_MAX_BYTES)
        .filter(|(i, c)| c.is_whitespace() && text[i + c.len_utf8()..].starts_with(['{', '[']))
        .map(|(i, _)| i)
}

fn is_json(text: &str) -> bool {
    serde_json::from_str::<IgnoredAny>(text).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_printable_rule_name_works_on_every_path() {
        let _why = br_testwhy::why!("s20 E14/B14: verbs took only 64 ASCII letters, digits, space, _ . -, so a saved rule named 'Lock (night)' or in Vietnamese could not be switched off, and 'gate run My rule' was cut at the first space; one name rule and one wire form");
        for name in ["Đóng cửa", "Lock (night)", "Mail & chat", "a\"b", "x"] {
            assert!(gate_rule_name_ok(name), "{name}");
            let wire = gate_rule_wire(name);
            assert_eq!(Some(name.to_string()), gate_rule_arg(&wire));
            let line = format!("{wire} {{\"a\":1}}");
            assert_eq!(Some((name.to_string(), r#"{"a":1}"#)), gate_rule_and_payload(&line));
        }
        for bad in ["", " a", "a\nb", "a\u{202E}b", &"x".repeat(129)] {
            assert!(!gate_rule_name_ok(bad), "{bad:?}");
        }
        let split = |s: &'static str| gate_rule_and_payload(s).map(|(n, p)| (n, p.to_string()));
        let want = |n: &str, p: &str| Some((n.to_string(), p.to_string()));
        assert_eq!(want("Notify", ""), split("Notify"));
        assert_eq!(want("Notify", r#"{"a": [1, 2]}"#), split(r#"Notify  {"a": [1, 2]} "#));
        assert_eq!(want("Notify", "1"), split("Notify 1"));
        assert_eq!(want("Notify me", ""), split("Notify me"));
        assert_eq!(want("Notify me", r#"{"a":1}"#), split(r#"Notify me {"a":1}"#));
        assert_eq!(want("Lock [night] now", r#"{"a":1}"#), split(r#"Lock [night] now {"a":1}"#));
        assert_eq!(want("Notify", "{bad"), split("Notify {bad"));
        assert_eq!(want("Lamp 1", ""), split(r#""Lamp 1""#));
        assert_eq!(None, split(r#""Lamp"1"#));
        assert_eq!(None, split(r#""Lamp"#));
        assert_eq!(Some("Lamp 1".to_string()), gate_rule_arg(" Lamp 1 "));
    }
}
