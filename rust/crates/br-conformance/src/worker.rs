// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Worker harness (port of tests/BetterRecall.Worker.Tests/TestEnv.cs and the layout fixture in
//! EndToEndTests.cs): scratch folders under `BR_TEST_TMP`, synthetic model installs, staging the
//! built worker next to a stand-in `BetterRecall.Agent.exe`, and the agent end of the worker pipe
//! (used by `br-fake-agent` and `br-retrieval-harness`).

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use br_contracts::{
    BinaryFrame, DataPaths, FrameError, InstallLayout, PipeNames, Settings, WorkerRequest,
    WorkerResponse, to_json_string,
};
use br_core::{CancelSource, CancelToken, PipeStream};
use serde_json::{Value, json};
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::PCWSTR;

/// Env var naming the built install layout (BetterRecall.Agent.exe, worker\, ui\ ...).
pub const LAYOUT_ENV: &str = "BR_LAYOUT_DIR";

/// Repo checkout root (`rust\crates\br-conformance\..\..\..`).
pub fn repo_root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..");
    br_contracts::full_path(&p).unwrap_or(p)
}

/// The built layout to test against: `BR_LAYOUT_DIR`, else `<repo>\artifacts\dev` when it holds a
/// worker. `Err` carries the reason to print when a test skips.
pub fn layout_dir() -> Result<PathBuf, String> {
    let (dir, from) = match std::env::var_os(LAYOUT_ENV).filter(|v| !v.is_empty()) {
        Some(v) => (PathBuf::from(v), LAYOUT_ENV.to_string()),
        None => (
            repo_root().join("artifacts").join("dev"),
            "the default".to_string(),
        ),
    };
    if InstallLayout::full(&dir, InstallLayout::WORKER_EXE).is_file() {
        Ok(dir)
    } else {
        Err(format!(
            "no built layout: {} ({from}) has no {}; set {LAYOUT_ENV}",
            dir.display(),
            InstallLayout::WORKER_EXE
        ))
    }
}

/// Returns the layout dir, or prints why and returns from the calling test.
#[macro_export]
macro_rules! require_layout {
    () => {
        match $crate::worker::layout_dir() {
            Ok(d) => d,
            Err(why) => {
                eprintln!("skipped: {why}");
                return;
            }
        }
    };
}

/// `BR_TEST_TMP` (else the temp dir) plus `betterrecall-worker`.
pub fn test_root() -> PathBuf {
    let base = std::env::var_os("BR_TEST_TMP")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("betterrecall-worker")
}

/// A fresh folder `<tag>-<12 hex>` under [`test_root`]. The first call of a run sweeps folders
/// earlier runs left behind once they are 30 minutes old.
pub fn new_dir(tag: &str) -> PathBuf {
    static SWEEP: Once = Once::new();
    SWEEP.call_once(|| sweep_stale(Duration::from_secs(30 * 60)));
    let name = PipeNames::new_worker();
    let hex = &name[name.len() - 12..];
    let d = test_root().join(format!("{tag}-{hex}"));
    fs::create_dir_all(&d).expect("create test dir");
    d
}

/// [`new_dir`] that is deleted on drop (best effort: a child still holding a file leaves it to
/// the stale sweep).
pub fn scoped(tag: &str) -> ScopedDir {
    ScopedDir { path: new_dir(tag) }
}

pub struct ScopedDir {
    path: PathBuf,
}

impl ScopedDir {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedDir {
    fn drop(&mut self) {
        try_delete(&self.path);
    }
}

/// True for a folder name [`new_dir`] makes: `<tag>-` plus 12 lowercase hex digits.
pub fn is_test_dir_name(name: &str) -> bool {
    match name.rfind('-') {
        Some(dash) if dash > 0 => {
            let tail = &name[dash + 1..];
            tail.len() == 12 && tail.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }
        _ => false,
    }
}

fn try_delete(d: &Path) {
    if d.exists() {
        let _ = fs::remove_dir_all(d);
    }
}

fn sweep_stale(age: Duration) {
    let Ok(entries) = fs::read_dir(test_root()) else {
        return;
    };
    let cutoff = SystemTime::now() - age;
    for e in entries.flatten() {
        let name = e.file_name();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t <= cutoff);
        if e.path().is_dir() && is_test_dir_name(&name.to_string_lossy()) && old {
            try_delete(&e.path());
        }
    }
}

/// Synthetic model files and other worker test data (shared with br-worker's tests).
pub fn test_data_dir() -> PathBuf {
    repo_root()
        .join("tests")
        .join("fixtures")
        .join("worker")
}

pub fn data(file: &str) -> PathBuf {
    test_data_dir().join(file)
}

/// Writes `<home>\settings.json`: defaults with `inference.modelDir = <home>\models`, then `edit`.
pub fn write_settings(home: &Path, edit: impl FnOnce(&mut Settings)) {
    let mut s = Settings::default();
    s.inference.model_dir = home.join("models").to_string_lossy().into_owned();
    edit(&mut s);
    fs::create_dir_all(home).expect("create home");
    let json = to_json_string(&s).expect("serialize settings");
    fs::write(DataPaths::settings_file(home), json).expect("write settings.json");
}

fn copy_file(dir: &Path, src: &str, dst: &str) -> Value {
    fs::create_dir_all(dir).expect("create model dir");
    let to = dir.join(dst);
    fs::copy(data(src), &to).unwrap_or_else(|e| panic!("copy test data {src}: {e}"));
    let size = fs::metadata(&to).expect("stat model file").len();
    json!({ "file": dst, "size": size })
}

fn write_manifest(dir: &Path, manifest: &Value) {
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(manifest).expect("serialize manifest"),
    )
    .expect("write manifest.json");
}

/// Synthetic EmbeddingGemma-2-shaped model set: two text buckets, a vision tower and a fusion graph.
pub fn install_embedding_gemma(model_dir: &Path) {
    let name = "embeddinggemma-2";
    let dir = model_dir.join(name);
    let files = vec![
        copy_file(&dir, "sp.model", "tokenizer.model"),
        copy_file(&dir, "text_16.onnxt", "text_16.onnx"),
        copy_file(&dir, "text_32.onnxt", "text_32.onnx"),
        copy_file(&dir, "vision_28.onnxt", "vision_70.onnx"),
        copy_file(&dir, "fusion_28.onnxt", "fusion_70.onnx"),
    ];
    let mut ids = vec![300i64; 32];
    ids[0] = 2;
    ids[31] = 1;
    write_manifest(
        &dir,
        &json!({
            "name": name,
            "id": "synthetic/embeddinggemma-2",
            "revision": "syn1",
            "dim": 768,
            "tokenizer": { "file": "tokenizer.model", "addBos": true, "addEos": true, "bosId": 2, "eosId": 1, "padId": 0 },
            "prompts": { "query": "task: search result | query: {text}", "document": "title: none | text: {text}" },
            "text": [ { "file": "text_16.onnx", "seq": 16 }, { "file": "text_32.onnx", "seq": 32 } ],
            "vision": [ {
                "tokens": 70,
                "file": "vision_70.onnx",
                "height": 64,
                "width": 112,
                "output": "image_embeds",
                "fusion": { "file": "fusion_70.onnx", "inputIdsInput": "input_ids", "attentionMaskInput": "attention_mask", "inputIds": ids },
            } ],
            "files": files,
        }),
    );
}

pub fn install_nsfw(model_dir: &Path) {
    let name = "nsfw-filter";
    let dir = model_dir.join(name);
    let files = vec![
        copy_file(&dir, "nsfw.onnxt", "model.fp32.onnx"),
        copy_file(&dir, "nsfw.onnxt", "model.fp16.onnx"),
        copy_file(&dir, "nsfw.onnxt", "model.int8.onnx"),
    ];
    write_manifest(
        &dir,
        &json!({
            "name": name,
            "id": "synthetic/nsfw-filter",
            "precisions": ["fp32", "fp16", "int8"],
            "filter": {
                "file": "model.onnx",
                "input": "pixel_values",
                "cellsOutput": "cells",
                "frameOutput": "logits",
                "fit": [224, 224],
                "pad": [224, 224],
                "stride": 32,
                "thresholds": {
                    "fp32": { "nsfw": 0.7, "border": 0.8 },
                    "fp16": { "nsfw": 0.7, "border": 0.8 },
                    "int8": { "nsfw": 0.45, "border": 0.65 }
                }
            },
            "files": files,
        }),
    );
}

pub fn install_vad(model_dir: &Path) {
    copy_file(
        &model_dir.join("silero-vad"),
        "vad.onnxt",
        "silero_vad.onnx",
    );
}

/// Copies every file under `from` into `to`, keeping relative paths.
pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let dst = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_tree(&e.path(), &dst)?;
        } else {
            fs::copy(e.path(), &dst)?;
        }
    }
    Ok(())
}

/// Which worker files [`StagedInstall::stage`] copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerFiles {
    /// The exe and the VC++ runtime DLLs: enough for fake mode (the exe imports only system DLLs
    /// and VCRUNTIME140; ONNX Runtime and OpenVINO load on demand in real mode). Keeps the copy
    /// small on the scratch drive.
    FakeOnly,
    /// The whole worker folder (real mode: ONNX Runtime, OpenVINO, DirectML).
    All,
}

/// A scratch install: `<scratch>\install\BetterRecall.Agent.exe` (a stand-in agent) and
/// `<scratch>\install\worker\` (a copy of the built worker), so the worker's server-image check
/// passes for the right reason. Deleted on drop.
pub struct StagedInstall {
    scratch: ScopedDir,
    install: PathBuf,
}

impl StagedInstall {
    pub fn stage(
        tag: &str,
        worker_dir: &Path,
        agent_exe: &Path,
        files: WorkerFiles,
    ) -> io::Result<Self> {
        let scratch = scoped(tag);
        let install = scratch.path().join("install");
        let to = install.join("worker");
        match files {
            WorkerFiles::All => copy_tree(worker_dir, &to)?,
            WorkerFiles::FakeOnly => {
                fs::create_dir_all(&to)?;
                for e in fs::read_dir(worker_dir)? {
                    let e = e?;
                    let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                    let keep = n == "betterrecall.worker.exe"
                        || (n.ends_with(".dll")
                            && (n.starts_with("vcruntime140") || n.starts_with("msvcp140")));
                    if keep {
                        fs::copy(e.path(), to.join(e.file_name()))?;
                    }
                }
            }
        }
        fs::copy(
            agent_exe,
            InstallLayout::full(&install, InstallLayout::AGENT_EXE),
        )?;
        Ok(Self { scratch, install })
    }

    pub fn install_dir(&self) -> &Path {
        &self.install
    }

    pub fn scratch(&self) -> &Path {
        self.scratch.path()
    }

    pub fn agent_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install, InstallLayout::AGENT_EXE)
    }

    pub fn worker_exe(&self) -> PathBuf {
        InstallLayout::full(&self.install, InstallLayout::WORKER_EXE)
    }
}

/// A started child that is killed on drop unless it already exited.
pub struct ChildGuard {
    child: Child,
}

impl ChildGuard {
    pub fn new(child: Child) -> Self {
        Self { child }
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Waits up to `timeout`; `None` when the child is still running.
    pub fn wait_timeout(&mut self, timeout: Duration) -> Option<ExitStatus> {
        wait_timeout(&mut self.child, timeout)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Polls `child` until it exits or `timeout` elapses.
pub fn wait_timeout(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Some(st),
            Ok(None) if Instant::now() >= deadline => return None,
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
}

/// The agent end of a private worker pipe: single instance, overlapped, byte mode, remote
/// clients rejected, default DACL (like the C# `NamedPipeServerStream` the tests used). Every
/// operation shares one deadline.
pub struct WorkerServer {
    stream: PipeStream,
    _deadline: CancelSource,
    ct: CancelToken,
}

impl WorkerServer {
    /// Creates `\\.\pipe\<name>`; all I/O fails once `timeout` has passed since creation.
    pub fn create(name: &str, timeout: Duration) -> io::Result<Self> {
        let full: Vec<u16> = format!(r"\\.\pipe\{}", PipeNames::base(name))
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(full.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh overlapped pipe handle owned only by this stream.
        let stream = unsafe { PipeStream::from_raw_handle(handle) }?;
        let deadline = CancelSource::with_timeout(&CancelToken::none(), timeout);
        let ct = deadline.token();
        Ok(Self {
            stream,
            _deadline: deadline,
            ct,
        })
    }

    /// Waits for the worker to connect.
    pub fn accept(&self) -> io::Result<()> {
        self.stream.wait_for_connection(&self.ct)
    }

    /// Sends one request frame and reads the reply frame.
    pub fn send(
        &self,
        req: &WorkerRequest,
        payload: &[u8],
    ) -> io::Result<(WorkerResponse, Vec<u8>)> {
        let header = serde_json::to_vec(req).map_err(io::Error::other)?;
        let mut io = PipeIo {
            stream: &self.stream,
            ct: &self.ct,
        };
        BinaryFrame::write(&mut io, &header, payload).map_err(frame_err)?;
        loop {
            let (h, p) = BinaryFrame::read(&mut io)
                .map_err(frame_err)?
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "worker closed the pipe")
                })?;
            let resp: WorkerResponse = serde_json::from_slice(&h).map_err(io::Error::other)?;
            // The worker sends id-0 keepalives every 20 s while a request runs (worker_loop.rs);
            // the agent matches replies by id, so skip them here as well.
            if resp.id == 0 && req.id != 0 {
                continue;
            }
            return Ok((resp, p));
        }
    }

    pub fn close(&self) {
        self.stream.close();
    }
}

fn frame_err(e: FrameError) -> io::Error {
    match e {
        FrameError::Io(e) => e,
        other => io::Error::other(other),
    }
}

struct PipeIo<'a> {
    stream: &'a PipeStream,
    ct: &'a CancelToken,
}

impl Read for PipeIo<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf, None, self.ct)
    }
}

impl Write for PipeIo<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write_all(buf, None, self.ct)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
