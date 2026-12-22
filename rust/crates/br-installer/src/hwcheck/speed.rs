// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Hardware check stage 2: after a fresh model download, Setup runs the installed worker's
//! device benchmark (`--bench-once`) on the real models and judges the device it chose.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use br_contracts::atomic_file::with_suffix;
use br_contracts::{BenchDevice, BenchResult, DataPaths, InstallLayout};

pub const KEYFRAMES_PER_SECOND: f64 = 0.15;
pub const WHISPER_TFLOPS: f64 = 0.077;
pub const BENCH_TIMEOUT: Duration = Duration::from_secs(300);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq)]
pub struct SpeedCheck {
    pub device: String,
    pub model: String,
    pub image_ms: f64,
    pub share: f64,
    pub weak: bool,
}

impl SpeedCheck {
    pub fn log_line(&self) -> String {
        format!(
            "hwcheck stage 2: device={} model={} imageMs={:.1} share={:.0}% weak={}",
            self.device,
            self.model,
            self.image_ms,
            self.share * 100.0,
            self.weak
        )
    }

    pub fn to_verdict(&self) -> br_contracts::performance::HwCheckVerdict {
        br_contracts::performance::HwCheckVerdict {
            weak: self.weak,
            share: self.share,
            device: self.device.clone(),
            model: self.model.clone(),
            image_ms: self.image_ms,
        }
    }
}

pub fn save_verdict(home: &Path, check: &SpeedCheck) {
    let path = br_contracts::DataPaths::hwcheck_cache(home);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec_pretty(&check.to_verdict()) {
        let _ = std::fs::write(&path, json);
    }
}

pub fn image_tflop(model: &str, tokens: i32) -> Option<f64> {
    match (model, tokens) {
        ("embeddinggemma-2", 70) => Some(0.25),
        ("embeddinggemma-2", 140) => Some(0.55),
        ("embeddinggemma-2", 280) => Some(1.28),
        ("siglip2-base", _) => Some(0.035),
        _ => None,
    }
}

fn chosen_row(bench: &BenchResult) -> Option<&BenchDevice> {
    let rows = bench.devices.iter().filter(|d| {
        d.ok && d.image_ms > 0.0
            && d.device == bench.chosen
            && (bench.chosen_adapter.is_none() || d.adapter == bench.chosen_adapter)
    });
    let rows: Vec<&BenchDevice> = rows.collect();
    rows.iter()
        .find(|d| d.model.as_deref() == Some("embeddinggemma-2"))
        .or_else(|| rows.first())
        .copied()
}

pub fn npu_rejects_embedder(bench: &BenchResult) -> bool {
    bench.devices.iter().any(|d| {
        d.device.eq_ignore_ascii_case("NPU")
            && d.model.as_deref() == Some("embeddinggemma-2")
            && !d.ok
    })
}

pub fn evaluate_speed(bench: &BenchResult, tokens: i32, whisper: bool) -> Option<SpeedCheck> {
    let row = chosen_row(bench)?;
    let model = row.model.clone().unwrap_or_default();
    let image_s = row.image_ms / 1000.0;
    let effective_tflops = image_tflop(&model, tokens)? / image_s;
    let whisper_share = if whisper {
        WHISPER_TFLOPS / effective_tflops
    } else {
        0.0
    };
    let share = KEYFRAMES_PER_SECOND * image_s + whisper_share;
    let device = match &row.adapter {
        Some(a) => format!("{} ({a})", row.device),
        None => row.device.clone(),
    };
    Some(SpeedCheck {
        device,
        model,
        image_ms: row.image_ms,
        share,
        weak: share > super::GPU_SHARE,
    })
}

pub fn worker_exe(install_dir: &Path) -> PathBuf {
    install_dir.join(InstallLayout::WORKER_EXE)
}

fn read_passing_partial(partial: &Path) -> Option<BenchResult> {
    let raw = std::fs::read_to_string(partial).ok()?;
    let bench: BenchResult = serde_json::from_str(&raw).ok()?;
    if bench.devices.iter().any(|d| d.ok) {
        Some(bench)
    } else {
        None
    }
}

pub fn run_bench(
    worker: &Path,
    home: &Path,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
) -> Result<BenchResult, String> {
    let dir = home.join("cache");
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let out = dir.join("setup-bench.json");
    let partial = dir.join("setup-bench.partial.json");
    let drop_partial = || {
        let _ = std::fs::remove_file(&partial);
        let _ = std::fs::remove_file(with_suffix(&partial, ".tmp"));
    };
    let _ = std::fs::remove_file(&out);
    drop_partial();
    let mut child = spawn(worker, &out, home)?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(res) = read_passing_partial(&partial) {
                    drop_partial();
                    crate::log::log_line(
                        home,
                        &format!("hwcheck stage 2: partial result after {} s", timeout.as_secs()),
                    );
                    return Ok(res);
                }
                drop_partial();
                return Err(format!("no result within {} s", timeout.as_secs()));
            }
            Ok(None) if cancel() => {
                let _ = child.kill();
                let _ = child.wait();
                drop_partial();
                return Err("skipped by the user".to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => return Err(format!("waiting for the worker: {e}")),
        }
    };
    drop_partial();
    if !status.success() {
        return Err(format!("worker exited with {status}"));
    }
    let raw = std::fs::read_to_string(&out).map_err(|e| format!("reading the result: {e}"))?;
    let _ = std::fs::remove_file(&out);
    serde_json::from_str(&raw).map_err(|e| format!("parsing the result: {e}"))
}

pub(crate) fn bench_work_dir(home: &Path) -> PathBuf {
    DataPaths::ensure_run_dir(home)
}

fn spawn(worker: &Path, out: &Path, home: &Path) -> Result<Child, String> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(worker);
    cmd.current_dir(bench_work_dir(home));
    cmd.arg("--bench-once")
        .arg(out)
        .arg("--home")
        .arg(home)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("starting {}: {e}", worker.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(device: &str, model: &str, image_ms: f64, ok: bool) -> BenchDevice {
        BenchDevice {
            device: device.into(),
            ep: "dml".into(),
            ok,
            image_ms,
            text_ms: 5.0,
            cosine: 1.0,
            error: None,
            model: Some(model.into()),
            text_device: None,
            compile_ms: None,
            adapter: None,
            adapter_auto: false,
            mem_mb: None,
        }
    }

    fn bench(chosen: &str, devices: Vec<BenchDevice>) -> BenchResult {
        BenchResult {
            chosen: chosen.into(),
            devices,
            tokens: None,
            chosen_adapter: None,
            nsfw: None,
            ocr: None,
            whisper: None,
            ner: None,
        }
    }

    #[test]
    fn fast_gpu_passes_with_whisper() {
        let _why = br_testwhy::why!("documented: stage 2 share formula (0.15 * img_s + Whisper share) passes when <= 20% (agents.md 3.9)");
        let b = bench(
            "gpu",
            vec![
                row("cpu", "embeddinggemma-2", 600.0, true),
                row("gpu", "embeddinggemma-2", 100.0, true),
            ],
        );
        let s = evaluate_speed(&b, 140, true).unwrap();
        assert_eq!(s.device, "gpu");
        assert!((s.share - 0.029).abs() < 0.001, "{}", s.share);
        assert!(!s.weak);
    }

    #[test]
    fn slow_device_is_weak() {
        let _why = br_testwhy::why!("documented: stage 2 flags hardware as weak when estimated compute share exceeds 20% with or without Whisper (agents.md 3.9)");
        let b = bench("cpu", vec![row("cpu", "embeddinggemma-2", 1500.0, true)]);
        assert!(evaluate_speed(&b, 140, false).unwrap().weak);
        let b = bench("cpu", vec![row("cpu", "embeddinggemma-2", 600.0, true)]);
        assert!(!evaluate_speed(&b, 140, true).unwrap().weak);
        let b = bench("cpu", vec![row("cpu", "embeddinggemma-2", 1000.0, true)]);
        assert!(evaluate_speed(&b, 140, true).unwrap().weak);
    }

    #[test]
    fn chosen_row_prefers_the_primary_model_and_skips_failures() {
        let _why = br_testwhy::why!("documented: stage 2 evaluates the chosen device's passing row and skips failed rows like primary model on NPU (agents.md 3.9)");
        let b = bench(
            "npu",
            vec![
                row("npu", "siglip2-base", 30.0, true),
                row("npu", "embeddinggemma-2", 0.0, false),
                row("gpu", "embeddinggemma-2", 50.0, true),
            ],
        );
        let s = evaluate_speed(&b, 140, false).unwrap();
        assert_eq!(s.model, "siglip2-base");
        assert_eq!(s.image_ms, 30.0);
    }

    #[test]
    fn several_gpus_use_the_chosen_adapter() {
        let _why = br_testwhy::why!("documented: multi-GPU stage 2 verdict uses the row matching chosen_adapter rather than the first GPU row (agents.md 3.9)");
        let mut a = row("gpu", "embeddinggemma-2", 400.0, true);
        a.adapter = Some("Slow GPU".into());
        let mut b2 = row("gpu", "embeddinggemma-2", 80.0, true);
        b2.adapter = Some("Fast GPU".into());
        let mut b = bench("gpu", vec![a, b2]);
        b.chosen_adapter = Some("Fast GPU".into());
        let s = evaluate_speed(&b, 140, true).unwrap();
        assert_eq!(s.device, "gpu (Fast GPU)");
        assert_eq!(s.image_ms, 80.0);
    }

    #[test]
    fn unknown_model_or_tokens_or_no_row_is_none() {
        let _why = br_testwhy::why!("documented: stage 2 returns None instead of failing install when model, token budget, or rows are unknown (agents.md 3.9, 4)");
        assert!(
            evaluate_speed(
                &bench("gpu", vec![row("gpu", "other", 50.0, true)]),
                140,
                true
            )
            .is_none()
        );
        assert!(
            evaluate_speed(
                &bench("gpu", vec![row("gpu", "embeddinggemma-2", 50.0, true)]),
                99,
                true
            )
            .is_none()
        );
        assert!(evaluate_speed(&bench("none", vec![]), 140, true).is_none());
    }

    #[test]
    fn npu_rejection_of_the_embedder_is_detected() {
        let _why = br_testwhy::why!("aa6adb8: stage 2 triggers two-phase SigLIP 2 download only when an NPU row fails on embeddinggemma-2 (agents.md 3.9)");
        let fail = bench(
            "CPU",
            vec![
                row("CPU", "embeddinggemma-2", 90.0, true),
                row("NPU", "embeddinggemma-2", 0.0, false),
            ],
        );
        assert!(npu_rejects_embedder(&fail));
        let pass = bench("NPU", vec![row("NPU", "embeddinggemma-2", 20.0, true)]);
        assert!(!npu_rejects_embedder(&pass));
        let gpu = bench("GPU", vec![row("GPU", "embeddinggemma-2", 0.0, false)]);
        assert!(!npu_rejects_embedder(&gpu));
    }

    #[test]
    fn bench_work_dir_is_outside_install_and_worker_folders() {
        let _why = br_testwhy::why!("5cecacf: worker Intel GPU dumps inside install dir caused exit 86; stage 2 bench cwd must live under <home>\\cache\\run outside install dir");
        let root = std::env::var_os("BR_TEST_TMP").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir)
            .join(format!("br-speed-cwd-{}", std::process::id()));
        let install_dir = root.join("install");
        let worker_dir = install_dir.join("worker");
        let home = root.join("home");

        let dir = bench_work_dir(&home);
        assert!(dir.is_dir(), "work dir must be created: {}", dir.display());
        assert!(
            !dir.starts_with(&install_dir),
            "work dir {} must not be inside install dir {}",
            dir.display(),
            install_dir.display()
        );
        assert!(
            !dir.starts_with(&worker_dir),
            "work dir {} must not be inside worker dir {}",
            dir.display(),
            worker_dir.display()
        );
        assert!(
            dir.starts_with(&home),
            "work dir {} should live under home {}",
            dir.display(),
            home.display()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn run_bench_uses_partial_result_on_timeout() {
        let _why = br_testwhy::why!("912fcc7: stage 2 bench discarded completed device rows on 300 s timeout; accept passing setup-bench.partial.json on timeout (agents.md 3.9)");
        let root = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-speed-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let script = root.join("fake-worker.cmd");
        let cmd_body = "@echo off\r\n> \"%~dp2setup-bench.partial.json\" echo {\"chosen\":\"GPU\",\"devices\":[{\"device\":\"GPU\",\"ep\":\"DirectML\",\"ok\":true,\"imageMs\":120.0,\"textMs\":5.0,\"cosine\":0.9999,\"model\":\"embeddinggemma-2\"}]}\r\nping -n 6 127.0.0.1 >nul 2>&1\r\n";
        std::fs::write(&script, cmd_body).unwrap();

        let res = run_bench(&script, &home, Duration::from_millis(1200), &|| false)
            .expect("timeout should return passing partial result");
        assert_eq!("GPU", res.chosen);
        assert_eq!(1, res.devices.len());
        assert!((res.devices[0].image_ms - 120.0).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_killed_bench_leaves_no_temp_file_dedup080_f3() {
        let _why = br_testwhy::why!("dedup080 F3: Setup kills the bench worker, which left its temp copy of the partial result in cache; the temp name is fixed and run_bench removes it");
        let root = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("br-speed-temp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let script = root.join("fake-worker.cmd");
        std::fs::write(&script, "@echo off\r\n> \"%~dp2setup-bench.partial.json.tmp\" echo {\r\nping -n 6 127.0.0.1 >nul 2>&1\r\n").unwrap();
        let tmp = home.join("cache").join("setup-bench.partial.json.tmp");
        let seen = std::cell::Cell::new(false);
        let cancel = || {
            seen.set(tmp.exists());
            seen.get()
        };
        assert!(run_bench(&script, &home, Duration::from_secs(5), &cancel).is_err());
        assert!(seen.get() && !tmp.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn evaluate_speed_on_partial_rows() {
        let _why = br_testwhy::why!("912fcc7: partial bench rows written before timeout must still produce a valid speed verdict and adapter label (agents.md 3.9)");
        let mut rtx = row("GPU", "embeddinggemma-2", 386.0, true);
        rtx.adapter = Some("NVIDIA GeForce RTX 4050".into());
        let cpu = row("CPU", "embeddinggemma-2", 1800.0, true);
        let mut partial = bench("GPU", vec![cpu, rtx]);
        partial.chosen_adapter = Some("NVIDIA GeForce RTX 4050".into());
        let check = evaluate_speed(&partial, 140, true).expect("speed verdict");
        assert_eq!("GPU (NVIDIA GeForce RTX 4050)", check.device);
        assert!((check.image_ms - 386.0).abs() < 1e-6);
        assert!(!check.weak);
    }
}
