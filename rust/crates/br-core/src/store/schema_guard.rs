// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Compares the tables, indexes and triggers of a database with the ones this app creates itself.

use std::collections::HashSet;
use std::path::Path;

use crate::sqlite::Connection;
use crate::store::StoreError;
use crate::store::encrypted_store::{EncryptedStore, key_connection};

const STATISTICS: [&str; 2] =
    ["create table sqlite_stat1(tbl,idx,stat)", "create table sqlite_stat4(tbl,idx,neq,nlt,ndlt,sample)"];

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

// PRIVACY: whoever made a backup knows its key and could add a trigger that writes settings, rules or a backup target at the next capture. Triggers and indexes must have the very text this app gives them. A table made by an older version may have fewer columns or another order, so for it only the words are compared: no word means no CHECK, no generated column and no foreign key.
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
        && !p.name.starts_with("fts")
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
    check(&c, holds)
}
