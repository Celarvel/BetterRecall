// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Fake agent for the worker tests (port of tests/BetterRecall.Worker.Tests/FakeAgent). Staged as
//! `<install>\BetterRecall.Agent.exe` so the worker's server-image check passes.
//!
//! `br-fake-agent <workerExe> <home> <out.txt> [--real] [--wav <path>] [--settings <json|@file>] [--space] [--measure]`
//!
//! Creates the private pipe, starts the worker, sends hello, embed_text (query + document),
//! embed_image (bgra8), transcribe, shutdown; writes every response header plus the worker exit
//! code to out.txt, one line each. `--settings` is handed to the worker on stdin
//! (`--settings-stdin`) as the agent's worker keys (sweep 4 C5). `--space` sends hello, bench,
//! embed_text and shutdown only, to see which embedder each reply names (sweep 4 A-M3).
//! `--measure` times start-up, hello, five text and three 1280x720 image embeds and one OCR read,
//! then reads the worker's memory and its CPU time over a 30 s idle window; no bench.

use std::fs;
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use br_conformance::worker::{WorkerServer, wait_timeout};
use br_contracts::{BinaryFrame, PipeNames, WorkerRequest, to_json_string};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetProcessTimes;

struct Args {
    worker_exe: String,
    home: String,
    out_file: String,
    real: bool,
    space: bool,
    measure: bool,
    wav: Option<String>,
    settings: Option<String>,
}

fn parse_args() -> Args {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        eprintln!(
            "usage: br-fake-agent <workerExe> <home> <out.txt> [--real] [--wav <path>] [--settings <json|@file>] [--space] [--measure]"
        );
        std::process::exit(2);
    }
    let mut r = Args {
        worker_exe: a[0].clone(),
        home: a[1].clone(),
        out_file: a[2].clone(),
        real: false,
        space: false,
        measure: false,
        wav: None,
        settings: None,
    };
    let mut i = 3;
    while i < a.len() {
        match a[i].as_str() {
            "--real" => r.real = true,
            "--space" => r.space = true,
            "--measure" => r.measure = true,
            "--wav" if i + 1 < a.len() => {
                i += 1;
                r.wav = Some(a[i].clone());
            }
            "--settings" if i + 1 < a.len() => {
                i += 1;
                let v = &a[i];
                // @file: JSON that a shell would mangle.
                r.settings = Some(match v.strip_prefix('@') {
                    Some(path) => fs::read_to_string(path).unwrap_or_else(|e| {
                        eprintln!("cannot read {path}: {e}");
                        std::process::exit(2);
                    }),
                    None => v.clone(),
                });
            }
            _ => {}
        }
        i += 1;
    }
    r
}

struct Session<'a> {
    server: &'a WorkerServer,
    lines: &'a mut Vec<String>,
    out_file: &'a str,
    timed: bool,
    id: i64,
}

impl Session<'_> {
    fn send(&mut self, mut r: WorkerRequest, payload: &[u8]) -> io::Result<()> {
        self.id += 1;
        r.id = self.id;
        let sw = Instant::now();
        let (resp, p) = self.server.send(&r, payload)?;
        let ms = sw.elapsed().as_millis();
        let head = to_json_string(&resp).map_err(io::Error::other)?;
        self.lines.push(if self.timed {
            format!("{head} payload={} ms={ms}", p.len())
        } else {
            format!("{head} payload={}", p.len())
        });
        // Partial results survive a kill (a hung worker in a timed-out test).
        write_lines(self.out_file, self.lines);
        Ok(())
    }
}

/// Writes `lines` CRLF-terminated (like .NET `File.WriteAllLines`).
fn write_lines(path: &str, lines: &[String]) {
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    fs::write(path, text).expect("write out file");
}

fn req(op: &str) -> WorkerRequest {
    WorkerRequest {
        op: op.to_string(),
        ..Default::default()
    }
}

fn embed_text(text: &str, kind: &str) -> WorkerRequest {
    WorkerRequest {
        text: Some(text.to_string()),
        kind: Some(kind.to_string()),
        ..req("embed_text")
    }
}

fn bgra(op: &str, w: i32, h: i32, nsfw: Option<f64>) -> WorkerRequest {
    WorkerRequest {
        format: Some("bgra8".to_string()),
        width: Some(w),
        height: Some(h),
        stride: Some(w * 4),
        nsfw,
        ..req(op)
    }
}

fn transcribe() -> WorkerRequest {
    WorkerRequest {
        format: Some("f32".to_string()),
        sample_rate: Some(16000),
        channels: Some(1),
        source: Some("mic".to_string()),
        language: Some("auto".to_string()),
        ..req("transcribe")
    }
}

fn main() {
    let args = parse_args();
    let name = PipeNames::new_worker();
    let long = args.real || args.measure;
    let timeout = if long {
        Duration::from_secs(30 * 60)
    } else {
        Duration::from_secs(60)
    };
    let server = match WorkerServer::create(&name, timeout) {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::write(&args.out_file, format!("agent error: pipe create: {e}\r\n"));
            std::process::exit(1);
        }
    };
    let started = Instant::now();
    let mut cmd = Command::new(&args.worker_exe);
    cmd.args(["--pipe", &name, "--home", &args.home]);
    if args.settings.is_some() {
        cmd.arg("--settings-stdin").stdin(Stdio::piped());
    }
    let mut worker = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::write(
                &args.out_file,
                format!("agent error: worker start: {e}\r\n"),
            );
            std::process::exit(1);
        }
    };
    if let Some(s) = &args.settings
        && let Some(mut stdin) = worker.stdin.take()
    {
        let _ = stdin.write_all(s.as_bytes());
        // Dropping stdin closes it: the worker reads to end of input.
    }

    let mut lines = Vec::new();
    if let Err(e) = run(&args, &server, &mut worker, started, &mut lines) {
        lines.push(format!("agent error: {:?}: {e}", e.kind()));
    }
    let wait = if long {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(15)
    };
    let status = match wait_timeout(&mut worker, wait) {
        Some(st) => st,
        None => {
            let _ = worker.kill();
            lines.push("worker killed".to_string());
            worker.wait().expect("wait for killed worker")
        }
    };
    lines.push(format!("exit={}", status.code().unwrap_or(-1)));
    write_lines(&args.out_file, &lines);
}

fn run(
    args: &Args,
    server: &WorkerServer,
    worker: &mut Child,
    started: Instant,
    lines: &mut Vec<String>,
) -> io::Result<()> {
    server.accept()?;
    let timed = args.real || args.measure;
    if args.measure {
        lines.push(format!(
            "measure connect_ms={}",
            started.elapsed().as_millis()
        ));
    }
    let mut s = Session {
        server,
        lines,
        out_file: &args.out_file,
        timed,
        id: 0,
    };
    if args.measure {
        s.send(req("hello"), &[])?;
        s.lines.push(format!(
            "measure hello_done_ms={}",
            started.elapsed().as_millis()
        ));
        for text in [
            "quarterly sales figures",
            "meeting notes from monday",
            "invoice 2026 total",
            "holiday photos beach",
            "rust port plan",
        ] {
            s.send(embed_text(text, "query"), &[])?;
        }
        let (mw, mh) = (1280, 720);
        let img: Vec<u8> = (0..(mw * mh * 4) as usize)
            .map(|i| ((i.wrapping_mul(31)) ^ (i >> 9)) as u8)
            .collect();
        for _ in 0..3 {
            s.send(bgra("embed_image", mw, mh, Some(0.8)), &img)?;
        }
        s.send(bgra("ocr", mw, mh, None), &img)?;
        let h = HANDLE(worker.as_raw_handle());
        let (ws, peak, private) = memory_mb(h);
        let cpu0 = cpu_seconds(h);
        s.lines.push(format!(
            "measure ws_mb={ws:.1} peak_ws_mb={peak:.1} private_mb={private:.1} cpu_s={cpu0:.2}"
        ));
        let idle = Instant::now();
        std::thread::sleep(Duration::from_secs(30));
        let cpu1 = cpu_seconds(h);
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let idle_ms = (cpu1 - cpu0) * 1000.0;
        let pct = idle_ms / idle.elapsed().as_secs_f64() / 1000.0 / cpus * 100.0;
        let (ws_after, _, _) = memory_mb(h);
        s.lines.push(format!(
            "measure idle_cpu_pct={pct:.3} idle_cpu_ms={idle_ms:.0} ws_after_idle_mb={ws_after:.1}"
        ));
        s.send(req("shutdown"), &[])?;
    } else if args.space {
        s.send(req("hello"), &[])?;
        s.send(req("bench"), &[])?;
        s.send(embed_text("hello world", "document"), &[])?;
        s.send(req("shutdown"), &[])?;
    } else if !args.real {
        s.send(req("hello"), &[])?;
        s.send(embed_text("hello world", "query"), &[])?;
        s.send(embed_text("hello world", "document"), &[])?;
        let img: Vec<u8> = (0..64 * 32 * 4)
            .map(|i: usize| i.wrapping_mul(7) as u8)
            .collect();
        s.send(bgra("embed_image", 64, 32, Some(0.8)), &img)?;
        let pcm: Vec<f32> = (0..16000).map(|i| 0.1 * (i as f32 * 0.05).sin()).collect();
        s.send(transcribe(), &BinaryFrame::floats_to_bytes(&pcm))?;
        s.send(req("shutdown"), &[])?;
    } else {
        s.send(req("hello"), &[])?;
        s.send(req("bench"), &[])?;
        s.send(embed_text("quarterly sales figures", "query"), &[])?;
        s.send(
            embed_text(
                "Tabelle mit Umsatzzahlen für das dritte Quartal",
                "document",
            ),
            &[],
        )?;
        let (w, h) = (1280usize, 720usize);
        let mut img = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                let grid = x % 64 == 0 || y % 48 == 0;
                let block = (x / 160 + y / 120) % 3 == 0;
                let r = if grid {
                    30
                } else if block {
                    220
                } else {
                    x * 255 / w
                };
                let g = if grid {
                    30
                } else if block {
                    230
                } else {
                    y * 255 / h
                };
                let b = if grid {
                    30
                } else if block {
                    240
                } else {
                    (x + y) % 256
                };
                img[o] = b as u8;
                img[o + 1] = g as u8;
                img[o + 2] = r as u8;
                img[o + 3] = 255;
            }
        }
        s.send(bgra("embed_image", w as i32, h as i32, Some(0.8)), &img)?;
        if let Some(wav) = args.wav.as_deref().filter(|p| !p.trim().is_empty()) {
            let samples = read_wav16(Path::new(wav))?;
            let payload = BinaryFrame::floats_to_bytes(&samples);
            s.send(transcribe(), &payload)?;
            s.send(transcribe(), &payload)?;
        }
        s.send(transcribe(), &BinaryFrame::floats_to_bytes(&[0f32; 16000]))?;
        s.send(req("shutdown"), &[])?;
    }
    Ok(())
}

/// (working set, peak working set, private bytes) in MiB.
fn memory_mb(h: HANDLE) -> (f64, f64, f64) {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            h,
            (&raw mut c).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    if ok.is_err() {
        return (0.0, 0.0, 0.0);
    }
    let mb = |b: usize| b as f64 / 1_048_576.0;
    (
        mb(c.WorkingSetSize),
        mb(c.PeakWorkingSetSize),
        mb(c.PrivateUsage),
    )
}

/// Kernel + user CPU time in seconds.
fn cpu_seconds(h: HANDLE) -> f64 {
    let (mut create, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) }.is_err() {
        return 0.0;
    }
    let t = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64;
    (t(kernel) + t(user)) / 10_000_000.0
}

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Reads a 16 kHz mono 16-bit PCM WAV as floats in [-1, 1).
fn read_wav16(path: &Path) -> io::Result<Vec<f32>> {
    let b = fs::read(path)?;
    if b.len() < 12 {
        return Err(bad("File too short for WAV header.".into()));
    }
    if &b[0..4] != b"RIFF" {
        return Err(bad("Not a RIFF file.".into()));
    }
    if &b[8..12] != b"WAVE" {
        return Err(bad("Not a WAVE file.".into()));
    }
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let (mut format, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    let mut has_fmt = false;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let size = u32_at(pos + 4) as usize;
        let body = pos + 8;
        if id == b"fmt " {
            if size < 16 || body + 16 > b.len() {
                return Err(bad(format!("'fmt ' chunk too small: {size}")));
            }
            format = u16_at(body);
            channels = u16_at(body + 2);
            rate = u32_at(body + 4);
            bits = u16_at(body + 14);
            has_fmt = true;
        } else if id == b"data" {
            let end = (body + size).min(b.len());
            data = Some(&b[body..end]);
        }
        pos = body + size + (size & 1);
    }
    if !has_fmt {
        return Err(bad("Missing 'fmt ' chunk in WAV.".into()));
    }
    let Some(data) = data else {
        return Err(bad("Missing 'data' chunk in WAV.".into()));
    };
    if format != 1 || bits != 16 || channels != 1 || rate != 16000 {
        return Err(bad(format!(
            "Expected PCM format 1, 16 bits, 1 channel, 16000 Hz, but got format={format}, bits={bits}, channels={channels}, rate={rate}."
        )));
    }
    Ok(data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
        .collect())
}
