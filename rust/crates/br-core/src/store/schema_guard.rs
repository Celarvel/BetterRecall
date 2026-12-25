// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Compares the tables, indexes and triggers of a database with the ones this app creates itself.

use std::collections::HashSet;
use std::path::Path;

use crate::sqlite::{Connection, Value};
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, key_connection};

const STATISTICS: [&str; 2] =
    ["create table sqlite_stat1(tbl,idx,stat)", "create table sqlite_stat4(tbl,idx,neq,nlt,ndlt,sample)"];

const MONTH: &str = "[0-9][0-9][0-9][0-9]-[0-9][0-9]";
const YEAR_2100_MS: i64 = 4_102_444_800_000;
const MOST_PIXELS: i64 = 1 << 17;
const GREW: [&str; 2] = ["captures", "chats"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holds {
    History,
    Images,
}

struct Part {
    kind: String,
    name: String,
    table: String,
    root: i64,
    sql: Option<String>,
}

fn parts(c: &Connection) -> Result<Vec<Part>, StoreError> {
    let mut st = c.prepare("SELECT type, name, tbl_name, rootpage, sql FROM sqlite_master")?;
    let mut out = Vec::new();
    while st.step()? {
        out.push(Part {
            kind: st.get_string(0)?,
            name: st.get_string(1)?,
            table: st.get_string(2)?,
            root: st.get_i64(3)?,
            sql: st.get_opt_string(4)?.map(|s| s.split_ascii_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()),
        });
    }
    Ok(out)
}

fn words(sql: &str) -> HashSet<&str> {
    sql.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()).collect()
}

fn reference(holds: Holds) -> Result<Vec<Part>, StoreError> {
    let c = Connection::open_in_memory()?;
    match holds {
        Holds::History => EncryptedStore::make_tables(&c, None)?,
        Holds::Images => EncryptedStore::make_image_table(&c)?,
    }
    parts(&c)
}

// PRIVACY: whoever made a backup knows its key and could add a trigger that writes settings, rules or a backup target at the next capture. Triggers and indexes must have the very text this app gives them. Only the tables that got columns later may have fewer or another order, so for them the words are compared: no other word means no CHECK, no generated column and no foreign key.
fn ours(p: &Part, known: &[Part]) -> bool {
    let Some(sql) = p.sql.as_deref() else {
        return p.kind == "index" && p.name.starts_with("sqlite_autoindex_") && known.iter().any(|k| k.kind == "table" && k.name == p.table);
    };
    if p.kind == "table" && STATISTICS.contains(&sql) {
        return sql.starts_with(&format!("create table {}(", p.name));
    }
    let Some(k) = known.iter().find(|k| k.kind == p.kind && k.name == p.name && k.table == p.table) else {
        return false;
    };
    let own = k.sql.as_deref().unwrap_or_default();
    if sql == own {
        return true;
    }
    p.kind == "table"
        && GREW.contains(&p.name.as_str())
        && sql.starts_with(&format!("create table {}(", p.name))
        && sql.is_ascii()
        && words(sql).is_subset(&words(own))
}

pub(crate) fn check(c: &Connection, holds: Holds) -> Result<(), StoreError> {
    let known = reference(holds)?;
    let mut names = HashSet::new();
    let mut roots = HashSet::new();
    for p in parts(c)? {
        let single = names.insert((p.kind.clone(), p.name.to_lowercase())) && (p.root == 0 || roots.insert(p.root));
        if !single || !ours(&p, &known) {
            return Err(StoreError::ForeignPart(format!("{} {}", p.kind, p.name)));
        }
    }
    Ok(())
}

// PRIVACY: the first look at a database from outside. Nothing is written, and no function that the file names may run.
pub(crate) fn check_file(path: &Path, key: &[u8], holds: Holds) -> Result<(), StoreError> {
    let c = Connection::open(path)?;
    c.set_defensive()?;
    c.exec_batch("PRAGMA trusted_schema=OFF")?;
    key_connection(&c, key)?;
    c.exec_batch("PRAGMA query_only=ON")?;
    check(&c, holds)?;
    check_values(&c, holds)
}

// PRIVACY: values that the app later uses as a file name, a key, a size or a place in memory. A row with any other form refuses the backup, before the store is opened and its index is built.
fn check_values(c: &Connection, holds: Holds) -> Result<(), StoreError> {
    const NAME: &str = "typeof({0}) <> 'text' OR length(CAST({0} AS BLOB)) NOT BETWEEN 1 AND 64 OR {0} GLOB '*[^0-9A-Za-z_-]*'";
    let named = |column: &str| NAME.replace("{0}", column);
    let whole = |column: &str, from: i64, to: i64| format!("typeof({column}) <> 'integer' OR {column} NOT BETWEEN {from} AND {to}");
    let rules: Vec<(&str, String)> = match holds {
        Holds::Images => vec![
            ("kf", whole("width", 0, MOST_PIXELS)),
            ("kf", whole("height", 0, MOST_PIXELS)),
            ("kf", "typeof(mime) <> 'text' OR mime NOT GLOB 'image/[a-z]*' OR length(CAST(mime AS BLOB)) > 32".to_string()),
        ],
        Holds::History => vec![
            ("captures", named("id")),
            ("captures", format!("kf_month IS NOT NULL AND (typeof(kf_month) <> 'text' OR length(CAST(kf_month AS BLOB)) <> 7 OR kf_month NOT GLOB '{MONTH}')")),
            ("captures", whole("ts", 0, YEAR_2100_MS)),
            ("captures", whole("kind", 0, 7)),
            ("captures", whole("width", 0, MOST_PIXELS)),
            ("captures", whole("height", 0, MOST_PIXELS)),
            ("vectors", whole("dim", 1, 8192)),
            ("vectors", "typeof(bin) <> 'blob' OR length(bin) < (dim + 63) / 64 * 8 OR length(bin) > 1024".to_string()),
            ("replay_frames", named("replay_id")),
        ],
    };
    for (table, wrong) in rules {
        if c.query_scalar_i64("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=$n", &[("$n", Value::Text(table))])? == Some(0) {
            continue;
        }
        if c.query_scalar_i64(&format!("SELECT 1 FROM {table} WHERE {wrong} LIMIT 1"), &[])?.is_some() {
            return Err(StoreError::ForeignPart(format!("a value in {table}: {wrong}")));
        }
    }
    Ok(())
}

pub(crate) fn is_month(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 7 && b.iter().enumerate().all(|(i, c)| if i == 4 { *c == b'-' } else { c.is_ascii_digit() })
}
