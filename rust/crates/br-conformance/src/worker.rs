// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Worker harness (port of tests/BetterRecall.Worker.Tests/TestEnv.cs and the layout fixture in
//! EndToEndTests.cs): scratch folders under `BR_TEST_TMP`, synthetic model installs, staging the
//! built worker next to a stand-in `BetterRecall.Agent.exe`, and the agent end of the worker pipe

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

pub const LAYOUT_ENV: &str = "BR_LAYOUT_DIR";
pub const REQUIRE_LAYOUT_ENV: &str = "BR_REQUIRE_LAYOUT";

pub fn repo_root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..");
    br_contracts::full_path(&p).unwrap_or(p)
}

pub fn layout_dir() -> Result<PathBuf, String> {
    let (dir, from) = match std::env::var_os(LAYOUT_ENV).filter(|v| !v.is_empty()) {
        Some(v) => (PathBuf::from(v), LAYOUT_ENV.to_string()),
        None => (
            repo_root().join("artifacts").join("dev"),
            "the default".to_string(),
        ),
    };
    let worker = InstallLayout::full(&dir, InstallLayout::WORKER_EXE);
    if worker.is_file() {
        assert_layout_version(&dir, &worker);
        Ok(dir)
    } else {
        Err(format!(
            "no built layout: {} ({from}) has no {}; set {LAYOUT_ENV}",
            dir.display(),
            InstallLayout::WORKER_EXE
        ))
    }
}

pub fn exe_product_version(exe: &Path) -> Option<String> {
    let bytes = std::fs::read(exe).ok()?;
    let key: Vec<u8> = "ProductVersion\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let at = bytes.windows(key.len()).rposition(|w| w == key.as_slice())? + key.len();
    let value: Vec<u16> = bytes[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .skip_while(|&u| u == 0)
        .take_while(|&u| u != 0)
        .collect();
    (!value.is_empty()).then(|| String::from_utf16_lossy(&value))
}

pub fn assert_layout_version(layout: &Path, exe: &Path) {
    let want = env!("CARGO_PKG_VERSION");
    let got = exe_product_version(exe);
    assert!(
        got.as_deref() == Some(want),
        "stale layout: {} is version {} but the tests are {want}; rebuild it with python Scripts/dev_build.py \
         (or point {LAYOUT_ENV} at a fresh build)",
        layout.display(),
        got.as_deref().unwrap_or("unknown"),
    );
}

pub fn skip_without_layout(why: &str) {
    skip_or_fail(std::env::var(REQUIRE_LAYOUT_ENV).is_ok_and(|v| v.trim() == "1"), why);
}

pub fn skip_or_fail(required: bool, why: &str) {
    assert!(!required, "{REQUIRE_LAYOUT_ENV}=1 but {why}");
    let current = thread::current();
    let test = current.name().unwrap_or("a test");
    let _ = writeln!(io::stderr(), "br-conformance: skipped {test}: {why}");
}

#[macro_export]
macro_rules! require_layout {
    () => {
        match $crate::worker::layout_dir() {
            Ok(d) => d,
            Err(why) => {
                $crate::worker::skip_without_layout(&why);
                return;
            }
        }
    };
}

pub fn test_root() -> PathBuf {
    let base = std::env::var_os("BR_TEST_TMP")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("betterrecall-worker")
}

pub fn new_dir(tag: &str) -> PathBuf {
    static SWEEP: Once = Once::new();
    SWEEP.call_once(|| sweep_stale(Duration::from_secs(30 * 60)));
    let name = PipeNames::new_worker();
    let hex = &name[name.len() - 12..];
    let d = test_root().join(format!("{tag}-{hex}"));
    fs::create_dir_all(&d).expect("create test dir");
    d
}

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

pub fn test_data_dir() -> PathBuf {
    repo_root()
        .join("tests")
        .join("fixtures")
        .join("worker")
}

pub fn data(file: &str) -> PathBuf {
    test_data_dir().join(file)
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerFiles {
    FakeOnly,
    All,
}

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

pub struct WorkerServer {
    stream: PipeStream,
    _deadline: CancelSource,
    ct: CancelToken,
}

impl WorkerServer {
    pub fn create(name: &str, timeout: Duration) -> io::Result<Self> {
        let full: Vec<u16> = format!(r"\\.\pipe\{}", PipeNames::base(name))
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: full is a NUL-terminated UTF-16 pipe path alive across the call and security attributes are null.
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
        // SAFETY: handle is a valid owned overlapped named-pipe handle from CreateNamedPipeW, checked against INVALID_HANDLE_VALUE above.
        let stream = unsafe { PipeStream::from_raw_handle(handle) }?;
        let deadline = CancelSource::with_timeout(&CancelToken::none(), timeout);
        let ct = deadline.token();
        Ok(Self {
            stream,
            _deadline: deadline,
            ct,
        })
    }

    pub fn accept(&self) -> io::Result<()> {
        self.stream.wait_for_connection(&self.ct)
    }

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
