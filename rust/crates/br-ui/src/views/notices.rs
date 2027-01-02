// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Notice snoozing: banners hidden for a while (ui.noticesSnoozed) or for good (ui.noticesHidden) and the no-network guarantee banner id.

use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};

use crate::i18n::tr;
use crate::mock::types::AgentExits;
use crate::mock::{AgentApi, AgentError, Settings};

pub const SNOOZE_DAYS: i64 = 30;
const NOTICES_HIDDEN_MAX: usize = 256;

pub fn notice_is_hidden(hidden: &str, id: &str) -> bool {
    hidden.split(',').any(|x| x.trim() == id)
}

pub(crate) fn append_notice(hidden: &str, id: &str) -> Option<String> {
    if notice_is_hidden(hidden, id) {
        return None;
    }
    let trimmed = hidden.trim();
    let next = if trimmed.is_empty() {
        id.to_string()
    } else {
        format!("{trimmed},{id}")
    };
    (next.len() <= NOTICES_HIDDEN_MAX).then_some(next)
}

pub fn hide_notice(agent: &dyn AgentApi, id: &str) -> Result<(), AgentError> {
    static WRITE: Mutex<()> = Mutex::new(());
    // LOCK: held from reading the list to its write, so two dismissals at once cannot drop one; background threads only.
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    match append_notice(&agent.settings().ui.notices_hidden, id) {
        Some(next) => agent.set_string_setting("ui.noticesHidden", next).map(|_| ()),
        None => Ok(()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataExit {
    CloudAi,
    LocalCloudModel,
    GateHosts,
    Integrations,
    LocalApi,
    Screenshots,
    Mcp,
    Ipc,
    GatePrograms,
    NetworkFolder,
}

// PRIVACY: the only list of ways out of this PC; the guarantee card, its banners and the protections list all read it.
pub fn data_exits(s: &Settings, agent: AgentExits) -> Vec<DataExit> {
    [
        (DataExit::CloudAi, crate::mock::ai_ends_guarantee(&s.ai)),
        (DataExit::LocalCloudModel, crate::mock::local_ai_in_cloud(&s.ai)),
        (DataExit::GateHosts, gate_reaches_internet(s)),
        (DataExit::Integrations, integrations_reach_network(s)),
        (DataExit::LocalApi, local_api_on(s)),
        (DataExit::Screenshots, screenshots_reach_network(s)),
        (DataExit::Mcp, s.mcp.enabled),
        (DataExit::Ipc, s.ipc.enabled),
        (DataExit::GatePrograms, agent.gate_programs || agent.gate_program_ran),
        (DataExit::NetworkFolder, agent.network_folder.is_some()),
    ]
    .into_iter()
    .filter_map(|(exit, on)| on.then_some(exit))
    .collect()
}

// PRIVACY: Local AI is a separate program that can send on what it gets, so it does not count as staying on this PC.
pub fn captures_stay_here(s: &Settings, agent: AgentExits) -> bool {
    !s.ai.enabled && data_exits(s, agent).is_empty()
}

pub fn guarantee_notice_id(s: &Settings) -> Option<String> {
    let reasons: String = data_exits(s, AgentExits::default())
        .into_iter()
        .filter_map(|e| match e {
            DataExit::CloudAi => Some('c'),
            DataExit::LocalCloudModel => Some('m'),
            DataExit::GateHosts => Some('g'),
            DataExit::Integrations => Some('i'),
            DataExit::LocalApi => Some('l'),
            DataExit::Screenshots => Some('s'),
            DataExit::Mcp | DataExit::Ipc | DataExit::GatePrograms | DataExit::NetworkFolder => None,
        })
        .collect();
    (!reasons.is_empty()).then(|| format!("nonet{reasons}"))
}

pub struct GuaranteeStatus {
    pub on: bool,
    pub lines: Vec<(&'static str, &'static str)>,
}

pub fn guarantee_status(s: &Settings, agent: AgentExits) -> GuaranteeStatus {
    let exits = data_exits(s, agent);
    let shots = exits.contains(&DataExit::Screenshots);
    let mut off: Vec<(&'static str, &'static str)> = exits
        .iter()
        .filter(|e| !(shots && **e == DataExit::GateHosts))
        .map(|e| match e {
            DataExit::CloudAi => (tr("Not available: cloud AI is on"), "ai"),
            DataExit::LocalCloudModel => (tr("Not available: the Local AI model runs in the cloud"), "ai"),
            DataExit::Screenshots => (tr("Not available: Recall Gate can send screenshots to other hosts"), "gate"),
            DataExit::GateHosts => (tr("Not available: Recall Gate can reach other hosts"), "integrations"),
            DataExit::Integrations => (tr("Not available: integrations can reach the network"), "integrations"),
            DataExit::LocalApi => (tr("Not available: the localhost API is on"), "integrations"),
            DataExit::Mcp => (tr("Not available: AI assistants (MCP) are allowed"), "mcp.enabled"),
            DataExit::Ipc => (tr("Not available: scripts (IPC) are allowed"), "ipc.enabled"),
            DataExit::GatePrograms if !agent.gate_programs => {
                (tr("Off until BetterRecall restarts: a Recall Gate rule started a program or script that may still be running"), "gate")
            }
            DataExit::GatePrograms => (tr("Not available: Recall Gate rules run programs or scripts"), "gate"),
            DataExit::NetworkFolder => {
                (tr("Not available: files can be saved to a network folder"), agent.network_folder.unwrap_or("gate.writeFolders"))
            }
        })
        .collect();
    if s.ai.enabled && br_contracts::AiDefaults::unchecked(&s.ai) {
        let line = if br_contracts::AiDefaults::unconfirmed(&s.ai) {
            tr("Not confirmed: your AI server does not say where this model runs.")
        } else {
            tr("Not checked: your Local AI model may run in the cloud. Use Check connection in Settings.")
        };
        off.push((line, "ai"));
    }
    if !off.is_empty() {
        return GuaranteeStatus { on: false, lines: off };
    }
    let line = match (s.update.auto, s.inference.amd_packages_allowed()) {
        (true, true) => tr("On, except updates, model downloads and AMD packages"),
        (true, false) => tr("On, except updates and model downloads"),
        (false, true) => tr("On, except model downloads and AMD packages"),
        (false, false) => tr("On, except model downloads"),
    };
    GuaranteeStatus { on: true, lines: vec![(line, "privacy")] }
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
    fn amd_packages_are_named_only_when_they_can_load_s26_e3() {
        let _why = br_testwhy::why!("sweep 26 E3: the no-network line left out AMD packages when they were allowed by the newer setting; it asks the same question as the agent");
        let named = |mode: &str, packages: bool| {
            let mut s = Settings::default();
            s.inference.amd_mode = mode.to_string();
            s.inference.amd_packages = packages;
            let st = guarantee_status(&s, AgentExits::default());
            assert!(st.on);
            st.lines[0].0.contains("AMD packages")
        };
        assert!(named("on", true));
        assert!(!named("on", false) && !named("auto", true) && !named("off", true));
    }

    #[test]
    fn a_local_ai_cloud_model_ends_the_guarantee_s20_r12() {
        let _why = br_testwhy::why!("s20 R12: the no-network guarantee read On while Local AI used a model that runs in the cloud; known cloud models now turn it off with their own banner id, models on this PC keep it");
        let mut s = Settings::default();
        s.ai.enabled = true;
        s.ai.provider = "local".to_string();
        s.ai.model = "qwen3:8b".to_string();
        let st = guarantee_status(&s, AgentExits::default());
        assert!(!st.on && st.lines[0].0.starts_with("Not checked") && st.lines[0].1 == "ai", "H2 review: nobody asked the server yet");
        s.ai.local_checked_model = br_contracts::AiDefaults::unconfirmed_mark(&s.ai.model, &br_contracts::AiDefaults::effective_endpoint(&s.ai));
        let st = guarantee_status(&s, AgentExits::default());
        assert!(!st.on && st.lines[0].0.starts_with("Not confirmed"), "H2 review: asked, but the server does not say");
        s.ai.local_checked_model = br_contracts::AiDefaults::checked_mark(&s.ai.model, &br_contracts::AiDefaults::effective_endpoint(&s.ai));
        assert!(guarantee_status(&s, AgentExits::default()).on);
        assert_eq!(guarantee_notice_id(&s), None);
        s.ai.model = "gpt-oss:120b-cloud".to_string();
        let st = guarantee_status(&s, AgentExits::default());
        assert!(!st.on);
        assert_eq!(st.lines[0].1, "ai");
        assert_eq!(guarantee_notice_id(&s).as_deref(), Some("nonetm"));
        s.ai.enabled = false;
        assert!(guarantee_status(&s, AgentExits::default()).on);
    }

    #[test]
    fn notices_hidden_at_the_same_time_are_all_kept_d3() {
        let _why = br_testwhy::why!("D3: every place read ui.noticesHidden and wrote the whole list on its own, so of two notices dismissed at once one came back; hide_notice writes one at a time");
        let agent = crate::mock::MockAgent::new(crate::mock::MockOptions::default());
        let ids: Vec<String> = (0..16).map(|i| format!("notice{i}")).collect();
        let start = std::sync::Barrier::new(ids.len());
        std::thread::scope(|s| {
            for id in &ids {
                s.spawn(|| {
                    start.wait();
                    hide_notice(&agent, id).unwrap();
                });
            }
        });
        let hidden = agent.settings().ui.notices_hidden;
        assert!(ids.iter().all(|id| notice_is_hidden(&hidden, id)), "{hidden}");
    }

    #[test]
    fn every_way_out_ends_the_guarantee_h1() {
        let _why = br_testwhy::why!("H1: the no-network guarantee read On while AI assistants (MCP), scripts (IPC), programs in rules or a network folder could take captures out; each ends it now, opens its own setting, ends the promise that captures stay here, and brings back no banner the user closed");
        let base = Settings::default();
        let none = AgentExits::default();
        assert!(guarantee_status(&base, none).on && captures_stay_here(&base, none));
        let mut gate = base.clone();
        gate.gate.enabled = true;
        let mut mcp = base.clone();
        mcp.mcp.enabled = true;
        let mut ipc = base.clone();
        ipc.ipc.enabled = true;
        let programs = AgentExits { gate_programs: true, ..none };
        let folder = |key| AgentExits { network_folder: Some(key), ..none };
        for (s, agent, key) in [
            (&mcp, none, "mcp.enabled"),
            (&ipc, none, "ipc.enabled"),
            (&gate, programs, "gate"),
            (&gate, folder("gate.writeFolders"), "gate.writeFolders"),
            (&base, folder("replay.exportDir"), "replay.exportDir"),
        ] {
            let st = guarantee_status(s, agent);
            assert!(!st.on && st.lines.len() == 1 && st.lines[0].1 == key, "{key}");
            assert!(!captures_stay_here(s, agent), "{key}");
            assert_eq!(None, guarantee_notice_id(s), "{key}");
        }
        let ran = AgentExits { gate_program_ran: true, ..none };
        for s in [&base, &gate] {
            let st = guarantee_status(s, ran);
            assert!(!st.on && st.lines.len() == 1 && st.lines[0].0.contains("a program or script that a Recall Gate rule started") && !captures_stay_here(s, ran), "r5 M1: also with Recall Gate off");
        }
        assert!(guarantee_status(&gate, none).on);
        let mut all = mcp.clone();
        all.ipc.enabled = true;
        all.ai.enabled = true;
        all.ai.provider = "gemini".to_string();
        let to: Vec<_> = guarantee_status(&all, none).lines.iter().map(|l| l.1).collect();
        assert_eq!(vec!["ai", "mcp.enabled", "ipc.enabled"], to, "one Open button for each reason");
        assert_eq!(Some("nonetc"), guarantee_notice_id(&all).as_deref());
    }
}
