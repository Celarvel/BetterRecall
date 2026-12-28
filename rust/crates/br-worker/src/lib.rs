// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! BetterRecall worker process (stage W1: host, pipe protocol, and fake engine).

pub mod args;
pub mod audio;
pub mod checks;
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

use br_contracts::atomic_file::{RETRIES, with_suffix, write_with};
use br_contracts::{BenchResult, CHECK_FLAG, DataPaths, PREPARE_MODELS_FLAG};

use crate::args::WorkerArgs;
use crate::engine::{EngineFactory, IWorkerEngine};
use crate::hosting::{Log, ProcessHardening, WorkerSettings, init_log};
use crate::protocol::{AgentPipe, LoopExit, RequestHandler, WorkerLoop};

pub fn run_with_mta_init<T>(
    init_mta: impl FnOnce(),
    first_model_step: impl FnOnce() -> T,
) -> T {
    init_mta();
    first_model_step()
}

pub fn start_engine_with_mta<T>(build_engine: impl FnOnce() -> T) -> T {
    run_with_mta_init(
        crate::models::ocr::windows_ocr::init_winrt_for_worker,
        build_engine,
    )
}

pub fn run() -> i32 {
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.get(1).map(String::as_str) == Some(BENCH_ONCE_FLAG) {
        return bench_once(&raw_args[2..]);
    }
    if raw_args.get(1).map(String::as_str) == Some(PREPARE_MODELS_FLAG) {
        return prepare_models(&raw_args[2..]);
    }
    let Some(parsed) = WorkerArgs::parse(&raw_args[1..]) else {
        return 2;
    };
    let home = parsed.home.clone();
    let _ = std::env::set_current_dir(DataPaths::ensure_run_dir(&home));

    init_log(DataPaths::logs_dir(&home), "info");
    let settings = if parsed.settings_from_stdin {
        match settings_from_stdin(&home) {
            Some(s) => s,
            None => return 2,
        }
    } else {
        WorkerSettings::load(&home)
    };

    init_log(DataPaths::logs_dir(&home), &settings.log_level);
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

    crate::hosting::prepare::allow_helper(&parsed.pipe);
    crate::inference::card_watch::share_with(&parsed.pipe);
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

fn settings_from_stdin(home: &Path) -> Option<WorkerSettings> {
    let mut stdin = std::io::stdin().lock();
    let from_agent = WorkerSettings::read_agent_input(&mut stdin)
        .map_err(|why| Log::error(&format!("settings from the agent: {why}; exiting")))
        .ok()?;
    WorkerSettings::try_from_json(&from_agent, home)
        .map_err(|why| Log::error(&format!("settings from the agent unreadable ({why}); exiting")))
        .ok()
}

pub fn parse_prepare_models<S: AsRef<str>>(args: &[S]) -> Option<PathBuf> {
    match args {
        [flag, home] if flag.as_ref() == "--home" && !home.as_ref().trim().is_empty() => {
            br_contracts::full_path(Path::new(home.as_ref().trim())).ok()
        }
        _ => None,
    }
}

fn prepare_models(args: &[String]) -> i32 {
    let (args, task) = args.split_at(args.len().min(2));
    let Some(home) = parse_prepare_models(args) else {
        return 2;
    };
    let _ = std::env::set_current_dir(DataPaths::ensure_run_dir(&home));
    init_log(DataPaths::logs_dir(&home), "info");
    let Some(settings) = settings_from_stdin(&home) else {
        return 2;
    };
    init_log(DataPaths::logs_dir(&home), &settings.log_level);
    Log::info("prepare-models: speed test and first compile in a helper process");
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
    if settings.fake {
        return 0;
    }
    if settings.worker_memory_low {
        crate::memory::set_low_memory_priority();
    }
    let started = std::time::Instant::now();
    let engine = start_engine_with_mta(|| crate::engine::real::RealEngine::new(settings, home));
    if !task.is_empty() {
        let done = answer_task(&engine, task);
        std::mem::forget(engine);
        return done.unwrap_or(2);
    }
    let res = engine.prepare_models();
    crate::memory::log_step("prepare_models");
    match res {
        Ok(()) => {
            Log::info(&format!("prepare-models: done in {} ms", started.elapsed().as_millis()));
            0
        }
        Err(e) => {
            Log::warn(&format!("prepare-models failed: {e}"));
            6
        }
    }
}

fn answer_task(engine: &crate::engine::real::RealEngine, task: &[String]) -> Option<i32> {
    let json = match task {
        [flag, request] if flag == CHECK_FLAG => {
            let request: br_contracts::CheckRequest = serde_json::from_str(request).ok()?;
            let result = engine.check_model(&request, |early| {
                println!("{}", serde_json::to_string(early).unwrap_or_default());
            });
            Log::info(&format!("check: {} {:?}: {}", request.model, result.verdict, result.detail.as_deref().unwrap_or("-")));
            serde_json::to_string(&result).ok()?
        }
        #[cfg(debug_assertions)]
        [flag] if flag == "--make-check-results" => {
            let rows = engine.known_answers().map_err(|e| Log::error(&format!("check results: {e}"))).ok()?;
            serde_json::to_string(&rows).ok()?
        }
        _ => return None,
    };
    println!("{json}");
    Some(0)
}

pub const BENCH_ONCE_FLAG: &str = "--bench-once";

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

pub fn partial_bench_path(out: &Path) -> PathBuf {
    out.with_file_name("setup-bench.partial.json")
}

pub fn bench_once_with(engine: &dyn IWorkerEngine, out: &Path) -> Result<BenchResult, String> {
    let partial_path = partial_bench_path(out);
    let _ = std::fs::remove_file(&partial_path);
    let write_partial = |res: &BenchResult| {
        if let Ok(json) = br_contracts::to_json_string(res) {
            let tmp = with_suffix(&partial_path, ".tmp");
            let _ = write_with(&partial_path, &tmp, json.as_bytes(), false, RETRIES, |tmp, path| {
                std::fs::rename(tmp, path)
            });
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
    init_log(DataPaths::logs_dir(&home), "info");
    let settings = WorkerSettings::load(&home);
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
