// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Hardware check stage 2: after a fresh model download, Setup runs the installed worker's
//! device benchmark (`--bench-once`) on the real models and judges the device it chose.
//!
//! The measured image embedding time gives the device's real throughput on these graphs
//! (`TFLOP per image / seconds`). From it: the share of the device the default workload needs,
//! `keyframes per second * image seconds` plus, with the Full set, Whisper's
//! [`WHISPER_TFLOPS`] at that throughput. Above [`super::GPU_SHARE`] the PC is weak.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use br_contracts::{BenchDevice, BenchResult, DataPaths, InstallLayout};

/// Keyframes per second of the default workload: one monitor, `capture.intervalMs` 2000
/// (`Recommender::expected_keyframes_per_second`).
pub const KEYFRAMES_PER_SECOND: f64 = 0.15;
/// Whisper large-v3-turbo on continuous speech, in TFLOP per second.
pub const WHISPER_TFLOPS: f64 = 0.077;
/// Longest Setup waits for the benchmark (first-time NPU compiles take tens of seconds). Sweep 9
/// C2: BetterRecall stays closed and `SETUP_MUTEX` held meanwhile, and the MCP relay waits at most
/// 600 s for that mutex, so the bench gets 300 s; past that the stage 2 check is skipped.
pub const BENCH_TIMEOUT: Duration = Duration::from_secs(300);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Stage 2 result.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeedCheck {
    /// Device the worker chose (`gpu`, `npu`, `cpu`), with the adapter name when there are several GPUs.
    pub device: String,
    pub model: String,
    pub image_ms: f64,
    /// Share of the device the default workload needs (`0..`).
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

/// TFLOP per image for the image embedder `model` at `tokens` (dense layers, attention and the
/// fusion pass; see the module docs of [`super`]).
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

/// Judges the worker's benchmark. `None` when the chosen row or its model is unknown.
/// 0.4.3: true when the benchmark measured EmbeddingGemma 2 on the NPU and it failed there.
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

/// The installed worker: `<install>\worker\BetterRecall.Worker.exe`.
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

/// Runs `worker --bench-once <home>\cache\setup-bench.json --home <home>` and reads the result.
/// `cancel` (the wizard's "Skip check") kills the worker and ends the check early.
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
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(&partial);
    let mut child = spawn(worker, &out, home)?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(res) = read_passing_partial(&partial) {
                    let _ = std::fs::remove_file(&partial);
                    crate::log::log_line(
                        home,
                        &format!("hwcheck stage 2: partial result after {} s", timeout.as_secs()),
                    );
                    return Ok(res);
                }
                let _ = std::fs::remove_file(&partial);
                return Err(format!("no result within {} s", timeout.as_secs()));
            }
            Ok(None) if cancel() => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&partial);
                return Err("skipped by the user".to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => return Err(format!("waiting for the worker: {e}")),
        }
    };
    let _ = std::fs::remove_file(&partial);
    if !status.success() {
        return Err(format!("worker exited with {status}"));
    }
    let raw = std::fs::read_to_string(&out).map_err(|e| format!("reading the result: {e}"))?;
    let _ = std::fs::remove_file(&out);
    serde_json::from_str(&raw).map_err(|e| format!("parsing the result: {e}"))
}

/// Writable per-user working directory for Setup's worker benchmark, outside the install tree so
/// GPU compiler dump files (e.g. Intel `kernel.errors.txt`) never land in the signed folder.
pub(crate) fn bench_work_dir(home: &Path) -> PathBuf {
    DataPaths::ensure_run_dir(home)
}

fn spawn(worker: &Path, out: &Path, home: &Path) -> Result<Child, String> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(worker);
    // Run from a per-user writable folder outside both Setup's download folder and the install tree.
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
        }
    }

    fn bench(chosen: &str, devices: Vec<BenchDevice>) -> BenchResult {
        BenchResult {
            chosen: chosen.into(),
            devices,
            tokens: None,
            chosen_adapter: None,
            nsfw: None,
        }
    }

    #[test]
    fn fast_gpu_passes_with_whisper() {
        // 0.55 TFLOP in 100 ms: 5.5 TFLOPS effective. 0.15 * 0.1 + 0.077 / 5.5 = 2.9 %.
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
        // CPU at 1.5 s per image: 0.15 * 1.5 = 22.5 % before Whisper.
        let b = bench("cpu", vec![row("cpu", "embeddinggemma-2", 1500.0, true)]);
        assert!(evaluate_speed(&b, 140, false).unwrap().weak);
        // 0.6 s: 9 % plus Whisper 0.077 / (0.55 / 0.6) = 8.4 %, 17.4 %: not weak; 1.0 s is.
        let b = bench("cpu", vec![row("cpu", "embeddinggemma-2", 600.0, true)]);
        assert!(!evaluate_speed(&b, 140, true).unwrap().weak);
        let b = bench("cpu", vec![row("cpu", "embeddinggemma-2", 1000.0, true)]);
        assert!(evaluate_speed(&b, 140, true).unwrap().weak);
    }

    #[test]
    fn chosen_row_prefers_the_primary_model_and_skips_failures() {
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
    fn missing_worker_is_an_error_not_a_panic() {
        let dir = std::path::PathBuf::from(env!("OUT_DIR")).join("br-speed-missing");
        let r = run_bench(&dir.join("nope.exe"), &dir, Duration::from_secs(1), &|| false);
        assert!(r.unwrap_err().starts_with("starting "));
    }

    // 0.4.3 two-phase NPU fallback: only an EmbeddingGemma 2 failure on the NPU asks for SigLIP 2.
    #[test]
    fn npu_rejection_of_the_embedder_is_detected() {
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

    // ---------------- 0.4.6 C7b: Setup timeout uses partial result ----------------

    #[test]
    fn run_bench_uses_partial_result_on_timeout() {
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
    fn evaluate_speed_on_partial_rows() {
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
