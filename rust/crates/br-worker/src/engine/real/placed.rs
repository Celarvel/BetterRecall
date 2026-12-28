// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The placement sent by the agent: which device a model may use, and the report of what runs.

use std::collections::BTreeMap;

use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use br_contracts::{
    DeviceClass, DeviceId, GraphicsCard, ModelPlacement, ModelRuns, ModelSetup, Placement, PlacementReport, RunTotals,
    RunningModel, Trouble,
};
use sha2::{Digest, Sha256};

use super::*;

const KINDS: [(&str, Slot); 5] = [
    (KIND_OCR, Slot::Ocr),
    (KIND_EMBEDDER, Slot::TextTower),
    (KIND_NSFW, Slot::Nsfw),
    (KIND_NER, Slot::Ner),
    (KIND_WHISPER, Slot::Whisper),
];

pub(super) struct RunBook {
    pub on: bool,
    changed: bool,
    rows: Vec<ModelRuns>,
    current: HashMap<&'static str, usize>,
}

impl Default for RunBook {
    fn default() -> Self {
        Self {
            on: br_contracts::placement::auto_placement_on(),
            changed: false,
            rows: Vec::new(),
            current: HashMap::new(),
        }
    }
}

pub(super) struct PlacedEmbedder {
    pub want: ModelPlacement,
    pub pool: Vec<DeviceInfo>,
    pub device: Option<DeviceInfo>,
    pub cpu: DeviceInfo,
}

impl PlacedEmbedder {
    pub fn allowed(&self) -> Vec<DeviceInfo> {
        let mut list: Vec<DeviceInfo> = self.device.iter().cloned().collect();
        if !list.iter().any(|d| d.kind == DeviceKind::Cpu) {
            list.push(self.cpu.clone());
        }
        list
    }

    pub fn forced_precision(&self) -> Option<&str> {
        self.device.as_ref()?;
        self.want.precision.as_deref().filter(|p| matches!(*p, "fp16" | "int8"))
    }

    pub fn is_choice(&self, c: &DeviceChoice) -> bool {
        self.device.as_ref().is_some_and(|d| d.id == c.device_id && d.ep == c.ep)
            && (self.want.precision.is_none() || self.want.precision == c.precision)
    }

    pub fn key(&self, key: &DeviceCacheKey) -> DeviceCacheKey {
        let text = format!("{:?}", self.want);
        let digest = Sha256::digest(text.as_bytes());
        let short: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
        let mut k = key.clone();
        k.setting = format!("{}|placed={short}", k.setting);
        k
    }

    pub fn pick<'o>(&self, outcomes: &'o [BenchOutcome], model: Option<&str>) -> Option<&'o BenchOutcome> {
        let on = |o: &&BenchOutcome, d: &DeviceInfo| o.ok && o.device.id == d.id && o.device.ep == d.ep;
        let of_model = |o: &&BenchOutcome| model.is_none_or(|m| o.model == m);
        let cpu = |o: &&BenchOutcome| o.ok && o.device.kind == DeviceKind::Cpu;
        self.device
            .as_ref()
            .and_then(|d| outcomes.iter().rev().filter(of_model).find(|o| on(o, d)))
            .or_else(|| outcomes.iter().rev().filter(of_model).find(cpu))
            .or_else(|| outcomes.iter().rev().find(cpu))
    }
}

impl RealState {
    pub(super) fn placed(&self, kind: &str) -> Option<ModelPlacement> {
        let sent = self.placement.models.get(kind).cloned();
        sent.or_else(|| {
            let waits = self.runs.on && !self.tests.helper && !self.by_hand.contains(&kind);
            waits.then(|| ModelPlacement { device: DeviceId::cpu(), precision: None, runtime: None })
        })
    }

    pub(super) fn out_for_model(&mut self, kind: &str, d: &DeviceInfo, why: &str) {
        let device = self.device_id(d);
        if let Some((kind, _)) = KINDS.into_iter().find(|k| k.0 == kind) {
            card_watch::note(kind, &device, Trouble::DoesNotRun, why);
            self.tests.set_bad(kind, device);
        }
    }

    pub(super) fn leave_reset_card(&mut self, kind: &str, devices: &[DeviceInfo]) {
        if !card_watch::take_reset() {
            return;
        }
        for d in devices.iter().filter(|d| d.kind != DeviceKind::Cpu) {
            let card = self.device_id(d);
            for (k, slot) in KINDS {
                if k == kind {
                    self.tests.set_bad(k, card.clone());
                }
                if self.loaded_model(slot).is_some_and(|m| m.device.same_device(&card)) {
                    self.give_up(slot);
                }
            }
        }
        self.run_failures.clear();
    }

    pub(super) fn set_amd_cards(&mut self, allowed: bool) {
        if !card_watch::allow_amd(allowed) {
            return;
        }
        Log::info(if allowed { "AMD graphics may be used" } else { "AMD graphics are closed" });
        (self.adapters, self.gpus) = (None, None);
        for (kind, slot) in KINDS {
            if !allowed && self.running.get(kind).is_some_and(|r| r.device.is_amd_card()) {
                self.moves.cancel(kind);
                self.running.remove(kind);
                self.give_up(slot);
            }
        }
    }

    fn cards(&mut self) -> &[GraphicsCard] {
        if self.cards.is_none() {
            self.cards = Some(if self.probe_dml {
                let mut list = br_contracts::graphics_cards();
                list.retain(|c| c.vendor_id != card_watch::VENDOR_AMD || !card_watch::amd_closed());
                list
            } else {
                Vec::new()
            });
        }
        self.cards.as_deref().unwrap_or(&[])
    }

    fn card_of(&mut self, d: &DeviceInfo) -> Option<GraphicsCard> {
        let luid = self.main.as_ref().and_then(|b| b.device_luid(&d.id));
        let cards = self.cards();
        if d.ep == "DirectML" {
            let index = OnnxBackend::dml_device_id(&d.id);
            return cards.iter().find(|c| c.dxgi_index == index).cloned();
        }
        if d.is_experimental() {
            let model: Option<u32> = d.id.rsplit(':').next().and_then(|n| n.parse().ok());
            return cards
                .iter()
                .find(|c| c.vendor_id == card_watch::VENDOR_AMD && Some(c.device_id) == model)
                .cloned();
        }
        if let Some(l) = luid {
            return cards.iter().find(|c| c.luid == l).cloned();
        }
        let mut same = cards
            .iter()
            .filter(|c| c.vendor_id == DxgiAdapter::VENDOR_INTEL && d.integrated.is_none_or(|i| i == c.integrated));
        let first = same.next().cloned();
        first.filter(|_| same.next().is_none())
    }

    pub(super) fn device_id(&mut self, d: &DeviceInfo) -> DeviceId {
        match d.kind {
            DeviceKind::Cpu => DeviceId::cpu(),
            DeviceKind::Npu => DeviceId::npu(),
            DeviceKind::Gpu => self.card_of(d).map_or_else(
                || DeviceId::card(d.integrated == Some(true), &format!("{}/{}", d.ep, d.id)),
                |c| c.id,
            ),
        }
    }

    fn find_placed(&mut self, want: &ModelPlacement, pool: &[DeviceInfo]) -> Option<DeviceInfo> {
        let mut hits = Vec::new();
        for d in pool {
            if self.device_id(d).same_device(&want.device) {
                hits.push(d.clone());
            }
        }
        hits.into_iter().min_by_key(|d| {
            if want.runtime.as_deref() == Some(d.ep.as_str()) {
                0
            } else if d.is_experimental() {
                3
            } else if d.ep == "OpenVINO" {
                1
            } else {
                2
            }
        })
    }

    // PRIVACY: the processor always stays in the list, so a model whose placed device is gone or broken still checks the screen, and with no processor either the load fails and the screen stays hidden.
    pub(super) fn placed_order(&mut self, kind: &str, want: &ModelPlacement, pool: &[DeviceInfo]) -> Vec<DeviceInfo> {
        self.cards = None;
        let bad = self.tests.is_bad(kind, &want.device);
        let placed = self.find_placed(want, pool).filter(|_| !bad);
        if self.tests.helper {
            return placed.into_iter().collect();
        }
        if placed.is_none() && !bad {
            Log::warn(&format!("placed device {} is not here; the processor is used", want.device));
        }
        let cpu = pool.iter().find(|d| d.kind == DeviceKind::Cpu).cloned();
        let mut order: Vec<DeviceInfo> = placed.into_iter().collect();
        if !order.iter().any(|d| d.kind == DeviceKind::Cpu) {
            order.extend(cpu);
        }
        self.without_failed(&order)
    }

    pub(super) fn placed_candidates(
        &mut self,
        tag: &str,
        model_hash: &str,
        want: &ModelPlacement,
    ) -> Result<Vec<BackendCandidate>, WorkerError> {
        let mut pool: Vec<(DeviceInfo, Arc<dyn IInferenceBackend>)> = Vec::new();
        if let Ok(main) = self.main_backend()
            && main.is_openvino_backend()
        {
            pool.extend(
                main.devices()
                    .iter()
                    .filter(|d| d.kind != DeviceKind::Cpu)
                    .map(|d| (d.clone(), Arc::clone(&main))),
            );
        }
        let cpu_ort = self.cpu_ort_backend()?;
        if self.dml_available() {
            self.cards = None;
            pool.extend(self.cards().iter().map(|c| {
                let id = format!("DML:{}", c.dxgi_index);
                (
                    DeviceInfo::new(DeviceKind::Gpu, id, c.name.clone(), "DirectML", None),
                    Arc::clone(&cpu_ort),
                )
            }));
        }
        let amd = self.amd_devices();
        if !amd.is_empty()
            && let Some(b) = self.amd_backend()
        {
            let checked = (tag != KIND_NSFW && !self.runs.on)
                .then(|| crate::inference::amd_checked::AmdChecked::load(&DataPaths::amd_checked(&self.home)));
            pool.extend(
                amd.into_iter()
                    .filter(|d| checked.as_ref().is_none_or(|c| c.passed(tag, model_hash, &d.id)))
                    .map(|d| (d, Arc::clone(&b))),
            );
        }
        pool.extend(
            cpu_ort
                .devices()
                .iter()
                .filter(|d| d.kind == DeviceKind::Cpu)
                .take(1)
                .map(|d| (d.clone(), Arc::clone(&cpu_ort))),
        );
        let devices: Vec<DeviceInfo> = pool.iter().map(|(d, _)| d.clone()).collect();
        let order = self.placed_order(tag, want, &devices);
        let names: Vec<String> = order.iter().map(|d| format!("{} {}", d.ep, d.id)).collect();
        Log::info(&format!("{tag} placed on {}: {}", want.device, names.join(", ")));
        let mut list = Vec::new();
        for d in order {
            let Some((_, backend)) = pool.iter().find(|(p, _)| p.id == d.id && p.ep == d.ep) else {
                continue;
            };
            let backend = Arc::clone(backend);
            let cache_dir = if d.ep == "OpenVINO" {
                Some(self.openvino_copies_dir(tag, model_hash)?)
            } else {
                None
            };
            let precision = if self.device_id(&d).same_device(&want.device) {
                want.precision.clone()
            } else {
                None
            };
            list.push(BackendCandidate {
                device: d,
                backend,
                cache_dir,
                precision,
            });
        }
        Ok(list)
    }

    pub(super) fn is_first_choice(
        cands: &[NsfwCandidate],
        chosen: &crate::inference::nsfw_precision::NsfwChosen,
    ) -> bool {
        cands.first().is_some_and(|c| {
            c.device.id == chosen.device_id
                && c.device.ep == chosen.ep
                && c.precision.as_ref().is_none_or(|p| *p == chosen.precision)
        })
    }

    pub(super) fn placed_embedder(&mut self, text_only: bool) -> Result<Option<PlacedEmbedder>, WorkerError> {
        let Some(want) = self.placed(KIND_EMBEDDER) else {
            return Ok(None);
        };
        let gpus = self.gpus();
        let cpu_ort = self.cpu_ort_backend()?;
        let cpu = cpu_ort.devices().iter().find(|d| d.kind == DeviceKind::Cpu).cloned();
        let mut pool = if text_only { Vec::new() } else { self.main_devices() };
        for d in gpus
            .into_iter()
            .filter(|d| !text_only || d.ep == "DirectML")
            .chain(cpu)
        {
            if !pool.iter().any(|p| p.id == d.id && p.ep == d.ep) {
                pool.push(d);
            }
        }
        let order = self.placed_order(KIND_EMBEDDER, &want, &pool);
        let cpu = order
            .iter()
            .chain(pool.iter().filter(|_| self.tests.helper))
            .find(|d| d.kind == DeviceKind::Cpu)
            .cloned()
            .ok_or_else(|| WorkerError::DeviceFailed("no CPU device".to_string()))?;
        let mut device = None;
        for d in order {
            if device.is_none() && self.device_id(&d).same_device(&want.device) {
                device = Some(d);
            }
        }
        Ok(Some(PlacedEmbedder { want, pool, device, cpu }))
    }

    pub(super) fn apply_placement(&mut self, p: &Placement) {
        if p.generation == self.placement.generation {
            return;
        }
        if p.generation < self.placement.generation {
            Log::info(&format!(
                "placement {} ignored: {} is newer",
                p.generation, self.placement.generation
            ));
            return;
        }
        self.note_running();
        self.set_amd_cards(p.amd);
        let old = std::mem::replace(&mut self.placement, p.clone());
        for (kind, slot) in KINDS {
            let Some(want) = p.models.get(kind) else {
                continue;
            };
            if old.models.get(kind) == Some(want) {
                continue;
            }
            self.run_failures.remove(kind);
            self.allow_again(want);
            self.tests.allow_again(kind);
            let Some(now) = self.running.get(kind) else {
                continue;
            };
            let fits = now.device.same_device(&want.device)
                && (want.precision.is_none() || now.precision.is_none() || want.precision == now.precision);
            self.moves.cancel(kind);
            if fits {
                continue;
            }
            if self.runs.on && p.paused.as_deref() != Some(kind) {
                Log::info(&format!("placement {}: {kind} moves from {} to {}", p.generation, now.device, want.device));
                self.moves.add(kind, slot, want, now, p.generation);
                continue;
            }
            Log::info(&format!("placement {}: {kind} leaves {}", p.generation, now.device));
            self.give_up(slot);
        }
        if let Some((kind, slot)) = KINDS.into_iter().find(|k| p.paused.as_deref() == Some(k.0)) {
            Log::info(&format!("placement {}: {kind} is paused and leaves the memory", p.generation));
            self.give_up(slot);
        }
        self.sync_device_fallbacks();
        let list: Vec<String> = p.models.iter().map(|(k, m)| format!("{k} {}", m.device)).collect();
        Log::info(&format!("placement {}: {}", p.generation, list.join(", ")));
    }

    fn allow_again(&mut self, want: &ModelPlacement) {
        let failed: Vec<String> = self.failed_devices.iter().cloned().collect();
        if failed.is_empty() {
            return;
        }
        let mut known: Vec<DeviceInfo> = self.main_devices();
        known.extend(self.gpus());
        for id in failed {
            let Some(d) = known.iter().find(|d| d.id == id).cloned() else {
                continue;
            };
            if self.device_id(&d).same_device(&want.device) {
                self.failed_devices.remove(&id);
            }
        }
    }

    pub(super) fn give_up(&mut self, slot: Slot) {
        if self.out.contains(&slot) {
            if !self.drop_on_return.contains(&slot) {
                self.drop_on_return.push(slot);
            }
        } else if slot == Slot::TextTower {
            self.drop_embedder();
        } else {
            self.unload(slot);
        }
    }

    pub(super) fn keep_returned(&mut self, slot: Slot) -> bool {
        let Some(i) = self.drop_on_return.iter().position(|s| *s == slot) else {
            return true;
        };
        self.drop_on_return.remove(i);
        if slot == Slot::TextTower {
            self.drop_embedder();
        } else {
            self.unload(slot);
        }
        false
    }

    pub(super) fn drop_moved_models(&mut self, now: &Placement) {
        for (kind, slot) in KINDS {
            if self.placement.models.get(kind) == now.models.get(kind) {
                continue;
            }
            match slot {
                Slot::TextTower => {
                    self.embedder = None;
                    self.choice = None;
                    self.nsfw_head = None;
                }
                Slot::Nsfw => self.nsfw = None,
                Slot::Ocr => {
                    self.ocr = None;
                    self.ocr_loaded_model = None;
                }
                Slot::Whisper => {
                    self.whisper = None;
                    self.whisper_device = None;
                    self.whisper_model = None;
                }
                _ => {}
            }
        }
    }

    pub(super) fn loaded_model(&mut self, slot: Slot) -> Option<RunningModel> {
        let (device, precision, text) = match slot {
            Slot::Ocr => (self.ocr.as_ref()?.device.clone(), self.ocr_precision_loaded.map(str::to_string), None),
            Slot::TextTower => {
                let e = self.embedder.as_ref()?;
                let split = e.text_device.id != e.device.id;
                (e.device.clone(), e.precision.clone(), split.then(|| e.text_device.clone()))
            }
            Slot::Nsfw => {
                let g = self.nsfw.as_ref()?;
                (g.device.clone(), Some(g.filter.precision.clone()), None)
            }
            Slot::Ner => (
                self.ner.as_ref()?.device().clone(),
                self.ner_precision_loaded.map(str::to_string),
                None,
            ),
            Slot::Whisper => {
                self.whisper.as_ref()?;
                (
                    self.whisper_device.clone()?,
                    Some(br_contracts::whisper_models::SHIPPED_PRECISION.to_string()),
                    None,
                )
            }
            _ => return None,
        };
        Some(RunningModel {
            device: self.device_id(&device),
            precision,
            runtime: device.ep.clone(),
            text_device: text.map(|d| self.device_id(&d)),
            generation: 0,
            fallback: false,
        })
    }

    fn note_running(&mut self) {
        let mut next: BTreeMap<String, RunningModel> = BTreeMap::new();
        for (kind, slot) in KINDS {
            if self.out.contains(&slot) {
                if let Some(mut r) = self.running.get(kind).cloned() {
                    if !self.drop_on_return.contains(&slot) {
                        self.stamp(kind, &mut r);
                    }
                    next.insert(kind.to_string(), r);
                }
                continue;
            }
            if let Some(mut r) = self.loaded_model(slot) {
                self.stamp(kind, &mut r);
                next.insert(kind.to_string(), r);
            }
        }
        let troubles = if self.runs.on { card_watch::count() } else { 0 };
        if next != self.running || self.reported_generation != self.placement.generation || self.told_troubles != troubles {
            self.told_troubles = troubles;
            self.running = next;
            self.reported_generation = self.placement.generation;
            self.report_seq += 1;
        }
    }

    fn stamp(&self, kind: &str, r: &mut RunningModel) {
        let want = self.placement.models.get(kind);
        if let Some(before) = self.moves.generation_before(kind) {
            r.generation = before;
            r.fallback = false;
            return;
        }
        r.generation = if want.is_some() { self.placement.generation } else { 0 };
        r.fallback = want.is_some_and(|w| !w.device.same_device(&r.device));
    }

    pub(super) fn count_run(&mut self, kind: &'static str, ms: f64, first: bool, audio_ms: u64) {
        if !self.runs.on {
            return;
        }
        let known = self.runs.current.get(kind).copied().filter(|_| !first);
        if let Some(i) = known.or_else(|| self.run_row(kind)) {
            self.runs.rows[i].totals.add(ms, first, audio_ms);
            self.runs.changed = true;
        }
    }

    pub(super) fn count_failure(&mut self, component: &str) {
        let Some((kind, _)) = KINDS.into_iter().find(|k| k.0 == component).filter(|_| self.runs.on) else {
            return;
        };
        if let Some(i) = self.run_row(kind) {
            self.runs.rows[i].totals.failed += 1;
            self.runs.changed = true;
        }
    }

    fn run_row(&mut self, kind: &'static str) -> Option<usize> {
        let setup = self.model_setup(kind)?;
        let i = self.runs.rows.iter().position(|r| r.setup == setup).unwrap_or_else(|| {
            self.runs.rows.push(ModelRuns { setup, totals: RunTotals::default() });
            self.runs.rows.len() - 1
        });
        self.runs.current.insert(kind, i);
        Some(i)
    }

    pub(super) fn model_setup(&mut self, kind: &str) -> Option<ModelSetup> {
        let text = kind == RUNS_SEARCH_TEXT;
        let slot = KINDS.iter().find(|k| k.0 == kind).map_or(Slot::TextTower, |k| k.1);
        let mut running = self.loaded_model(slot)?;
        if text && let Some(d) = self.embedder.as_ref().map(|e| e.text_device.clone()) {
            running.device = self.device_id(&d);
            running.runtime = d.ep;
        }
        let of_manifest = |st: &Self, name| ModelCatalog::load(&st.s.model_dir, name).map(|m| m.hash);
        let (hash, variant) = match slot {
            Slot::Ocr => (
                of_manifest(self, ModelCatalog::OCR),
                self.ocr_loaded_model.map(|m| m.as_str().to_string()),
            ),
            Slot::Ner => (of_manifest(self, ModelCatalog::NER), None),
            Slot::Nsfw => (self.nsfw.as_ref().map(|g| g.filter.manifest.hash.clone()), None),
            Slot::Whisper => {
                let name = self.whisper_model?.component_id();
                (Some(folder_hash(&ModelCatalog::dir(&self.s.model_dir, name))), Some(name.to_string()))
            }
            _ => {
                let e = self.embedder.as_ref()?;
                (Some(e.manifest.hash.clone()), (!text).then(|| format!("{} tokens", e.image_tokens())))
            }
        };
        let main = self.main.clone().filter(|b| b.is_openvino_backend());
        let driver = match running.device.class() {
            Some(DeviceClass::Npu) => main.as_ref().map(|b| b.npu_driver_version().to_string()),
            Some(DeviceClass::Cpu) | None => None,
            _ => self.cards().iter().find(|c| c.id == running.device).map(|c| c.driver.clone()),
        };
        let backend = if running.runtime == "OpenVINO" { main } else { self.cpu_ort.clone() };
        Some(ModelSetup {
            model: kind.to_string(),
            variant,
            model_hash: hash.unwrap_or_default().chars().take(16).collect(),
            device: running.device,
            precision: running.precision,
            runtime: running.runtime,
            runtime_version: backend.map_or(String::new(), |b| b.version().to_string()),
            driver: driver.unwrap_or_default(),
        })
    }

    pub(super) fn placement_report(&mut self, with_runs: bool) -> PlacementReport {
        self.note_running();
        let runs = (with_runs && self.runs.changed).then(|| self.runs.rows.clone());
        self.runs.changed &= runs.is_none();
        PlacementReport {
            sequence: self.report_seq,
            generation: self.placement.generation,
            models: self.running.clone(),
            runs,
            tests: self.tests.results(),
            moves: self.moves.done(),
            troubles: if self.runs.on { card_watch::troubles() } else { Vec::new() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placed_model_uses_its_device_or_the_processor_only() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step B): a model whose placed device is missing or failed goes to the processor, never to another device the agent did not choose");
        let home = std::env::temp_dir().join("br-no-such-home");
        let s = WorkerSettings::from(&br_contracts::Settings::default(), &home);
        let mut st = RealState::fresh(s, home, None, None, false);
        let device = |kind, id: &str, ep: &str| DeviceInfo::new(kind, id.to_string(), id.to_string(), ep, None);
        let pool = [
            device(DeviceKind::Npu, "NPU", "OpenVINO"),
            device(DeviceKind::Gpu, "DML:0", "DirectML"),
            device(DeviceKind::Cpu, "CPU", "CPU"),
        ];
        let mut order = |device: DeviceId| {
            let want = ModelPlacement { device, precision: None, runtime: None };
            st.placed_order(KIND_OCR, &want, &pool).into_iter().map(|d| d.id).collect::<Vec<_>>()
        };
        assert_eq!(order(DeviceId::npu()), ["NPU", "CPU"]);
        assert_eq!(order(DeviceId::card(false, r"PCI\VEN_FFFF&DEV_0001\X")), ["CPU"]);
        assert_eq!(order(DeviceId::cpu()), ["CPU"]);
    }
}
