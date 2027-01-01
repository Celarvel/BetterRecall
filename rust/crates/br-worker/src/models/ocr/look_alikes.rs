// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Letters that look the same in Latin, Cyrillic and Greek. The text model knows all three and sometimes mixes them in
//! one word, which search and the detector of names cannot find. Each letter is replaced by exactly one letter.

const CYRILLIC: (&str, &str) = ("АВЕКМНОРСТУХІЈЅаеорсухіјѕ", "ABEKMHOPCTYXIJSaeopcyxijs");
const GREEK: (&str, &str) = ("ΑΒΕΖΗΙΚΜΝΟΡΤΥΧο", "ABEZHIKMNOPTYXo");

fn swap(c: char, from: &str, to: &str) -> Option<char> {
    from.chars().position(|f| f == c).and_then(|i| to.chars().nth(i))
}

pub fn to_latin(c: char) -> Option<char> {
    swap(c, CYRILLIC.0, CYRILLIC.1).or_else(|| swap(c, GREEK.0, GREEK.1))
}

fn is_cyrillic(c: char) -> bool {
    ('\u{400}'..='\u{52f}').contains(&c)
}

fn is_greek(c: char) -> bool {
    ('\u{370}'..='\u{3ff}').contains(&c)
}

fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic() || (('\u{c0}'..='\u{24f}').contains(&c) || ('\u{1e00}'..='\u{1eff}').contains(&c)) && c.is_alphabetic()
}

pub fn one_script(text: String) -> String {
    let other = |c: char| is_cyrillic(c) || is_greek(c);
    if !text.chars().any(other) || !text.chars().any(is_latin) {
        return text;
    }
    let only_look_alikes = text.chars().filter(|c| other(*c)).all(|c| to_latin(c).is_some());
    let cyrillic = text.chars().filter(|c| is_cyrillic(*c)).count() > text.chars().filter(|c| is_latin(*c)).count();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for word in chars.chunk_by(|a, b| a.is_alphabetic() == b.is_alphabetic()) {
        let latin = word.iter().any(|c| is_latin(*c));
        let fits = word.iter().filter(|c| other(**c)).all(|c| to_latin(*c).is_some());
        let to_cyrillic = |c: char| if c == 'k' { Some('к') } else { swap(c, CYRILLIC.1, CYRILLIC.0) };
        if fits && word.iter().any(|c| other(*c)) && (latin || only_look_alikes) {
            out.extend(word.iter().map(|c| if other(*c) { to_latin(*c).unwrap_or(*c) } else { *c }));
        } else if latin
            && word.iter().all(|c| is_cyrillic(*c) || to_cyrillic(*c).is_some())
            && (word.iter().any(|c| is_cyrillic(*c)) || cyrillic && word.len() == 1 && word[0].is_lowercase())
        {
            out.extend(word.iter().map(|c| to_cyrillic(*c).unwrap_or(*c)));
        } else {
            out.extend(word);
        }
    }
    out
}
