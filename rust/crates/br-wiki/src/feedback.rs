// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The words that lead to the page "Diagnostics & feedback" (`feedback_words.txt`), in every language of the app.

const WORDS: &str = include_str!("feedback_words.txt");
const MIN_TYPED: usize = 4;
const MAX_MISSING: usize = 2;

const PLAIN: &[(&str, char)] = &[
    ("àáâãäåāăạảấầẩẫậắằẳẵặ", 'a'),
    ("èéêëēĕẹẻẽếềểễệ", 'e'),
    ("ìíîïīĩỉị", 'i'),
    ("òóôõöøōơọỏốồổỗộớờởỡợ", 'o'),
    ("ùúûüūũưụủứừửữự", 'u'),
    ("ýÿỳỵỷỹ", 'y'),
    ("ñ", 'n'),
    ("ç", 'c'),
    ("đ", 'd'),
    ("ё", 'е'),
];

fn fold(text: &str) -> String {
    let text: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .map(|c| if c.is_alphanumeric() { PLAIN.iter().find(|(from, _)| from.contains(c)).map_or(c, |(_, to)| *to) } else { ' ' })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn holds(query: &str, phrase: &str) -> bool {
    if !phrase.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || ('а'..='я').contains(&c)) {
        return query.contains(phrase);
    }
    format!(" {query} ").contains(&format!(" {phrase} "))
}

pub fn feedback_section(query: &str) -> Option<&'static str> {
    let query = fold(query);
    if query.is_empty() {
        return None;
    }
    let typed = query.chars().count();
    let mut started = None;
    for line in WORDS.lines() {
        let Some((head, phrases)) = line.split_once(':') else {
            continue;
        };
        let place = if head.starts_with("logs") { "feedback#logs-and-diagnostics" } else { "feedback" };
        for phrase in phrases.split(',').map(fold) {
            if phrase == query || (head.ends_with('+') && holds(&query, &phrase)) {
                return Some(place);
            }
            let almost = !phrase.contains(' ') && phrase.starts_with(&query) && phrase.chars().count() <= typed + MAX_MISSING;
            if typed >= MIN_TYPED && almost {
                started = started.or(Some(place));
            }
        }
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyday_words_do_not_lead_to_the_feedback_page_u8() {
        let _why = br_testwhy::why!("U8 review 2: the first letters of any feedback phrase won, so export, stop, copy, file, send, info and does opened with the feedback page; now only a single word that is almost complete counts");
        for typed in ["export", "stop", "copy", "file", "send", "info", "does", "level", "work", "comp", "arch", "copi"] {
            assert_eq!(None, feedback_section(typed), "{typed}");
        }
        for typed in ["cras", "crash", "bug", "error", "report", "contact", "email", "broken", "not working", "feedba"] {
            assert_eq!(Some("feedback"), feedback_section(typed), "{typed}");
        }
        let export = crate::find("export").hits;
        assert!(export.iter().take(3).all(|h| h.page != "feedback"), "{export:?}");
    }

    #[test]
    fn trouble_words_lead_to_the_feedback_page_d76() {
        let _why = br_testwhy::why!("D-76, verified behavior: crash, bug, logs, contact and the like lead straight to the page Diagnostics & feedback in every language of the app, words of other subjects don't");
        let (page, logs) = (Some("feedback"), Some("feedback#logs-and-diagnostics"));
        for (typed, to) in [
            ("crash", page), ("Crashed", page), ("it crashed again", page), ("bug", page), ("error", page), ("broken", page), ("not working", page),
            ("it doesn\u{2019}t work", page), ("report", page), ("feedback", page), ("contact", page), ("email", page), ("logs", logs), ("log", logs), ("export logs", logs),
            ("abgestürzt", page), ("Fehler", page), ("Protokolle", logs),
            ("no funciona", page), ("correo electrónico", page), ("registros", logs),
            ("ça ne marche pas", page), ("erreur", page), ("journaux", logs),
            ("não funciona", page), ("erro", page), ("diagnóstico", logs),
            ("ứng dụng bị văng", page), ("loi", page), ("nhật ký", logs),
            ("не работает", page), ("ошибка", page), ("журнал", logs),
            ("アプリがクラッシュする", page), ("エラー", page), ("ログ", logs),
            ("버그", page), ("오류", page), ("로그", logs),
            ("闪退", page), ("错误", page), ("日志", logs),
            ("log in with my face", None), ("hide my email address", None), ("audit log", None), ("replay", None), ("cat", None), ("", None),
        ] {
            assert_eq!(to, feedback_section(typed), "{typed}");
        }
        for typed in ["crash", "logs", "エラー"] {
            let hits = crate::find(typed).hits;
            assert_eq!("feedback", hits[0].page, "{typed}");
        }
        assert_eq!("feedback", crate::find("log.level").hits[0].page);
    }
}
