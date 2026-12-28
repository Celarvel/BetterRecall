// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.6 M6: Pure model residency and LRU eviction by memory budget (`L3`).

use std::fmt::Write;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Slot {
    TextTower,
    VisionTower,
    Ocr,
    Ner,
    Nsfw,
    Whisper,
    Vad,
}

impl Slot {
    pub const fn label(self) -> &'static str {
        match self {
            Self::TextTower => "text",
            Self::VisionTower => "vision",
            Self::Ocr => "ocr",
            Self::Ner => "ner",
            Self::Nsfw => "nsfw",
            Self::Whisper => "whisper",
            Self::Vad => "vad",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub slot: Slot,
    pub cost_mb: u32,
    pub last_used: Instant,
    pub pinned: bool,
    pub group: Option<&'static str>,
}

pub struct Residency {
    pub budget_mb: u32,
    entries: Vec<Entry>,
    leaked_mb: u32,
}

impl Residency {
    pub const fn estimate_mb(slot: Slot) -> u32 {
        match slot {
            Slot::TextTower => 450,
            Slot::VisionTower => 650,
            Slot::Ocr => 400,
            Slot::Ner => 180,
            Slot::Nsfw => 150,
            Slot::Whisper => 850,
            Slot::Vad => 10,
        }
    }

    pub fn for_edition(lite: bool) -> Self {
        Self {
            budget_mb: br_contracts::model_pick::worker_share_mb(lite) as u32,
            entries: Vec::new(),
            leaked_mb: 0,
        }
    }

    pub fn loaded(&mut self, slot: Slot, cost_mb: u32, now: Instant) {
        self.loaded_with_group(slot, cost_mb, now, None);
    }

    pub fn loaded_with_group(
        &mut self,
        slot: Slot,
        cost_mb: u32,
        now: Instant,
        group: Option<&'static str>,
    ) {
        let pinned = slot == Slot::TextTower;
        if let Some(e) = self.entries.iter_mut().find(|e| e.slot == slot) {
            e.cost_mb = cost_mb;
            e.last_used = now;
            e.pinned = pinned;
            e.group = group;
        } else {
            self.entries.push(Entry {
                slot,
                cost_mb,
                last_used: now,
                pinned,
                group,
            });
        }
    }

    pub fn touch(&mut self, slot: Slot, now: Instant) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.slot == slot) {
            e.last_used = now;
        }
    }

    pub fn unloaded(&mut self, slot: Slot) {
        self.entries.retain(|e| e.slot != slot);
    }

    pub fn forgotten(&mut self, slot: Slot) {
        let cost = self
            .entries
            .iter()
            .find(|e| e.slot == slot)
            .map_or_else(|| Self::estimate_mb(slot), |e| e.cost_mb);
        self.leaked_mb = self.leaked_mb.saturating_add(cost);
        self.unloaded(slot);
    }

    pub fn has(&self, slot: Slot) -> bool {
        self.entries.iter().any(|e| e.slot == slot)
    }

    pub fn resident_mb(&self) -> u32 {
        self.entries
            .iter()
            .map(|e| e.cost_mb)
            .sum::<u32>()
            .saturating_add(self.leaked_mb)
    }

    pub fn make_room(&self, need_mb: u32, in_use: Slot) -> Vec<Slot> {
        self.make_room_except(need_mb, &[in_use])
    }

    pub fn make_room_except(&self, need_mb: u32, in_use: &[Slot]) -> Vec<Slot> {
        let mut evict = Vec::new();
        let mut remaining: Vec<&Entry> = self.entries.iter().collect();
        let projected = |list: &[&Entry]| -> u32 {
            list.iter()
                .map(|e| e.cost_mb)
                .sum::<u32>()
                .saturating_add(self.leaked_mb)
                .saturating_add(need_mb)
        };

        while projected(&remaining) > self.budget_mb {
            let Some(victim) = remaining
                .iter()
                .filter(|e| !e.pinned && !in_use.contains(&e.slot))
                .min_by_key(|e| e.last_used)
                .copied()
            else {
                break;
            };
            let v_slot = victim.slot;
            let v_group = victim.group;
            if let Some(g) = v_group {
                let mut members = Vec::new();
                remaining.retain(|e| {
                    if e.group == Some(g) && !e.pinned && !in_use.contains(&e.slot) {
                        members.push(e.slot);
                        false
                    } else {
                        true
                    }
                });
                for m in members {
                    if !evict.contains(&m) {
                        evict.push(m);
                    }
                }
            } else {
                remaining.retain(|e| e.slot != v_slot);
                evict.push(v_slot);
            }
        }
        evict
    }

    pub fn oldest(&mut self, in_use: &[Slot]) -> Vec<Slot> {
        let one_less = self.resident_mb().saturating_sub(1);
        let budget = std::mem::replace(&mut self.budget_mb, one_less);
        let slots = self.make_room_except(0, in_use);
        self.budget_mb = budget;
        slots
    }

    pub fn summary(&self) -> String {
        let mut parts = String::from("resident=[");
        for (i, e) in self.entries.iter().enumerate() {
            if i > 0 {
                parts.push(',');
            }
            let _ = write!(parts, "{}:{}MB", e.slot.label(), e.cost_mb);
        }
        if self.leaked_mb > 0 {
            let _ = write!(parts, " kept={}MB", self.leaked_mb);
        }
        let _ = write!(parts, "] budget={}", self.budget_mb);
        parts
    }
}
