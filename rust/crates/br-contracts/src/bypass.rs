// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Bypass permissions (0.8.0): what can run without asking, for how long, and how it is stored and shown.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::json::utc_timestamp;

pub const BYPASS_KEY: &str = "security.bypass";

pub const BYPASS_MINUTES: [i64; 8] = [5, 10, 30, 60, 300, 720, 1440, 0];
pub const BYPASS_FOREVER: i64 = 0;
pub const BYPASS_LONG_FROM_MINUTES: i64 = 300;
pub const BYPASS_MAX_MINUTES: i64 = 1440;

pub fn bypass_minutes_ok(minutes: i64) -> bool {
    BYPASS_MINUTES.contains(&minutes)
}

pub fn bypass_is_long(minutes: i64) -> bool {
    minutes == BYPASS_FOREVER || minutes >= BYPASS_LONG_FROM_MINUTES
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BypassFeature {
    Programs,
    Mcp,
    McpImages,
    Gate,
    Ai,
    AiImages,
}

impl BypassFeature {
    pub const ALL: [Self; 6] =
        [Self::Programs, Self::Mcp, Self::McpImages, Self::Gate, Self::Ai, Self::AiImages];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Programs => "programs",
            Self::Mcp => "mcp",
            Self::McpImages => "mcpImages",
            Self::Gate => "gate",
            Self::Ai => "ai",
            Self::AiImages => "aiImages",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Programs => "Other programs",
            Self::Mcp => "AI clients (MCP)",
            Self::McpImages => "AI clients (MCP): screenshots",
            Self::Gate => "Recall Gate screenshots",
            Self::Ai => "AI Ask: text",
            Self::AiImages => "AI Ask: images",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }
}

pub fn bypass_ids(features: &[BypassFeature]) -> String {
    features.iter().map(|f| f.id()).collect::<Vec<_>>().join(",")
}

pub const UNTIL_OFF: &str = "Until I turn it off";

pub const PROGRAM_MINUTES: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgramBypass {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display: String,
    pub kinds: Vec<String>,
    pub what: Vec<String>,
    #[serde(with = "utc_timestamp")]
    pub until: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgramAsk {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display: String,
    pub count: usize,
    pub minutes: i64,
    pub kinds: Vec<String>,
    pub what: Vec<String>,
    pub rule: bool,
    #[serde(default)]
    pub can_allow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BypassTerm {
    pub from: DateTime<Utc>,
    pub until: Option<DateTime<Utc>>,
}

impl BypassTerm {
    pub fn starting(from: DateTime<Utc>, minutes: i64) -> Option<Self> {
        if !bypass_minutes_ok(minutes) {
            return None;
        }
        let from = DateTime::from_timestamp_millis(from.timestamp_millis())?;
        let until = match minutes {
            BYPASS_FOREVER => None,
            m => Some(from.checked_add_signed(Duration::minutes(m))?),
        };
        Some(Self { from, until })
    }

    // PRIVACY: a start in the future means that the clock was set back, so the time that is left is unknown and the term is over.
    pub fn active_at(&self, now: DateTime<Utc>) -> bool {
        self.sound() && self.from <= now && self.until.is_none_or(|u| now < u)
    }

    fn sound(&self) -> bool {
        self.until
            .is_none_or(|u| u > self.from && u - self.from <= Duration::minutes(BYPASS_MAX_MINUTES))
    }

    pub fn wider_than(&self, old: &Self) -> bool {
        let later = match (self.until, old.until) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(new), Some(old)) => new > old,
        };
        later || self.from < old.from
    }

    fn from_value(v: &Value) -> Option<Self> {
        let time = |k: &str| utc_timestamp::parse_utc(v.get(k)?.as_str()?).ok();
        let until = match v.get("until")?.as_str()? {
            "forever" => None,
            _ => Some(time("until")?),
        };
        Some(Self { from: time("from")?, until }).filter(Self::sound)
    }
}

impl Serialize for BypassTerm {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let until = self.until.map_or_else(|| "forever".to_string(), |u| stamp(&u));
        BTreeMap::from([("from", stamp(&self.from)), ("until", until)]).serialize(s)
    }
}

fn stamp(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BypassTerms(BTreeMap<BypassFeature, BypassTerm>);

impl BypassTerms {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, f: BypassFeature) -> Option<BypassTerm> {
        self.0.get(&f).copied()
    }

    pub fn set(&mut self, f: BypassFeature, term: BypassTerm) {
        self.0.insert(f, term);
    }

    pub fn remove(&mut self, f: BypassFeature) -> bool {
        self.0.remove(&f).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (BypassFeature, BypassTerm)> + '_ {
        self.0.iter().map(|(f, t)| (*f, *t))
    }

    pub fn wider_than(&self, old: &Self) -> bool {
        self.iter().any(|(f, t)| old.get(f).is_none_or(|o| t.wider_than(&o)))
    }

    // PRIVACY: what an unapproved save may keep: a feature that was on, with the shorter of the two times.
    pub fn capped_by(&self, old: &Self) -> Self {
        Self(
            self.iter()
                .filter_map(|(f, t)| old.get(f).map(|o| (f, if t.wider_than(&o) { o } else { t })))
                .collect(),
        )
    }
}

impl Serialize for BypassTerms {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(self.0.iter().map(|(f, t)| (f.id(), t)))
    }
}

// PRIVACY: an entry that cannot be read is off.
impl<'de> Deserialize<'de> for BypassTerms {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(Self(
            v.as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((BypassFeature::parse(k)?, BypassTerm::from_value(v)?)))
                .collect(),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BypassActive {
    pub feature: String,
    #[serde(with = "utc_timestamp")]
    pub from: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "utc_timestamp::opt")]
    pub until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BypassState {
    pub active: Vec<BypassActive>,
    #[serde(default)]
    pub programs: Vec<ProgramBypass>,
    pub can_turn_on: bool,
    pub minutes: Vec<i64>,
    pub long_from_minutes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BypassRequest {
    pub features: Vec<String>,
    pub minutes: i64,
    #[serde(default)]
    pub long_confirmed: bool,
}

pub fn parse_bypass_features(ids: &[String]) -> Option<Vec<BypassFeature>> {
    let mut out = Vec::new();
    for id in ids {
        let f = BypassFeature::parse(id)?;
        if !out.contains(&f) {
            out.push(f);
        }
    }
    (!out.is_empty()).then_some(out)
}
