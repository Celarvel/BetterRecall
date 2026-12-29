// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The small file of model run times per device (`cache\live-hw.json`): kept across restarts, written
//! rarely, started again when it is damaged or from a newer version.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use br_contracts::{CheckCosts, DeviceId, ModelPlacement, ModelRuns, ModelSetup, RunTimes, SelfTest, atomic_file};
use serde::{Deserialize, Serialize};

use crate::util::AgentLog;
use crate::worker::amd_gate::AmdRecord;
use crate::worker::shortage::ShortTime;

const FORMAT: u32 = 1;
const MAX_BYTES: usize = 64 * 1024;
const MAX_ROWS: usize = 120;
const WRITE_EVERY: Duration = Duration::from_secs(60 * 60);
const KEEP_RUNS: u64 = 400;
const HINT_RUNS: u64 = 5;
const MEMORY_RULE: u32 = 1;
const SHORTAGE_STEP: u64 = 30 * 60;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    pub median_ms: u32,
    #[serde(flatten)]
    pub costs: CheckCosts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Figure {
    pub setup: ModelSetup,
    pub runs: u64,
    pub median_ms: u32,
    pub slow_ms: u32,
    times: RunTimes,
    #[serde(default, skip_serializing_if = "RunTimes::is_empty")]
    next_to_game: RunTimes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms_per_audio_second: Option<f64>,
    pub last_good: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<Checked>,
    pub failures: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Block>,
}

impl Figure {
    pub(crate) fn new(setup: ModelSetup) -> Self {
        Self {
            setup,
            runs: 0,
            median_ms: 0,
            slow_ms: 0,
            times: RunTimes::default(),
            next_to_game: RunTimes::default(),
            ms_per_audio_second: None,
            last_good: 0,
            tested: None,
            peak_mb: None,
            checked: None,
            failures: 0,
            blocked: None,
        }
    }

    pub fn is_blocked(&self, now: i64) -> bool {
        self.blocked.as_ref().is_some_and(|b| b.until.is_none_or(|until| now < until))
    }

    pub fn was_checked(&self, now: i64) -> bool {
        self.checked.is_some() || self.is_blocked(now)
    }

    pub fn real_runs(&self) -> u64 {
        self.times.count() + self.next_to_game.count()
    }

    pub fn is_of_version(&self, in_use: &BTreeMap<String, ModelSetup>) -> bool {
        let r = &self.setup;
        let Some(now) = in_use.get(&r.model) else {
            return false;
        };
        r.model_hash == now.model_hash
            && (r.variant.is_none() || r.variant == now.variant)
            && in_use.values().all(|s| {
                let other_runtime = s.runtime == r.runtime
                    && !r.runtime_version.is_empty()
                    && s.runtime_version != r.runtime_version;
                let other_driver = s.device.same_device(&r.device) && !r.driver.is_empty() && s.driver != r.driver;
                !other_runtime && !other_driver
            })
    }

    pub fn game_factor(&self) -> Option<f64> {
        let (usual, game) = (self.times.median()?, self.next_to_game.median()?);
        let n = self.next_to_game.count() as f64;
        Some(1.0 + (game / usual - 1.0) * n / (n + 20.0))
    }

    fn add(&mut self, r: &ModelRuns, game: bool, now: i64) {
        let times = if game { &mut self.next_to_game } else { &mut self.times };
        times.merge(&r.totals.times);
        if times.count() > KEEP_RUNS {
            times.shrink(2);
        }
        self.runs += r.totals.count;
        self.failures += r.totals.failed;
        if r.totals.count + r.totals.first > 0 {
            self.last_good = now;
        }
        if r.totals.audio_ms > 0 {
            let new = r.totals.total_us as f64 / r.totals.audio_ms as f64;
            let old = self.ms_per_audio_second.unwrap_or(new);
            self.ms_per_audio_second = Some(old + (new - old) * 0.2);
        }
        self.settle();
    }

    fn settle(&mut self) {
        let shown = if self.times.is_empty() { &self.next_to_game } else { &self.times };
        self.median_ms = shown.median().unwrap_or(0.0).round() as u32;
        self.slow_ms = shown.slow().unwrap_or(0.0).round() as u32;
    }

    fn into_hint(mut self, setup: ModelSetup) -> Self {
        let n = self.times.count();
        if n > HINT_RUNS {
            self.times.shrink(n.div_ceil(HINT_RUNS) as u32);
        }
        Self {
            setup,
            next_to_game: RunTimes::default(),
            tested: None,
            checked: None,
            failures: 0,
            blocked: None,
            ..self
        }
    }

    fn worth_writing(&self, old: &Self) -> bool {
        let moved = |a: f64, b: f64| (a - b).abs() > b.abs() * 0.1;
        moved(f64::from(self.median_ms), f64::from(old.median_ms))
            || moved(f64::from(self.slow_ms), f64::from(old.slow_ms))
            || moved(self.game_factor().unwrap_or(1.0), old.game_factor().unwrap_or(1.0))
            || moved(self.ms_per_audio_second.unwrap_or(0.0), old.ms_per_audio_second.unwrap_or(0.0))
            || (self.failures > 0) != (old.failures > 0)
            || self.tested != old.tested
            || self.peak_mb != old.peak_mb
            || self.checked != old.checked
            || self.blocked != old.blocked
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Doubtful {
    pub model: String,
    pub device: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    pub until: i64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    format: u32,
    #[serde(default)]
    memory_rule: u32,
    rows: Vec<Figure>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    doubtful: Vec<Doubtful>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    amd: Option<AmdRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    places: BTreeMap<String, ModelPlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moved: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shortage: Option<ShortTime>,
}

#[derive(Debug)]
pub struct RunFigures {
    path: PathBuf,
    rows: Vec<Figure>,
    doubtful: Vec<Doubtful>,
    amd: Option<AmdRecord>,
    amd_copy: Option<PathBuf>,
    places: BTreeMap<String, ModelPlacement>,
    moved: Vec<String>,
    shortage: ShortTime,
    shortage_written: u64,
    written: Vec<Figure>,
    written_at: Instant,
}

impl RunFigures {
    pub fn load(path: PathBuf, now: Instant) -> Self {
        let mut saved = match std::fs::metadata(&path) {
            Err(_) => Default::default(),
            Ok(m) => Self::read(&path, m.len()).unwrap_or_else(|why| {
                AgentLog::warn(&format!("run times of the models: {why}; started again"));
                Default::default()
            }),
        };
        if saved.memory_rule < MEMORY_RULE {
            for r in &mut saved.rows {
                (r.checked, r.tested) = (None, None);
            }
        }
        Self {
            path,
            doubtful: saved.doubtful,
            amd: saved.amd,
            amd_copy: None,
            places: saved.places,
            moved: saved.moved,
            shortage: saved.shortage.unwrap_or_default(),
            shortage_written: saved.shortage.unwrap_or_default().seconds,
            written: saved.rows.clone(),
            rows: saved.rows,
            written_at: now,
        }
    }

    pub fn with_amd_copy(mut self, copy: PathBuf) -> Self {
        if self.amd.is_none() {
            let bytes = std::fs::read(&copy).ok().filter(|b| b.len() <= MAX_BYTES);
            self.amd = bytes.and_then(|b| serde_json::from_slice(&b).ok());
        }
        self.amd_copy = Some(copy);
        self
    }

    pub fn amd(&self) -> AmdRecord {
        self.amd.clone().unwrap_or_default()
    }

    pub fn set_amd(&mut self, record: &AmdRecord, now: Instant) {
        if self.amd.as_ref() == Some(record) {
            return;
        }
        self.amd = Some(record.clone());
        self.write(true, now);
        if let (Some(copy), Ok(bytes)) = (&self.amd_copy, serde_json::to_vec(record))
            && let Err(e) = atomic_file::write(copy, &bytes)
        {
            AgentLog::warn_err("record of the AMD faults not written", &e.to_string());
        }
    }

    pub fn places(&self) -> &BTreeMap<String, ModelPlacement> {
        &self.places
    }

    pub fn set_places(&mut self, places: BTreeMap<String, ModelPlacement>, now: Instant) {
        if self.places != places {
            self.places = places;
            self.write(false, now);
        }
    }

    pub fn has_moved(&self, model: &str) -> bool {
        self.moved.iter().any(|m| m == model)
    }

    pub fn note_moved(&mut self, model: &str, now: Instant) {
        if !self.has_moved(model) {
            self.moved.push(model.to_string());
            self.write(true, now);
        }
    }

    pub fn forget_moved(&mut self, now: Instant) {
        if !self.moved.is_empty() {
            self.moved.clear();
            self.write(true, now);
        }
    }

    pub fn forget_figures(&mut self, now: Instant) {
        self.rows.clear();
        self.moved.clear();
        self.shortage = ShortTime::default();
        self.write(true, now);
    }

    pub fn shortage(&self) -> ShortTime {
        self.shortage
    }

    pub fn set_shortage(&mut self, s: ShortTime, now: Instant) {
        let important = (self.shortage.told_at, self.shortage.closed_at, self.shortage.what)
            != (s.told_at, s.closed_at, s.what);
        let much = s.seconds.abs_diff(self.shortage_written) >= SHORTAGE_STEP;
        self.shortage = s;
        if important || much {
            self.shortage_written = s.seconds;
            self.write(false, now);
        }
    }

    pub fn start_amd_cards_again(&mut self, now: Instant) {
        for r in self.rows.iter_mut().filter(|r| r.setup.device.is_amd_card()) {
            (r.blocked, r.tested, r.checked) = (None, None, None);
        }
        self.write(true, now);
    }

    fn read(path: &std::path::Path, len: u64) -> Result<Saved, &'static str> {
        if len > MAX_BYTES as u64 {
            return Err("the file is too large");
        }
        let bytes = std::fs::read(path).map_err(|_| "the file cannot be read")?;
        let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "the file is damaged")?;
        if v["format"] != FORMAT {
            return Err("the file has another format");
        }
        serde_json::from_value(v).map_err(|_| "the file is damaged")
    }

    pub fn rows(&self) -> &[Figure] {
        &self.rows
    }

    pub fn driver_is(&mut self, device: &DeviceId, driver: &str) {
        if !driver.is_empty() {
            self.rows
                .retain(|r| r.setup.driver == driver || !r.setup.device.same_device(device));
        }
    }

    pub fn add(&mut self, r: &ModelRuns, game: bool, now: i64) {
        let i = self.row_of(&r.setup);
        self.rows[i].add(r, game, now);
    }

    pub fn block(&mut self, setup: &ModelSetup, block: Option<Block>, now: Instant) {
        let i = self.row_of(setup);
        self.rows[i].blocked = block;
        self.write(true, now);
    }

    pub fn passed(&mut self, setup: &ModelSetup, at: i64, peak_mb: Option<u32>) {
        let i = self.row_of(setup);
        self.rows[i].tested = Some(at);
        self.rows[i].blocked = None;
        self.rows[i].peak_mb = peak_mb.or(self.rows[i].peak_mb);
    }

    pub fn checked(&mut self, setup: &ModelSetup, at: i64, peak_mb: u32, checked: Checked) {
        self.passed(setup, at, Some(peak_mb));
        let i = self.row_of(setup);
        self.rows[i].checked = Some(checked);
        self.rows[i].last_good = at;
    }

    pub fn failed_in_use(&mut self, t: &SelfTest, block: Block, now: Instant) {
        let i = self.row_of(&t.setup);
        let row = &self.rows[i];
        let ran_since = row.tested.filter(|&tested| row.last_good > tested);
        self.doubtful.push(Doubtful {
            model: t.setup.model.clone(),
            device: t.setup.device.clone(),
            since: ran_since.or(t.last_good.max(row.tested)),
            until: t.at,
        });
        self.block(&t.setup, Some(block), now);
    }

    pub fn doubtful(&self) -> &[Doubtful] {
        &self.doubtful
    }

    pub fn forget_doubtful(&mut self, d: &Doubtful, now: Instant) {
        self.doubtful.retain(|x| x != d);
        self.write(true, now);
    }

    fn row_of(&mut self, setup: &ModelSetup) -> usize {
        if let Some(i) = self.rows.iter().position(|r| r.setup == *setup) {
            return i;
        }
        self.driver_is(&setup.device, &setup.driver);
        self.rows
            .retain(|r| r.setup.model != setup.model || r.setup.model_hash == setup.model_hash);
        let other_runtime = self.rows.iter().position(|r| {
            let same_but_runtime = ModelSetup {
                runtime_version: setup.runtime_version.clone(),
                ..r.setup.clone()
            };
            same_but_runtime == *setup
        });
        let row = match other_runtime {
            Some(i) => self.rows.remove(i).into_hint(setup.clone()),
            None => Figure::new(setup.clone()),
        };
        if self.rows.len() >= MAX_ROWS {
            self.drop_oldest();
        }
        self.rows.push(row);
        self.rows.len() - 1
    }

    fn drop_oldest(&mut self) {
        let oldest = self
            .rows
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| (r.blocked.is_some(), r.last_good))
            .map(|(i, _)| i);
        if let Some(i) = oldest {
            self.rows.remove(i);
        }
    }

    pub fn write_if_due(&mut self, now: Instant, ending: bool) {
        let due = ending || now.saturating_duration_since(self.written_at) >= WRITE_EVERY;
        let changed = || {
            self.rows.len() != self.written.len()
                || self.rows.iter().any(|r| {
                    let old = self.written.iter().find(|w| w.setup == r.setup);
                    old.is_none_or(|old| r.worth_writing(old))
                })
        };
        if due && changed() {
            self.write(false, now);
        }
    }

    fn write(&mut self, flush: bool, now: Instant) {
        let bytes = loop {
            let saved = Saved {
                format: FORMAT,
                memory_rule: MEMORY_RULE,
                amd: self.amd.clone(),
                places: self.places.clone(),
                moved: self.moved.clone(),
                shortage: Some(self.shortage).filter(|s| *s != ShortTime::default()),
                rows: self.rows.clone(),
                doubtful: self.doubtful.clone(),
            };
            let Ok(bytes) = serde_json::to_vec(&saved) else {
                return;
            };
            if bytes.len() <= MAX_BYTES || self.rows.is_empty() {
                break bytes;
            }
            self.drop_oldest();
        };
        self.written_at = now;
        let res = if flush {
            atomic_file::write(&self.path, &bytes)
        } else {
            atomic_file::write_unsynced(&self.path, &bytes)
        };
        match res {
            Ok(()) => {
                self.written.clone_from(&self.rows);
                AgentLog::debug(&format!(
                    "run times of the models: {} rows, {} bytes written",
                    self.rows.len(),
                    bytes.len()
                ));
            }
            Err(e) => AgentLog::warn_err("run times of the models not written", &e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use br_contracts::RunTotals;

    fn setup(model: &str, device: DeviceId, driver: &str, runtime_version: &str) -> ModelSetup {
        ModelSetup {
            model: model.to_string(),
            variant: None,
            model_hash: "aa".to_string(),
            device,
            precision: Some("fp16".to_string()),
            runtime: "OpenVINO".to_string(),
            runtime_version: runtime_version.to_string(),
            driver: driver.to_string(),
        }
    }

    fn runs(setup: &ModelSetup, ms: f64, n: usize) -> ModelRuns {
        let mut totals = RunTotals::default();
        for _ in 0..n {
            totals.add(ms, false, 0);
        }
        ModelRuns {
            setup: setup.clone(),
            totals,
        }
    }

    fn file(name: &str) -> PathBuf {
        let dir = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("br-figures-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn old_memory_figures_are_checked_again() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step G): files of step F and older counted private memory only, so a model looked smaller than it is; without the new mark the checks are done again and the run times stay");
        let path = file("memory-rule");
        let now = Instant::now();
        let ocr = setup("ocr", DeviceId::npu(), "1", "1");
        let mut f = RunFigures::load(path.clone(), now);
        f.add(&runs(&ocr, 800.0, 20), false, 7);
        f.checked(&ocr, 8, 900, Checked { median_ms: 800, costs: CheckCosts::default() });
        f.write_if_due(now, true);
        assert!(RunFigures::load(path.clone(), now).rows()[0].checked.is_some());
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("memoryRule");
        std::fs::write(&path, v.to_string()).unwrap();
        let old = RunFigures::load(path.clone(), now);
        assert!(old.rows()[0].checked.is_none() && old.rows()[0].tested.is_none() && old.rows()[0].median_ms > 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn it_writes_rarely_and_reads_back_what_it_wrote() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): the file of run times is written at most once an hour and only after a change of 10 %, else every look would wear the disk; at the end it is written without waiting");
        let path = file("rare");
        let start = Instant::now();
        let hour = Duration::from_secs(3600);
        let ocr = setup("ocr", DeviceId::npu(), "1", "1");
        let mut f = RunFigures::load(path.clone(), start);
        f.add(&runs(&ocr, 800.0, 20), false, 7);
        f.write_if_due(start + hour / 2, false);
        assert!(!path.exists(), "too early");
        f.write_if_due(start + hour, false);
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
        f.add(&runs(&ocr, 800.0, 20), false, 8);
        f.write_if_due(start + hour * 3, true);
        assert!(!path.exists(), "nothing changed");
        f.add(&runs(&ocr, 3000.0, 80), false, 9);
        f.write_if_due(start + hour + hour / 2, true);
        let back = RunFigures::load(path.clone(), start);
        assert_eq!(f.rows(), back.rows());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_damaged_or_newer_file_is_started_again() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): a damaged, newer or too large file of run times is ignored and must never stop the agent");
        let path = file("bad");
        let huge = " ".repeat(MAX_BYTES + 1);
        for bad in ["{\"format\":1,\"rows\":[{\"runs\":", "{\"format\":2,\"rows\":[]}", "[]", &huge] {
            std::fs::write(&path, bad).unwrap();
            let len = std::fs::metadata(&path).unwrap().len();
            assert!(RunFigures::read(&path, len).is_err());
            assert!(RunFigures::load(path.clone(), Instant::now()).rows().is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_new_driver_drops_the_card_and_a_new_runtime_keeps_a_hint() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): times and blocks of an old driver say nothing about the new one, so all rows of that card go; after a new runtime the times stay as a weak hint without the old block");
        let now = Instant::now();
        let card = DeviceId::card(false, r"PCI\VEN_10DE&DEV_1\A");
        let (ocr, ner) = (setup("ocr", card.clone(), "1", "1"), setup("ner", card, "1", "1"));
        let on_npu = setup("ocr", DeviceId::npu(), "9", "1");
        let path = file("driver");
        let mut f = RunFigures::load(path.clone(), now);
        for s in [&ocr, &ner, &on_npu] {
            f.add(&runs(s, 800.0, 100), false, 1);
        }
        let block = Block { reason: "failed".to_string(), until: None };
        f.block(&on_npu, Some(block.clone()), now);
        let saved = RunFigures::load(path.clone(), now);
        assert!(saved.rows().iter().any(|r| r.blocked == Some(block.clone())), "a block is on disk at once");

        let new_runtime = ModelSetup { runtime_version: "2".to_string(), ..on_npu };
        f.add(&runs(&new_runtime, 400.0, 20), false, 2);
        let row = f.rows().iter().find(|r| r.setup == new_runtime).unwrap();
        assert!(row.blocked.is_none());
        assert!(row.median_ms < 500, "20 new runs outweigh the hint: {}", row.median_ms);
        assert_eq!(f.rows().len(), 3);

        f.add(&runs(&ModelSetup { driver: "2".to_string(), ..ocr }, 700.0, 1), false, 3);
        let left: Vec<&str> = f.rows().iter().map(|r| r.setup.driver.as_str()).collect();
        assert_eq!(left, ["9", "2"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_file_stays_below_its_limit() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step C): the file of run times has a limit of 64 KB and 120 rows; the oldest rows go first, a block stays");
        let path = file("limit");
        let now = Instant::now();
        let mut f = RunFigures::load(path.clone(), now);
        let long = "X".repeat(400);
        for i in 0..150 {
            let s = setup("ocr", DeviceId::card(false, &format!("{long}{i}")), "1", "1");
            f.add(&runs(&s, 800.0, 3), false, i);
            if i == 0 {
                f.block(&s, Some(Block { reason: "failed".to_string(), until: Some(9) }), now);
            }
        }
        assert_eq!(f.rows().len(), MAX_ROWS);
        f.write_if_due(now, true);
        assert!(std::fs::metadata(&path).unwrap().len() <= MAX_BYTES as u64);
        assert!(f.rows()[0].blocked.is_some());
        assert_eq!(f.rows().last().unwrap().last_good, 149);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_wrong_answer_in_use_keeps_the_time_since_the_last_good_test() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): a wrong answer in use blocks the device without an end and writes at once which time is in doubt, else the screens read by a broken device are never done again");
        let path = file("doubt");
        let now = Instant::now();
        let mut f = RunFigures::load(path.clone(), now);
        let npu = setup("ocr", DeviceId::npu(), "1", "2026.4");
        f.passed(&npu, 1_000, Some(500));
        let test = SelfTest { setup: npu.clone(), at: 9_000, last_good: None, wrong: Some("x".into()) };
        f.failed_in_use(&test, Block { reason: "wrong".into(), until: None }, now);

        let f = RunFigures::load(path.clone(), now);
        assert_eq!(f.doubtful().len(), 1);
        assert_eq!((f.doubtful()[0].since, f.doubtful()[0].until), (Some(1_000), 9_000));
        assert!(f.rows()[0].is_blocked(i64::MAX));
        assert_eq!(f.rows()[0].peak_mb, Some(500));
        let _ = std::fs::remove_file(&path);
    }
}
