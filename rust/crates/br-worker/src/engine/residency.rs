// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.6 M6: Pure model residency and LRU / idle eviction policy (`L3`).

use std::collections::HashMap;
use std::fmt::Write;
use std::time::{Duration, Instant};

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
    pub idle_after: HashMap<Slot, Duration>,
    entries: Vec<Entry>,
}

impl Residency {
    /// Static initial private-memory guess (MiB) before a slot's first real load delta is measured.
    pub const fn estimate_mb(slot: Slot) -> u32 {
        match slot {
            Slot::TextTower => 450,
            Slot::VisionTower => 650,
            Slot::Ocr => 250,
            Slot::Ner => 180,
            Slot::Nsfw => 90,
            Slot::Whisper => 850,
            Slot::Vad => 10,
        }
    }

    /// Edition budgets and default idle windows from the M6 specification.
    pub fn for_edition(lite: bool) -> Self {
        let mut idle_after = HashMap::new();
        idle_after.insert(Slot::Whisper, Duration::from_secs(5 * 60));
        idle_after.insert(Slot::Ner, Duration::from_secs(10 * 60));
        idle_after.insert(Slot::Nsfw, Duration::from_secs(10 * 60));
        idle_after.insert(Slot::VisionTower, Duration::from_secs(10 * 60));
        Self {
            budget_mb: if lite { 600 } else { 2_200 },
            idle_after,
            entries: Vec::new(),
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

    pub fn has(&self, slot: Slot) -> bool {
        self.entries.iter().any(|e| e.slot == slot)
    }

    pub fn resident_mb(&self) -> u32 {
        self.entries.iter().map(|e| e.cost_mb).sum()
    }

    /// Slots to unload (LRU first, never pinned, never `in_use`) so `need_mb` fits `budget_mb`.
    /// When an evicted slot belongs to a `group`, all unpinned same-group members not equal to
    /// `in_use` are also included.
    pub fn make_room(&self, need_mb: u32, in_use: Slot) -> Vec<Slot> {
        let mut evict = Vec::new();
        let mut remaining: Vec<&Entry> = self.entries.iter().collect();
        let projected = |list: &[&Entry]| -> u32 {
            list.iter()
                .map(|e| e.cost_mb)
                .sum::<u32>()
                .saturating_add(need_mb)
        };

        while projected(&remaining) > self.budget_mb {
            let Some(victim) = remaining
                .iter()
                .filter(|e| !e.pinned && e.slot != in_use)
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
                    if e.group == Some(g) && !e.pinned && e.slot != in_use {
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

    /// Slots idle at least their configured `idle_after` duration at `now`.
    pub fn idle(&self, now: Instant) -> Vec<Slot> {
        self.entries
            .iter()
            .filter(|e| !e.pinned)
            .filter(|e| {
                self.idle_after
                    .get(&e.slot)
                    .is_some_and(|d| now.saturating_duration_since(e.last_used) >= *d)
            })
            .map(|e| e.slot)
            .collect()
    }

    pub fn summary(&self) -> String {
        let mut parts = String::from("resident=[");
        for (i, e) in self.entries.iter().enumerate() {
            if i > 0 {
                parts.push(',');
            }
            let _ = write!(parts, "{}:{}MB", e.slot.label(), e.cost_mb);
        }
        let _ = write!(parts, "] budget={}", self.budget_mb);
        parts
    }
}
