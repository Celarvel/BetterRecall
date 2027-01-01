// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The built-in test of a model on its device: at each load and every two hours of use in the worker,
//! and as a full check with times in the helper process.

use br_contracts::model_pick::KIND_WHISPER;
use br_contracts::{CheckCosts, CheckRequest, CheckResult, CheckVerdict, DeviceId, ModelSetup, Placement, RunTotals, SelfTest};

use super::*;
use crate::audio::test_clip::{CLIP_TEXT, test_clip};
#[cfg(debug_assertions)]
use crate::checks::Known;
use crate::checks::{self, Answer, Score};
use crate::inference::proof;

const TEST_EVERY: Duration = Duration::from_secs(2 * 60 * 60);
const MAX_DEVICES: usize = 8;
const TIMED_RUNS: usize = 5;
const HEAD_THRESHOLD: f64 = 0.5;

type Load = fn(&mut RealState) -> Result<(), WorkerError>;

#[derive(Default, Clone)]
pub(super) struct TestBook {
    pub helper: bool,
    tested: HashMap<&'static str, Instant>,
    bad: Vec<(&'static str, DeviceId)>,
    results: Vec<SelfTest>,
}

impl TestBook {
    pub fn is_bad(&self, kind: &str, device: &DeviceId) -> bool {
        self.bad.iter().any(|(k, d)| *k == kind && d.same_device(device))
    }

    pub fn set_bad(&mut self, kind: &'static str, device: DeviceId) {
        if !self.is_bad(kind, &device) {
            self.bad.push((kind, device));
        }
    }

    pub fn allow_again(&mut self, kind: &str) {
        self.bad.retain(|(k, _)| *k != kind);
    }

    pub fn results(&self) -> Vec<SelfTest> {
        self.results.clone()
    }

    fn last_good(&self, kind: &str, device: &DeviceId) -> Option<i64> {
        self.results
            .iter()
            .filter(|r| r.setup.model == kind && r.setup.device.same_device(device))
            .filter_map(|r| if r.wrong.is_none() { Some(r.at) } else { r.last_good })
            .max()
    }

    fn add(&mut self, t: SelfTest) {
        self.results.retain(|r| r.setup != t.setup || r.at > t.at);
        if !self.results.iter().any(|r| r.setup == t.setup) {
            self.results.push(t);
        }
    }

    pub fn absorb(&mut self, o: Self) -> bool {
        let before = self.results.clone();
        for (kind, when) in o.tested {
            if self.tested.get(kind).is_none_or(|w| *w < when) {
                self.tested.insert(kind, when);
            }
        }
        for (kind, device) in o.bad {
            if !self.is_bad(kind, &device) {
                self.bad.push((kind, device));
            }
        }
        for t in o.results {
            self.add(t);
        }
        self.results != before
    }
}

struct TestInput {
    images: Vec<RgbImage>,
    lines: Vec<String>,
    text: Option<&'static str>,
    clip: Vec<f32>,
    all: bool,
}

impl TestInput {
    fn new(kind: &str, all: bool) -> Option<Self> {
        let mut input = Self {
            images: Vec::new(),
            lines: Vec::new(),
            text: None,
            clip: Vec::new(),
            all,
        };
        match kind {
            KIND_OCR => input.images = checks::text_pages(all),
            KIND_NSFW => input.images = checks::filter_pages(),
            KIND_EMBEDDER => {
                input.images = checks::search_pages(all);
                input.text = Some(checks::SEARCH_TEXT);
            }
            KIND_NER => input.lines = checks::NAME_LINES.map(str::to_string).to_vec(),
            KIND_WHISPER => {
                let (clip, spoken) = test_clip();
                spoken?;
                input.clip = clip;
            }
            _ => return None,
        }
        Some(input)
    }
}

fn timed<T>(ms: &mut f64, run: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = run();
    *ms += started.elapsed().as_secs_f64() * 1000.0;
    out
}

fn known_answer(setup: &ModelSetup) -> Option<Answer> {
    if setup.model == KIND_WHISPER {
        return Some(Answer::Speech(CLIP_TEXT.to_string()));
    }
    checks::known_answer(setup).cloned()
}

#[cfg(debug_assertions)]
fn spoiled(kind: &str, answer: Answer) -> Answer {
    if std::env::var("BR_SPOIL_CHECK").is_ok_and(|v| v == kind) { answer.spoiled() } else { answer }
}

#[cfg(not(debug_assertions))]
fn spoiled(_kind: &str, answer: Answer) -> Answer {
    answer
}

impl RealState {
    pub(super) fn ensure_ocr(&mut self) -> Result<(), WorkerError> {
        self.load_tested(KIND_OCR, Slot::Ocr, Self::load_ocr)
    }

    pub(super) fn ensure_nsfw(&mut self) -> Result<(), WorkerError> {
        self.load_tested(KIND_NSFW, Slot::Nsfw, Self::load_nsfw)
    }

    pub(super) fn ensure_ner(&mut self) -> Result<(), WorkerError> {
        self.load_tested(KIND_NER, Slot::Ner, Self::load_ner)
    }

    pub(super) fn ensure_embedder(&mut self) -> Result<(), WorkerError> {
        self.load_tested(KIND_EMBEDDER, Slot::TextTower, Self::load_embedder)
    }

    pub(super) fn load_whisper(&mut self) -> Result<(), WorkerError> {
        self.load_tested(KIND_WHISPER, Slot::Whisper, Self::load_whisper_model)
    }

    // PRIVACY: a model that answers wrong on its device leaves it before it sees a screen, and the same call loads it on the processor.
    fn load_tested(&mut self, kind: &'static str, slot: Slot, load: Load) -> Result<(), WorkerError> {
        if self.placement.paused.as_deref() == Some(kind) {
            return Err(WorkerError::Loading(format!("{kind} (memory is needed for a check)")));
        }
        let _working = card_watch::working(kind, true);
        let was_loaded = self.loaded_model(slot).is_some();
        load(self)?;
        if self.tests.helper {
            return Ok(());
        }
        let due = !was_loaded || self.tests.tested.get(kind).is_none_or(|t| t.elapsed() >= TEST_EVERY);
        if !due {
            return Ok(());
        }
        for _ in 0..MAX_DEVICES {
            if self.passes_test(kind, slot) {
                return Ok(());
            }
            self.give_up(slot);
            load(self)?;
        }
        self.give_up(slot);
        Err(WorkerError::DeviceFailed(format!("{kind} answers wrong on every device")))
    }

    pub(super) fn has_known_answer(&mut self, kind: &str) -> bool {
        self.model_setup(kind).is_some_and(|s| known_answer(&s).is_some())
    }

    fn passes_test(&mut self, kind: &'static str, slot: Slot) -> bool {
        if self.loaded_model(slot).is_none_or(|m| m.device == DeviceId::cpu()) {
            return true;
        }
        let Some(setup) = self.model_setup(kind) else {
            return true;
        };
        let last_good = self.tests.last_good(kind, &setup.device);
        let now = Utc::now().timestamp();
        self.tests.tested.insert(kind, Instant::now());
        let (Some(want), Some(input)) = (known_answer(&setup), TestInput::new(kind, false)) else {
            // PRIVACY: an AMD device that no check of the agent has passed may read text or find names only with a known answer.
            let unproven = setup.runtime.starts_with(crate::inference::PLUGIN_EP_PREFIX)
                && matches!(kind, KIND_OCR | KIND_NER)
                && self.placed(kind).is_none();
            if unproven {
                Log::warn(&format!("{kind} on {}: no built-in test for this version; another device is used", setup.device));
                self.tests.set_bad(kind, setup.device);
                return false;
            }
            Log::info(&format!("{kind} on {}: no built-in test for this version", setup.device));
            return true;
        };
        let (got, ms) = match self.answer(kind, &input) {
            Ok(a) => a,
            Err(e) => {
                Log::warn(&format!("{kind} on {}: the built-in test did not run: {}", setup.device, e.wire_message()));
                return true;
            }
        };
        let res = checks::compare(&want, &spoiled(kind, got));
        let good = res.is_ok();
        let line = format!("{kind} on {}: built-in test", setup.device);
        match &res {
            Ok(how) => Log::info(&format!("{line} passed in {ms:.0} ms ({how})")),
            Err(how) => {
                Log::error(&format!("{line} WRONG ({how}); the device is out for this model"));
                self.tests.set_bad(kind, setup.device.clone());
            }
        }
        self.tests.add(SelfTest { setup, at: now, last_good, wrong: res.err() });
        self.report_seq += 1;
        good
    }

    pub(super) fn passes_new_test(&mut self, kind: &'static str, slot: Slot) -> bool {
        let Some(setup) = self.model_setup(kind) else {
            return false;
        };
        let started = Utc::now().timestamp();
        let passed = self.passes_test(kind, slot);
        let ran = self.tests.results.iter_mut().find(|r| r.setup == setup && r.at >= started);
        ran.is_some_and(|r| {
            r.last_good = Some(r.last_good.unwrap_or(started));
            passed && r.wrong.is_none()
        })
    }

    fn answer(&mut self, kind: &str, input: &TestInput) -> Result<(Answer, f64), WorkerError> {
        let gone = || WorkerError::Internal("the model is not loaded".into());
        let mut ms = 0.0;
        let answer = match kind {
            KIND_OCR => {
                let ocr = self.ocr.as_mut().ok_or_else(gone)?;
                let mut pages = Vec::new();
                for p in &input.images {
                    let lines = timed(&mut ms, || ocr.read(p))?;
                    let mut lines: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
                    lines.sort_unstable();
                    pages.push(lines.join("\n"));
                }
                Answer::Text(pages)
            }
            KIND_NSFW => {
                let gate = self.nsfw.as_mut().ok_or_else(gone)?;
                let mut scores = Vec::new();
                for p in &input.images {
                    let s = timed(&mut ms, || gate.filter.score(p))?;
                    scores.push(Score(s.nsfw, s.border, s.blocked));
                }
                Answer::Scores(scores)
            }
            KIND_NER => {
                let ner = self.ner.as_ref().ok_or_else(gone)?;
                let found = timed(&mut ms, || ner.find(&input.lines))?;
                let spans = |e: Option<Vec<OcrEntity>>| {
                    e.unwrap_or_default().into_iter().map(|e| (e.start, e.length, e.label)).collect()
                };
                Answer::Spans(found.into_iter().map(spans).collect())
            }
            KIND_WHISPER => {
                let w = self.whisper.as_ref().ok_or_else(gone)?;
                let res = timed(&mut ms, || w.transcribe(&input.clip, "en", Instant::now()))?;
                Answer::Speech(res.text)
            }
            _ => self.search_answer(input, &mut ms)?,
        };
        Ok((answer, ms))
    }

    fn search_answer(&mut self, input: &TestInput, ms: &mut f64) -> Result<Answer, WorkerError> {
        let e = self.embedder.as_mut().ok_or_else(|| WorkerError::Internal("the model is not loaded".into()))?;
        let (mut vectors, mut scores) = (Vec::new(), Vec::new());
        if e.has_vision() {
            for p in &input.images {
                let v = timed(ms, || e.embed_image(p, None))?;
                if let Some(head) = &self.nsfw_head {
                    let s = head.score(&v, e.image_tokens(), HEAD_THRESHOLD)?;
                    scores.push(Score(s.p_yes, s.p_border, s.blocked));
                }
                vectors.push(checks::compact(&v));
            }
        }
        if let Some(text) = input.text.filter(|_| input.all || !e.has_vision()) {
            let v = timed(ms, || e.embed_text(text, TextKind::Document))?;
            vectors.push(checks::compact(&v));
        }
        Ok(Answer::Vectors { vectors, scores })
    }

    pub(super) fn load_for_check(&mut self, kind: &str) -> Result<(), WorkerError> {
        let _working = card_watch::working(if kind == KIND_EMBEDDER { KIND_EMBEDDER } else { "" }, true);
        match kind {
            KIND_OCR => self.ensure_ocr(),
            KIND_NSFW => self.ensure_nsfw(),
            KIND_NER => self.ensure_ner(),
            KIND_WHISPER => self.load_whisper(),
            KIND_EMBEDDER => self.load_embedder_for_check(),
            other => Err(WorkerError::bad_request(format!("unknown model {other}"))),
        }
    }

    fn load_embedder_for_check(&mut self) -> Result<(), WorkerError> {
        let (primary, fallback, key) = self.models()?;
        let m = primary.or(fallback).ok_or_else(|| WorkerError::ModelNotInstalled(KIND_EMBEDDER.to_string()))?;
        let placed = self.placed_embedder(m.is_text_only())?.ok_or_else(|| WorkerError::bad_request("no device"))?;
        let want = placed.want.device.clone();
        let device = match placed.device.clone() {
            Some(d) => d,
            None if want == DeviceId::cpu() => placed.cpu.clone(),
            None => return Err(WorkerError::DeviceFailed(format!("{want} is not here"))),
        };
        let precision = placed.want.precision.clone().or_else(|| {
            let usual = if device.kind == DeviceKind::Cpu { "int8" } else { "fp16" };
            Some(m.installed_precision(usual, |p| self.precision_allowed_on(&device, p)))
        });
        let backend = self.embedder_backend(&device, m.is_text_only(), precision.as_deref())?;
        let copies = self.compiled_dir(&m, &key);
        let mut e = Embedder::with_precision(
            backend,
            device.clone(),
            m,
            self.s.image_tokens,
            Some(copies),
            Some(device),
            precision,
        )?;
        e.load_all(true, true)?;
        self.embedder = Some(e);
        self.ensure_nsfw_head();
        Ok(())
    }

    fn setup_before_load(&mut self, req: &CheckRequest) -> ModelSetup {
        let name = match req.model.as_str() {
            KIND_OCR => Some(ModelCatalog::OCR),
            KIND_NSFW => Some(ModelCatalog::NSFW_FILTER),
            KIND_NER => Some(ModelCatalog::NER),
            _ => None,
        };
        let hash = name.and_then(|n| ModelCatalog::load(&self.s.model_dir, n)).map(|m| m.hash).unwrap_or_default();
        let driver = if req.on.device == DeviceId::npu() {
            self.main_backend().map(|b| b.npu_driver_version().to_string()).ok()
        } else {
            br_contracts::graphics_cards().into_iter().find(|c| c.id == req.on.device).map(|c| c.driver)
        };
        ModelSetup {
            model: req.model.clone(),
            variant: None,
            model_hash: hash.chars().take(16).collect(),
            device: req.on.device.clone(),
            precision: req.on.precision.clone(),
            runtime: req.on.runtime.clone().unwrap_or_default(),
            runtime_version: String::new(),
            driver: driver.unwrap_or_default(),
        }
    }

    fn check(&mut self, req: &CheckRequest, before_load: impl FnOnce(&CheckResult)) -> CheckResult {
        let kind = req.model.as_str();
        self.tests.helper = true;
        self.set_amd_cards(req.on.device.is_amd_card());
        self.placement = Placement { generation: 1, models: [(req.model.clone(), req.on.clone())].into(), ..Placement::default() };
        proof::watch();
        let started = Instant::now();
        let me = std::process::id();
        let memory_before = br_contracts::usage::sample_ram_mb(me);
        let planned = Some(self.setup_before_load(req));
        let failed = |e: WorkerError| CheckResult {
            setup: planned.clone(),
            ..CheckResult::without_run(CheckVerdict::Failed, WorkerErrors::clean(&e.wire_message()))
        };
        before_load(&failed(WorkerError::Internal("the check ended early".into())));
        if let Err(e) = self.load_for_check(kind) {
            return failed(e);
        }
        let mut out = CheckResult::without_run(CheckVerdict::NoReference, String::new());
        out.load_ms = started.elapsed().as_millis() as u64;
        out.setup = self.model_setup(kind);
        let Some(setup) = out.setup.clone() else {
            return failed(WorkerError::Internal("the model is not loaded".into()));
        };
        let luid = br_contracts::graphics_cards().iter().find(|c| c.id == setup.device).map(|c| c.luid);
        let engine_ms = || -> f64 {
            br_contracts::usage::engine_ms_per_adapter(me)
                .iter()
                .filter(|(l, _)| luid.map_or_else(|| br_contracts::usage::is_npu_adapter(*l), |want| *l == want))
                .map(|e| e.1)
                .sum()
        };
        let engine_before = engine_ms();
        let (Some(all), Some(one)) = (TestInput::new(kind, true), TestInput::new(kind, false)) else {
            out.detail = Some("no English voice in Windows for the test".to_string());
            return out;
        };
        let audio_ms = one.clip.len() as u64 / 16;
        let mut totals = RunTotals::default();
        let mut run = |st: &mut Self, input: &TestInput, first: bool| {
            let (answer, ms) = st.answer(kind, input)?;
            totals.add(ms, first, audio_ms);
            Ok::<_, WorkerError>((answer, ms))
        };
        let got = match run(self, &all, true) {
            Ok((a, _)) => spoiled(kind, a),
            Err(e) => return failed(e),
        };
        let (device_before, processor_before) = (engine_ms(), br_contracts::usage::cpu_ms(me));
        let mut timed_ms = 0.0;
        for _ in 0..TIMED_RUNS {
            match run(self, &one, false) {
                Ok((_, ms)) => {
                    timed_ms += ms;
                    out.slowest_ms = out.slowest_ms.max(ms.round() as u64);
                }
                Err(e) => return failed(e),
            }
        }
        out.totals = totals;
        let cores = std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64);
        let percent = |ms: f64| (100.0 * ms / timed_ms.max(1.0)).round().clamp(0.0, 100.0) as u32;
        out.costs = Some(CheckCosts {
            device_percent: percent(engine_ms() - device_before),
            processor_percent: percent((br_contracts::usage::cpu_ms(me) - processor_before) / cores),
            memory_mb: (br_contracts::usage::sample_ram_mb(me) - memory_before).max(0) as u32,
            card_mb: br_contracts::usage::sample_gpu_memory(me).gpu_dedicated_mb.max(0) as u32,
        });
        let used = engine_ms() - engine_before;
        let loaded = proof::on_devices();
        out.ran_on = loaded.iter().map(proof::Loaded::line).collect();
        if setup.device != DeviceId::cpu() {
            out.ran_on.push(format!("{used:.0} ms of work on the device"));
        }
        let elsewhere = setup.device != DeviceId::cpu() && (used <= 0.0 || !loaded.iter().all(proof::Loaded::on_its_device));
        if !setup.device.same_device(&req.on.device) || elsewhere {
            out.verdict = CheckVerdict::WrongDevice;
            out.detail = Some(format!("asked for {}, ran elsewhere", req.on.device));
            return out;
        }
        let Some(want) = known_answer(&setup) else {
            out.detail = Some("no known answer for this version of the model".to_string());
            return out;
        };
        let (verdict, how) = match checks::compare(&want, &got) {
            Ok(how) => (CheckVerdict::Correct, how),
            Err(how) => (CheckVerdict::Wrong, how),
        };
        out.verdict = verdict;
        out.detail = Some(how);
        out
    }

    #[cfg(debug_assertions)]
    fn known_answers(&mut self, only: Option<&str>) -> Result<Vec<Known>, WorkerError> {
        let on = |precision: &str| br_contracts::ModelPlacement {
            device: DeviceId::cpu(),
            precision: Some(precision.to_string()),
            runtime: None,
        };
        let mut out: Vec<Known> = Vec::new();
        let kinds: [(&str, &[&str], &[&str]); 4] = [
            (KIND_OCR, &["medium", "lite"], &["fp32", "fp16", "int8"]),
            (KIND_EMBEDDER, &["70", "140", "280"], &["fp16", "int8"]),
            (KIND_NSFW, &[""], &["fp32", "fp16", "int8"]),
            (KIND_NER, &[""], &["full", "int8"]),
        ];
        self.tests.helper = true;
        let lite = (KIND_EMBEDDER, kinds[1].1, kinds[1].2);
        let all = kinds.into_iter().map(|k| (k, false)).chain([(lite, true)]);
        let all = all.filter(|((kind, ..), _)| only.is_none_or(|o| o == *kind));
        for ((kind, variants, precisions), lite) in all {
            self.s.lite_edition = lite;
            for (variant, precision) in variants.iter().flat_map(|v| precisions.iter().map(move |p| (v, p))) {
                if let Ok(tokens) = variant.parse() {
                    self.s.image_tokens = tokens;
                } else {
                    self.s.ocr_model = (*variant).to_string();
                }
                (self.ocr, self.embedder, self.nsfw, self.ner) = (None, None, None, None);
                self.placement = Placement { generation: 1, models: [(kind.to_string(), on(precision))].into(), ..Placement::default() };
                self.load_for_check(kind)?;
                let input = TestInput::new(kind, true).ok_or_else(|| WorkerError::Internal("no input".into()))?;
                let (answer, _) = self.answer(kind, &input)?;
                let setup = self.model_setup(kind).ok_or_else(|| WorkerError::Internal("no setup".into()))?;
                let row = Known::of(&setup, answer);
                if !out.iter().any(|k| k.is_for(&setup)) {
                    out.push(row);
                }
            }
        }
        Ok(out)
    }
}

impl RealEngine {
    pub fn check_model(&self, req: &CheckRequest, before_load: impl FnOnce(&CheckResult)) -> CheckResult {
        self.state.lock().expect("real engine lock").check(req, before_load)
    }

    #[cfg(debug_assertions)]
    pub fn known_answers(&self, only: Option<&str>) -> Result<Vec<Known>, WorkerError> {
        self.state.lock().expect("real engine lock").known_answers(only)
    }
}
