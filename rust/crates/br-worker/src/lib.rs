// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! BetterRecall worker process (stage W1: host, pipe protocol, and fake engine).

pub mod args;
pub mod audio;
pub mod engine;
pub mod hosting;
pub mod inference;
pub mod memory;
pub mod models;
pub mod protocol;
pub mod vectors;
pub mod zero;

pub use zero::ZeroOnDrop;

use std::path::{Path, PathBuf};
use std::time::Duration;

use br_contracts::{BenchResult, DataPaths};

use crate::args::WorkerArgs;
use crate::engine::{EngineFactory, IWorkerEngine};
use crate::hosting::{Log, ProcessHardening, WorkerSettings};
use crate::protocol::{AgentPipe, LoopExit, RequestHandler, WorkerLoop};

/// Executes `init_mta` strictly before `first_model_step`.
pub fn run_with_mta_init<T>(
    init_mta: impl FnOnce(),
    first_model_step: impl FnOnce() -> T,
) -> T {
    init_mta();
    first_model_step()
}

/// Initialises the process-wide WinRT MTA and profile-language cache, then runs `build_engine`.
pub fn start_engine_with_mta<T>(build_engine: impl FnOnce() -> T) -> T {
    run_with_mta_init(
        crate::models::ocr::windows_ocr::init_winrt_for_worker,
        build_engine,
    )
}

/// Entry point for `BetterRecall.Worker.exe`.
///
/// Exit codes:
/// - `0`: normal exit (shutdown, idle, or clean pipe close)
/// - `2`: bad arguments or settings
/// - `3`: pipe connect failed
/// - `4`: pipe server is not the expected agent
/// - `5`: protocol error
/// - `6`: `--bench-once` failed (no device passed, or the result could not be written)
pub fn run() -> i32 {
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.get(1).map(String::as_str) == Some(BENCH_ONCE_FLAG) {
        return bench_once(&raw_args[2..]);
    }
    let Some(parsed) = WorkerArgs::parse(&raw_args[1..]) else {
        return 2;
    };
    let home = parsed.home.clone();
    let _ = std::env::set_current_dir(DataPaths::ensure_run_dir(&home));

    // Logging first, so a settings.json parse warning is written; then again at the configured level.
    Log::init(Some(DataPaths::logs_dir(&home)), "info");
    let settings = if parsed.settings_from_stdin {
        let mut stdin = std::io::stdin().lock();
        let from_agent = match WorkerSettings::read_agent_input(&mut stdin) {
            Ok(s) => s,
            Err(why) => {
                Log::error(&format!("settings from the agent: {why}; exiting"));
                return 2;
            }
        };
        match WorkerSettings::try_from_json(&from_agent, &home) {
            Ok(s) => s,
            Err(why) => {
                Log::error(&format!("settings from the agent unreadable ({why}); exiting"));
                return 2;
            }
        }
    } else {
        WorkerSettings::load(&home)
    };

    Log::init(Some(DataPaths::logs_dir(&home)), &settings.log_level);
    if Log::debug_enabled() {
        spawn_usage_thread();
    }
    let settings_src = if parsed.settings_from_stdin {
        "agent"
    } else {
        "file"
    };
    let fake_pascal = if settings.fake { "True" } else { "False" };
    let tokens_str = br_contracts::format_image_tokens(
        if settings.image_tokens_auto { 0 } else { settings.image_tokens },
        settings.image_tokens,
    );
    Log::info(&format!(
        "start settings={settings_src} modelDir={} fake={fake_pascal} device={} gpuAdapter={} dim={} tokens={} nsfwDevice={}",
        settings.model_dir.display(),
        settings.device,
        settings.gpu_adapter,
        settings.dim,
        tokens_str,
        settings.nsfw_device,
    ));
    Log::info(&crate::hosting::CpuTopology::current().log_line());
    crate::hosting::CpuTopology::apply_setting_with_rule(
        settings.cpu_threads,
        settings.cpu_threads_rule,
        &home,
    );

    ProcessHardening::apply(
        settings.memory_isolation,
        settings.worker_eco_qos,
        settings.worker_priority,
    );
    if !settings.fake && settings.worker_memory_low {
        crate::memory::set_low_memory_priority();
    }

    let pipe = match AgentPipe::connect(&parsed.pipe, Duration::from_secs(10)) {
        Ok(p) => p,
        Err(e) => {
            Log::error(&format!("pipe connect failed: {e}"));
            return 3;
        }
    };

    let base_dir = exe_dir();
    let expected = AgentPipe::expected_agent_image(&base_dir);
    let trusted = match pipe.verify_server(&expected) {
        Ok(res) => {
            if !res.trusted {
                Log::error(&format!("pipe server pid {} is not the agent", res.pid));
            }
            res.trusted
        }
        Err(e) => {
            Log::error(&format!("server check failed: {e}"));
            false
        }
    };
    if !trusted {
        return 4;
    }

    let engine = start_engine_with_mta(|| EngineFactory::create(&settings, &home));
    let settings_ref = settings.clone();
    let handler = RequestHandler::new(engine.as_ref(), move || settings_ref.clone());
    let exit = WorkerLoop::run(
        &pipe,
        &handler,
        Duration::from_secs(settings.idle_exit_s as u64),
        WorkerLoop::KEEPALIVE_EVERY,
        WorkerLoop::KEEPALIVE_MAX,
    );
    Log::info(&format!("exit {exit:?}"));
    if exit == LoopExit::ProtocolError {
        5
    } else {
        0
    }
}

/// Setup's hardware check, stage 2: `--bench-once <out.json> --home <dir>` runs the engine's
/// device benchmark on the installed models with the settings in `<home>`, writes the
/// [`br_contracts::BenchResult`] JSON to `<out.json>` and exits. No pipe and no agent.
pub const BENCH_ONCE_FLAG: &str = "--bench-once";

/// Parses `<out.json> --home <dir>` (the arguments after [`BENCH_ONCE_FLAG`]).
pub fn parse_bench_once<S: AsRef<str>>(args: &[S]) -> Option<(PathBuf, PathBuf)> {
    match args {
        [out, flag, home] if flag.as_ref() == "--home" => {
            let out = out.as_ref().trim();
            let home = home.as_ref().trim();
            if out.is_empty() || home.is_empty() {
                return None;
            }
            let out = br_contracts::full_path(std::path::Path::new(out)).ok()?;
            let home = br_contracts::full_path(std::path::Path::new(home)).ok()?;
            Some((out, home))
        }
        _ => None,
    }
}

/// 0.4.6 C7b: Setup's partial benchmark file written after each device outcome beside `out`.
pub fn partial_bench_path(out: &Path) -> PathBuf {
    out.with_file_name("setup-bench.partial.json")
}

/// 0.4.6 C7b: runs `engine` in Setup benchmark mode (`setup: true`), writes
/// `setup-bench.partial.json` after each device outcome, and writes the final result to `out`.
pub fn bench_once_with(engine: &dyn IWorkerEngine, out: &Path) -> Result<BenchResult, String> {
    let partial_path = partial_bench_path(out);
    let _ = std::fs::remove_file(&partial_path);
    let write_partial = |res: &BenchResult| {
        if let Ok(json) = br_contracts::to_json_string(res) {
            let tmp = PathBuf::from(format!("{}.tmp", partial_path.display()));
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &partial_path);
            }
        }
    };
    let result = engine
        .bench_with_options(true, Some(&mut |res| write_partial(res)))
        .map_err(|e| e.to_string())?;
    let json = br_contracts::to_json_string(&result).map_err(|e| e.to_string())?;
    std::fs::write(out, json).map_err(|e| format!("could not write the result: {e}"))?;
    let _ = std::fs::remove_file(&partial_path);
    Ok(result)
}

fn bench_once(args: &[String]) -> i32 {
    let Some((out, home)) = parse_bench_once(args) else {
        return 2;
    };
    let _ = std::env::set_current_dir(DataPaths::ensure_run_dir(&home));
    Log::init(Some(DataPaths::logs_dir(&home)), "info");
    let settings = WorkerSettings::load(&home);
    // Sweep 9 F3 (recheck): Setup's speed check runs this worker too; it gets the same DLL
    // search hardening as a normal worker before any model runtime loads.
    // 0.4.5: the same throttling as a running worker, so the device choice uses the speeds
    // the worker really gets (benched unthrottled, the iGPU looked 4x faster than it ran).
    ProcessHardening::apply(
        settings.memory_isolation,
        settings.worker_eco_qos,
        settings.worker_priority,
    );
    if !settings.fake && settings.worker_memory_low {
        crate::memory::set_low_memory_priority();
    }
    let tokens_str = br_contracts::format_image_tokens(
        if settings.image_tokens_auto { 0 } else { settings.image_tokens },
        settings.image_tokens,
    );
    Log::info(&format!(
        "bench-once modelDir={} device={} tokens={tokens_str}",
        settings.model_dir.display(),
        settings.device,
    ));
    crate::hosting::CpuTopology::apply_setting_with_rule(
        settings.cpu_threads,
        settings.cpu_threads_rule,
        &home,
    );
    let engine = start_engine_with_mta(|| EngineFactory::create(&settings, &home));
    let result = match bench_once_with(&*engine, &out) {
        Ok(r) => r,
        Err(e) => {
            Log::error(&format!("bench-once failed: {e}"));
            return 6;
        }
    };
    Log::info(&format!("bench-once chosen={}", result.chosen));
    0
}

fn spawn_usage_thread() {
    let _ = std::thread::Builder::new()
        .name("BetterRecall.WorkerUsage".to_string())
        .spawn(|| {
            let pid = std::process::id();
            let mut prev = None;
            loop {
                std::thread::sleep(Duration::from_secs(60));
                if !Log::debug_enabled() {
                    continue;
                }
                let cur = br_contracts::usage::sample_process(pid);
                Log::debug(&br_contracts::usage::format_process_usage(
                    "worker",
                    &cur,
                    prev.as_ref(),
                ));
                prev = Some(cur);
            }
        });
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}
