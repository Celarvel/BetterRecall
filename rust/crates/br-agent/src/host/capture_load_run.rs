// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 30-minute capture & indexing load harness (`--selftest-capture-load [minutes]`, 0.4.6 P8).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{InstallLayout, Settings, full_path, to_pretty_json_string};
use br_core::{CancelToken, EncryptedStore, win32 as core_win32};
use chrono::Utc;
use serde::Serialize;

use crate::capture::{
    CapturePolicy, CaptureService, GpuDeviceCache, GpuDevices, ImageCodec, ImageCodecDecoder,
    KeyframePipeline, KeyframeReader, KeyframeRequest, KeyframeStore, OutputCapture,
    WorkerKeyframeReader,
};
use crate::native::{Rect, foreground_window, tick_count64};
use crate::privacy::RedactionMasks;
use crate::replay::ReplaySampler;
use crate::scheduling::{
    EmbeddingScheduler, EmbeddingStore, GovernanceInputs, UserNotificationState,
};
use crate::util::AgentLog;
use crate::worker::{ProcessWorkerLauncher, WorkerClient, WorkerError, WorkerLane, WorkerSupervisor};

#[derive(Debug, Clone, PartialEq)]
pub struct LoadRunArgs {
    pub minutes: f64,
    pub ocr_home: Option<PathBuf>,
    pub worker_exe: Option<PathBuf>,
    pub store_dir: Option<PathBuf>,
    pub backlog: usize,
    pub npu: bool,
    pub json_out: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneLatency {
    pub count: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadRunReport {
    pub minutes: f64,
    pub backlog_seeded: usize,
    pub npu_forced: bool,
    pub ocr_installed: bool,
    pub keyframes_requested: i64,
    pub keyframes_stored: i64,
    pub unchecked: i64,
    pub ocr_timeouts: i64,
    pub nsfw: i64,
    pub worker_busy: i64,
    pub superseded: i64,
    pub held_total: i64,
    pub hold_recovered: i64,
    pub hold_dropped_full: i64,
    pub hold_dropped_age: i64,
    pub ocr_keyframe_lane: LaneLatency,
    pub ocr_sample_lane: LaneLatency,
    pub fg_max_gap_ms: i64,
    pub sample_interval_ms: i64,
    pub waiting_new_end: i64,
    pub pending_new_after_drain: i64,
    pub jobs_processed: usize,
    pub jobs_per_min: f64,
    pub screens_without_text: i64,
}

pub fn parse_load_run_args(args: &[String]) -> Result<LoadRunArgs, String> {
    let mut minutes = 30.0f64;
    let mut i = 1usize;
    if let Some(first) = args.get(1)
        && !first.starts_with("--")
    {
        minutes = first
            .parse::<f64>()
            .map_err(|_| format!("Invalid minutes value: {first}"))?;
        if !minutes.is_finite() || minutes <= 0.0 {
            return Err("minutes must be > 0".to_string());
        }
        i = 2;
    }
    let mut out = LoadRunArgs {
        minutes,
        ocr_home: None,
        worker_exe: None,
        store_dir: None,
        backlog: 20_000,
        npu: false,
        json_out: None,
    };
    while i < args.len() {
        match args[i].as_str() {
            "--ocr-home" if i + 1 < args.len() => {
                i += 1;
                let p = PathBuf::from(&args[i]);
                out.ocr_home = Some(full_path(&p).unwrap_or(p));
            }
            "--worker" if i + 1 < args.len() => {
                i += 1;
                let p = PathBuf::from(&args[i]);
                out.worker_exe = Some(full_path(&p).unwrap_or(p));
            }
            "--store" if i + 1 < args.len() => {
                i += 1;
                let p = PathBuf::from(&args[i]);
                out.store_dir = Some(full_path(&p).unwrap_or(p));
            }
            "--backlog" if i + 1 < args.len() => {
                i += 1;
                out.backlog = args[i]
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid --backlog value: {}", args[i]))?;
            }
            "--npu" => out.npu = true,
            "--json" if i + 1 < args.len() => {
                i += 1;
                let p = PathBuf::from(&args[i]);
                out.json_out = Some(full_path(&p).unwrap_or(p));
            }
            other => return Err(format!("Unknown or incomplete argument: {other}")),
        }
        i += 1;
    }
    Ok(out)
}

pub fn load_run_verdict(r: &LoadRunReport) -> Result<(), String> {
    let mut errs = Vec::new();
    if r.unchecked != 0 {
        errs.push(format!("unchecked={} (expected 0)", r.unchecked));
    }
    if r.hold_dropped_age + r.hold_dropped_full != 0 {
        errs.push(format!(
            "hold_dropped_age={} + hold_dropped_full={} (expected 0)",
            r.hold_dropped_age, r.hold_dropped_full
        ));
    }
    if r.fg_max_gap_ms > 10_000 {
        errs.push(format!(
            "fg_max_gap_ms={} > 10000 ms",
            r.fg_max_gap_ms
        ));
    }
    if r.pending_new_after_drain != 0 {
        errs.push(format!(
            "pending_new_after_drain={} (expected 0 within 10 min)",
            r.pending_new_after_drain
        ));
    }
    if r.ocr_installed && r.screens_without_text != 0 {
        errs.push(format!(
            "screens_without_text={} (expected 0 while OCR installed)",
            r.screens_without_text
        ));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

fn percentile(samples: &[f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn lane_latency(samples: &[f64]) -> LaneLatency {
    LaneLatency {
        count: samples.len(),
        p50_ms: percentile(samples, 0.50),
        p95_ms: percentile(samples, 0.95),
    }
}

struct MeasuredReader {
    inner: Arc<dyn KeyframeReader>,
    kf_ms: Mutex<Vec<f64>>,
    sample_ms: Mutex<Vec<f64>>,
}

impl MeasuredReader {
    fn new(inner: Arc<dyn KeyframeReader>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            kf_ms: Mutex::new(Vec::new()),
            sample_ms: Mutex::new(Vec::new()),
        })
    }

    fn snapshot(&self) -> (LaneLatency, LaneLatency) {
        let kf = self.kf_ms.lock().unwrap_or_else(|e| e.into_inner());
        let sp = self.sample_ms.lock().unwrap_or_else(|e| e.into_inner());
        (lane_latency(&kf), lane_latency(&sp))
    }
}

impl KeyframeReader for MeasuredReader {
    fn read(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        ct: &CancelToken,
    ) -> Result<br_contracts::OcrResult, WorkerError> {
        self.inner.read(bgra, width, height, stride, entities, ct)
    }

    fn read_in(
        &self,
        bgra: &[u8],
        width: i32,
        height: i32,
        stride: i32,
        entities: bool,
        lane: WorkerLane,
        ct: &CancelToken,
    ) -> Result<br_contracts::OcrResult, WorkerError> {
        let sw = Instant::now();
        let res = self
            .inner
            .read_in(bgra, width, height, stride, entities, lane, ct);
        let ms = sw.elapsed().as_secs_f64() * 1000.0;
        let bucket = match lane {
            WorkerLane::Sample => &self.sample_ms,
            _ => &self.kf_ms,
        };
        bucket.lock().unwrap_or_else(|e| e.into_inner()).push(ms);
        res
    }

    fn keyframe_waiting(&self) -> bool {
        self.inner.keyframe_waiting()
    }

    fn is_ready(&self) -> bool {
        self.inner.is_ready()
    }

    fn ready(&self, ct: &CancelToken) -> Result<i32, WorkerError> {
        self.inner.ready(ct)
    }

    fn ocr_model(&self) -> Option<String> {
        self.inner.ocr_model()
    }

    fn worker_free(&self) -> bool {
        self.inner.worker_free()
    }

    fn waiting_lanes_summary(&self) -> Option<String> {
        self.inner.waiting_lanes_summary()
    }
}

pub struct CaptureLoadRun;

impl CaptureLoadRun {
    pub fn run(args: &[String]) -> i32 {
        AgentLog::set_also_console(true);
        let parsed = match parse_load_run_args(args) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        };
        let store_dir = parsed
            .store_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-capture-load-store"));
        if let Err(e) = fs::create_dir_all(&store_dir) {
            eprintln!("create store dir {} failed: {e}", store_dir.display());
            return 1;
        }
        let mut key = vec![0u8; 32];
        core_win32::fill_random(&mut key);
        let store = match EncryptedStore::open(&store_dir, move || key.clone(), None) {
            Ok(st) => Arc::new(st),
            Err(e) => {
                eprintln!("store open failed: {e}");
                return 1;
            }
        };

        let mut s = Settings::default();
        if parsed.npu {
            s.ocr.device = "npu".to_string();
            s.inference.device = "npu".to_string();
            s.privacy.nsfw_device = "npu".to_string();
        }
        let tiny_px = vec![255u8; 16 * 16 * 4];
        // SAFETY: tiny_px holds 16 * 16 * 4 initialized BGRA bytes matching the dimensions and stride passed, and encode_bgra does not retain the pointer.
        let tiny_webp = unsafe {
            ImageCodec::encode_bgra(tiny_px.as_ptr(), 16, 16, 16 * 4, "webp", 80)
        }
        .unwrap_or_default();
        let seeded = match store.seed_backlog_for_selftest(
            parsed.backlog,
            &store_dir,
            &tiny_webp,
            "image/webp",
        ) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("seed backlog failed: {e}");
                return 1;
            }
        };

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let w_exe = parsed
            .worker_exe
            .clone()
            .unwrap_or_else(|| InstallLayout::full(&exe_dir, InstallLayout::WORKER_EXE));
        let home = parsed.ocr_home.clone().unwrap_or_else(|| store_dir.clone());
        let s_worker = s.clone();
        let eco_qos = s.governance.eco_qos;
        let launcher = Arc::new(ProcessWorkerLauncher::new(
            w_exe,
            move || eco_qos,
            Some(Arc::new(move || {
                br_contracts::to_json_string(&s_worker).unwrap_or_default()
            })),
        ));
        let supervisor = WorkerSupervisor::new(launcher, home, || 24 * 3600);
        let worker = Arc::new(WorkerClient::new(supervisor.clone()));
        let measured_reader =
            MeasuredReader::new(Arc::new(WorkerKeyframeReader::new(worker.clone())));

        let st_for_sched = store.clone();
        let s_for_sched = s.clone();
        let dim_for_sched = s.index.dim;
        let scheduler = EmbeddingScheduler::with_decoder(
            Arc::new(move || Some(st_for_sched.clone() as Arc<dyn EmbeddingStore>)),
            Arc::new(move || s_for_sched.clone()),
            worker,
            Arc::new(move || GovernanceInputs {
                cpu_percent: 1.0,
                igpu_percent: Some(0.0),
                on_battery: false,
                notification: UserNotificationState::AcceptsNotifications,
                user_idle_ms: 0,
            }),
            Arc::new(|| false),
            Some(Arc::new(move || dim_for_sched)),
            Arc::new(ImageCodecDecoder),
        );
        scheduler.start();

        let fg_mon = Arc::new(AtomicI32::new(0));
        let fg_last_ms = Arc::new(AtomicI64::new(tick_count64()));
        let fg_max_gap_ms = Arc::new(AtomicI64::new(0));

        let st_for_kf = store.clone();
        let s_for_kf = s.clone();
        let fg_mon_cb = fg_mon.clone();
        let fg_last_cb = fg_last_ms.clone();
        let fg_max_cb = fg_max_gap_ms.clone();
        let sched_cb = Arc::downgrade(&scheduler);
        let pipeline = KeyframePipeline::new(
            Arc::new(move || Some(st_for_kf.clone() as Arc<dyn KeyframeStore>)),
            Arc::new(move || s_for_kf.clone()),
            Arc::new(move |meta| {
                let now = tick_count64();
                if meta.monitor == fg_mon_cb.load(Ordering::Acquire) {
                    let prev = fg_last_cb.swap(now, Ordering::AcqRel);
                    let gap = (now - prev).max(0);
                    let _ = fg_max_cb.fetch_max(gap, Ordering::AcqRel);
                }
                if let Some(sc) = sched_cb.upgrade() {
                    sc.signal_fresh();
                }
            }),
            Some(measured_reader.clone()),
            Some(Arc::new(RedactionMasks::new())),
            None,
        );
        let ocr_ms_est = Arc::new(AtomicU64::new(0));
        let ocr_est_cb = ocr_ms_est.clone();
        pipeline.set_ocr_time(Some(Arc::new(move |ms| {
            let prev = f64::from_bits(ocr_est_cb.load(Ordering::Acquire));
            let next = CaptureService::ocr_ewma_ms(prev, ms);
            ocr_est_cb.store(next.to_bits(), Ordering::Release);
        })));
        let sampler = Arc::new(ReplaySampler::new());
        pipeline.set_sampler(Some(sampler));

        let outputs = GpuDevices::outputs();
        let monitor_ids: Vec<i32> = outputs.iter().map(|o| o.index).collect();
        pipeline.track_monitors(&monitor_ids);

        let devices = Arc::new(GpuDeviceCache::new());
        let pipe_cb = pipeline.clone();
        let captures: Vec<Arc<OutputCapture>> = outputs
            .into_iter()
            .map(|o| {
                let p = pipe_cb.clone();
                Arc::new(OutputCapture::new(o, devices.clone(), Arc::new(move |g| p.post(g))))
            })
            .collect();
        for c in &captures {
            c.start();
        }

        let run_start_utc = Utc::now();
        let clock = Instant::now();
        let end_ms = (parsed.minutes * 60_000.0) as i64;
        let mut next_kf = 0i64;
        let mut next_sample = 0i64;
        let mut next_report = 60_000i64;
        let mut requested = 0i64;
        let mut sample_interval =
            CaptureService::sample_interval_ms(s.replay.sample_seconds, 0.0, captures.len());
        let mut mon_bounds: HashMap<i32, Rect> = HashMap::new();
        for c in &captures {
            let i = c.info();
            mon_bounds.insert(
                i.index,
                Rect::new(i.left, i.top, i.left + i.width, i.top + i.height),
            );
        }

        while (clock.elapsed().as_millis() as i64) < end_ms {
            let now = clock.elapsed().as_millis() as i64;
            let fg_hwnd = foreground_window();
            let fg_idx = captures
                .iter()
                .find(|c| {
                    crate::guardrails::WindowInspector::try_get_bounds(fg_hwnd).is_some_and(|r| {
                        let i = c.info();
                        r.left < i.left + i.width
                            && i.left < r.right
                            && r.top < i.top + i.height
                            && i.top < r.bottom
                    })
                })
                .map_or(0, |c| c.info().index);
            fg_mon.store(fg_idx, Ordering::Release);

            let est = f64::from_bits(ocr_ms_est.load(Ordering::Acquire));
            sample_interval =
                CaptureService::sample_interval_ms(s.replay.sample_seconds, est, captures.len());
            let do_kf = now >= next_kf;
            let do_sample = now >= next_sample;
            if do_kf {
                next_kf = now + i64::from(s.capture.interval_ms);
            }
            if do_sample {
                next_sample = now + sample_interval;
            }
            if do_kf || do_sample {
                let ts = Utc::now();
                for c in &captures {
                    let i = c.info();
                    if do_kf {
                        requested += 1;
                    }
                    c.set_pending_keyframe(Some(KeyframeRequest {
                        ts,
                        app: "selftest".to_string(),
                        exe_path: String::new(),
                        title: String::new(),
                        context: format!("{fg_hwnd}"),
                        force: false,
                        max_width: s.capture.max_width.clamp(640, 3840),
                        dirty_min_percent: s
                            .capture
                            .dirty_min_percent
                            .clamp(0.0, 100.0)
                            .min(CapturePolicy::TRIGGER_MIN_SCORE),
                        site: String::new(),
                        keyframe: do_kf,
                        replay_sample: do_sample,
                        trigger: false,
                        secrets: None,
                        bounds: mon_bounds.get(&i.index).copied().unwrap_or_default(),
                        mask_only: false,
                        bench: false,
                        foreground: i.index == fg_idx,
                    }));
                }
            }

            if now >= next_report {
                next_report += 60_000;
                let drops = pipeline.drop_counts();
                let waiting_new = store.pending_new_count().unwrap_or(-1);
                let elapsed_min = (clock.elapsed().as_secs_f64() / 60.0).max(1e-6);
                let jpm = scheduler.processed() as f64 / elapsed_min;
                let (kf_l, sp_l) = measured_reader.snapshot();
                println!(
                    "[{:.1}m] req={} kept={} unch={} to={} nsfw={} busy={} sup={} held={}/{} dropF={} dropA={} ocrKf(p50={:.0}/p95={:.0}) ocrSp(p50={:.0}/p95={:.0}) fgGap={}ms samp={}ms waitNew={} jpm={:.1}",
                    clock.elapsed().as_secs_f64() / 60.0,
                    requested,
                    pipeline.kept(),
                    drops.unchecked,
                    drops.ocr_timeouts,
                    scheduler.dropped(),
                    drops.worker_busy,
                    drops.superseded,
                    drops.held_total,
                    drops.hold_recovered,
                    pipeline.hold_dropped_full(),
                    pipeline.hold_dropped_age(),
                    kf_l.p50_ms,
                    kf_l.p95_ms,
                    sp_l.p50_ms,
                    sp_l.p95_ms,
                    fg_max_gap_ms.load(Ordering::Acquire),
                    sample_interval,
                    waiting_new,
                    jpm
                );
            }
            thread::sleep(Duration::from_millis(200));
        }

        for c in &captures {
            c.stop();
        }
        pipeline.stop();

        let waiting_new_end = store.pending_new_count().unwrap_or(-1);
        let drain_deadline = Instant::now() + Duration::from_secs(600);
        let mut pending_new_after_drain = waiting_new_end;
        while pending_new_after_drain > 0 && Instant::now() < drain_deadline {
            thread::sleep(Duration::from_secs(1));
            pending_new_after_drain = store.pending_new_count().unwrap_or(-1);
        }

        let drops = pipeline.drop_counts();
        let (ocr_keyframe_lane, ocr_sample_lane) = measured_reader.snapshot();
        let elapsed_min = (clock.elapsed().as_secs_f64() / 60.0).max(1e-6);
        let jobs_processed = scheduler.processed();
        let screens_without_text = store
            .count_screens_without_text_since_for_selftest(run_start_utc)
            .unwrap_or(0);
        let report = LoadRunReport {
            minutes: parsed.minutes,
            backlog_seeded: seeded,
            npu_forced: parsed.npu,
            ocr_installed: !pipeline.ocr_not_installed(),
            keyframes_requested: requested,
            keyframes_stored: pipeline.kept(),
            unchecked: drops.unchecked,
            ocr_timeouts: drops.ocr_timeouts,
            nsfw: scheduler.dropped() as i64,
            worker_busy: drops.worker_busy,
            superseded: drops.superseded,
            held_total: drops.held_total,
            hold_recovered: drops.hold_recovered,
            hold_dropped_full: pipeline.hold_dropped_full(),
            hold_dropped_age: pipeline.hold_dropped_age(),
            ocr_keyframe_lane,
            ocr_sample_lane,
            fg_max_gap_ms: fg_max_gap_ms.load(Ordering::Acquire),
            sample_interval_ms: sample_interval,
            waiting_new_end,
            pending_new_after_drain,
            jobs_processed,
            jobs_per_min: jobs_processed as f64 / elapsed_min,
            screens_without_text,
        };

        scheduler.stop();
        supervisor.shutdown();
        devices.clear();
        store.close();

        if let Some(ref out_path) = parsed.json_out
            && let Ok(json) = to_pretty_json_string(&report)
        {
            let _ = fs::write(out_path, json);
        }
        println!(
            "summary: {}",
            to_pretty_json_string(&report).unwrap_or_default()
        );
        match load_run_verdict(&report) {
            Ok(()) => {
                println!("PASS");
                0
            }
            Err(why) => {
                eprintln!("FAIL: {why}");
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_load_run_args_parses_defaults_and_flags() {
        let def = parse_load_run_args(&["exe".into()]).expect("default args");
        assert_eq!(30.0, def.minutes);
        assert_eq!(20_000, def.backlog);
        assert!(!def.npu);

        let custom = parse_load_run_args(&[
            "exe".into(),
            "5".into(),
            "--backlog".into(),
            "100".into(),
            "--npu".into(),
            "--json".into(),
            r"K:\scratch\out.json".into(),
        ])
        .expect("custom args");
        assert_eq!(5.0, custom.minutes);
        assert_eq!(100, custom.backlog);
        assert!(custom.npu);
        assert_eq!(
            Some(PathBuf::from(r"K:\scratch\out.json")),
            custom.json_out
        );

        assert!(parse_load_run_args(&["exe".into(), "0".into()]).is_err());
        assert!(parse_load_run_args(&["exe".into(), "--bogus".into()]).is_err());
    }

    #[test]
    fn load_run_verdict_enforces_all_p8_rules() {
        let good = LoadRunReport {
            ocr_installed: true,
            fg_max_gap_ms: 10_000,
            ..Default::default()
        };
        assert!(load_run_verdict(&good).is_ok());

        let mut bad = good.clone();
        bad.unchecked = 1;
        assert!(load_run_verdict(&bad).is_err());

        let mut bad_hold = good.clone();
        bad_hold.hold_dropped_age = 1;
        assert!(load_run_verdict(&bad_hold).is_err());

        let mut bad_gap = good.clone();
        bad_gap.fg_max_gap_ms = 10_001;
        assert!(load_run_verdict(&bad_gap).is_err());

        let mut bad_drain = good.clone();
        bad_drain.pending_new_after_drain = 3;
        assert!(load_run_verdict(&bad_drain).is_err());

        let mut bad_text = good;
        bad_text.screens_without_text = 2;
        assert!(load_run_verdict(&bad_text).is_err());
    }
}
