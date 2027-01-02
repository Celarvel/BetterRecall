// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Integration tests for `br-fetch` (stage I3) against a local loopback HTTP server.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use br_fetch::{
    Catalog, CatalogFile, Component, ComponentState, Downloader, FetchError, FetchProgress,
    InstallOptions, ModelSet, NoFetchProgress, install_components, installed_state,
    remove_components, remove_components_from_catalog,
};
use br_fetch::{Backend, HardwareProfile, Selection, prune_unwanted, remove_old_models};
use sha2::{Digest, Sha256};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let path = base.join(format!("i3-fetch-{label}-{pid}-{id}"));
        fs::create_dir_all(&path).expect("create test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    path: String,
    range: Option<String>,
    user_agent: Option<String>,
}

#[derive(Default)]
struct ServerConfig {
    files: HashMap<String, Vec<u8>>,
    redirects: HashMap<String, String>,
    ignore_range: bool,
    cut_after: Option<usize>,
    fail_500_remaining: usize,
    fail_503_remaining: usize,
    fail_429_remaining: usize,
    bad_range_remaining: usize,
    cut_next: Option<usize>,
    requests: Vec<RecordedRequest>,
}

struct LocalHttpServer {
    addr: String,
    config: Arc<Mutex<ServerConfig>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalHttpServer {
    fn start(files: HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let addr = format!("127.0.0.1:{port}");
        let config = Arc::new(Mutex::new(ServerConfig {
            files,
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));

        let cfg_clone = Arc::clone(&config);
        let stop_clone = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_clone.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = incoming {
                    handle_conn(stream, &cfg_clone);
                }
            }
        });

        Self {
            addr,
            config,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    fn url(&self, path: &str) -> String {
        let clean = path.trim_start_matches('/');
        format!("http://{}/{clean}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.config.lock().unwrap().requests.clone()
    }
}

impl Drop for LocalHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, config: &Arc<Mutex<ServerConfig>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let path = req_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();

    let mut range: Option<String> = None;
    let mut user_agent: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("user-agent") {
                user_agent = Some(v.trim().to_string());
            }
        }
    }

    let (redirect, fail_500, fail_503, file_data, ignore_range, cut_after, bad_range) = {
        let mut cfg = config.lock().unwrap();
        let bad_range = if range.is_some() && cfg.bad_range_remaining > 0 {
            cfg.bad_range_remaining -= 1;
            true
        } else {
            false
        };
        let cut_after = if bad_range { None } else { cfg.cut_next.take().or(cfg.cut_after) };
        cfg.requests.push(RecordedRequest {
            path: path.clone(),
            range: range.clone(),
            user_agent,
        });
        let fail_500 = if cfg.fail_500_remaining > 0 {
            cfg.fail_500_remaining -= 1;
            true
        } else {
            false
        };
        let fail_503 = if cfg.fail_503_remaining > 0 {
            cfg.fail_503_remaining -= 1;
            true
        } else {
            false
        };
        if cfg.fail_429_remaining > 0 {
            cfg.fail_429_remaining -= 1;
            let _ = write!(
                stream,
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            return;
        }
        let redirect = cfg.redirects.get(&path).cloned();
        let file_data = cfg.files.get(&path).cloned();
        (
            redirect,
            fail_500,
            fail_503,
            file_data,
            cfg.ignore_range,
            cut_after,
            bad_range,
        )
    };

    if fail_500 {
        let _ = write!(
            stream,
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }

    if fail_503 {
        let _ = write!(
            stream,
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }

    if let Some(target) = redirect {
        let _ = write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }

    let Some(data) = file_data else {
        let _ = write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    };

    if bad_range {
        let _ = write!(
            stream,
            "HTTP/1.1 206 Partial Content
Content-Range: bytes 0-{}/{}
Content-Length: {}
Connection: close

",
            data.len() - 1,
            data.len(),
            data.len()
        );
        let _ = stream.write_all(&data);
        return;
    }

    let (status_line, slice, extra_header) = if !ignore_range
        && let Some(ref r) = range
        && let Some(start_str) = r.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-'))
        && let Ok(start) = start_str.parse::<usize>()
    {
        if start >= data.len() {
            let _ = write!(
                stream,
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                data.len()
            );
            return;
        }
        let end = data.len() - 1;
        (
            "HTTP/1.1 206 Partial Content",
            &data[start..],
            format!("Content-Range: bytes {start}-{end}/{}\r\n", data.len()),
        )
    } else {
        ("HTTP/1.1 200 OK", data.as_slice(), String::new())
    };

    let _ = write!(
        stream,
        "{status_line}\r\n{extra_header}Content-Length: {}\r\nConnection: close\r\n\r\n",
        slice.len()
    );
    let to_send = match cut_after {
        Some(n) => &slice[..n.min(slice.len())],
        None => slice,
    };
    let _ = stream.write_all(to_send);
    let _ = stream.flush();
}

struct RecordingProgress {
    total: AtomicU64,
    sum: AtomicU64,
    files: Mutex<Vec<String>>,
}

impl RecordingProgress {
    fn new() -> Self {
        Self {
            total: AtomicU64::new(0),
            sum: AtomicU64::new(0),
            files: Mutex::new(Vec::new()),
        }
    }
}

impl FetchProgress for RecordingProgress {
    fn total(&self, bytes: u64) {
        self.total.store(bytes, Ordering::SeqCst);
    }
    fn bytes(&self, delta: u64) {
        self.sum.fetch_add(delta, Ordering::SeqCst);
    }
    fn file(&self, rel_path: &str) {
        self.files.lock().unwrap().push(rel_path.to_string());
    }
}

fn make_test_catalog(base_url: &str, components: Vec<Component>) -> Catalog {
    let rev = "0123456789abcdef0123456789abcdef01234567";
    let cat = Catalog {
        repo: "test/models".to_string(),
        revision: rev.to_string(),
        base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
        components,
    };
    cat.validate().expect("test catalog must validate");
    cat.with_base_url_for_test(base_url)
}

fn catalog_file(path: &str, data: &[u8]) -> CatalogFile {
    CatalogFile {
        path: path.to_string(),
        size: data.len() as u64,
        sha256: sha256_hex(data),
        backend: None,
    }
}

#[test]
fn catalog_embedded_validates_and_bad_catalogs_rejected() {
    let _why = br_testwhy::why!("documented: embedded model catalog pins Full/Minimal/Lite sets without retired NSFW models and rejects traversal, http, bad SHA-256, or missing manifest (agents.md 3.9)");
    let cat = Catalog::embedded().expect("embedded catalog must parse");
    assert_eq!(cat.components_for(ModelSet::Minimal).len(), 5);
    assert_eq!(cat.components_for(ModelSet::Full).len(), 10, "every Whisper size is part of Full for the benchmark");
    let lite: Vec<&str> = cat
        .components_for(ModelSet::Lite)
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert!(lite.contains(&"ocr"));
    assert!(lite.contains(&"nsfw-filter"));
    assert!(lite.contains(&"adult-text"));
    assert!(lite.iter().all(|id| ["ocr", "nsfw-filter", "adult-text", br_fetch::LITE_EMBEDDER].contains(id)));

    let minimal_ids: Vec<&str> = cat
        .components_for(ModelSet::Minimal)
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(
        minimal_ids,
        vec![
            "embeddinggemma-2",
            "nsfw-filter",
            "adult-text",
            "ocr",
            "ner"
        ]
    );
    assert!(cat.component("nsfw-classifier").is_none());
    assert!(cat.component("nsfw-detector").is_none());

    let full_ids: Vec<&str> = cat
        .components_for(ModelSet::Full)
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert!(full_ids.contains(&"siglip2-base"));
    assert!(full_ids.contains(&"whisper-large-v3-turbo"));
    assert!(full_ids.contains(&"silero-vad"));

    let rev = "893eb2c63a11443e9f5061745c69ecbd5e1bd16a";
    let good_hash = sha256_hex(b"{}");

    let bad_path = format!(
        r#"{{"repo":"a/b","revision":"{rev}","baseUrl":"https://huggingface.co/a/b/resolve/{rev}/","components":[{{"id":"c","sets":["full"],"bytes":2,"files":[{{"path":"../evil","size":2,"sha256":"{good_hash}"}},{{"path":"manifest.json","size":2,"sha256":"{good_hash}"}}]}}]}}"#
    );
    assert!(matches!(
        Catalog::from_json(&bad_path).expect_err(".. path rejected"),
        FetchError::Catalog(_)
    ));

    let bad_base = format!(
        r#"{{"repo":"a/b","revision":"{rev}","baseUrl":"http://huggingface.co/a/b/resolve/{rev}/","components":[{{"id":"c","sets":["full"],"bytes":2,"files":[{{"path":"manifest.json","size":2,"sha256":"{good_hash}"}}]}}]}}"#
    );
    assert!(matches!(
        Catalog::from_json(&bad_base).expect_err("http base rejected"),
        FetchError::Catalog(_)
    ));

    let bad_hash = format!(
        r#"{{"repo":"a/b","revision":"{rev}","baseUrl":"https://huggingface.co/a/b/resolve/{rev}/","components":[{{"id":"c","sets":["full"],"bytes":2,"files":[{{"path":"manifest.json","size":2,"sha256":"deadbeef"}}]}}]}}"#
    );
    assert!(matches!(
        Catalog::from_json(&bad_hash).expect_err("short hash rejected"),
        FetchError::Catalog(_)
    ));

    let no_manifest = format!(
        r#"{{"repo":"a/b","revision":"{rev}","baseUrl":"https://huggingface.co/a/b/resolve/{rev}/","components":[{{"id":"c","sets":["full"],"bytes":2,"files":[{{"path":"model.onnx","size":2,"sha256":"{good_hash}"}}]}}]}}"#
    );
    assert!(matches!(
        Catalog::from_json(&no_manifest).expect_err("missing manifest rejected"),
        FetchError::Catalog(_)
    ));
}

#[test]
fn download_verifies_renames_and_rejects_bad_bytes_or_size() {
    let _why = br_testwhy::why!("documented: downloads verify exact byte size and SHA-256 on .part before rename and delete .part on mismatch (agents.md 2.6)");
    let dir = TestDir::new("verify");
    let good_bytes = b"hello-betterrecall-model-weights".to_vec();
    let good_hash = sha256_hex(&good_bytes);
    let mut wrong_bytes = good_bytes.clone();
    wrong_bytes[0] ^= 0xFF;

    let mut files = HashMap::new();
    files.insert("/good.bin".to_string(), good_bytes.clone());
    files.insert("/wrong.bin".to_string(), wrong_bytes);
    files.insert("/short.bin".to_string(), b"short".to_vec());
    let server = LocalHttpServer::start(files);
    let dl = Downloader::new().with_retry_delays(vec![Duration::from_millis(10)]);

    let dest = dir.path().join("good.bin");
    dl.download_file(
        &server.url("/good.bin"),
        &dest,
        good_bytes.len() as u64,
        &good_hash,
        &NoFetchProgress,
        &|| false,
    )
    .expect("good download");
    assert_eq!(fs::read(&dest).unwrap(), good_bytes);
    assert!(!dir.path().join("good.bin.part").exists());

    let reqs = server.requests();
    assert_eq!(
        reqs[0].user_agent.as_deref(),
        Some(format!("BetterRecall/{}", env!("CARGO_PKG_VERSION")).as_str())
    );

    let wrong_dest = dir.path().join("wrong.bin");
    let err = dl
        .download_file(
            &server.url("/wrong.bin"),
            &wrong_dest,
            good_bytes.len() as u64,
            &good_hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect_err("wrong bytes must fail");
    assert!(matches!(err, FetchError::Verify { .. }));
    assert!(!wrong_dest.exists());
    assert!(!dir.path().join("wrong.bin.part").exists());

    let short_dest = dir.path().join("short.bin");
    let err = dl
        .download_file(
            &server.url("/short.bin"),
            &short_dest,
            good_bytes.len() as u64,
            &good_hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect_err("wrong size must fail");
    assert!(matches!(err, FetchError::Verify { .. }));
    assert!(!short_dest.exists());
    assert!(!dir.path().join("short.bin.part").exists());
}

#[test]
fn resume_with_range_and_fallback_when_range_ignored() {
    let _why = br_testwhy::why!("documented: interrupted transfers keep .part and resume with Range, falling back to full 200 if Range is ignored (agents.md 2.6)");
    let dir = TestDir::new("resume");
    let payload: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
    let hash = sha256_hex(&payload);

    let mut files = HashMap::new();
    files.insert("/model.bin".to_string(), payload.clone());
    let server = LocalHttpServer::start(files);
    server.config.lock().unwrap().cut_after = Some(5_000);

    let no_retry = Downloader::new().with_retry_delays(vec![]);
    let dest = dir.path().join("model.bin");
    let err = no_retry
        .download_file(
            &server.url("/model.bin"),
            &dest,
            payload.len() as u64,
            &hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect_err("cut transfer must fail");
    assert!(matches!(err, FetchError::Io { .. }));
    assert!(!dest.exists());
    assert_eq!(
        fs::metadata(dir.path().join("model.bin.part")).unwrap().len(),
        5_000
    );

    server.config.lock().unwrap().cut_after = None;
    no_retry
        .download_file(
            &server.url("/model.bin"),
            &dest,
            payload.len() as u64,
            &hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect("resume must succeed");
    assert_eq!(fs::read(&dest).unwrap(), payload);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].range.as_deref(), Some("bytes=5000-"));

    let dest2 = dir.path().join("model2.bin");
    fs::write(dir.path().join("model2.bin.part"), &payload[..4_000]).unwrap();
    server.config.lock().unwrap().ignore_range = true;
    no_retry
        .download_file(
            &server.url("/model.bin"),
            &dest2,
            payload.len() as u64,
            &hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect("200 fallback must succeed");
    assert_eq!(fs::read(&dest2).unwrap(), payload);
    assert!(!dir.path().join("model2.bin.part").exists());
}

#[test]
fn retry_on_500_and_fail_immediately_on_404() {
    let _why = br_testwhy::why!("documented: transient 5xx responses retry with backoff while 404 fails immediately without retry (agents.md 2.6)");
    let dir = TestDir::new("retry");
    let payload = b"retry-payload-ok".to_vec();
    let hash = sha256_hex(&payload);

    let mut files = HashMap::new();
    files.insert("/ok.bin".to_string(), payload.clone());
    let server = LocalHttpServer::start(files);
    server.config.lock().unwrap().fail_500_remaining = 1;

    let dl = Downloader::new().with_retry_delays(vec![
        Duration::from_millis(10),
        Duration::from_millis(10),
        Duration::from_millis(10),
    ]);

    let dest = dir.path().join("ok.bin");
    dl.download_file(
        &server.url("/ok.bin"),
        &dest,
        payload.len() as u64,
        &hash,
        &NoFetchProgress,
        &|| false,
    )
    .expect("500 once then 200 must succeed");
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert_eq!(server.requests().len(), 2);

    let missing_dest = dir.path().join("missing.bin");
    let err = dl
        .download_file(
            &server.url("/does-not-exist"),
            &missing_dest,
            10,
            &hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect_err("404 must fail");
    assert!(matches!(err, FetchError::Http { status: 404, .. }));
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn redirect_followed_and_non_loopback_http_redirect_refused() {
    let _why = br_testwhy::why!("documented: redirects follow allowed targets and refuse non-loopback http:// URLs (agents.md 2.6)");
    let dir = TestDir::new("redirect");
    let payload = b"redirected-bytes".to_vec();
    let hash = sha256_hex(&payload);

    let mut files = HashMap::new();
    files.insert("/cdn/file.bin".to_string(), payload.clone());
    let server = LocalHttpServer::start(files);
    {
        let mut cfg = server.config.lock().unwrap();
        cfg.redirects
            .insert("/resolve/file.bin".to_string(), "/cdn/file.bin".to_string());
        cfg.redirects.insert(
            "/evil/file.bin".to_string(),
            "http://example.com/file.bin".to_string(),
        );
    }

    let dl = Downloader::new().with_retry_delays(vec![]);
    let dest = dir.path().join("file.bin");
    dl.download_file(
        &server.url("/resolve/file.bin"),
        &dest,
        payload.len() as u64,
        &hash,
        &NoFetchProgress,
        &|| false,
    )
    .expect("redirect to local path must succeed");
    assert_eq!(fs::read(&dest).unwrap(), payload);

    let bad_dest = dir.path().join("evil.bin");
    let err = dl
        .download_file(
            &server.url("/evil/file.bin"),
            &bad_dest,
            payload.len() as u64,
            &hash,
            &NoFetchProgress,
            &|| false,
        )
        .expect_err("redirect to non-loopback http:// must be refused");
    assert!(matches!(err, FetchError::Http { status: 302, .. }));
    assert!(!bad_dest.exists());
}

#[test]
fn cancel_mid_file_leaves_part_and_next_call_resumes() {
    let _why = br_testwhy::why!("90227da: cancelling mid-download must stop promptly, leave .part on disk, and let the next call resume with Range (agents.md 2.6, 5)");
    struct CancelAfterFirstChunk {
        cancel: Arc<AtomicBool>,
    }
    impl FetchProgress for CancelAfterFirstChunk {
        fn total(&self, _bytes: u64) {}
        fn bytes(&self, delta: u64) {
            if delta > 0 {
                self.cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    let dir = TestDir::new("cancel");
    let payload: Vec<u8> = (0..2_500_000).map(|i| (i % 251) as u8).collect();
    let hash = sha256_hex(&payload);

    let mut files = HashMap::new();
    files.insert("/big.bin".to_string(), payload.clone());
    let server = LocalHttpServer::start(files);
    let dl = Downloader::new().with_retry_delays(vec![]);

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let prog = CancelAfterFirstChunk {
        cancel: Arc::clone(&cancel_flag),
    };
    let dest = dir.path().join("big.bin");
    let err = dl
        .download_file(
            &server.url("/big.bin"),
            &dest,
            payload.len() as u64,
            &hash,
            &prog,
            &|| cancel_flag.load(Ordering::SeqCst),
        )
        .expect_err("must cancel mid-file");
    assert!(matches!(err, FetchError::Cancelled));
    assert!(!dest.exists());
    let part_len = fs::metadata(dir.path().join("big.bin.part")).unwrap().len();
    assert!(part_len > 0 && part_len < payload.len() as u64);

    dl.download_file(
        &server.url("/big.bin"),
        &dest,
        payload.len() as u64,
        &hash,
        &NoFetchProgress,
        &|| false,
    )
    .expect("resume after cancel must succeed");
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert!(!dir.path().join("big.bin.part").exists());
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[1].range.as_deref(),
        Some(format!("bytes={part_len}-").as_str())
    );
}

#[test]
fn connection_refused_gives_offline() {
    let _why = br_testwhy::why!("documented: first-attempt connection failure returns FetchError::Offline rather than a transfer error (agents.md 2.6)");
    let dir = TestDir::new("offline");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind temp port");
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);

    let dl = Downloader::new().with_retry_delays(vec![Duration::from_millis(10)]);
    let err = dl
        .download_file(
            &format!("http://127.0.0.1:{closed_port}/model.bin"),
            &dir.path().join("model.bin"),
            10,
            &sha256_hex(b"0123456789"),
            &NoFetchProgress,
            &|| false,
        )
        .expect_err("closed port must fail");
    assert!(matches!(err, FetchError::Offline));
}

#[test]
fn install_components_skips_good_writes_manifest_last_checks_space_and_progress() {
    let _why = br_testwhy::why!("documented: install_components checks free space +5%, skips verified files, and fetches manifest.json last (agents.md 2.6, 3.9)");
    let dir = TestDir::new("install-components");
    let models_dir = dir.path().join("models");

    let existing_bytes = b"already-present-weights".to_vec();
    let new_bytes = b"fresh-weights-to-fetch-1234567890".to_vec();
    let manifest_bytes = br#"{"id":"comp-a","version":1}"#.to_vec();

    let comp = Component {
        id: "comp-a".to_string(),
        sets: vec!["full".to_string(), "minimal".to_string()],
        bytes: (existing_bytes.len() + new_bytes.len() + manifest_bytes.len()) as u64,
        files: vec![
            catalog_file("manifest.json", &manifest_bytes),
            catalog_file("existing.bin", &existing_bytes),
            catalog_file("new.bin", &new_bytes),
        ],
    };

    let mut files = HashMap::new();
    files.insert("/comp-a/existing.bin".to_string(), existing_bytes.clone());
    files.insert("/comp-a/new.bin".to_string(), new_bytes.clone());
    files.insert("/comp-a/manifest.json".to_string(), manifest_bytes.clone());
    let server = LocalHttpServer::start(files);
    let catalog = make_test_catalog(&server.base_url(), vec![comp]);

    fs::create_dir_all(models_dir.join("comp-a")).unwrap();
    fs::write(models_dir.join("comp-a").join("existing.bin"), &existing_bytes).unwrap();

    let comps = catalog.components_for(ModelSet::Minimal);
    let low_space_opts = InstallOptions::for_catalog(&catalog)
        .with_downloader(Downloader::new().with_retry_delays(vec![]))
        .with_free_space(|_| Ok(10));
    let err = install_components(&models_dir, &comps, &low_space_opts, &NoFetchProgress, &|| false)
        .expect_err("low space must fail");
    assert!(matches!(err, FetchError::NotEnoughSpace { .. }));
    assert!(server.requests().is_empty());

    let progress = RecordingProgress::new();
    let ok_opts = InstallOptions::for_catalog(&catalog)
        .with_downloader(Downloader::new().with_retry_delays(vec![]))
        .with_free_space(|_| Ok(1_000_000));
    let report = install_components(&models_dir, &comps, &ok_opts, &progress, &|| false)
        .expect("install_components");

    let expected_fetched = (new_bytes.len() + manifest_bytes.len()) as u64;
    assert_eq!(report.skipped_files, 1);
    assert_eq!(report.downloaded_files, 2);
    assert_eq!(report.bytes_downloaded, expected_fetched);
    assert_eq!(progress.total.load(Ordering::SeqCst), expected_fetched);
    assert_eq!(progress.sum.load(Ordering::SeqCst), expected_fetched);

    let req_paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(req_paths, vec!["/comp-a/new.bin", "/comp-a/manifest.json"]);
    assert_eq!(
        *progress.files.lock().unwrap(),
        vec![
            "comp-a/new.bin".to_string(),
            "comp-a/manifest.json".to_string(),
        ]
    );
}

#[test]
fn remove_components_refuses_unknown_id_and_deletes_only_catalog_folders() {
    let _why = br_testwhy::why!("documented: remove_components refuses unknown or traversal IDs and only deletes cataloged model folders (agents.md 3.9)");
    let dir = TestDir::new("remove");
    let models_dir = dir.path().join("models");
    fs::create_dir_all(models_dir.join("silero-vad")).unwrap();
    fs::write(models_dir.join("silero-vad").join("file.onnx"), b"x").unwrap();
    fs::create_dir_all(models_dir.join("user-custom")).unwrap();
    fs::write(models_dir.join("user-custom").join("keep.txt"), b"keep").unwrap();

    let err = remove_components(&models_dir, &["silero-vad", "user-custom"])
        .expect_err("unknown id must be refused");
    assert!(matches!(err, FetchError::Catalog(_)));
    assert!(models_dir.join("silero-vad").exists());
    assert!(models_dir.join("user-custom").exists());

    let err = remove_components(&models_dir, &["../models"])
        .expect_err("traversal id must be refused");
    assert!(matches!(err, FetchError::Catalog(_)));

    remove_components(&models_dir, &["silero-vad"]).expect("remove silero-vad");
    assert!(!models_dir.join("silero-vad").exists());
    assert!(models_dir.join("user-custom").join("keep.txt").exists());

    let m = br#"{"ok":true}"#.to_vec();
    let custom_cat = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![Component {
            id: "alpha".to_string(),
            sets: vec!["full".to_string()],
            bytes: m.len() as u64,
            files: vec![catalog_file("manifest.json", &m)],
        }],
    );
    let err = remove_components_from_catalog(&models_dir, &custom_cat, &["user-custom"])
        .expect_err("id not in custom catalog must fail");
    assert!(matches!(err, FetchError::Catalog(_)));
}

#[test]
fn installed_state_reports_missing_partial_and_complete() {
    let _why = br_testwhy::why!("documented: component state is Complete only when manifest.json hash matches, else Partial or Missing (agents.md 3.9)");
    let dir = TestDir::new("state");
    let models_dir = dir.path().join("models");

    let m_a = br#"{"id":"a"}"#.to_vec();
    let w_a = b"weights-a".to_vec();
    let m_b = br#"{"id":"b"}"#.to_vec();
    let m_c = br#"{"id":"c"}"#.to_vec();

    let catalog = make_test_catalog(
        "http://127.0.0.1:1/",
        vec![
            Component {
                id: "comp-missing".to_string(),
                sets: vec!["full".to_string()],
                bytes: m_a.len() as u64,
                files: vec![catalog_file("manifest.json", &m_a)],
            },
            Component {
                id: "comp-partial".to_string(),
                sets: vec!["full".to_string()],
                bytes: (m_b.len() + w_a.len()) as u64,
                files: vec![
                    catalog_file("weights.bin", &w_a),
                    catalog_file("manifest.json", &m_b),
                ],
            },
            Component {
                id: "comp-complete".to_string(),
                sets: vec!["full".to_string()],
                bytes: m_c.len() as u64,
                files: vec![catalog_file("manifest.json", &m_c)],
            },
        ],
    );

    fs::create_dir_all(models_dir.join("comp-partial")).unwrap();
    fs::write(models_dir.join("comp-partial").join("weights.bin"), &w_a).unwrap();

    fs::create_dir_all(models_dir.join("comp-complete")).unwrap();
    fs::write(models_dir.join("comp-complete").join("manifest.json"), &m_c).unwrap();

    let states = installed_state(&models_dir, &catalog);
    assert_eq!(
        states,
        vec![
            ("comp-missing".to_string(), ComponentState::Missing),
            ("comp-partial".to_string(), ComponentState::Partial),
            ("comp-complete".to_string(), ComponentState::Complete),
        ]
    );
}

#[test]
fn get_bytes_enforces_cap_follows_redirect_and_refuses_disallowed_urls() {
    let _why = br_testwhy::why!("documented: get_bytes enforces response byte caps, follows allowed redirects, and refuses non-loopback http URLs (agents.md 2.6)");
    let mut files = HashMap::new();
    files.insert("/small.json".to_string(), b"{\"ok\":true}".to_vec());
    files.insert("/exact.bin".to_string(), vec![0x42u8; 16]);
    files.insert("/too-big.bin".to_string(), vec![0x99u8; 17]);
    let server = LocalHttpServer::start(files);
    server
        .config
        .lock()
        .unwrap()
        .redirects
        .insert("/redir".to_string(), "/small.json".to_string());
    server
        .config
        .lock()
        .unwrap()
        .redirects
        .insert("/bad-redir".to_string(), "http://example.com/evil".to_string());

    let dl = Downloader::new().with_retry_delays(vec![]);

    let exact = dl
        .get_bytes(
            &server.url("/exact.bin"),
            16,
            &[("User-Agent", "BetterRecall-Updater/0.3.0-dev")],
        )
        .expect("exact cap succeeds");
    assert_eq!(exact, vec![0x42u8; 16]);
    assert_eq!(
        server.requests().last().and_then(|r| r.user_agent.as_deref()),
        Some("BetterRecall-Updater/0.3.0-dev")
    );

    let err = dl
        .get_bytes(&server.url("/too-big.bin"), 16, &[])
        .expect_err("over cap must fail");
    assert!(matches!(err, FetchError::Io { .. }), "got {err:?}");

    let redir = dl
        .get_bytes(&server.url("/redir"), 1024, &[])
        .expect("allowed redirect succeeds");
    assert_eq!(redir, b"{\"ok\":true}");

    let err = dl
        .get_bytes(&server.url("/bad-redir"), 1024, &[])
        .expect_err("disallowed redirect refused");
    assert!(
        matches!(&err, FetchError::Http { status: 302, url } if url == "http://example.com/evil"),
        "got {err:?}"
    );

    let err = dl
        .get_bytes("http://example.com/releases", 1024, &[])
        .expect_err("disallowed initial url refused");
    assert!(matches!(err, FetchError::Http { status: 0, .. }), "got {err:?}");
}

#[test]
fn hold_part_open_for_writing_returns_in_use_and_preserves_part() {
    let _why = br_testwhy::why!("f7db10e (C2): concurrent writers corrupted the same .part file; .part opens read-share only and returns FetchError::InUse preserving bytes");
    let payload = vec![0xABu8; 1024];
    let payload_sha = sha256_hex(&payload);

    let mut files = HashMap::new();
    files.insert("/model.bin".to_string(), payload);
    let server = LocalHttpServer::start(files);

    let dir = TestDir::new("in-use");
    let dest = dir.path().join("model.bin");
    let part = dir.path().join("model.bin.part");

    let initial_part_data = b"untouched part bytes";
    fs::write(&part, initial_part_data).expect("write initial part");

    let _holder = std::fs::OpenOptions::new()
        .write(true)
        .open(&part)
        .expect("open part for writing");

    let dl = Downloader::new().with_retry_delays(vec![]);
    let res = dl.download_file(
        &server.url("/model.bin"),
        &dest,
        1024,
        &payload_sha,
        &NoFetchProgress,
        &|| false,
    );

    match res {
        Err(FetchError::InUse) => {}
        other => panic!("expected FetchError::InUse, got {other:?}"),
    }

    let part_data = fs::read(&part).expect("read part");
    assert_eq!(part_data, initial_part_data);
    assert!(!dest.exists());
}

#[test]
fn get_bytes_cancellable_aborts_on_cancel_during_retry_sleep() {
    let _why = br_testwhy::why!("f7db10e (C4): hung update checks delayed quit by 10 s; get_bytes_cancellable must abort promptly during retry sleep");
    let mut files = HashMap::new();
    files.insert("/retry.json".to_string(), b"{\"ok\":true}".to_vec());
    let server = LocalHttpServer::start(files);
    server.config.lock().unwrap().fail_503_remaining = 5;

    let dl = Downloader::new().with_retry_delays(vec![Duration::from_secs(10)]);

    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_c = Arc::clone(&cancelled);

    thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        cancelled_c.store(true, Ordering::SeqCst);
    });

    let cancel_fn = move || cancelled.load(Ordering::SeqCst);

    let start = std::time::Instant::now();
    let res = dl.get_bytes_cancellable(&server.url("/retry.json"), 1024, &[], &cancel_fn);
    let elapsed = start.elapsed();

    assert!(matches!(res, Err(FetchError::Cancelled)), "got {res:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "cancellation took too long: {elapsed:?}"
    );
}

#[test]
fn download_aborts_immediately_on_oversized_stream_s7_5() {
    let _why = br_testwhy::why!("bddd1bf (S7-5): oversized HTTP stream kept writing past expected size; abort immediately with Verify and remove .part");
    let dir = TestDir::new("oversize");
    let expected = b"small-expected-payload".to_vec();
    let expected_hash = sha256_hex(&expected);
    let huge = vec![0x55u8; 2_500_000];

    let mut files = HashMap::new();
    files.insert("/huge.bin".to_string(), huge);
    let server = LocalHttpServer::start(files);

    let dl = Downloader::new().with_retry_delays(vec![]);
    let progress = RecordingProgress::new();
    let dest = dir.path().join("huge.bin");
    let err = dl
        .download_file(
            &server.url("/huge.bin"),
            &dest,
            expected.len() as u64,
            &expected_hash,
            &progress,
            &|| false,
        )
        .expect_err("oversized stream must abort with Verify");
    assert!(matches!(err, FetchError::Verify { .. }), "got {err:?}");
    assert!(!dest.exists());
    assert!(!dir.path().join("huge.bin.part").exists());
    assert_eq!(
        progress.sum.load(Ordering::SeqCst),
        0,
        "must abort before writing or reporting oversized chunk"
    );
}

#[test]
fn redirect_with_query_resolves_against_path_not_query_slash_s7_7() {
    let _why = br_testwhy::why!("bddd1bf (S7-7): slash inside URL query string broke relative redirect resolution; resolve against path before query");
    let dir = TestDir::new("redir-query");
    let payload = b"query-redirect-ok".to_vec();
    let hash = sha256_hex(&payload);

    let mut files = HashMap::new();
    files.insert("/a/c.bin".to_string(), payload.clone());
    let server = LocalHttpServer::start(files);
    server
        .config
        .lock()
        .unwrap()
        .redirects
        .insert("/a/b?q=1/2".to_string(), "c.bin".to_string());

    let dl = Downloader::new().with_retry_delays(vec![]);
    let dest = dir.path().join("c.bin");
    dl.download_file(
        &server.url("/a/b?q=1/2"),
        &dest,
        payload.len() as u64,
        &hash,
        &NoFetchProgress,
        &|| false,
    )
    .expect("relative redirect from URL with slash in query must resolve to /a/c.bin");
    assert_eq!(fs::read(&dest).unwrap(), payload);
}

#[test]
fn models_dir_lock_blocks_second_writer_e1() {
    let _why = br_testwhy::why!("8d46ade (E1): Setup and Models page raced into one models folder; ModelsDirLock serializes writers (LOCK download.rs:157)");
    let dir = TestDir::new("e1-lock");
    assert!(!br_fetch::models_download_running(dir.path()));
    let held = br_fetch::ModelsDirLock::try_acquire(dir.path())
        .expect("lock io")
        .expect("first lock");
    assert!(br_fetch::models_download_running(dir.path()));
    assert!(br_fetch::ModelsDirLock::try_acquire(dir.path()).expect("io").is_none());

    let comp = Component {
        id: "comp".to_string(),
        sets: vec!["full".to_string()],
        bytes: 1,
        files: vec![CatalogFile {
            path: "manifest.json".to_string(),
            size: 1,
            sha256: sha256_hex(b"x"),
            backend: None,
        }],
    };
    let cat = Catalog {
        repo: "t/m".to_string(),
        revision: "0123456789abcdef0123456789abcdef01234567".to_string(),
        base_url: "http://127.0.0.1:1/".to_string(),
        components: vec![comp.clone()],
    };
    let opts = InstallOptions::for_catalog(&cat);
    let res = install_components(dir.path(), &[&comp], &opts, &NoFetchProgress, &|| false);
    assert!(matches!(res, Err(FetchError::InUse)), "{res:?}");

    fs::create_dir_all(dir.path().join("comp")).unwrap();
    fs::write(dir.path().join("comp").join("manifest.json"), b"x").unwrap();
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        drop(held);
    });
    let waited = std::time::Instant::now();
    let opts = InstallOptions::for_catalog(&cat).waiting_for_other_download();
    let report = install_components(dir.path(), &[&comp], &opts, &NoFetchProgress, &|| false)
        .expect("runs after the other download ends");
    release.join().unwrap();
    assert_eq!(report.skipped_files, 1);
    assert!(waited.elapsed() >= Duration::from_millis(350));
    assert!(!br_fetch::models_download_running(dir.path()));
}

#[test]
fn remaining_bytes_counts_part_files_e3() {
    let _why = br_testwhy::why!("8d46ade (E3): Models page ignored .part progress and over-reported bytes left; remaining_bytes subtracts .part and verified files");
    let dir = TestDir::new("e3-remaining");
    let big = vec![7u8; 1000];
    let comp = Component {
        id: "comp".to_string(),
        sets: vec!["minimal".to_string()],
        bytes: 1010,
        files: vec![
            CatalogFile {
                path: "w.bin".to_string(),
                size: 1000,
                sha256: sha256_hex(&big),
                backend: None,
            },
            CatalogFile {
                path: "manifest.json".to_string(),
                size: 10,
                sha256: sha256_hex(b"0123456789"),
                backend: None,
            },
        ],
    };
    let cdir = dir.path().join("comp");
    fs::create_dir_all(&cdir).unwrap();
    assert_eq!(br_fetch::remaining_bytes(dir.path(), &comp, false), 1010);
    fs::write(cdir.join("w.bin.part"), &big[..900]).unwrap();
    assert_eq!(br_fetch::remaining_bytes(dir.path(), &comp, false), 110);
    fs::rename(cdir.join("w.bin.part"), cdir.join("w.bin")).unwrap();
    assert_eq!(br_fetch::remaining_bytes(dir.path(), &comp, true), 1010);
    fs::write(cdir.join("w.bin"), &big).unwrap();
    assert_eq!(br_fetch::remaining_bytes(dir.path(), &comp, true), 10);
    assert_eq!(br_fetch::remaining_bytes(dir.path(), &comp, false), 10);
}

#[test]
fn one_bad_content_range_keeps_resume_on() {
    let _why = br_testwhy::why!("09d4c6e (L12): a single bad Content-Range permanently disabled Range resume; count bad ranges so one mismatch restarts and keeps resume on");
    let dir = TestDir::new("bad-range");
    let payload: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
    let hash = sha256_hex(&payload);
    let mut files = HashMap::new();
    files.insert("/model.bin".to_string(), payload.clone());
    let server = LocalHttpServer::start(files);
    {
        let mut cfg = server.config.lock().unwrap();
        cfg.bad_range_remaining = 1;
        cfg.cut_next = Some(5_000);
    }
    let dest = dir.path().join("model.bin");
    fs::write(dir.path().join("model.bin.part"), &payload[..4_000]).unwrap();
    let dl = Downloader::new().with_retry_delays(vec![
        Duration::from_millis(10),
        Duration::from_millis(10),
        Duration::from_millis(10),
    ]);
    dl.download_file(
        &server.url("/model.bin"),
        &dest,
        payload.len() as u64,
        &hash,
        &NoFetchProgress,
        &|| false,
    )
    .expect("download completes");
    assert_eq!(fs::read(&dest).unwrap(), payload);
    let ranges: Vec<Option<String>> = server.requests().into_iter().map(|r| r.range).collect();
    assert_eq!(Some("bytes=4000-"), ranges[0].as_deref(), "{ranges:?}");
    assert_eq!(None, ranges[1].as_deref(), "restart after the bad range: {ranges:?}");
    assert_eq!(Some("bytes=5000-"), ranges[2].as_deref(), "resume kept on: {ranges:?}");
}

#[test]
fn models_dir_lock_file_stays_after_release_l11() {
    let _why = br_testwhy::why!("658e9f7 (L11): deleting .download.lock on release reopened a two-writer race; lock file stays on disk (LOCK download.rs:157)");
    let dir = TestDir::new("l11-lock");
    let held = br_fetch::ModelsDirLock::try_acquire(dir.path())
        .expect("lock io")
        .expect("first lock");
    drop(held);
    assert!(dir.path().join(".download.lock").exists(), "lock file kept");
    let again = br_fetch::ModelsDirLock::try_acquire(dir.path())
        .expect("lock io")
        .expect("lock again");
    assert!(br_fetch::ModelsDirLock::try_acquire(dir.path()).expect("io").is_none());
    drop(again);
}

fn tagged(path: &str, data: &[u8], backend: Backend) -> CatalogFile {
    CatalogFile {
        backend: Some(backend),
        ..catalog_file(path, data)
    }
}

#[test]
fn hardware_profile_picks_backends() {
    let _why = br_testwhy::why!("aa6adb8: per-PC selection chooses OpenVINO/ONNX backends for host hardware and defers siglip2-base on Intel NPU (agents.md 3.9)");
    let set = |hw: HardwareProfile| hw.backends().into_iter().collect::<Vec<_>>();
    let intel = HardwareProfile {
        intel_cpu: true,
        ..Default::default()
    };
    assert_eq!(set(intel), vec![Backend::Openvino]);
    assert_eq!(set(HardwareProfile::default()), vec![Backend::Onnx]);
    let mixed = HardwareProfile {
        intel_cpu: true,
        other_gpu: true,
        ..Default::default()
    };
    assert_eq!(set(mixed), vec![Backend::Openvino, Backend::Onnx]);
    let npu = Selection::for_hardware(&HardwareProfile {
        intel_npu: true,
        ..Default::default()
    });
    assert!(
        !npu.wants_component("siglip2-base"),
        "SigLIP 2 waits for the Stage 2 benchmark"
    );
}

#[test]
fn install_components_follows_the_selection() {
    let _why = br_testwhy::why!("aa6adb8: install_components and remaining_bytes download only selection-included backend graphs and respect later include calls (agents.md 3.9)");
    let dir = TestDir::new("install-selection");
    let models_dir = dir.path().join("models");
    let manifest = br#"{"id":"emb"}"#.to_vec();
    let ir = b"ir-graph".to_vec();
    let onnx = b"onnx-graph".to_vec();
    let tok = b"tok".to_vec();
    let extra = b"extra".to_vec();
    let emb = Component {
        id: "emb".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![
            catalog_file("manifest.json", &manifest),
            tagged("text.xml", &ir, Backend::Openvino),
            tagged("text.onnx", &onnx, Backend::Onnx),
            catalog_file("tokenizer.model", &tok),
            catalog_file("extra.bin", &extra),
        ],
    };
    let skip = Component {
        id: "skipme".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![catalog_file("manifest.json", &manifest)],
    };
    let mut files = HashMap::new();
    for (p, d) in [
        ("/emb/manifest.json", &manifest),
        ("/emb/text.xml", &ir),
        ("/emb/text.onnx", &onnx),
        ("/emb/tokenizer.model", &tok),
        ("/emb/extra.bin", &extra),
        ("/skipme/manifest.json", &manifest),
    ] {
        files.insert(p.to_string(), d.clone());
    }
    let server = LocalHttpServer::start(files);
    let catalog = make_test_catalog(&server.base_url(), vec![emb, skip]);

    let mut sel = Selection::for_hardware(&HardwareProfile {
        intel_cpu: true,
        ..Default::default()
    });
    sel.exclude("skipme", None);
    sel.exclude("emb", Some(&["extra.bin".to_string()]));
    sel.save(&models_dir).unwrap();
    let comps = catalog.components_for(ModelSet::Full);
    assert_eq!(
        br_fetch::remaining_bytes(&models_dir, comps[0], false),
        (manifest.len() + ir.len() + tok.len()) as u64
    );
    assert_eq!(br_fetch::remaining_bytes(&models_dir, comps[1], false), 0);
    let opts = InstallOptions::for_catalog(&catalog)
        .with_downloader(Downloader::new().with_retry_delays(vec![]))
        .with_free_space(|_| Ok(1_000_000));
    install_components(&models_dir, &comps, &opts, &NoFetchProgress, &|| false).unwrap();
    let got: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        got,
        vec![
            "/emb/text.xml",
            "/emb/tokenizer.model",
            "/emb/manifest.json"
        ]
    );
    assert!(!models_dir.join("skipme").exists());

    sel.include(
        &catalog,
        "emb",
        Some(&["text.onnx".to_string(), "extra.bin".to_string()]),
    );
    sel.save(&models_dir).unwrap();
    install_components(&models_dir, &comps, &opts, &NoFetchProgress, &|| false).unwrap();
    let got: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(&got[3..], &["/emb/text.onnx", "/emb/extra.bin"]);
    assert_eq!(Selection::load(&models_dir), sel);
}

#[test]
fn prune_unwanted_removes_left_out_files_and_components() {
    let _why = br_testwhy::why!("aa6adb8: prune_unwanted dry-run deletes nothing and real run deletes excluded files, .part files, and components (agents.md 3.9)");
    let dir = TestDir::new("prune-unwanted");
    let models = dir.path().join("models");
    let comp = Component {
        id: "nsfw".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![
            catalog_file("manifest.json", b"m"),
            catalog_file("model_int8.onnx", b"a"),
            catalog_file("model_fp32.onnx", b"b"),
        ],
    };
    let sig = Component {
        id: "siglip2-base".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![catalog_file("manifest.json", b"m")],
    };
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp, sig]);
    fs::create_dir_all(models.join("nsfw")).unwrap();
    for f in [
        "manifest.json",
        "model_int8.onnx",
        "model_fp32.onnx",
        "model_fp32.onnx.part",
    ] {
        fs::write(models.join("nsfw").join(f), b"x").unwrap();
    }
    fs::create_dir_all(models.join("siglip2-base")).unwrap();
    fs::write(models.join("siglip2-base").join("manifest.json"), b"m").unwrap();

    let mut sel = Selection::default();
    sel.exclude("nsfw", Some(&["model_fp32.onnx".to_string()]));
    sel.exclude("siglip2-base", None);
    let dry = prune_unwanted(&models, &catalog, &sel, true).unwrap();
    assert_eq!(dry.len(), 2);
    assert!(
        models.join("siglip2-base").exists(),
        "dry run deletes nothing"
    );
    let mut removed = prune_unwanted(&models, &catalog, &sel, false).unwrap();
    removed.sort();
    assert_eq!(removed, vec!["nsfw/model_fp32.onnx", "siglip2-base/"]);
    assert!(models.join("nsfw").join("model_int8.onnx").is_file());
    assert!(models.join("nsfw").join("manifest.json").is_file());
    assert!(!models.join("nsfw").join("model_fp32.onnx.part").exists());
    assert!(!models.join("siglip2-base").exists());
}

#[test]
fn remove_old_models_keeps_only_what_the_catalog_names() {
    let _why = br_testwhy::why!("aa6adb8: remove_old_models sweeps uncatalogued model files while keeping user folders, selection.json, .download.lock, and hidden dirs (agents.md 3.9)");
    let dir = TestDir::new("old-models");
    let models = dir.path().join("models");
    let comp = Component {
        id: "ocr".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![
            catalog_file("manifest.json", b"m"),
            catalog_file("rec-br.onnx", b"r"),
            catalog_file("sub/dict.txt", b"d"),
        ],
    };
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
    let w = |p: &str| {
        let f = models.join(p);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, b"x").unwrap();
    };
    for p in [
        "ocr/manifest.json",
        "ocr/rec-br.onnx.part",
        "ocr/sub/dict.txt",
        "ocr/rec-old.onnx",
        "ocr/rec-old.onnx.part",
        "ocr/gone/x.bin",
        "ocr/sub/old.txt",
        "clip-vit/manifest.json",
        "user-stuff/notes.txt",
        "selection.json",
        ".download.lock",
        ".hidden/keep",
    ] {
        w(p);
    }
    fs::write(models.join("ocr").join("manifest.json"), b"m").unwrap();
    assert_eq!(remove_old_models(&models, &catalog, true).unwrap().len(), 5);
    assert!(models.join("clip-vit").exists(), "dry run deletes nothing");
    let mut removed = remove_old_models(&models, &catalog, false).unwrap();
    removed.sort();
    assert_eq!(
        removed,
        vec![
            "clip-vit/",
            "ocr/gone/",
            "ocr/rec-old.onnx",
            "ocr/rec-old.onnx.part",
            "ocr/sub/old.txt"
        ]
    );
    for keep in [
        "ocr/manifest.json",
        "ocr/rec-br.onnx.part",
        "ocr/sub/dict.txt",
        "user-stuff/notes.txt",
        "selection.json",
        ".download.lock",
        ".hidden/keep",
    ] {
        assert!(models.join(keep).exists(), "{keep}");
    }
    assert!(
        remove_old_models(&dir.path().join("nope"), &catalog, false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn paddleocr_recognisers_are_gone_from_the_catalog_and_swept_from_disk() {
    let _why = br_testwhy::why!("8e55c49: retired PaddleOCR recognisers must be absent from the catalog and swept from existing model directories by remove_old_models");
    let embedded = Catalog::embedded().unwrap();
    let ocr = embedded.component("ocr").unwrap();
    let paddle = ["main", "korean", "cyrillic", "arabic", "devanagari", "th", "el", "ta", "te"];
    for f in &ocr.files {
        assert!(
            !paddle.iter().any(|x| f.path == format!("rec-{x}.onnx") || f.path == format!("dict-{x}.txt")),
            "{}",
            f.path
        );
    }
    assert_eq!(ocr.bytes, ocr.files.iter().map(|f| f.size).sum::<u64>());

    let dir = TestDir::new("paddleocr-sweep");
    let models = dir.path().join("models");
    let mut comp = ocr.clone();
    for f in &mut comp.files {
        if f.path == "manifest.json" {
            *f = catalog_file("manifest.json", b"m");
        }
    }
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
    let d = models.join("ocr");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("manifest.json"), b"m").unwrap();
    fs::write(d.join("rec-br.int8.onnx"), b"x").unwrap();
    fs::write(d.join("dict-vi.txt"), b"x").unwrap();
    let mut gone = Vec::new();
    for x in paddle {
        for f in [format!("rec-{x}.onnx"), format!("dict-{x}.txt")] {
            fs::write(d.join(&f), b"x").unwrap();
            gone.push(format!("ocr/{f}"));
        }
    }
    let mut removed = remove_old_models(&models, &catalog, false).unwrap();
    removed.sort();
    gone.sort();
    assert_eq!(gone, removed);
    assert!(d.join("rec-br.int8.onnx").is_file() && d.join("dict-vi.txt").is_file());
}

fn update_case(dir: &TestDir) -> (PathBuf, Component, HashMap<String, Vec<u8>>) {
    let files = [("a.onnx", "new-a"), ("sub/b.onnx", "new-b"), ("same.txt", "same"), ("manifest.json", "new manifest")];
    let comp = Component {
        id: "comp-a".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: files.iter().map(|(p, d)| catalog_file(p, d.as_bytes())).collect(),
    };
    let served = files.iter().map(|(p, d)| (format!("/comp-a/{p}"), d.as_bytes().to_vec())).collect();
    let models = dir.path().join("models");
    let d = models.join("comp-a");
    fs::create_dir_all(d.join("sub")).unwrap();
    for (p, data) in [("a.onnx", "old-a"), ("sub/b.onnx", "old-b"), ("same.txt", "same"), ("manifest.json", "old manifest")] {
        fs::write(d.join(p), data).unwrap();
    }
    (models, comp, served)
}

fn update_state(models: &Path) -> (String, String, String, usize) {
    let d = models.join("comp-a");
    let read = |p: &str| fs::read_to_string(d.join(p)).unwrap();
    (read("a.onnx"), read("sub/b.onnx"), read("manifest.json"), fs::read_dir(&d).unwrap().count())
}

#[test]
fn a_model_update_is_switched_in_one_step_f8() {
    let _why = br_testwhy::why!("F8: an update replaced the model files one by one while the worker ran, so a stopped download left new files under the old manifest; all files are fetched next to the old ones and moved in while the worker is stopped");
    let old = ("old-a".to_string(), "old-b".to_string(), "old manifest".to_string(), 5);
    let new = ("new-a".to_string(), "new-b".to_string(), "new manifest".to_string(), 4);
    let dir = TestDir::new("update-switch");
    let (models, comp, mut served) = update_case(&dir);
    fs::create_dir_all(models.join("comp-a").join(".update-000000000000")).unwrap();
    let b = served.remove("/comp-a/sub/b.onnx").unwrap();
    let options = |c: &Catalog| {
        InstallOptions::for_catalog(c).with_downloader(Downloader::new().with_retry_delays(vec![]))
    };
    let broken = LocalHttpServer::start(served.clone());
    let catalog = make_test_catalog(&broken.base_url(), vec![comp.clone()]);
    let comps = catalog.components_for(ModelSet::Full);
    install_components(&models, &comps, &options(&catalog), &NoFetchProgress, &|| false).expect_err("one file is missing");
    assert_eq!(old, update_state(&models), "nothing changes before every file is there");
    assert!(remove_old_models(&models, &catalog, false).unwrap().is_empty());

    served.insert("/comp-a/sub/b.onnx".to_string(), b);
    let server = LocalHttpServer::start(served);
    let catalog = make_test_catalog(&server.base_url(), vec![comp]);
    let comps = catalog.components_for(ModelSet::Full);
    assert_eq!(17, br_fetch::remaining_bytes(&models, comps[0], true), "the fetched file counts");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (log, at) = (seen.clone(), models.clone());
    let opts = options(&catalog).switching_with(move |switch| {
        log.lock().unwrap().push(update_state(&at));
        switch();
        log.lock().unwrap().push(update_state(&at));
    });
    let report = install_components(&models, &comps, &opts, &NoFetchProgress, &|| false).unwrap();
    assert_eq!((2, 2), (report.downloaded_files, report.skipped_files));
    assert_eq!(vec![old, new], *seen.lock().unwrap());
}

#[test]
fn a_model_update_that_stopped_halfway_is_finished_f8() {
    let _why = br_testwhy::why!("F8: after a power cut between two moved files the model was half old and half new; the ready mark says that every file was checked, and the next start moves the rest without a download");
    let dir = TestDir::new("update-halfway");
    let (models, comp, _) = update_case(&dir);
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp.clone()]);
    let sha = &comp.files.iter().find(|f| f.path == "manifest.json").unwrap().sha256;
    let staged = models.join("comp-a").join(format!(".update-{}", &sha[..12]));
    fs::create_dir_all(staged.join("sub")).unwrap();
    fs::write(models.join("comp-a").join("a.onnx"), "new-a").unwrap();
    fs::write(staged.join("sub").join("b.onnx"), "new-b").unwrap();
    fs::write(staged.join("manifest.json"), "new manifest").unwrap();
    assert!(br_fetch::finish_model_updates(&models, &catalog).unwrap().is_empty(), "not checked yet");
    assert_eq!("old-b", update_state(&models).1);
    fs::write(staged.join("ready"), "").unwrap();
    assert_eq!(vec!["comp-a"], br_fetch::finish_model_updates(&models, &catalog).unwrap());
    assert_eq!(("new-a".into(), "new-b".into(), "new manifest".into(), 4), update_state(&models));
}

#[test]
fn a_damaged_file_of_a_ready_update_is_not_switched_in_and_the_old_model_stays_u1() {
    let _why = br_testwhy::why!("U1 review 4: a model update started by the user and cut off by a power loss was marked ready, held a file of the right size with wrong bytes, and was moved in at the next start; the old model was gone. The files are hashed before the switch, and a damaged one puts the old files back");
    let old = ("old-a".to_string(), "old-b".to_string(), "old manifest".to_string(), 4);
    for half_done in [false, true] {
        let dir = TestDir::new("update-ready-damaged");
        let (models, comp, _) = update_case(&dir);
        let c = models.join("comp-a");
        let sha = &comp.files.iter().find(|f| f.path == "manifest.json").unwrap().sha256;
        let staged = c.join(format!(".update-{}", &sha[..12]));
        fs::create_dir_all(staged.join("sub")).unwrap();
        let (a, b) = if half_done { ("\0\0\0\0\0", "new-b") } else { ("new-a", "\0\0\0\0\0") };
        if half_done {
            fs::create_dir_all(staged.join(".old")).unwrap();
            fs::rename(c.join("a.onnx"), staged.join(".old").join("a.onnx")).unwrap();
            fs::write(c.join("a.onnx"), a).unwrap();
        } else {
            fs::write(staged.join("a.onnx"), a).unwrap();
        }
        fs::write(staged.join("sub").join("b.onnx"), b).unwrap();
        fs::write(staged.join("manifest.json"), "new manifest").unwrap();
        fs::write(staged.join("ready"), "").unwrap();
        let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
        let res = br_fetch::finish_model_updates(&models, &catalog);
        assert!(matches!(res, Err(FetchError::Verify { .. })), "half_done={half_done}: {res:?}");
        assert_eq!(old, update_state(&models), "half_done={half_done}");
        assert!(br_fetch::finish_model_updates(&models, &catalog).unwrap().is_empty(), "half_done={half_done}");
    }
}

#[test]
fn a_file_that_is_gone_or_was_moved_before_the_cut_is_checked_too_u1() {
    let _why = br_testwhy::why!("U1 re-check 1: a finished model update cut off by a power loss looked only at files in its folder and at replaced ones; a file taken away by an antivirus, a new file that was moved already and damage after the last move passed, so old weights ran under the new manifest. The installed file is checked against the catalog as well");
    let gone = Vec::<(&str, &str)>::new();
    let whole = [("a.onnx", "new-a"), ("sub/b.onnx", "new-b"), ("manifest.json", "new manifest")];
    for (case, in_folder, moved, other_file) in [
        ("quarantined in the folder", whole[1..].to_vec(), gone.clone(), None),
        ("new file moved and damaged", whole[..].to_vec(), gone.clone(), Some("\0\0\0\0")),
        ("damaged after the last move", gone.clone(), vec![("a.onnx", "\0\0\0\0\0"), whole[1], whole[2]], None),
        ("lost after the last move", gone, vec![("a.onnx", ""), whole[1], whole[2]], None),
    ] {
        let dir = TestDir::new("update-lost");
        let (models, mut comp, _) = update_case(&dir);
        let c = models.join("comp-a");
        if let Some(bytes) = other_file {
            comp.files.push(catalog_file("added.bin", b"more"));
            fs::write(c.join("added.bin"), bytes).unwrap();
        }
        let sha = comp.files.iter().find(|f| f.path == "manifest.json").unwrap().sha256.clone();
        let staged = c.join(format!(".update-{}", &sha[..12]));
        fs::create_dir_all(staged.join(".old").join("sub")).unwrap();
        fs::create_dir_all(staged.join("sub")).unwrap();
        for (path, bytes) in in_folder {
            fs::write(staged.join(path), bytes).unwrap();
        }
        for (path, bytes) in moved {
            fs::rename(c.join(path), staged.join(".old").join(path)).unwrap();
            if !bytes.is_empty() {
                fs::write(c.join(path), bytes).unwrap();
            }
        }
        fs::write(staged.join("ready"), "").unwrap();
        let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
        let res = br_fetch::finish_model_updates(&models, &catalog);
        assert!(matches!(res, Err(FetchError::Verify { .. })), "{case}: {res:?}");
        let (a, b, manifest, _) = update_state(&models);
        assert_eq!(("old-a", "old-b", "old manifest"), (a.as_str(), b.as_str(), manifest.as_str()), "{case}");
        assert!(!staged.exists(), "{case}");
        assert!(br_fetch::finish_model_updates(&models, &catalog).unwrap().is_empty(), "{case}");
    }
}

#[test]
fn a_blocked_model_update_puts_the_old_files_back_f8() {
    let _why = br_testwhy::why!("F8 review M1: a model file that another program held longer than the switch waits left new files next to the old manifest, and the worker started on the mix; the moved files go back and the next start tries again. A cancelled download run keeps the ready mark");
    let dir = TestDir::new("update-blocked");
    let (models, comp, served) = update_case(&dir);
    let server = LocalHttpServer::start(served);
    let catalog = make_test_catalog(&server.base_url(), vec![comp]);
    let comps = catalog.components_for(ModelSet::Full);
    let opts = InstallOptions::for_catalog(&catalog);
    let old = ("old-a".to_string(), "old-b".to_string(), "old manifest".to_string());
    let now = || {
        let (a, b, m, _) = update_state(&models);
        (a, b, m)
    };
    let staged = || {
        fs::read_dir(models.join("comp-a"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(".update-"))
    };
    let held = fs::OpenOptions::new().read(true).share_mode(1).open(models.join("comp-a").join("sub").join("b.onnx")).unwrap();
    let res = install_components(&models, &comps, &opts, &NoFetchProgress, &|| false);
    assert!(matches!(res, Err(FetchError::FileOpen { .. })), "{res:?}");
    drop(held);
    assert_eq!(old, now());
    let ready = staged().expect("staged").join("ready");
    assert!(ready.is_file());
    install_components(&models, &comps, &opts, &NoFetchProgress, &|| true).expect_err("cancelled");
    assert!(ready.is_file(), "a cancel keeps the mark");

    assert_eq!(vec!["comp-a"], br_fetch::finish_model_updates(&models, &catalog).unwrap());
    assert_eq!(("new-a".into(), "new-b".into(), "new manifest".into()), now());
    assert!(staged().is_none());
}

#[test]
fn a_damaged_staged_file_in_a_half_done_switch_is_fetched_again_f8() {
    let _why = br_testwhy::why!("F8 review M1: a half-done switch whose staged file is damaged has to download again; the old files come back first, so a stopped download never leaves the mix without a mark. A part file from 0.7.x is taken over");
    let dir = TestDir::new("update-damaged");
    let (models, comp, served) = update_case(&dir);
    let sha = comp.files.iter().find(|f| f.path == "manifest.json").unwrap().sha256.clone();
    let c = models.join("comp-a");
    let staged = c.join(format!(".update-{}", &sha[..12]));
    fs::create_dir_all(staged.join(".old")).unwrap();
    fs::create_dir_all(staged.join("sub")).unwrap();
    fs::rename(c.join("a.onnx"), staged.join(".old").join("a.onnx")).unwrap();
    fs::write(c.join("a.onnx"), "new-a").unwrap();
    fs::write(staged.join("sub").join("b.onnx"), "bad-b").unwrap();
    fs::write(staged.join("ready"), "").unwrap();
    fs::write(c.join("manifest.json.part"), "new").unwrap();
    let mut without_b = served.clone();
    without_b.remove("/comp-a/sub/b.onnx");
    let broken = LocalHttpServer::start(without_b);
    let catalog = make_test_catalog(&broken.base_url(), vec![comp.clone()]);
    let options = |c: &Catalog| InstallOptions::for_catalog(c).with_downloader(Downloader::new().with_retry_delays(vec![]));
    let comps = catalog.components_for(ModelSet::Full);
    install_components(&models, &comps, &options(&catalog), &NoFetchProgress, &|| false).expect_err("b is missing");
    let state = update_state(&models);
    assert_eq!(("old-a", "old-b", "old manifest"), (state.0.as_str(), state.1.as_str(), state.2.as_str()));
    assert!(!staged.join("ready").exists());
    assert!(!c.join("manifest.json.part").exists(), "the part file moves along (L2)");

    let server = LocalHttpServer::start(served);
    let catalog = make_test_catalog(&server.base_url(), vec![comp]);
    let comps = catalog.components_for(ModelSet::Full);
    install_components(&models, &comps, &options(&catalog), &NoFetchProgress, &|| false).unwrap();
    assert_eq!(("new-a".into(), "new-b".into(), "new manifest".into(), 4), update_state(&models));
}

#[test]
fn remove_old_models_keeps_an_old_model_until_its_new_manifest_is_in() {
    let _why = br_testwhy::why!("3130939: upgrades pruned old model files before the new manifest finished downloading; skip components whose manifest does not match catalog");
    let dir = TestDir::new("old-model-in-use");
    let models = dir.path().join("models");
    let comp = Component {
        id: "embeddinggemma-2".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![
            catalog_file("manifest.json", b"new manifest"),
            catalog_file("text.fp16.onnx", b"t"),
        ],
    };
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
    let d = models.join("embeddinggemma-2");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("manifest.json"), b"old manifest").unwrap();
    fs::write(d.join("text.xml"), b"x").unwrap();
    fs::write(d.join("text.bin"), b"b").unwrap();
    assert!(remove_old_models(&models, &catalog, false).unwrap().is_empty());
    assert!(d.join("text.xml").is_file() && d.join("text.bin").is_file());

    fs::write(d.join("manifest.json"), b"new manifest").unwrap();
    let mut removed = remove_old_models(&models, &catalog, false).unwrap();
    removed.sort();
    assert_eq!(removed, vec!["embeddinggemma-2/text.bin", "embeddinggemma-2/text.xml"]);
}

#[test]
fn remove_old_models_deletes_retired_nsfw_folders() {
    let _why = br_testwhy::why!("8b84d4f: retired nsfw-classifier and nsfw-detector folders must be cleaned by remove_old_models while nsfw-filter stays (agents.md 3.9)");
    let dir = TestDir::new("retired-nsfw");
    let models = dir.path().join("models");
    for old in ["nsfw-classifier", "nsfw-detector"] {
        let d = models.join(old);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("manifest.json"), b"{}").unwrap();
        fs::write(d.join("weights.onnx"), b"w").unwrap();
    }
    let keep = models.join("nsfw-filter");
    fs::create_dir_all(&keep).unwrap();
    fs::write(keep.join("manifest.json"), b"{}").unwrap();

    let catalog = Catalog::embedded().unwrap();
    let removed = remove_old_models(&models, &catalog, false).unwrap();
    assert!(removed.contains(&"nsfw-classifier/".to_string()), "{removed:?}");
    assert!(removed.contains(&"nsfw-detector/".to_string()), "{removed:?}");
    assert!(!models.join("nsfw-classifier").exists());
    assert!(!models.join("nsfw-detector").exists());
    assert!(models.join("nsfw-filter").is_dir());
}

#[test]
fn a_model_placed_by_hand_is_not_removed_as_an_old_one() {
    let _why = br_testwhy::why!("Optiplex round 2a, 2027-01-02: the explicit text model is not in the catalog yet, so every start deleted its folder and the check never ran");
    let dir = TestDir::new("by-hand");
    let models = dir.path().join("models");
    let d = models.join("adult-text");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("manifest.json"), b"{}").unwrap();
    fs::write(d.join("model.onnx"), b"w").unwrap();
    let catalog = Catalog::embedded().unwrap();
    assert!(remove_old_models(&models, &catalog, false).unwrap().is_empty());
    assert!(d.join("model.onnx").is_file());
}

#[test]
fn embedded_catalog_tags_both_backends_of_twin_models() {
    let _why = br_testwhy::why!("3130939: tagging ONNX-only models with backend skipped them on Intel OpenVINO PCs; only IR+ONNX twin siglip2-base is backend-tagged");
    let cat = Catalog::embedded().unwrap();
    for id in ["siglip2-base"] {
        let c = cat.component(id).unwrap();
        let count = |b: Backend| c.files.iter().filter(|f| f.backend == Some(b)).count();
        assert!(
            count(Backend::Openvino) >= 2 && count(Backend::Onnx) >= 2,
            "{id}"
        );
        for f in &c.files {
            let want = if f.path.ends_with(".onnx") {
                Some(Backend::Onnx)
            } else if f.path.ends_with(".xml") || f.path.ends_with(".bin") {
                Some(Backend::Openvino)
            } else {
                None
            };
            assert_eq!(f.backend, want, "{id}/{}", f.path);
        }
    }
    for id in [
        "embeddinggemma-2",
        "embeddinggemma-2-lite",
        "nsfw-filter",
        "ocr",
        "whisper-large-v3-turbo",
    ] {
        assert!(
            cat.component(id)
                .unwrap()
                .files
                .iter()
                .all(|f| f.backend.is_none()),
            "{id}"
        );
    }
}

#[test]
fn concurrent_selection_updates_keep_every_change() {
    let _why = br_testwhy::why!("8bce7e8 (N12): concurrent Setup and agent writes lost selection.json updates; selection.lock and per-PID temp preserve every update");
    let dir = TestDir::new("selection-race");
    let models = dir.path().to_path_buf();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let models = models.clone();
            thread::spawn(move || {
                for j in 0..10 {
                    Selection::update(&models, |s| s.exclude(&format!("comp-{i}-{j}"), None))
                        .expect("update");
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let sel = Selection::load(&models);
    for i in 0..8 {
        for j in 0..10 {
            assert!(!sel.wants_component(&format!("comp-{i}-{j}")), "lost comp-{i}-{j}");
        }
    }
}

#[test]
fn whole_component_include_keeps_the_backend_filter() {
    let _why = br_testwhy::why!("7aeff7f (N3): whole-component include fetched the wrong backend graphs (up to 1.5 GB); keep backend filter unless explicit files are named");
    let comp = Component {
        id: "sig".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: vec![
            catalog_file("manifest.json", b"m"),
            tagged("vision.xml", b"x", Backend::Openvino),
            tagged("vision.onnx", b"o", Backend::Onnx),
        ],
    };
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp.clone()]);
    let mut sel = Selection::for_hardware(&HardwareProfile {
        intel_cpu: true,
        ..Default::default()
    });
    sel.exclude("sig", None);
    sel.include(&catalog, "sig", None);
    assert!(sel.wants_component("sig"));
    assert!(sel.wants_file("sig", &comp.files[1]), "the OpenVINO graph comes");
    assert!(!sel.wants_file("sig", &comp.files[2]), "the ONNX graph stays out");
    sel.include(&catalog, "sig", Some(&["vision.onnx".to_string()]));
    assert!(sel.wants_file("sig", &comp.files[2]), "named after a failover: it comes");
}

#[test]
fn a_failed_connection_later_in_the_download_is_retried() {
    let _why = br_testwhy::why!("C11 one failed connection at the start of any file ended the whole model download as Offline; only the first request of the run gives up at once");
    let dir = TestDir::new("connect-later");
    let data: Vec<(&str, &[u8])> = vec![("a.bin", b"first"), ("b.bin", b"second"), ("manifest.json", b"m")];
    let files = data.iter().map(|(n, d)| (format!("/comp/{n}"), d.to_vec())).collect();
    let server = LocalHttpServer::start(files);
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    server
        .config
        .lock()
        .unwrap()
        .redirects
        .insert("/comp/b.bin".to_string(), format!("http://{closed}/b.bin"));
    let comp = Component {
        id: "comp".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: data.iter().map(|(n, d)| catalog_file(n, d)).collect(),
    };
    let catalog = make_test_catalog(&server.base_url(), vec![comp]);
    let opts = InstallOptions::for_catalog(&catalog)
        .with_downloader(Downloader::new().with_retry_delays(vec![Duration::from_secs(1); 3]));
    let config = Arc::clone(&server.config);
    let heal = thread::spawn(move || {
        for _ in 0..1000 {
            let mut c = config.lock().unwrap();
            if c.requests.iter().any(|r| r.path == "/comp/b.bin") {
                c.redirects.clear();
                return;
            }
            drop(c);
            thread::sleep(Duration::from_millis(10));
        }
    });
    let report = install_components(
        &dir.path().join("models"),
        &catalog.components_for(ModelSet::Full),
        &opts,
        &NoFetchProgress,
        &|| false,
    )
    .expect("the second try gets the file");
    heal.join().unwrap();
    assert_eq!(3, report.downloaded_files);
}

#[test]
fn too_many_requests_waits_as_told_and_retries() {
    let _why = br_testwhy::why!("C11 a 429 from the model host ended the download; 408 and 429 are retried like 5xx and Retry-After is honoured");
    let dir = TestDir::new("retry-after");
    let server = LocalHttpServer::start(HashMap::from([("/m.bin".to_string(), b"data".to_vec())]));
    server.config.lock().unwrap().fail_429_remaining = 1;
    let started = std::time::Instant::now();
    Downloader::new()
        .with_retry_delays(vec![Duration::from_millis(1)])
        .download_file(&server.url("/m.bin"), &dir.path().join("m.bin"), 4, &sha256_hex(b"data"), &NoFetchProgress, &|| false)
        .expect("429 once then 200");
    assert!(started.elapsed() >= Duration::from_secs(1));
}

#[test]
fn a_component_that_lost_its_weights_is_partial_but_one_variant_is_enough() {
    let _why = br_testwhy::why!("sweep21 F4: a model whose weight file was removed (antivirus) still counted as Complete from its manifest alone, so no Download button came; a missing twin variant alone is normal and stays Complete");
    let dir = TestDir::new("lost-weights");
    let m = br#"{"id":"a"}"#.to_vec();
    let w = b"weights".to_vec();
    let comp = Component {
        id: "comp-a".to_string(),
        sets: vec!["full".to_string()],
        bytes: (m.len() + 3 * w.len()) as u64,
        files: vec![
            catalog_file("manifest.json", &m),
            catalog_file("model.int8.onnx", &w),
            catalog_file("model.onnx", &w),
            catalog_file("tokenizer.json", &w),
        ],
    };
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
    let c = dir.path().join("comp-a");
    fs::create_dir_all(&c).unwrap();
    for f in ["model.int8.onnx", "model.onnx", "tokenizer.json"] {
        fs::write(c.join(f), &w).unwrap();
    }
    fs::write(c.join("manifest.json"), &m).unwrap();
    let state = || installed_state(dir.path(), &catalog)[0].1;
    assert_eq!(state(), ComponentState::Complete);
    fs::remove_file(c.join("model.onnx")).unwrap();
    assert_eq!(state(), ComponentState::Complete, "one variant left");
    fs::write(c.join("model.int8.onnx"), b"cut").unwrap();
    assert_eq!(state(), ComponentState::Partial, "wrong size");
    fs::remove_file(c.join("model.int8.onnx")).unwrap();
    assert_eq!(state(), ComponentState::Partial, "no weights");
    fs::write(c.join("model.onnx"), &w).unwrap();
    fs::remove_file(c.join("tokenizer.json")).unwrap();
    assert_eq!(state(), ComponentState::Partial, "no tokenizer");
}

#[test]
fn a_selection_file_held_by_another_program_is_not_replaced_by_an_empty_one() {
    let _why = br_testwhy::why!("sweep21 F5: a failed read of selection.json counted as an empty selection and was saved, so models the user removed could come back by themselves");
    let dir = TestDir::new("held-selection");
    Selection::update(dir.path(), |s| {
        s.removed_components.insert("first".to_string());
    })
    .unwrap();
    let hold = |mode: u32| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(mode)
            .open(Selection::path(dir.path()))
            .unwrap()
    };
    let add = |id: &str| {
        Selection::update(dir.path(), |s| {
            s.removed_components.insert(id.to_string());
        })
    };
    let held = hold(4);
    assert!(add("second").is_err());
    drop(held);
    let held = hold(4);
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(80));
        drop(held);
    });
    add("third").expect("a short hold is waited out");
    release.join().unwrap();
    let left = Selection::load(dir.path()).removed_components;
    assert_eq!(left.into_iter().collect::<Vec<_>>(), ["first", "third"]);
}

#[test]
fn a_part_left_from_an_older_model_file_is_fetched_again_from_the_start() {
    let _why = br_testwhy::why!("sweep21 F6: a .part of an older revision was resumed, failed its hash after all the remaining bytes and ended the whole model download; the file starts over once");
    let dir = TestDir::new("old-part");
    let payload: Vec<u8> = (0..9_000).map(|i| (i % 251) as u8).collect();
    let manifest = br#"{"id":"m"}"#.to_vec();
    let server = LocalHttpServer::start(HashMap::from([
        ("/m/model.bin".to_string(), payload.clone()),
        ("/m/manifest.json".to_string(), manifest.clone()),
    ]));
    let install = |served_as: &[u8]| {
        let comp = Component {
            id: "m".to_string(),
            sets: vec!["full".to_string(), "minimal".to_string()],
            bytes: (payload.len() + manifest.len()) as u64,
            files: vec![catalog_file("manifest.json", &manifest), catalog_file("model.bin", served_as)],
        };
        let catalog = make_test_catalog(&server.base_url(), vec![comp]);
        fs::create_dir_all(dir.path().join("m")).unwrap();
        fs::write(dir.path().join("m").join("model.bin.part"), vec![9u8; 4_000]).unwrap();
        let comps = catalog.components_for(ModelSet::Minimal);
        let opts = InstallOptions::for_catalog(&catalog);
        install_components(dir.path(), &comps, &opts, &NoFetchProgress, &|| false)
    };
    let hits = || server.requests().iter().filter(|r| r.path == "/m/model.bin").count();
    install(&payload).expect("starts over");
    assert_eq!(fs::read(dir.path().join("m").join("model.bin")).unwrap(), payload);
    assert_eq!(hits(), 2);
    let err = install(&vec![7u8; 9_000]).expect_err("only once");
    assert!(matches!(err, FetchError::Verify { .. }));
    assert_eq!(hits(), 4);
}

#[test]
fn a_page_from_a_proxy_does_not_wipe_a_partial_model_file() {
    let _why = br_testwhy::why!("sweep21 F7: a 200 answer that was not the file (a proxy page) emptied the .part before its length was looked at, so gigabytes had to be fetched again");
    let dir = TestDir::new("proxy-page");
    let payload: Vec<u8> = (0..9_000).map(|i| (i % 251) as u8).collect();
    let server = LocalHttpServer::start(HashMap::from([(
        "/model.bin".to_string(),
        b"<html>Please sign in</html>".to_vec(),
    )]));
    server.config.lock().unwrap().ignore_range = true;
    let dl = Downloader::new().with_retry_delays(vec![]);
    let part = dir.path().join("model.bin.part");
    fs::write(&part, &payload[..4_000]).unwrap();
    let get = || {
        dl.download_file(
            &server.url("/model.bin"),
            &dir.path().join("model.bin"),
            payload.len() as u64,
            &sha256_hex(&payload),
            &NoFetchProgress,
            &|| false,
        )
    };
    assert!(matches!(get().expect_err("a page"), FetchError::Verify { .. }));
    assert_eq!(fs::metadata(&part).unwrap().len(), 4_000);
    {
        let mut cfg = server.config.lock().unwrap();
        cfg.files.insert("/model.bin".to_string(), payload.clone());
        cfg.ignore_range = false;
    }
    get().expect("resumes");
    assert_eq!(server.requests()[1].range.as_deref(), Some("bytes=4000-"));
}

#[test]
fn an_openvino_model_needs_both_its_files_and_no_bench_report() {
    let _why = br_testwhy::why!("sweep21 F4 review R5 R6: with only the .xml of an OpenVINO model left it still counted as Complete, and a Whisper folder without bench_report.json counted as Partial, which paused transcription");
    let dir = TestDir::new("openvino-pair");
    let w = b"weights".to_vec();
    let with = |path: &str, backend: br_fetch::Backend| CatalogFile {
        backend: Some(backend),
        ..catalog_file(path, &w)
    };
    let comp = Component {
        id: "comp-a".to_string(),
        sets: vec!["full".to_string()],
        bytes: 5 * w.len() as u64,
        files: vec![
            catalog_file("manifest.json", &w),
            catalog_file("bench_report.json", &w),
            with("text.bin", br_fetch::Backend::Openvino),
            with("text.onnx", br_fetch::Backend::Onnx),
            with("text.xml", br_fetch::Backend::Openvino),
        ],
    };
    let catalog = make_test_catalog("http://127.0.0.1:1/", vec![comp]);
    let c = dir.path().join("comp-a");
    fs::create_dir_all(&c).unwrap();
    let state = |files: &[&str]| {
        for f in ["manifest.json", "text.bin", "text.onnx", "text.xml"] {
            let _ = fs::remove_file(c.join(f));
            if f == "manifest.json" || files.contains(&f) {
                fs::write(c.join(f), &w).unwrap();
            }
        }
        installed_state(dir.path(), &catalog)[0].1
    };
    assert_eq!(state(&["text.bin", "text.onnx", "text.xml"]), ComponentState::Complete);
    assert_eq!(state(&["text.bin", "text.xml"]), ComponentState::Complete);
    assert_eq!(state(&["text.onnx"]), ComponentState::Complete);
    assert_eq!(state(&["text.onnx", "text.xml"]), ComponentState::Complete);
    assert_eq!(state(&["text.xml"]), ComponentState::Partial);
    assert_eq!(state(&["text.bin"]), ComponentState::Partial);
}

#[test]
fn a_model_download_survives_more_drops_than_retries_while_it_moves_on() {
    let _why = br_testwhy::why!("sweep21 F3: a model file got 4 connections in total, so unstable Wi-Fi ended a download that made progress each time; progress resets the retry count");
    let dir = TestDir::new("drops");
    let payload: Vec<u8> = (0..14_000).map(|i| (i % 251) as u8).collect();
    let manifest = br#"{"id":"m"}"#.to_vec();
    let server = LocalHttpServer::start(HashMap::from([
        ("/m/model.bin".to_string(), payload.clone()),
        ("/m/manifest.json".to_string(), manifest.clone()),
    ]));
    server.config.lock().unwrap().cut_after = Some(3_000);
    let comp = Component {
        id: "m".to_string(),
        sets: vec!["full".to_string(), "minimal".to_string()],
        bytes: (payload.len() + manifest.len()) as u64,
        files: vec![
            catalog_file("manifest.json", &manifest),
            catalog_file("model.bin", &payload),
        ],
    };
    let catalog = make_test_catalog(&server.base_url(), vec![comp]);
    let comps = catalog.components_for(ModelSet::Minimal);
    install_components(
        dir.path(),
        &comps,
        &InstallOptions::for_catalog(&catalog),
        &NoFetchProgress,
        &|| false,
    )
    .expect("every connection made progress");
    assert_eq!(fs::read(dir.path().join("m").join("model.bin")).unwrap(), payload);
    assert_eq!(server.requests().iter().filter(|r| r.path == "/m/model.bin").count(), 5);
}

struct StagedFixture {
    _dir: TestDir,
    models: PathBuf,
    server: LocalHttpServer,
    catalog: Catalog,
}

const STAGED_FILES: [(&str, &[u8], &[u8]); 3] = [
    ("weights.bin", b"old weights", b"the new weights"),
    ("shared.bin", b"the same in both", b"the same in both"),
    ("manifest.json", br#"{"id":"m-1.0"}"#, br#"{"id":"m-1.1"}"#),
];

impl StagedFixture {
    fn new(label: &str) -> Self {
        let dir = TestDir::new(label);
        let models = dir.path().join("models");
        let mut files = HashMap::new();
        for (name, old, new) in STAGED_FILES {
            fs::create_dir_all(models.join("m")).unwrap();
            fs::write(models.join("m").join(name), old).unwrap();
            for id in ["m", "absent", "full-only"] {
                files.insert(format!("/{id}/{name}"), new.to_vec());
            }
        }
        fs::create_dir_all(models.join("full-only")).unwrap();
        fs::write(models.join("full-only").join("manifest.json"), b"{}").unwrap();
        let server = LocalHttpServer::start(files);
        let comp = |id: &str, sets: &[&str]| Component {
            id: id.to_string(),
            sets: sets.iter().map(ToString::to_string).collect(),
            bytes: 0,
            files: STAGED_FILES.iter().map(|(n, _, new)| catalog_file(n, new)).collect(),
        };
        let catalog = make_test_catalog(
            &server.base_url(),
            vec![comp("m", &["full", "lite"]), comp("absent", &["full", "lite"]), comp("full-only", &["full"])],
        );
        Self { _dir: dir, models, server, catalog }
    }

    fn plan(&self, version: &str) -> br_fetch::ModelPlan {
        br_fetch::plan_for_installed(&self.models, &self.catalog, ModelSet::Lite, &Selection::default(), version).unwrap()
    }

    fn lock(&self) -> br_fetch::ModelsDirLock {
        br_fetch::ModelsDirLock::try_acquire(&self.models).unwrap().unwrap()
    }

    fn stage(&self, version: &str) -> Result<(), FetchError> {
        let opts = InstallOptions::for_catalog(&self.catalog);
        br_fetch::stage(&self.models, &self.plan(version), &opts, &self.lock(), &NoFetchProgress, &|| false)
    }

    fn settle(&self, version: &str) -> Result<br_fetch::Leftover, FetchError> {
        br_fetch::settle_staged(&self.models, &self.catalog, ModelSet::Lite, version, &|v| v == "9.0.0")
    }

    fn staged(&self) -> PathBuf {
        self.models.join(br_fetch::STAGED_DIR)
    }

    fn update_dir(&self) -> PathBuf {
        let manifest = &self.catalog.components[0].files[2];
        self.models.join("m").join(format!(".update-{}", &manifest.sha256[..12]))
    }

    fn model_is(&self, new: bool) -> bool {
        STAGED_FILES
            .iter()
            .all(|(n, o, w)| fs::read(self.models.join("m").join(n)).is_ok_and(|b| b == if new { *w } else { *o }))
    }
}

#[test]
fn staged_update_loads_only_changed_files_of_installed_models_and_switches_them() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: models come with the update; only changed files of models on this PC and of its edition are loaded, the old model stays whole until the switch and no staging folder is left");
    let f = StagedFixture::new("staged-basic");
    let plan = f.plan("0.7.2");
    assert_eq!(1, plan.components.len(), "{plan:?}");
    assert_eq!("m", plan.components[0].id);
    let names: Vec<&str> = plan.components[0].files.iter().map(|x| x.path.as_str()).collect();
    assert_eq!(vec!["weights.bin", "manifest.json"], names);
    let mut removed = Selection::default();
    removed.removed_components.insert("m".to_string());
    assert!(br_fetch::plan_for_installed(&f.models, &f.catalog, ModelSet::Lite, &removed, "0.7.2").unwrap().is_empty());

    f.stage("0.7.2").unwrap();
    assert!(f.model_is(false), "the old model works on until the switch");
    assert_eq!(2, f.server.requests().len());
    assert_eq!(br_fetch::Leftover::Kept, br_fetch::settle_staged(&f.models, &f.catalog, ModelSet::Lite, "0.7.1", &|v| v == "0.7.2").unwrap());
    assert_eq!(br_fetch::Leftover::Switched(vec!["m".to_string()]), f.settle("0.7.2").unwrap());
    assert!(f.model_is(true));
    assert!(!f.staged().exists());
    assert!(!f.models.join("absent").exists());
    assert_eq!(br_fetch::Leftover::Nothing, f.settle("0.7.2").unwrap());
}

#[test]
fn staged_switch_stopped_at_any_move_ends_in_a_whole_model() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: a power cut at any step of the switch leaves files that the next start finishes (0.8.0: also between the two moves of the manifest, where F8 dropped the update and left the model without one), or puts the old model back when a staged file is damaged");
    let names = ["weights.bin", "manifest.json"];
    for moves in 0..=7usize {
        for damaged in [false, true] {
            let f = StagedFixture::new(&format!("staged-cut-{moves}-{damaged}"));
            f.stage("0.7.2").unwrap();
            let update = f.update_dir();
            fs::create_dir_all(update.join(".old")).unwrap();
            for step in 0..moves {
                let (now, new) = (f.models.join("m"), f.staged().join("m"));
                match step {
                    0 | 1 => fs::rename(new.join(names[step]), update.join(names[step])).unwrap(),
                    2 => fs::write(update.join("ready"), b"").unwrap(),
                    _ => {
                        let name = names[(step - 3) / 2];
                        let (from, to) = if step % 2 == 1 {
                            (now.join(name), update.join(".old").join(name))
                        } else {
                            (update.join(name), now.join(name))
                        };
                        fs::rename(from, to).unwrap();
                    }
                }
            }
            let last = f.staged().join("m/manifest.json");
            let is_damaged = damaged && last.is_file();
            if is_damaged {
                fs::write(&last, br#"{"id":"m-9.9"}"#).unwrap();
            }
            let res = f.settle("0.7.2");
            assert_eq!(is_damaged, res.is_err(), "moves={moves} {res:?}");
            assert!(f.model_is(!is_damaged), "moves={moves} damaged={is_damaged}");
            assert!(!f.staged().exists(), "moves={moves}");
            assert!(!update.exists(), "moves={moves}");
        }
    }
}

#[test]
fn staged_switch_that_was_cut_with_a_damaged_moved_file_keeps_the_old_model_r1() {
    let _why = br_testwhy::why!("U1 port review 1 (04ec7242): a power cut after the update folder was marked ready left a damaged file in it; the plan was dropped but the folder stayed, and the next step switched the damaged file in without a check and deleted the old model; the update is undone first");
    for cut in 0..3usize {
        let f = StagedFixture::new(&format!("staged-moved-damage-{cut}"));
        f.stage("0.7.2").unwrap();
        let (update, m) = (f.update_dir(), f.models.join("m"));
        fs::create_dir_all(update.join(".old")).unwrap();
        for name in ["weights.bin", "manifest.json"] {
            fs::rename(f.staged().join("m").join(name), update.join(name)).unwrap();
        }
        fs::write(update.join("weights.bin"), b"\0\0\0 new weights").unwrap();
        fs::write(update.join("ready"), b"").unwrap();
        if cut > 0 {
            fs::rename(m.join("weights.bin"), update.join(".old/weights.bin")).unwrap();
        }
        if cut > 1 {
            fs::rename(update.join("weights.bin"), m.join("weights.bin")).unwrap();
        }
        assert!(matches!(f.settle("0.7.2"), Err(FetchError::Verify { .. })), "cut={cut}");
        assert_eq!(Vec::<String>::new(), br_fetch::finish_model_updates(&f.models, &f.catalog).unwrap(), "cut={cut}");
        assert!(f.model_is(false), "cut={cut}");
        assert!(!update.exists() && !f.staged().exists(), "cut={cut}");
    }
}

#[test]
fn a_dropped_plan_takes_its_unfinished_update_folder_along_r4() {
    let _why = br_testwhy::why!("U1 port review 4 (04ec7242): a switch cut before the update folder was marked ready left that folder behind for good when the plan was dropped; a ready one stays, it may hold the old files");
    for ready in [false, true] {
        let f = StagedFixture::new(&format!("staged-unready-{ready}"));
        f.stage("0.7.2").unwrap();
        let update = f.update_dir();
        fs::create_dir_all(&update).unwrap();
        fs::rename(f.staged().join("m/weights.bin"), update.join("weights.bin")).unwrap();
        if ready {
            fs::write(update.join("ready"), b"").unwrap();
        }
        br_fetch::discard_staged(&f.models, &f.lock()).unwrap();
        assert_eq!(ready, update.exists());
        assert!(f.model_is(false) && !f.staged().exists());
    }
}

#[test]
fn staged_switch_leaves_out_models_that_are_no_longer_wanted_or_whole() {
    let _why = br_testwhy::why!("U1 review 3: a model removed, left out by the edition or without one unchanged file while the update waited came back with only its changed files; the switch skips it");
    let f = StagedFixture::new("staged-removed");
    f.stage("0.7.2").unwrap();
    fs::remove_dir_all(f.models.join("m")).unwrap();
    Selection::update(&f.models, |s| {
        s.removed_components.insert("m".to_string());
    })
    .unwrap();
    assert_eq!(br_fetch::Leftover::Switched(vec![]), f.settle("0.7.2").unwrap());
    assert!(!f.models.join("m").exists() && !f.staged().exists());

    let mut f = StagedFixture::new("staged-edition");
    f.stage("0.7.2").unwrap();
    f.catalog.components[0].sets = vec!["full".to_string()];
    assert_eq!(br_fetch::Leftover::Switched(vec![]), f.settle("0.7.2").unwrap());
    assert!(f.model_is(false) && !f.staged().exists());

    for whole_folder in [false, true] {
        let f = StagedFixture::new(&format!("staged-gone-{whole_folder}"));
        f.stage("0.7.2").unwrap();
        if whole_folder {
            fs::remove_dir_all(f.models.join("m")).unwrap();
        } else {
            fs::remove_file(f.models.join("m/shared.bin")).unwrap();
        }
        assert_eq!(br_fetch::Leftover::Switched(vec![]), f.settle("0.7.2").unwrap());
        assert!(!f.staged().exists());
        assert_eq!(!whole_folder, fs::read(f.models.join("m/weights.bin")).is_ok_and(|b| b == STAGED_FILES[0].1));
        assert_eq!(!whole_folder, f.models.join("m").exists());
    }
}

#[test]
fn staged_switch_that_was_cut_puts_the_old_files_of_an_unwanted_model_back() {
    let _why = br_testwhy::why!("U1 re-check E: a switch cut half way and then not wanted any more was skipped without putting its old files back, so the model stayed half new; a removed model does not come back");
    for removed in [false, true] {
        let mut f = StagedFixture::new(&format!("staged-cut-unwanted-{removed}"));
        f.stage("0.7.2").unwrap();
        let (update, m) = (f.update_dir(), f.models.join("m"));
        fs::create_dir_all(update.join(".old")).unwrap();
        fs::write(update.join("ready"), b"").unwrap();
        fs::rename(f.staged().join("m/manifest.json"), update.join("manifest.json")).unwrap();
        fs::rename(m.join("weights.bin"), update.join(".old/weights.bin")).unwrap();
        fs::rename(f.staged().join("m/weights.bin"), m.join("weights.bin")).unwrap();
        if removed {
            fs::remove_dir_all(f.models.join("m")).unwrap();
        }
        f.catalog.components[0].sets = vec!["full".to_string()];
        assert_eq!(br_fetch::Leftover::Switched(vec![]), f.settle("0.7.2").unwrap());
        assert_eq!(!removed, f.model_is(false));
        assert_eq!(!removed, f.models.join("m").exists());
        assert!(!f.staged().exists() && !update.exists());
    }
}

#[test]
fn staged_switch_with_a_model_file_in_use_keeps_the_old_model_and_works_later() {
    use std::os::windows::fs::OpenOptionsExt;
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: a model file that another program holds open rolls the switch back; the next start switches");
    let f = StagedFixture::new("staged-in-use");
    f.stage("0.7.2").unwrap();
    let held = fs::OpenOptions::new().read(true).share_mode(1).open(f.models.join("m/manifest.json")).unwrap();
    assert!(matches!(f.settle("0.7.2"), Err(FetchError::FileOpen { .. })));
    drop(held);
    assert!(f.model_is(false));
    assert_eq!(br_fetch::Leftover::Switched(vec!["m".to_string()]), f.settle("0.7.2").unwrap());
    assert!(f.model_is(true));
}

#[test]
fn staged_files_that_a_changed_plan_still_needs_are_kept() {
    let _why = br_testwhy::why!("U1 re-check D: when one file of the plan changed, everything already loaded was deleted and loaded again; only the changed file is");
    let mut f = StagedFixture::new("staged-changed");
    f.stage("0.7.2").unwrap();
    f.catalog.components[0].files[0] = catalog_file("weights-2.bin", STAGED_FILES[0].2);
    fs::write(f.models.join("m/weights-2.bin"), STAGED_FILES[0].2).unwrap();
    f.stage("0.7.3").unwrap();
    assert_eq!(2, f.server.requests().len(), "the manifest is not loaded again");
    let left: Vec<_> = fs::read_dir(f.staged().join("m")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(vec!["manifest.json"], left);
}

#[test]
fn unfinished_staging_of_an_update_nobody_installs_goes_after_two_weeks() {
    let _why = br_testwhy::why!("U1 re-check C: the files of a cancelled update stayed as long as the update was offered; an unfinished staging folder goes after 14 days, a finished one waits for its update");
    let f = StagedFixture::new("staged-age");
    let age = |days: u64| {
        let plan = fs::OpenOptions::new().write(true).open(f.staged().join("plan.json")).unwrap();
        plan.set_modified(std::time::SystemTime::now() - Duration::from_secs(days * 86_400)).unwrap();
    };
    let settle = || br_fetch::settle_staged(&f.models, &f.catalog, ModelSet::Lite, "0.7.1", &|v| v == "0.7.2").unwrap();
    f.stage("0.7.2").unwrap();
    age(30);
    assert_eq!(br_fetch::Leftover::Kept, settle());
    br_fetch::stage_later(&f.models, &f.plan("0.7.2"), &f.lock()).unwrap();
    age(13);
    assert_eq!(br_fetch::Leftover::Kept, settle());
    age(15);
    assert_eq!(br_fetch::Leftover::Dropped, settle());
    assert!(f.model_is(false) && !f.staged().exists());
}

#[test]
fn staging_from_a_silent_server_ends_soon_after_the_limit_or_a_cancel() {
    let _why = br_testwhy::why!("U1 re-check B: a server that takes the connection and never answers held Cancel and the time limit up for 60 s; staging waits 10 s for an answer");
    let f = StagedFixture::new("staged-silent");
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let cat = f.catalog.clone().with_base_url_for_test(format!("http://{}/", silent.local_addr().unwrap()));
    let (opts, plan) = (InstallOptions::for_catalog(&cat), f.plan("0.7.2"));
    let started = std::time::Instant::now();
    let limit = Duration::from_secs(1);
    let res = br_fetch::stage_within(limit, &f.models, &plan, &opts, &f.lock(), &NoFetchProgress, &|| false);
    assert_eq!(br_fetch::Staged::TimeUp, res.unwrap());
    assert!(started.elapsed() < Duration::from_secs(25), "{:?}", started.elapsed());
    assert!(!br_fetch::staged_plan(&f.models).expect("the plan stays").1);
}

#[test]
fn staged_folder_of_another_update_is_reused_or_removed() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: a newer update with the same models reuses the loaded files; other or unreadable staging folders go, and an unfinished one is loaded on by its own version only");
    let mut f = StagedFixture::new("staged-other");
    f.stage("0.7.2").unwrap();
    f.stage("0.7.3").unwrap();
    assert_eq!(2, f.server.requests().len(), "same files: nothing loaded again");
    assert_eq!(br_fetch::Leftover::Dropped, f.settle("0.7.2").unwrap());
    assert!(!f.staged().exists());

    fs::create_dir_all(f.staged()).unwrap();
    fs::write(f.staged().join("plan.json"), b"{\"format\":2}").unwrap();
    assert_eq!(br_fetch::Leftover::Dropped, f.settle("0.7.3").unwrap());

    br_fetch::stage_later(&f.models, &f.plan("0.7.3"), &f.lock()).unwrap();
    assert!(matches!(f.settle("0.7.3").unwrap(), br_fetch::Leftover::Unfinished(_)));
    f.catalog.components[0].files[0] = catalog_file("weights.bin", b"another release");
    assert_eq!(br_fetch::Leftover::Dropped, f.settle("0.7.3").unwrap());
    assert!(f.model_is(false));
}

#[test]
fn staging_stops_on_bad_files_full_disk_and_links_without_touching_the_model() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: damaged download, full drive, no network and a linked model or staging folder never change the old model or a folder behind a link");
    let f = StagedFixture::new("staged-bad");
    let mut wrong = f.plan("0.7.2");
    wrong.components[0].files[0].sha256 = "0".repeat(64);
    let opts = InstallOptions::for_catalog(&f.catalog);
    let res = br_fetch::stage(&f.models, &wrong, &opts, &f.lock(), &NoFetchProgress, &|| false);
    assert!(matches!(res, Err(FetchError::Verify { .. })), "{res:?}");

    let mut plan = f.plan("0.7.2");
    plan.install_bytes = 1000;
    let full = InstallOptions::for_catalog(&f.catalog).with_free_space(|_| Ok(1000));
    let res = br_fetch::stage(&f.models, &plan, &full, &f.lock(), &NoFetchProgress, &|| false);
    assert!(matches!(res, Err(FetchError::NotEnoughSpace { .. })), "{res:?}");
    br_fetch::discard_staged(&f.models, &f.lock()).unwrap();

    let outside = f.models.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), b"keep").unwrap();
    let link = |at: &Path| {
        let ok = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(&outside).output().unwrap();
        assert!(ok.status.success());
    };
    link(&f.staged());
    f.stage("0.7.2").unwrap();
    assert!(outside.join("keep.txt").is_file());
    assert_eq!(1, fs::read_dir(&outside).unwrap().count());
    br_fetch::discard_staged(&f.models, &f.lock()).unwrap();
    assert!(f.model_is(false));

    fs::rename(f.models.join("m"), f.models.join("moved")).unwrap();
    link(&f.models.join("m"));
    fs::write(outside.join("manifest.json"), b"{}").unwrap();
    assert!(f.plan("0.7.2").is_empty());
}

#[test]
fn a_model_plan_as_0_7_1_wrote_it_still_reads() {
    let _why = br_testwhy::why!("U1 port verified 2026-12-25: an installed 0.7.1 reads the plan of a 0.8.0 Setup and 0.8.0 reads what 0.7.1 staged, so format 1 keeps its fields");
    let raw = br#"{"format":1,"version":"0.8.0","modelsDir":"C:\\m","installBytes":13,"repo":"Celarvel/BetterRecall-models","revision":"0123456789abcdef0123456789abcdef01234567","components":[{"id":"m","files":[{"path":"a.bin","size":3,"sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}]}]}"#;
    let plan = br_fetch::ModelPlan::from_json(raw).unwrap();
    assert_eq!((1, 13, 3), (plan.format, plan.install_bytes, plan.bytes()));
    assert_eq!(raw.to_vec(), serde_json::to_vec(&plan).unwrap());
}

#[test]
fn model_plans_that_leave_the_models_folder_or_host_are_refused() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: a plan from Setup is checked like the catalog; paths outside the model folder, other formats, odd repos and duplicate names are refused");
    let f = StagedFixture::new("staged-plan");
    let good = serde_json::to_value(f.plan("0.7.2")).unwrap();
    assert!(br_fetch::ModelPlan::from_json(good.to_string().as_bytes()).is_ok());
    let mut extra = good.clone();
    extra["later"] = "field".into();
    assert!(br_fetch::ModelPlan::from_json(extra.to_string().as_bytes()).is_ok(), "unknown fields are ignored");
    let bad = |pointer: &str, value: serde_json::Value| {
        let mut v = good.clone();
        *v.pointer_mut(pointer).unwrap() = value.clone();
        assert!(br_fetch::ModelPlan::from_json(v.to_string().as_bytes()).is_err(), "{pointer} = {value}");
    };
    bad("/format", 2.into());
    bad("/repo", "../evil".into());
    bad("/revision", "main".into());
    for id in ["..", ".old", "a/b", "C:", "ready", "plan.json"] {
        bad("/components/0/id", id.into());
    }
    for path in ["../x", "/x", "C:/x", "a\\b", "manifest.json"] {
        bad("/components/0/files/0/path", path.into());
    }
    bad("/components/0/files/0/sha256", "xyz".into());
    bad("/components/0/files", serde_json::json!([]));
}

#[test]
fn model_files_beside_setup_are_used_without_internet_u5() {
    let _why = br_testwhy::why!("U5 (D-57) verified 2026-12-25: Setup on a USB drive takes model files from the models folder next to it without a connection; a file with other content is loaded from the internet instead, and a model with a missing file does not hold back the complete ones");
    let stick = TestDir::new("stick");
    let put = |id: &str, name: &str, bytes: &[u8]| {
        fs::create_dir_all(stick.path().join(id)).unwrap();
        fs::write(stick.path().join(id).join(name), bytes).unwrap();
    };
    let offline = |c: &Catalog| {
        let mut c = c.clone();
        c.base_url = "http://127.0.0.1:1/".to_string();
        InstallOptions::for_catalog(&c).with_local_source(Some(stick.path().to_path_buf()))
    };
    for (name, _, new) in STAGED_FILES {
        put("m", name, new);
        if name != "weights.bin" {
            put("absent", name, new);
        }
        put("full-only", name, new);
    }

    let f = StagedFixture::new("stick-upgrade");
    br_fetch::stage(&f.models, &f.plan("0.7.2"), &offline(&f.catalog), &f.lock(), &NoFetchProgress, &|| false).unwrap();
    assert_eq!(br_fetch::Leftover::Switched(vec!["m".to_string()]), f.settle("0.7.2").unwrap());
    assert!(f.model_is(true));

    let fresh = TestDir::new("stick-fresh");
    let comps: Vec<&Component> = ["absent", "m", "full-only"].iter().map(|id| f.catalog.component(id).unwrap()).collect();
    let res = install_components(fresh.path(), &comps, &offline(&f.catalog), &NoFetchProgress, &|| false);
    assert!(matches!(res, Err(FetchError::Offline)), "{res:?}");
    let has = |id: &str| fresh.path().join(id).join("manifest.json").is_file();
    assert!(has("m") && has("full-only") && !has("absent"));

    let f = StagedFixture::new("stick-bad");
    put("m", "weights.bin", b"THE NEW WEIGHTS");
    let opts = InstallOptions::for_catalog(&f.catalog).with_local_source(Some(stick.path().to_path_buf()));
    br_fetch::stage(&f.models, &f.plan("0.7.2"), &opts, &f.lock(), &NoFetchProgress, &|| false).unwrap();
    assert_eq!(vec!["/m/weights.bin"], f.server.requests().iter().map(|r| r.path.clone()).collect::<Vec<_>>());
    f.settle("0.7.2").unwrap();
    assert!(f.model_is(true));
}

#[test]
fn every_web_client_trusts_the_certificates_windows_trusts() {
    let _why = br_testwhy::why!(
        "D-88: AI Ask said \"Provider unreachable\" for Gemini, OpenAI, Claude and others, because the TLS setup only knew a built-in root list; every TlsConfig uses RootCerts::PlatformVerifier"
    );
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates");
    let mut open = vec![crates.to_path_buf()];
    let mut seen = 0;
    while let Some(dir) = open.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "target" && n != "tests") {
                    open.push(path);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).expect("read source");
                for part in text.split("TlsConfig::builder()").skip(1) {
                    seen += 1;
                    let setup = part.split(".build()").next().unwrap_or_default();
                    assert!(
                        setup.contains("RootCerts::PlatformVerifier"),
                        "{} sets up TLS without the Windows certificates",
                        path.display()
                    );
                }
            }
        }
    }
    assert!(seen >= 3, "found only {seen} TLS setups");
}
