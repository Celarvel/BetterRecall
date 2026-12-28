// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Whether AI models may run on AMD graphics cards. In automatic mode only a PC with nothing but AMD
//! graphics uses them, and a fault turns them off until a new driver or runtime. Turned on by hand, a
//! fault stops only the model that had it.

use std::time::{Duration, Instant};

use br_contracts::{AmdMode, DeviceId, GraphicsCard};
use serde::{Deserialize, Serialize};

pub const AMD_CODE: u32 = 1;
const VENDOR_AMD: u32 = 0x1002;
const REAL_VENDORS: [u32; 5] = [VENDOR_AMD, 0x8086, 0x10DE, 0x5143, 0x4D4F_4351];
const STABLE: Duration = Duration::from_secs(10 * 60);
const SAME_EVENT: i64 = 60;
const DAY: i64 = 24 * 60 * 60;
const WEEK: i64 = 7 * DAY;
const MAX_VERSIONS: usize = 3;
const KEPT: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Fault {
    WrongAnswer,
    Crash,
    Reset,
    DoesNotLoad,
    DoesNotRun,
    NoAnswer,
}

impl Fault {
    fn is_severe(self) -> bool {
        matches!(self, Self::WrongAnswer | Self::Crash | Self::Reset)
    }

    fn counts_at_once(self, others_ran: bool) -> bool {
        match self {
            Self::WrongAnswer | Self::DoesNotRun => true,
            Self::Crash | Self::Reset => !others_ran,
            Self::DoesNotLoad | Self::NoAnswer => false,
        }
    }

    fn remembered_for(self) -> i64 {
        if self == Self::DoesNotLoad { WEEK } else { DAY }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::WrongAnswer => "wrong",
            Self::Crash => "crash",
            Self::Reset => "reset",
            Self::DoesNotLoad => "load",
            Self::DoesNotRun => "run",
            Self::NoAnswer => "answer",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub driver: String,
    pub runtime: String,
    pub code: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub model: String,
    pub card: DeviceId,
    pub what: Fault,
    pub at: i64,
    pub version: Version,
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AmdRecord {
    pub only_amd: Option<bool>,
    pub off: bool,
    pub trying: bool,
    pub faults: Vec<Event>,
    pub suspected: Vec<Event>,
    pub tries: Vec<i64>,
    pub told: bool,
    pub closed: bool,
    pub runtime: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Wait,
    ModelOff,
    AllOff,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Off(Fault),
    Models(Vec<String>),
}

pub struct AmdGate {
    record: AmdRecord,
    mode: AmdMode,
    pending: Option<(bool, Instant)>,
    drivers: Vec<(DeviceId, String)>,
}

fn only_amd(cards: &[GraphicsCard]) -> Option<bool> {
    let mut real = cards.iter().filter(|c| REAL_VENDORS.contains(&c.vendor_id)).peekable();
    real.peek()?;
    Some(real.all(|c| c.vendor_id == VENDOR_AMD))
}

impl AmdGate {
    pub fn new(record: AmdRecord, mode: AmdMode, cards: &[GraphicsCard]) -> Self {
        let mut g = Self { record, mode, pending: None, drivers: Vec::new() };
        if only_amd(cards).is_some_and(|now| Some(now) != g.record.only_amd) {
            g.record.only_amd = None;
        }
        g.note_drivers(cards);
        g
    }

    pub fn record(&self) -> &AmdRecord {
        &self.record
    }

    pub fn is_settled(&self) -> bool {
        self.pending.is_none() && self.record.only_amd.is_some()
    }

    pub fn is_allowed(&self) -> bool {
        match self.mode {
            AmdMode::On => true,
            AmdMode::Off => false,
            AmdMode::Auto => self.record.only_amd == Some(true) && !self.record.off,
        }
    }

    fn note_drivers(&mut self, cards: &[GraphicsCard]) {
        let amd = cards.iter().filter(|c| c.vendor_id == VENDOR_AMD);
        self.drivers = amd.map(|c| (c.id.clone(), c.driver.clone())).collect();
    }

    pub fn note_cards(&mut self, cards: &[GraphicsCard], now: Instant) {
        let Some(only) = only_amd(cards) else {
            return;
        };
        self.note_drivers(cards);
        if self.record.only_amd == Some(only) {
            self.pending = None;
            return;
        }
        match self.pending {
            Some((p, since)) if p == only => {
                if now.saturating_duration_since(since) >= STABLE {
                    self.record.only_amd = Some(only);
                    self.pending = None;
                }
            }
            _ => self.pending = Some((only, now)),
        }
    }

    pub fn note_runtime(&mut self, version: &str) {
        if !version.is_empty() {
            self.record.runtime = version.to_string();
        }
    }

    pub fn set_mode(&mut self, mode: AmdMode) {
        if mode != self.mode && mode == AmdMode::On && self.record.off {
            self.try_again();
        }
        self.mode = mode;
        if mode == AmdMode::Auto && self.is_too_much() {
            self.record.off = true;
        }
    }

    fn is_too_much(&self) -> bool {
        let mut models: Vec<&str> = Vec::new();
        for e in self.record.faults.iter().filter(|e| e.active) {
            if e.what.is_severe() {
                return true;
            }
            if !models.contains(&e.model.as_str()) {
                models.push(&e.model);
            }
        }
        models.len() >= 2
    }

    fn version_of(&self, card: &DeviceId) -> Version {
        let driver = self.drivers.iter().find(|d| d.0.same_device(card)).map(|d| d.1.clone());
        Version { driver: driver.unwrap_or_default(), runtime: self.record.runtime.clone(), code: AMD_CODE }
    }

    pub fn note(&mut self, what: Fault, model: &str, card: &DeviceId, others_ran: bool, now: i64) -> Answer {
        let near = |e: &Event| e.what == what && what == Fault::Reset && e.card.same_device(card) && now - e.at < SAME_EVENT;
        if self.record.faults.iter().chain(&self.record.suspected).any(near) {
            return Answer::Wait;
        }
        let event = Event {
            model: model.to_string(),
            card: card.clone(),
            what,
            at: now,
            version: self.version_of(card),
            active: true,
        };
        let r = &mut self.record;
        r.suspected.retain(|e| now - e.at < e.what.remembered_for());
        let again = r.suspected.iter().any(|e| e.what == what && e.model == model && e.card.same_device(card));
        if !what.counts_at_once(others_ran) && !again {
            r.suspected.push(event);
            return Answer::Wait;
        }
        r.suspected.retain(|e| e.what != what || e.model != model);
        r.faults.push(event);
        if r.faults.len() > KEPT {
            r.faults.remove(0);
        }
        (r.trying, r.told, r.closed) = (false, false, false);
        if self.mode == AmdMode::Auto && self.is_too_much() {
            self.record.off = true;
            return Answer::AllOff;
        }
        Answer::ModelOff
    }

    pub fn barred(&self) -> Vec<(String, DeviceId)> {
        self.record.faults.iter().filter(|e| e.active).map(|e| (e.model.clone(), e.card.clone())).collect()
    }

    pub fn try_after_change(&mut self, now: i64) -> bool {
        let active: Vec<Event> = self.record.faults.iter().filter(|e| e.active).cloned().collect();
        if active.is_empty() || self.mode == AmdMode::Off || self.drivers.is_empty() {
            return false;
        }
        let known: Vec<&Version> = self.record.faults.iter().map(|e| &e.version).collect();
        let is_new = |v: &Version| {
            !known.iter().any(|k| {
                let same = |a: &str, b: &str| a.is_empty() || b.is_empty() || a == b;
                same(&k.driver, &v.driver) && same(&k.runtime, &v.runtime) && k.code == v.code
            })
        };
        let here = |e: &Event| self.drivers.iter().find(|d| d.0.same_device(&e.card)).or(self.drivers.first());
        let changed = active.iter().all(|e| here(e).is_some_and(|d| is_new(&self.version_of(&d.0))));
        let mut versions: Vec<&Version> = Vec::new();
        for v in known {
            if !versions.contains(&v) {
                versions.push(v);
            }
        }
        let rested = self.record.tries.last().is_none_or(|t| now - t >= WEEK);
        if !changed || !rested || versions.len() >= MAX_VERSIONS {
            return false;
        }
        self.record.tries.push(now);
        self.open_again();
        self.record.trying = true;
        true
    }

    pub fn try_again(&mut self) {
        self.record.faults.clear();
        self.record.tries.clear();
        self.open_again();
        self.record.trying = false;
    }

    fn open_again(&mut self) {
        self.record.off = false;
        self.record.suspected.clear();
        for e in &mut self.record.faults {
            e.active = false;
        }
    }

    pub fn note_passed(&mut self, model: &str) {
        self.record.trying = false;
        self.record.suspected.retain(|e| e.model != model || e.what != Fault::DoesNotLoad);
    }

    pub fn close(&mut self) {
        self.record.closed = true;
    }

    pub fn note_told(&mut self) {
        self.record.told = true;
    }

    pub fn notice(&self) -> Option<Notice> {
        let r = &self.record;
        if r.closed || self.mode == AmdMode::Off {
            return None;
        }
        if (r.off || r.trying) && self.mode == AmdMode::Auto {
            let last = r.faults.iter().rev().find(|e| e.what.is_severe()).or(r.faults.last())?;
            return Some(Notice::Off(last.what));
        }
        let mut models: Vec<String> = self.barred().into_iter().map(|b| b.0).collect();
        models.sort_unstable();
        models.dedup();
        (!models.is_empty()).then_some(Notice::Models(models))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: &str = r"PCI\VEN_1002&DEV_73FF&SUBSYS_1\6";

    fn card(vendor_id: u32, driver: &str) -> GraphicsCard {
        let instance = CARD.replace("1002", &format!("{vendor_id:04X}"));
        GraphicsCard {
            id: DeviceId::card(false, &instance),
            luid: 1,
            dxgi_index: 0,
            name: "x".into(),
            vendor_id,
            device_id: 1,
            integrated: false,
            memory_mb: 8192,
            driver: driver.into(),
        }
    }

    fn only_amd_pc(mode: AmdMode) -> AmdGate {
        let record = AmdRecord { only_amd: Some(true), runtime: "1".into(), ..AmdRecord::default() };
        AmdGate::new(record, mode, &[card(VENDOR_AMD, "1")])
    }

    #[test]
    fn a_fault_turns_amd_off_only_in_automatic_mode() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step G): after a wrong answer or a crash automatic mode leaves the AMD card with all models; turned on by hand only the failing model leaves it, else the user's choice is undone");
        let on = DeviceId::card(false, CARD);
        let mut auto = only_amd_pc(AmdMode::Auto);
        assert!(auto.is_allowed());
        assert_eq!(auto.note(Fault::WrongAnswer, "ocr", &on, false, 0), Answer::AllOff);
        assert!(!auto.is_allowed());
        assert_eq!(auto.notice(), Some(Notice::Off(Fault::WrongAnswer)));

        let mut by_hand = only_amd_pc(AmdMode::On);
        assert_eq!(by_hand.note(Fault::Crash, "ocr", &on, false, 0), Answer::ModelOff);
        assert_eq!(by_hand.note(Fault::Reset, "ner", &on, false, 0), Answer::ModelOff);
        assert!(by_hand.is_allowed());
        assert_eq!(by_hand.barred().len(), 2);
        assert_eq!(by_hand.notice(), Some(Notice::Models(vec!["ner".into(), "ocr".into()])));

        let mut two = only_amd_pc(AmdMode::Auto);
        assert_eq!(two.note(Fault::DoesNotRun, "ocr", &on, false, 0), Answer::ModelOff);
        assert!(two.is_allowed(), "one model that does not run is no reason to turn AMD off");
        assert_eq!(two.note(Fault::DoesNotRun, "ner", &on, false, 0), Answer::AllOff);
    }

    #[test]
    fn it_is_tried_again_after_a_new_driver_but_not_for_ever() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step G): AMD that was turned off stays off with the same driver, is tried again with another one, at most once in 7 days, and no more after three versions with a fault");
        let on = DeviceId::card(false, CARD);
        let mut g = only_amd_pc(AmdMode::Auto);
        g.note(Fault::Crash, "ocr", &on, false, 0);
        g.close();
        assert!(!g.try_after_change(1) && g.notice().is_none());
        let now = Instant::now();
        g.note_cards(&[card(VENDOR_AMD, "2")], now);
        assert!(g.try_after_change(2) && g.is_allowed());
        g.note(Fault::Crash, "ocr", &on, false, 3);
        assert!(g.notice().is_some(), "a new fault is told again after the last notice was closed");
        g.note_cards(&[card(VENDOR_AMD, "3")], now);
        assert!(!g.try_after_change(4), "too soon");
        assert!(g.try_after_change(2 + WEEK));
        g.note(Fault::Crash, "ocr", &on, false, 5 + WEEK);
        g.note_cards(&[card(VENDOR_AMD, "4")], now);
        assert!(!g.try_after_change(3 * WEEK), "three versions had a fault");
        g.try_again();
        assert!(g.is_allowed() && g.notice().is_none());
    }

    #[test]
    fn a_pc_with_another_card_never_uses_amd_by_itself() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step G): the search model ran on an AMD card next to a card of another maker with the AMD switch off; automatic mode needs a PC with only AMD graphics for 10 minutes, and an empty list changes nothing");
        let cards = [card(VENDOR_AMD, "1"), card(0x10DE, "1")];
        let mut g = AmdGate::new(AmdRecord::default(), AmdMode::Auto, &cards);
        let start = Instant::now();
        g.note_cards(&cards, start);
        g.note_cards(&cards, start + STABLE);
        assert!(!g.is_allowed() && g.is_settled());
        let amd = &cards[..1];
        g.note_cards(amd, start + STABLE);
        g.note_cards(&[], start + STABLE * 2);
        assert!(!g.is_allowed());
        g.note_cards(amd, start + STABLE * 2);
        assert!(g.is_allowed());
        g.set_mode(AmdMode::Off);
        assert!(!g.is_allowed());
    }
}
