// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

mod common;

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use br_contracts::{DataPaths, PipeNames, Settings, full_path};
use br_worker::args::WorkerArgs;
use br_worker::hosting::{Log, LogLevel, LogSink, WorkerSettings, init_log};
use br_worker::protocol::{AgentPipe, RequestHandler};
use br_worker::vectors::VectorMath;
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, Utc};
use common::{ScopedDir, test_settings};

#[test]
fn matryoshka_truncates_and_renormalises() {
    let _why = br_testwhy::why!("documented: Matryoshka vector truncation supports 768/512/256 index dims with L2 renormalization and rejects dim > 768 (agents.md 2.3, 3.3)");
    let mut full: Vec<f32> = (1..=768).map(|i| (i as f64).sin() as f32).collect();
    VectorMath::l2_normalize_in_place(&mut full);
    for dim in [768usize, 512, 256] {
        let v = VectorMath::matryoshka(&full, dim).expect("matryoshka");
        assert_eq!(dim, v.len());
        let norm = v.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
        assert!(VectorMath::cosine(&v, &full[..dim]).unwrap() > 0.99999);
    }
    assert!(VectorMath::matryoshka(&full, 1024).is_err());
}

#[test]
fn cosine_and_nan() {
    let _why = br_testwhy::why!("documented: VectorMath cosine and has_non_finite detect NaN, Inf, and zero-norm vectors so corrupt model outputs are rejected (agents.md 3.3)");
    assert!((VectorMath::cosine(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]).unwrap() - 1.0).abs() < 1e-10);
    assert!((VectorMath::cosine(&[1.0, 0.0], &[-1.0, 0.0]).unwrap() + 1.0).abs() < 1e-10);
    assert!(VectorMath::cosine(&[1.0, f32::NAN], &[1.0, 1.0]).unwrap().is_nan());
    assert!(VectorMath::cosine(&[0.0, 0.0], &[1.0, 1.0]).unwrap().is_nan());
    assert!(VectorMath::has_non_finite(&[1.0, f32::INFINITY]));
    assert!(!VectorMath::has_non_finite(&[1.0, 2.0]));
}

#[test]
fn unreadable_settings_check_images_at_the_strongest_level() {
    let _why = br_testwhy::why!("U6 review 8: with an unreadable settings file, or one without the level, the worker used the weaker default of a new install");
    assert_eq!("strongest", WorkerSettings::parse("{}").unwrap().privacy.nsfw_level);
    assert_eq!("strongest", WorkerSettings::parse(r#"{"privacy":{"nsfwLevel":7}}"#).unwrap().privacy.nsfw_level);
    assert_eq!("fast", WorkerSettings::parse(r#"{"privacy":{"nsfwLevel":"fast"}}"#).unwrap().privacy.nsfw_level);
    let home = std::env::var_os("BR_TEST_TMP")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("br-worker-level-{}", std::process::id()));
    let file = br_contracts::DataPaths::settings_file(&home);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "not json").unwrap();
    assert_eq!("strongest", WorkerSettings::load(&home).nsfw_level);
    std::fs::remove_dir_all(&home).unwrap();
    assert_eq!("fast", WorkerSettings::load(&home).nsfw_level);
}

#[test]
fn worker_settings_fall_back_on_bad_and_out_of_range_values() {
    let _why = br_testwhy::why!("documented: WorkerSettings defaults and validation fall back on invalid nsfw/device/dim/imageTokens/language/adapter values (agents.md 3.3)");
    let home = Path::new(r"Z:\no-such-dir");

    let w = WorkerSettings::from(&Settings::default(), home);
    assert_eq!("auto", w.nsfw_device);
    assert_eq!("auto", w.nsfw_gpu_adapter);
    assert!(w.nsfw_filter);
    assert_eq!("fast", w.nsfw_level);
    assert_eq!("auto", w.nsfw_precision);
    assert_eq!("auto", w.gpu_adapter);

    let mut s = Settings::default();
    s.privacy.nsfw_device = " IGPU ".into();
    s.privacy.nsfw_gpu_adapter = " RTX 3050 ".into();
    s.privacy.nsfw_level = " BALANCED ".into();
    s.privacy.nsfw_precision = " FP16 ".into();
    s.inference.gpu_adapter = " RTX 3050 ".into();
    s.audio.language = "DE".into();
    let w = WorkerSettings::from(&s, home);
    assert_eq!("igpu", w.nsfw_device);
    assert_eq!("RTX 3050", w.nsfw_gpu_adapter);
    assert_eq!("balanced", w.nsfw_level);
    assert_eq!("fp16", w.nsfw_precision);
    assert_eq!("RTX 3050", w.gpu_adapter);
    assert_eq!("de", w.audio_language);

    let mut s = Settings::default();
    s.privacy.nsfw_device = "tpu".into();
    s.privacy.nsfw_gpu_adapter = "   ".into();
    s.inference.gpu_adapter = "   ".into();
    s.index.dim = 128;
    s.inference.image_tokens = 1120;
    s.inference.device = "TPU".into();
    s.audio.language = "xx".into();
    let w = WorkerSettings::from(&s, Path::new(r"C:\home"));
    assert_eq!("auto", w.nsfw_device);
    assert_eq!("auto", w.nsfw_gpu_adapter);
    assert_eq!("auto", w.gpu_adapter);
    assert_eq!(768, w.dim);
    assert_eq!(140, w.image_tokens);
    assert_eq!("auto", w.device);
    assert_eq!(PathBuf::from(r"C:\home\models"), w.model_dir);
    assert_eq!("auto", w.audio_language);

    let mut s = Settings::default();
    s.inference.gpu_adapter = "a".repeat(129);
    assert_eq!("auto", WorkerSettings::from(&s, home).gpu_adapter);
}

#[test]
fn args_and_pipe_names() {
    let _why = br_testwhy::why!("documented: worker CLI args and pipe name validation require BetterRecall.worker.<hex> and derive expected BetterRecall.Agent.exe path (agents.md 2.3, 3.3)");
    let name = PipeNames::new_worker();
    assert_eq!(
        Some(name.clone()),
        AgentPipe::normalize_name(Some(&format!(r"\\.\pipe\{name}")))
    );
    assert_eq!(None, AgentPipe::normalize_name(Some("BetterRecall.ui.S-1-5")));
    assert_eq!(
        None,
        AgentPipe::normalize_name(Some("BetterRecall.worker.XYZ"))
    );
    assert!(WorkerArgs::parse(&["--pipe", &name, "--home", r"C:\x"]).is_some());
    assert!(WorkerArgs::parse(&["--pipe", &name]).is_none());
    assert!(WorkerArgs::parse(&["--pipe", "evil", "--home", r"C:\x"]).is_none());
    assert!(WorkerArgs::parse(&["--pipe", &name, "--home", r"C:\x", "--extra"]).is_none());
    assert_eq!(
        PathBuf::from(r"C:\Prog\BR\BetterRecall.Agent.exe"),
        AgentPipe::expected_agent_image(Path::new(r"C:\Prog\BR\worker\"))
    );
}

#[test]
fn final_path_resolves_a_junction() {
    let _why = br_testwhy::why!("documented: PRIVACY (agent_pipe.rs) AgentPipe::final_path resolves NTFS junctions and strips extended prefix so peer exe verification cannot be spoofed");
    let dir = ScopedDir::new("junction");
    let real = dir.path().join("real");
    let link = dir.path().join("link");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("a.exe"), [1u8, 2, 3]).unwrap();

    let status = Command::new("cmd.exe")
        .args([
            "/c",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &real.to_string_lossy(),
        ])
        .status()
        .expect("run cmd.exe /c mklink /J");
    assert!(
        status.success() && link.exists(),
        "mklink /J failed with {status:?} (link exists: {})",
        link.exists()
    );

    let real_final = AgentPipe::final_path(&real.join("a.exe"));
    let link_final = AgentPipe::final_path(&link.join("a.exe"));
    assert!(
        real_final
            .to_string_lossy()
            .eq_ignore_ascii_case(&link_final.to_string_lossy()),
        "{} != {}",
        real_final.display(),
        link_final.display()
    );
    assert!(!real_final.to_string_lossy().starts_with(r"\\?\"));
    assert_eq!(
        full_path(&dir.path().join("missing.exe")).unwrap(),
        AgentPipe::final_path(&dir.path().join("missing.exe"))
    );
}


#[test]
fn language_must_be_a_whisper_code() {
    let _why = br_testwhy::why!("documented: transcribe request language must be auto or a valid lowercase Whisper ISO code (agents.md 2.3, 3.3)");
    let cases = [
        ("auto", true),
        ("en", true),
        ("vi", true),
        ("haw", true),
        ("yue", true),
        ("xx", false),
        ("zz", false),
        ("eng", false),
        ("EN", false),
    ];
    for (lang, ok) in cases {
        assert_eq!(ok, RequestHandler::is_language(lang), "lang={lang}");
    }
}

#[test]
fn settings_with_bom_comments_and_trailing_commas_are_read() {
    let _why = br_testwhy::why!("documented: WorkerSettings::load accepts UTF-8 BOM, // comments, and trailing commas in hand-edited settings.json (agents.md 3.3)");
    let dir = ScopedDir::new("lenient");
    let json = concat!(
        "\u{FEFF}{\n",
        "  // set by hand\n",
        "  \"inference\": { \"device\": \"cpu\", \"idleExitS\": 77, },\n",
        "  \"log\": { \"level\": \"debug\" },\n",
        "}\n"
    );
    fs::write(DataPaths::settings_file(dir.path()), json.as_bytes()).unwrap();
    let s = WorkerSettings::load(dir.path());
    assert_eq!("cpu", s.device);
    assert_eq!(77, s.idle_exit_s);
    assert_eq!("debug", s.log_level);
}

#[test]
fn a_key_of_the_wrong_type_keeps_only_that_default() {
    let _why = br_testwhy::why!("documented: a mistyped key in settings.json falls back to default for that key only without discarding valid sibling keys (agents.md 3.3)");
    let parsed = WorkerSettings::parse(
        r#"{ "inference": { "device": "cpu", "idleExitS": "soon" }, "index": { "dim": 512 } }"#,
    )
    .expect("parse");
    assert_eq!("cpu", parsed.inference.device);
    assert_eq!(
        Settings::default().inference.idle_exit_s,
        parsed.inference.idle_exit_s
    );
    assert_eq!(512, parsed.index.dim);
}

#[test]
fn a_bad_key_elsewhere_keeps_capture_and_performance_sections() {
    let _why = br_testwhy::why!("D-5 (d2ae84e): sweep 16 settings fallback dropped capture and performance sections when another key had a wrong type");
    let parsed = WorkerSettings::parse(
        r#"{ "inference": { "idleExitS": "soon" }, "capture": { "intervalMs": 4500, "monitors": [2] }, "performance": { "mode": "eco" } }"#,
    )
    .expect("parse");
    assert_eq!(4500, parsed.capture.interval_ms);
    assert_eq!(vec![2], parsed.capture.monitors);
    assert_eq!("eco", parsed.performance.mode);
}


#[test]
fn agent_settings_input_wins_over_settings_json_and_fails_closed() {
    let _why = br_testwhy::why!("documented: --settings-stdin JSON from agent overrides settings.json, validates cpuThreads 0..=64 and 64 KiB cap, and fails closed on bad input (agents.md 2.3, 3.3)");
    let dir = ScopedDir::new("s4w-args");
    let file = test_settings(dir.path(), |x| {
        x.index.dim = 768;
        x.inference.device = "cpu".into();
        x.ocr.languages = "de".into();
    });
    assert_eq!(768, file.dim);
    let s = WorkerSettings::try_from_json(
        r#"{"index":{"dim":512},"ocr":{"languages":"en"}}"#,
        dir.path(),
    )
    .expect("try_from_json");
    assert_eq!(512, s.dim);
    assert_eq!("en", s.ocr_languages);
    assert_eq!("auto", s.device);
    assert_eq!(140, s.image_tokens);
    assert!(WorkerSettings::try_from_json("not json", dir.path()).is_err());
    assert_eq!(0, s.cpu_threads);
    let t = |v: &str| {
        WorkerSettings::try_from_json(&format!(r#"{{"inference":{{"cpuThreads":{v}}}}}"#), dir.path())
            .expect("try_from_json")
            .cpu_threads
    };
    assert_eq!(6, t("6"));
    assert_eq!(64, t("64"));
    assert_eq!(0, t("65"));
    assert_eq!(0, t("-3"));
    assert_eq!(0, t("\"x\""));
    assert!(WorkerSettings::try_from_json("[1,2]", dir.path()).is_err());
    let rate = WorkerSettings::try_from_json(
        r#"{"perf":{"captureMonitors":3,"captureIntervalMs":4000,"whisperCap":"small"}}"#,
        dir.path(),
    )
    .expect("perf capture rate");
    assert_eq!((3, 4000), (rate.capture_monitors, rate.capture_interval_ms));
    assert_eq!(br_contracts::WhisperRule::Small, rate.whisper_cap);

    let read = |b: &[u8]| -> Result<String, String> {
        let mut cur = Cursor::new(b);
        WorkerSettings::read_agent_input(&mut cur)
    };
    assert_eq!(Ok("{}".to_string()), read(b"{}"));
    assert_eq!(Err("missing".to_string()), read(&[]));
    let oversized = vec![b' '; WorkerSettings::MAX_AGENT_INPUT_BYTES + 1];
    assert!(read(&oversized).unwrap_err().starts_with("larger than"));
    assert!(read(&[0xC3, 0x28]).is_err());

    let name = PipeNames::new_worker();
    let home_str = dir.path().to_string_lossy().into_owned();
    assert!(
        WorkerArgs::parse(&["--pipe", &name, "--home", &home_str, "--settings-stdin"])
            .unwrap()
            .settings_from_stdin
    );
    assert!(
        !WorkerArgs::parse(&["--pipe", &name, "--home", &home_str])
            .unwrap()
            .settings_from_stdin
    );
    assert!(WorkerArgs::parse(&["--pipe", &name, "--home", &home_str, "--settings", "{}"])
        .is_none());
    assert!(WorkerArgs::parse(&["--pipe", &name, "--home"]).is_none());
}

fn to_system_time(dt: DateTime<FixedOffset>) -> SystemTime {
    let secs = dt.timestamp().max(0) as u64;
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

#[test]
fn c8_worker_log_rotates_at_10mib_and_prunes_beyond_14_files() {
    let _why = br_testwhy::why!("documented: C8 worker log rotates at 10 MiB MAX_FILE_BYTES and prunes beyond 14 KEEP_FILES (agents.md 3.3)");
    let dir = ScopedDir::new("s5w-log");
    let utc = FixedOffset::east_opt(0).unwrap();
    let start_day = Utc::now().date_naive().and_hms_opt(10, 0, 0).unwrap();
    let now_base = DateTime::<FixedOffset>::from_naive_utc_and_offset(start_day, utc);
    let clock_val = Arc::new(Mutex::new(now_base));

    let mut old_names = Vec::new();
    for d in 1..=18 {
        let old_date = now_base - ChronoDuration::days(30 - d);
        let name = format!("worker-{}.log", old_date.format("%Y%m%d"));
        old_names.push(name.clone());
        let old_path = dir.path().join(&name);
        fs::write(&old_path, "old\n").unwrap();
        let f = OpenOptions::new().write(true).open(&old_path).unwrap();
        f.set_modified(to_system_time(now_base - ChronoDuration::minutes(30 - d))).unwrap();
    }

    let today_file = dir
        .path()
        .join(format!("worker-{}.log", now_base.format("%Y%m%d")));
    {
        let f = File::create(&today_file).unwrap();
        f.set_len(Log::MAX_FILE_BYTES + 1).unwrap();
        f.set_modified(to_system_time(now_base)).unwrap();
    }

    let c = clock_val.clone();
    let mut sink = LogSink::with_clock(move || *c.lock().unwrap());
    sink.set_level(LogLevel::Debug);
    sink.init(Some(dir.path().to_path_buf()), "worker".to_string());

    let list_names = || -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("worker-") && n.ends_with(".log"))
            .collect();
        v.sort();
        v
    };

    let after_init: HashSet<String> = list_names().into_iter().collect();
    assert_eq!(Log::KEEP_FILES, after_init.len());
    assert!(!after_init.contains(&old_names[4]));
    assert!(after_init.contains(&old_names[5]));

    sink.write(LogLevel::Debug, "first-rotated", None);
    let first_rot = dir
        .path()
        .join(format!("worker-{}-100000.log", now_base.format("%Y%m%d")));
    assert!(first_rot.exists());
    assert!(fs::read_to_string(&first_rot).unwrap().contains("first-rotated"));
    assert_eq!(Log::MAX_FILE_BYTES + 1, fs::metadata(&today_file).unwrap().len());
    let after_first: HashSet<String> = list_names().into_iter().collect();
    assert_eq!(Log::KEEP_FILES, after_first.len());
    assert!(!after_first.contains(&old_names[5]));

    {
        let f = OpenOptions::new().write(true).open(&first_rot).unwrap();
        f.set_len(Log::MAX_FILE_BYTES + 1).unwrap();
    }
    *clock_val.lock().unwrap() = now_base + ChronoDuration::seconds(1);
    sink.write(LogLevel::Info, "second-rotated", None);
    let second_rot = dir
        .path()
        .join(format!("worker-{}-100001.log", now_base.format("%Y%m%d")));
    assert!(second_rot.exists());
    assert!(
        fs::read_to_string(&second_rot)
            .unwrap()
            .contains("second-rotated")
    );
    assert_eq!(Log::KEEP_FILES, list_names().len());
}

#[test]
fn c8_static_log_facade_writes_and_prunes_beyond_14_files() {
    let _why = br_testwhy::why!("documented: C8 static Log facade (LOCK hosting/log.rs) writes worker-*.log and prunes old log files beyond KEEP_FILES (agents.md 3.3)");
    let dir = ScopedDir::new("s5w-log-static");
    let utc = FixedOffset::east_opt(0).unwrap();
    let today = Utc::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
    let today_dt = DateTime::<FixedOffset>::from_naive_utc_and_offset(today, utc);
    let mut oldest_path: Option<PathBuf> = None;
    for d in 1..=16 {
        let old_date = today_dt - ChronoDuration::days(30 - d);
        let old = dir
            .path()
            .join(format!("worker-{}.log", old_date.format("%Y%m%d")));
        if oldest_path.is_none() {
            oldest_path = Some(old.clone());
        }
        fs::write(&old, "old\n").unwrap();
        let f = OpenOptions::new().write(true).open(&old).unwrap();
        f.set_modified(to_system_time(today_dt - ChronoDuration::minutes(30 - d))).unwrap();
    }

    init_log(dir.path(), "info");
    Log::info("static-probe");
    Log::disable();

    let log_files: Vec<PathBuf> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.starts_with("worker-") && n.ends_with(".log")
        })
        .collect();
    assert_eq!(Log::KEEP_FILES, log_files.len());
    assert!(!oldest_path.unwrap().exists());
    let wrote_probe = log_files
        .iter()
        .any(|p| fs::read_to_string(p).unwrap_or_default().contains("static-probe"));
    assert!(wrote_probe, "today's worker-*.log must contain 'static-probe'");
}

#[test]
fn cpu_threads_bench_round_trips_through_the_cache() {
    let _why = br_testwhy::why!("documented: cpu-threads.json cache round-trips CpuThreadsBench results and returns None on corrupt JSON (14e8115, agents.md 3.3)");
    use br_worker::hosting::cpu_topology::{read_bench, write_bench};
    let dir = ScopedDir::new("cpu-threads");
    assert_eq!(None, read_bench(dir.path()));
    let b = br_contracts::CpuThreadsBench::from_runs(&[(2, 90.0), (4, 60.0), (8, 58.0)], 16)
        .expect("bench");
    write_bench(dir.path(), &b).expect("write");
    let back = read_bench(dir.path()).expect("read");
    assert_eq!(b, back);
    assert_eq!(Some(4), back.recommended_for(16));
    fs::write(DataPaths::cpu_threads_cache(dir.path()), "{not json").unwrap();
    assert_eq!(None, read_bench(dir.path()));
}
