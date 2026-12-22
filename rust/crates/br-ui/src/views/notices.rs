// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Notice snoozing: banners hidden for a while (ui.noticesSnoozed) and the no-network guarantee banner id.

use chrono::{DateTime, Duration, Utc};

use crate::i18n::tr;
use crate::mock::Settings;

pub const SNOOZE_DAYS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataExit {
    CloudAi,
    LocalCloudModel,
    GateHosts,
    Integrations,
    LocalApi,
    Screenshots,
}

pub fn data_exits(s: &Settings) -> Vec<DataExit> {
    [
        (DataExit::CloudAi, crate::mock::ai_ends_guarantee(&s.ai)),
        (DataExit::LocalCloudModel, crate::mock::local_ai_in_cloud(&s.ai)),
        (DataExit::GateHosts, gate_reaches_internet(s)),
        (DataExit::Integrations, integrations_reach_network(s)),
        (DataExit::LocalApi, local_api_on(s)),
        (DataExit::Screenshots, screenshots_reach_network(s)),
    ]
    .into_iter()
    .filter_map(|(exit, on)| on.then_some(exit))
    .collect()
}

// PRIVACY: Local AI and MCP clients are separate programs that can send on what they read, so neither counts as staying on this PC.
pub fn captures_stay_here(s: &Settings) -> bool {
    !s.ai.enabled && !s.mcp.enabled && data_exits(s).is_empty()
}

pub fn guarantee_notice_id(s: &Settings) -> Option<String> {
    let reasons: String = data_exits(s)
        .into_iter()
        .map(|e| match e {
            DataExit::CloudAi => 'c',
            DataExit::LocalCloudModel => 'm',
            DataExit::GateHosts => 'g',
            DataExit::Integrations => 'i',
            DataExit::LocalApi => 'l',
            DataExit::Screenshots => 's',
        })
        .collect();
    (!reasons.is_empty()).then(|| format!("nonet{reasons}"))
}

pub struct GuaranteeStatus {
    pub on: bool,
    pub lines: Vec<&'static str>,
    pub group: &'static str,
}

pub fn guarantee_status(s: &Settings) -> GuaranteeStatus {
    let exits = data_exits(s);
    let shots = exits.contains(&DataExit::Screenshots);
    let off: Vec<(&'static str, &'static str)> = exits
        .iter()
        .filter(|e| !(shots && **e == DataExit::GateHosts))
        .map(|e| match e {
            DataExit::CloudAi => (tr("Off: cloud AI is on"), "ai"),
            DataExit::LocalCloudModel => (tr("Off: the Local AI model runs in the cloud"), "ai"),
            DataExit::Screenshots => (tr("Off: Recall Gate can send screenshots to the internet"), "gate"),
            DataExit::GateHosts => (tr("Off: Recall Gate can reach the internet"), "integrations"),
            DataExit::Integrations => (tr("Off: integrations can reach the network"), "integrations"),
            DataExit::LocalApi => (tr("Off: the localhost API is on"), "integrations"),
        })
        .collect();
    match off.first() {
        Some((_, group)) => GuaranteeStatus { on: false, group, lines: off.iter().map(|(l, _)| *l).collect() },
        None => GuaranteeStatus {
            on: true,
            group: "privacy",
            lines: vec![if s.update.auto {
                tr("On, except updates and model downloads")
            } else {
                tr("On, except model downloads")
            }],
        },
    }
}

pub fn gate_reaches_internet(s: &Settings) -> bool {
    s.gate.enabled && s.integrations.http && s.gate.allow_hosts.iter().any(|h| !h.trim().is_empty())
}

pub fn screenshots_reach_network(s: &Settings) -> bool {
    gate_reaches_internet(s) && s.gate.screenshots_out
}

pub fn integrations_reach_network(s: &Settings) -> bool {
    s.gate.enabled
        && ((s.integrations.webhooks && s.gate.allow_hosts.iter().any(|h| !h.trim().is_empty()))
            || (s.integrations.home_assistant && !s.integrations.home_assistant_url.trim().is_empty()))
}

pub fn local_api_on(s: &Settings) -> bool {
    s.gate.enabled && s.integrations.local_api
}

fn day(now: DateTime<Utc>) -> u32 {
    now.format("%Y%m%d").to_string().parse().unwrap_or(0)
}

fn entries(snoozed: &str) -> impl Iterator<Item = (&str, u32)> {
    snoozed.split(',').filter_map(|e| {
        let (id, until) = e.trim().split_once(':')?;
        Some((id, until.parse().ok()?))
    })
}

pub fn is_snoozed(snoozed: &str, id: &str, now: DateTime<Utc>) -> bool {
    let today = day(now);
    entries(snoozed).any(|(i, until)| i == id && today < until)
}

pub fn snooze(snoozed: &str, id: &str, now: DateTime<Utc>) -> String {
    let today = day(now);
    let until = day(now + Duration::days(SNOOZE_DAYS));
    let mut out: Vec<String> = entries(snoozed)
        .filter(|(i, u)| *i != id && today < *u)
        .map(|(i, u)| format!("{i}:{u}"))
        .collect();
    out.push(format!("{id}:{until}"));
    let mut joined = out.join(",");
    while joined.len() > 256 {
        out.remove(0);
        joined = out.join(",");
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_ai_cloud_model_ends_the_guarantee_s20_r12() {
        let _why = br_testwhy::why!("s20 R12: the no-network guarantee read On while Local AI used a model that runs in the cloud; known cloud models now turn it off with their own banner id, models on this PC keep it");
        let mut s = Settings::default();
        s.ai.enabled = true;
        s.ai.provider = "local".to_string();
        s.ai.model = "qwen3:8b".to_string();
        assert!(guarantee_status(&s).on);
        assert_eq!(guarantee_notice_id(&s), None);
        s.ai.model = "gpt-oss:120b-cloud".to_string();
        let st = guarantee_status(&s);
        assert!(!st.on);
        assert_eq!(st.group, "ai");
        assert_eq!(guarantee_notice_id(&s).as_deref(), Some("nonetm"));
        s.ai.enabled = false;
        assert!(guarantee_status(&s).on);
    }
}
