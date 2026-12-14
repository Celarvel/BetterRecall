// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use br_contracts::{
    AgentStatus, BenchDevice, BenchResult, BinaryFrame, DataPaths, Envelope, ErrorReply,
    FrameError, HotkeySettings, InstallLayout, LineError, LineProtocol, LineReader, McpToolList,
    ModelsList, ModelsProgress, OcrEntity, OcrLine, OcrResult, PipeNames, PurgeResult,
    ReindexStatus, SearchResponse, Settings, ThumbData, TokenBench, TranscribeResult,
    TranscriptSegment, UpdateProgress, UpdateStatus, WhisperLanguages, WorkerHello, WorkerRequest,
    WorkerResponse, full_path, hotkey_ok, to_json_string, valid_ai_endpoint,
};
use br_contracts::NsfwScores;
use serde::Serialize;
use serde::de::DeserializeOwned;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("contracts")
}

fn test_tmp_root() -> PathBuf {
    if let Some(t) = std::env::var_os("BR_TEST_TMP")
        && !t.is_empty()
    {
        return PathBuf::from(t);
    }
    if let Some(t) = std::env::var_os("CARGO_TARGET_DIR")
        && !t.is_empty()
    {
        return PathBuf::from(t).join("test-tmp");
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|d| d.parent()).map(|d| d.join("test-tmp")))
        .expect("unable to determine cargo target dir for test temp folder")
}

struct ScopedDir {
    path: PathBuf,
    junctions: Vec<PathBuf>,
}

impl ScopedDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = test_tmp_root()
            .join("br-contracts-tests")
            .join(format!("{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create test dir");
        Self {
            path: dir,
            junctions: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn add_junction(&mut self, link: PathBuf) {
        self.junctions.push(link);
    }
}

impl Drop for ScopedDir {
    fn drop(&mut self) {
        for j in &self.junctions {
            let _ = fs::remove_dir(j);
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn assert_fixture_roundtrip<T>(name: &str)
where
    T: DeserializeOwned + Serialize,
{
    let path = fixtures_dir().join(format!("{name}.json"));
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let parsed: T = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to deserialize {name} from {raw}: {e}"));
    let reserialized = to_json_string(&parsed)
        .unwrap_or_else(|e| panic!("failed to serialize {name}: {e}"));
    assert_eq!(reserialized, raw, "fixture mismatch for {name}");
}

#[test]
fn contract_fixtures_round_trip_identically() {
    let _why = br_testwhy::why!("documented: golden JSON files in tests/fixtures/contracts pin the IPC and worker wire format (agents.md 3.5)");
    assert_fixture_roundtrip::<WorkerRequest>("WorkerRequest");
    assert_fixture_roundtrip::<WorkerResponse>("WorkerResponse");
    assert_fixture_roundtrip::<WorkerHello>("WorkerHello");
    assert_fixture_roundtrip::<TranscriptSegment>("TranscriptSegment");
    assert_fixture_roundtrip::<TranscribeResult>("TranscribeResult");
    assert_fixture_roundtrip::<BenchDevice>("BenchDevice");
    assert_fixture_roundtrip::<TokenBench>("TokenBench");
    assert_fixture_roundtrip::<BenchResult>("BenchResult");
    assert_fixture_roundtrip::<OcrEntity>("OcrEntity");
    assert_fixture_roundtrip::<OcrLine>("OcrLine");
    assert_fixture_roundtrip::<OcrResult>("OcrResult");
    assert_fixture_roundtrip::<Settings>("Settings");
    assert_fixture_roundtrip::<AgentStatus>("AgentStatus");
    assert_fixture_roundtrip::<SearchResponse>("SearchResponse");
    assert_fixture_roundtrip::<ErrorReply>("ErrorReply");
    assert_fixture_roundtrip::<McpToolList>("McpToolList");
    assert_fixture_roundtrip::<ModelsList>("ModelsList");
    assert_fixture_roundtrip::<ModelsProgress>("ModelsProgress");
    assert_fixture_roundtrip::<UpdateStatus>("UpdateStatus");
    assert_fixture_roundtrip::<UpdateProgress>("UpdateProgress");
}

#[test]
fn frame_write_and_read_round_trip_with_start_token() {
    let _why = br_testwhy::why!("documented: worker protocol frame is u32 LE hdrLen + JSON header + u32 LE payLen + payload (agents.md 2.3)");
    let mut buf = Vec::new();
    BinaryFrame::write(&mut buf, br#"{"id":1}"#, &[1, 2, 3]).expect("write frame");
    assert_eq!(4 + 8 + 4 + 3, buf.len());

    let mut cur = Cursor::new(buf);
    let (h, p) = BinaryFrame::read(&mut cur)
        .expect("read frame")
        .expect("non-eof");
    assert_eq!(br#"{"id":1}"#, h.as_slice());
    assert_eq!(&[1u8, 2, 3], p.as_slice());
    assert!(BinaryFrame::read(&mut cur).expect("eof").is_none());
}

#[test]
fn frame_rejects_oversized_header_and_mid_frame_eof() {
    let _why = br_testwhy::why!("8b24383: worker binary frame enforces the 4 MiB MAX_HEADER_BYTES cap and rejects mid-frame EOF (agents.md 2.3)");
    let mut too_big = Vec::new();
    too_big.extend_from_slice(&((BinaryFrame::MAX_HEADER_BYTES as u32) + 1).to_le_bytes());
    let mut cur = Cursor::new(too_big);
    assert!(matches!(
        BinaryFrame::read(&mut cur),
        Err(FrameError::HeaderTooLarge)
    ));

    let mut partial = Cursor::new(vec![4u8, 0u8]);
    assert!(matches!(
        BinaryFrame::read(&mut partial),
        Err(FrameError::UnexpectedEof)
    ));
}

#[test]
fn floats_and_bytes_round_trip() {
    let _why = br_testwhy::why!("documented: worker embedding vector payloads use packed f32 little-endian bytes (agents.md 2.3)");
    let input = [1.5f32, -0.25, 0.0, 42.125];
    let bytes = BinaryFrame::floats_to_bytes(&input);
    assert_eq!(16, bytes.len());
    assert_eq!(input.to_vec(), BinaryFrame::bytes_to_floats(&bytes));
}

#[test]
fn whisper_languages_has_100_codes_and_is_case_sensitive() {
    let _why = br_testwhy::why!("6368726: arbitrary 2-3 letter codes passed audio.language; WhisperLanguages enforces the exact case-sensitive code list (agents.md 3.10)");
    assert_eq!(100, WhisperLanguages::ALL_CODES.len());
    assert!(WhisperLanguages::is_valid("auto"));
    assert!(WhisperLanguages::is_valid("en"));
    assert!(WhisperLanguages::is_valid("yue"));
    assert!(!WhisperLanguages::is_valid("EN"));
    assert!(!WhisperLanguages::is_valid("xx"));
}

#[test]
fn pipe_names_and_layout_paths() {
    let _why = br_testwhy::why!("documented: worker pipe naming (BetterRecall.worker.<32hex>), InstallLayout paths, DataPaths and user SID lookup (agents.md 2.1, 2.3)");
    let w = PipeNames::new_worker();
    assert!(w.starts_with("BetterRecall.worker."));
    assert_eq!("BetterRecall.worker.".len() + 32, w.len());
    assert_eq!(w, PipeNames::base(&format!(r"\\.\pipe\{w}")));
    assert_eq!(w, PipeNames::base(&format!(r"\pipe\{w}")));
    assert_eq!(
        PathBuf::from(r"C:\Prog\BR\BetterRecall.Agent.exe"),
        InstallLayout::full(Path::new(r"C:\Prog\BR"), InstallLayout::AGENT_EXE)
    );
    assert_eq!(
        PathBuf::from(r"C:\Prog\BR\BetterRecall.Agent.exe"),
        full_path(Path::new(r"C:\Prog\BR\worker\..\BetterRecall.Agent.exe")).unwrap()
    );
    assert_eq!(
        PathBuf::from(r"C:\home\logs"),
        DataPaths::logs_dir(Path::new(r"C:\home"))
    );
    let sid = PipeNames::user_sid().expect("user_sid");
    assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");
}

#[test]
fn exactly_4096_bytes_is_accepted_4097_is_rejected() {
    let _why = br_testwhy::why!("documented: public and MCP line-protocol requests are capped at 4096 bytes with exact TooLong error (agents.md 2.2)");
    let ok = format!("{}\n", "a".repeat(4096));
    let mut cur = Cursor::new(ok.as_bytes());
    assert_eq!(
        4096,
        LineProtocol::read_line(&mut cur, 4096)
            .unwrap()
            .unwrap()
            .len()
    );

    let bad = format!("{}\n", "a".repeat(4097));
    let mut cur = Cursor::new(bad.as_bytes());
    let err = LineProtocol::read_line(&mut cur, 4096).unwrap_err();
    assert!(matches!(err, LineError::TooLong(4096)));
    assert_eq!(LineProtocol::TOO_LONG_ERROR, err.to_string());

    let mut reader = LineReader::new(Cursor::new(ok.as_bytes()));
    assert_eq!(4096, reader.read_line(4096).unwrap().unwrap().len());
    let mut bad_reader = LineReader::new(Cursor::new(bad.as_bytes()));
    let err = bad_reader.read_line(4096).unwrap_err();
    assert_eq!(LineProtocol::TOO_LONG_ERROR, err.to_string());
}

#[test]
fn bom_and_cr_are_stripped() {
    let _why = br_testwhy::why!("documented: line-protocol framing strips UTF-8 BOM and trailing CR on every request line (agents.md 2.2)");
    let mut bytes = vec![0xEFu8, 0xBB, 0xBF];
    bytes.extend_from_slice(b"ping\r\nversion\r\n");
    let mut cur = Cursor::new(bytes.as_slice());
    assert_eq!(
        Some("ping".to_string()),
        LineProtocol::read_line(&mut cur, 4096).unwrap()
    );
    assert_eq!(
        Some("version".to_string()),
        LineProtocol::read_line(&mut cur, 4096).unwrap()
    );
    assert_eq!(None, LineProtocol::read_line(&mut cur, 4096).unwrap());

    let mut reader = LineReader::new(Cursor::new(bytes.as_slice()));
    assert_eq!(Some("ping".to_string()), reader.read_line(4096).unwrap());
    assert_eq!(Some("version".to_string()), reader.read_line(4096).unwrap());
    assert_eq!(None, reader.read_line(4096).unwrap());
}

#[test]
fn last_line_without_newline_and_utf8() {
    let _why = br_testwhy::why!("documented: line-protocol framing accepts UTF-8 requests including a final line without trailing newline (agents.md 2.2)");
    let mut cur = Cursor::new("search cà phê 東京".as_bytes());
    assert_eq!(
        Some("search cà phê 東京".to_string()),
        LineProtocol::read_line(&mut cur, 4096).unwrap()
    );
    assert_eq!(None, LineProtocol::read_line(&mut cur, 4096).unwrap());
}

#[test]
fn empty_lines_come_back_empty() {
    let _why = br_testwhy::why!("documented: line-protocol reader returns empty strings for blank lines without closing the stream (agents.md 2.2)");
    let mut cur = Cursor::new(b"\n\r\nping\n".as_slice());
    assert_eq!(
        Some(String::new()),
        LineProtocol::read_line(&mut cur, 4096).unwrap()
    );
    assert_eq!(
        Some(String::new()),
        LineProtocol::read_line(&mut cur, 4096).unwrap()
    );
    assert_eq!(
        Some("ping".to_string()),
        LineProtocol::read_line(&mut cur, 4096).unwrap()
    );
}

#[test]
fn envelope_shapes() {
    let _why = br_testwhy::why!("documented: pipe response envelope wire format is {ok:true,data:..} or {ok:false,error:..} (agents.md 2.2)");
    assert_eq!(r#"{"ok":true,"data":null}"#, Envelope::ok_raw("null"));
    assert_eq!(
        r#"{"ok":false,"error":"Store is locked."}"#,
        Envelope::error("Store is locked.")
    );
    let (ok, _, err) = Envelope::parse(&Envelope::error("x")).unwrap();
    assert!(!ok);
    assert_eq!(Some("x".to_string()), err);
}

#[test]
fn purge_result_omits_undeleted_when_nothing_is_left() {
    let _why = br_testwhy::why!("documented: purge all wire reply omits undeleted when zero files remain (agents.md 2.2)");
    let r = PurgeResult {
        purged: 3,
        undeleted: None,
    };
    assert_eq!(r#"{"purged":3}"#, to_json_string(&r).unwrap());
}

#[test]
fn thumb_data_base64_round_trip() {
    let _why = br_testwhy::why!("documented: ThumbData wire JSON encodes image bytes in base64 field (agents.md 2.2)");
    let t = ThumbData {
        id: "s_1".into(),
        mime: "image/webp".into(),
        width: 320,
        height: 180,
        bytes: vec![1, 2, 3, 255],
    };
    let json = to_json_string(&t).unwrap();
    assert!(json.contains(r#""base64":"AQID/w==""#), "json={json}");
    let back: ThumbData = serde_json::from_str(&json).unwrap();
    assert_eq!(t, back);
}

fn default_home_path() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .expect("LOCALAPPDATA");
    local.join("BetterRecall")
}

#[test]
fn default_home_keeps_plain_names_other_homes_get_the_mutex_suffix() {
    let _why = br_testwhy::why!("c22f453, bbb4259: dev/test instances shared pipes and mutexes with installed home; non-default homes must append .<16 hex SHA-256> (agents.md 2.4)");
    let default = default_home_path();
    let sid = "S-1-5-21-1";
    assert_eq!(format!("BetterRecall.ui.{sid}"), PipeNames::ui(sid, &default));
    assert_eq!(
        format!("BetterRecall.mcp.{sid}"),
        PipeNames::mcp(sid, &default)
    );
    assert_eq!(
        format!("BetterRecall.{sid}"),
        PipeNames::public("BetterRecall", sid, &default)
    );
    assert_eq!(
        PipeNames::SHOW_LAUNCHER_EVENT,
        PipeNames::show_launcher_event_for(&default)
    );
    assert_eq!("BetterRecall.UI", PipeNames::ui_instance_key_for(&default));

    let other = test_tmp_root().join("some-home");
    let mutex_name = PipeNames::agent_mutex_for(&other);
    let suffix = &mutex_name[PipeNames::AGENT_MUTEX.len()..];
    assert_eq!(17, suffix.len());
    assert!(suffix.starts_with('.'));
    assert!(
        suffix[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'F'))
    );
    assert_eq!(
        format!("BetterRecall.ui.{sid}{suffix}"),
        PipeNames::ui(sid, &other)
    );
    assert_eq!(
        format!("BetterRecall.mcp.{sid}{suffix}"),
        PipeNames::mcp(sid, &other)
    );
    assert_eq!(
        format!("x.{sid}{suffix}"),
        PipeNames::public(r"\\.\pipe\x", sid, &other)
    );
    assert_eq!(
        format!("{}{suffix}", PipeNames::SHOW_LAUNCHER_EVENT),
        PipeNames::show_launcher_event_for(&other)
    );
    assert_eq!(
        format!("BetterRecall.UI{suffix}"),
        PipeNames::ui_instance_key_for(&other)
    );
    let other_slash = PathBuf::from(format!("{}\\", other.display()));
    assert_eq!(
        PipeNames::ui(sid, &other),
        PipeNames::ui(sid, &other_slash)
    );
    assert!(PipeNames::reserved(&PipeNames::ui(sid, &other)));
}

#[test]
fn dev_build_refuses_the_default_home_without_the_flag() {
    let _why = br_testwhy::why!("PRIVACY tag (layout.rs), bbb4259: dev builds opened the user's real default home; .devbuild must refuse default home unless explicitly allowed");
    let default = default_home_path();
    let dir = ScopedDir::new("dev-guard");
    assert!(!InstallLayout::refuses_home(dir.path(), &default, false));
    fs::write(dir.path().join(InstallLayout::DEV_BUILD_MARKER), "dev").unwrap();
    assert!(InstallLayout::refuses_home(dir.path(), &default, false));
    assert!(!InstallLayout::refuses_home(dir.path(), &default, true));
    let scratch_home = test_tmp_root().join("scratch-home");
    assert!(!InstallLayout::refuses_home(
        dir.path(),
        &scratch_home,
        false
    ));
    fs::write(dir.path().join(InstallLayout::INSTALL_MARKER), "0.3.0-dev\n").unwrap();
    assert!(!InstallLayout::refuses_home(dir.path(), &default, false));
}

#[test]
fn real_path_resolves_junctions() {
    let _why = br_testwhy::why!("23eb638: SUBST and junction paths broke pipe trust and allowClients; InstallLayout::real_path must resolve junctions via GetFinalPathNameByHandleW");
    let mut dir = ScopedDir::new("s5l-b8");
    let real_app = dir.path().join("b8-real");
    let ver_real = real_app.join("0.2.4-bbbbbbbbbbbb");
    fs::create_dir_all(&ver_real).unwrap();
    let junc_app = dir.path().join("b8-junc");

    let st = Command::new("cmd.exe")
        .args([
            "/c",
            "mklink",
            "/J",
            &junc_app.to_string_lossy(),
            &real_app.to_string_lossy(),
        ])
        .status()
        .expect("cmd.exe /c mklink /J failed to spawn");
    assert!(
        st.success() && junc_app.exists(),
        "mklink /J failed to create junction {} -> {} (exit {:?})",
        junc_app.display(),
        real_app.display(),
        st.code()
    );
    dir.add_junction(junc_app.clone());

    let expected_real = InstallLayout::real_path(&real_app);
    assert_eq!(expected_real, InstallLayout::real_path(&junc_app));
    assert_eq!(
        expected_real
            .join("0.2.4-bbbbbbbbbbbb")
            .join("nonexistent.exe"),
        InstallLayout::real_path(&junc_app.join("0.2.4-bbbbbbbbbbbb").join("nonexistent.exe"))
    );
}

#[test]
fn envelope_parse_raw_keeps_data_text_exactly() {
    let _why = br_testwhy::why!("5971307: Rust MCP server reordered agent JSON data keys; Envelope::parse_raw must preserve exact raw data text (agents.md 5)");
    let line = r#"{"ok":true,"data":{"zeta":1,"alpha":2.50,"name":"ä"}}"#;
    let (ok, data, err) = Envelope::parse_raw(line).unwrap();
    assert!(ok);
    assert_eq!(data.as_deref(), Some(r#"{"zeta":1,"alpha":2.50,"name":"ä"}"#));
    assert!(err.is_none());

    let (ok, data, err) = Envelope::parse_raw(r#"{"ok":false,"error":"Locked."}"#).unwrap();
    assert!(!ok);
    assert!(data.is_none());
    assert_eq!(err.as_deref(), Some("Locked."));

    let (ok, data, _) = Envelope::parse_raw(r#"{"ok":true,"data":null}"#).unwrap();
    assert!(ok);
    assert_eq!(data.as_deref(), Some("null"));
    assert!(Envelope::parse_raw("not json").is_err());
}

#[test]
fn hotkey_ok_detects_reordered_and_spaced_duplicates_s6_9() {
    let _why = br_testwhy::why!("S6-9 (2086149): reordered or spaced duplicate hotkeys passed validation; hotkey_ok must compare canonical modifier order (agents.md 5)");
    let mut h = HotkeySettings {
        pause: "Ctrl+Alt+P".to_string(),
        timeline: "Alt+Ctrl+P".to_string(),
        ..HotkeySettings::default()
    };
    assert!(!hotkey_ok(&h, &h.pause));
    assert!(!hotkey_ok(&h, &h.timeline));

    h.timeline = "Ctrl + Alt + p".to_string();
    assert!(!hotkey_ok(&h, &h.pause));
    assert!(!hotkey_ok(&h, &h.timeline));

    h.timeline = "Alt+Shift+P".to_string();
    assert!(hotkey_ok(&h, &h.pause));
    assert!(hotkey_ok(&h, &h.timeline));
}

#[test]
fn valid_ai_endpoint_rejects_path_whitespace_control_and_unbracketed_colons_s6_11() {
    let _why = br_testwhy::why!("S6-11 (2086149): AI endpoints with whitespace, control chars or unbracketed colons passed validation; valid_ai_endpoint must reject them (agents.md 5)");
    assert!(!valid_ai_endpoint("https://api.example.com/v1 /chat"));
    assert!(!valid_ai_endpoint("https://api.example.com/v1\t/chat"));
    assert!(!valid_ai_endpoint("https://api.example.com/v1\n/chat"));
    assert!(!valid_ai_endpoint("https://a:b:443"));
    assert!(!valid_ai_endpoint("https://foo:bar:8443/v1"));
    assert!(valid_ai_endpoint("https://api.example.com:443/v1"));
    assert!(valid_ai_endpoint("https://[::1]:8443/v1"));
    assert!(valid_ai_endpoint("http://[::1]:8080/v1"));
}

#[test]
fn reindex_status_and_worker_hello_ocr_model_serde_roundtrip() {
    let _why = br_testwhy::why!("documented: ReindexStatus and WorkerHello.ocrModel wire JSON format omits None optionals and uses camelCase (agents.md 2.2, 2.3, 3.5)");
    let offer = ReindexStatus {
        offer_ocr: 42,
        offer_embed: 17,
        active: false,
        phase: None,
        total: 0,
        done: 0,
        eta_secs: None,
        state: None,
    };
    let json = to_json_string(&offer).expect("ser offer");
    assert!(json.contains("\"offerOcr\":42"));
    assert!(json.contains("\"offerEmbed\":17"));
    assert!(!json.contains("phase"));
    assert!(!json.contains("etaSecs"));
    assert!(!json.contains("state"));
    let back: ReindexStatus = serde_json::from_str(&json).expect("de offer");
    assert_eq!(offer, back);

    let running = ReindexStatus {
        offer_ocr: 0,
        offer_embed: 0,
        active: true,
        phase: Some("ocr".to_string()),
        total: 100,
        done: 25,
        eta_secs: Some(90),
        state: Some("running".to_string()),
    };
    let json_run = to_json_string(&running).expect("ser running");
    assert!(json_run.contains("\"phase\":\"ocr\""));
    assert!(json_run.contains("\"etaSecs\":90"));
    assert!(json_run.contains("\"state\":\"running\""));
    let back_run: ReindexStatus = serde_json::from_str(&json_run).expect("de running");
    assert_eq!(running, back_run);

    let mut hello = WorkerHello {
        protocol: 1,
        device: "CPU".to_string(),
        ep: "OpenVINO".to_string(),
        model: "m".to_string(),
        revision: "r".to_string(),
        dim: 768,
        asr: false,
        vad: false,
        missing: Vec::new(),
        nsfw_device: None,
        ocr_device: Some("onnx CPU".to_string()),
        image_embedding: None,
        ocr_model: None,
        text_revision: None,
        nsfw_level: None,
        nsfw_precision: None,
        embedding_model: None,
        nsfw_head: None,
        lanes: None,
    };
    let j_absent = to_json_string(&hello).expect("ser hello absent");
    assert!(!j_absent.contains("ocrModel"));
    let h_absent: WorkerHello = serde_json::from_str(&j_absent).expect("de hello absent");
    assert_eq!(None, h_absent.ocr_model);

    hello.ocr_model = Some("rec_vi.onnx@0123456789ab".to_string());
    let j_present = to_json_string(&hello).expect("ser hello present");
    assert!(j_present.contains("\"ocrModel\":\"rec_vi.onnx@0123456789ab\""));
    let h_present: WorkerHello = serde_json::from_str(&j_present).expect("de hello present");
    assert_eq!(hello.ocr_model, h_present.ocr_model);
}

#[test]
fn worker_response_nsfw_scores_round_trip() {
    let _why = br_testwhy::why!("documented: WorkerResponse.nsfwScores wire format omits None and deserializes older responses without the field (agents.md 2.3, 3.5)");
    let plain = WorkerResponse::ok(7);
    let j_plain = to_json_string(&plain).expect("ser plain");
    assert!(!j_plain.contains("nsfwScores"));
    let back: WorkerResponse = serde_json::from_str(&j_plain).expect("de plain");
    assert_eq!(None, back.nsfw_scores);

    let old: WorkerResponse =
        serde_json::from_str(r#"{"id":3,"ok":true,"dropped":"nsfw"}"#).expect("de old");
    assert_eq!(Some("nsfw".to_string()), old.dropped);
    assert_eq!(None, old.nsfw_scores);

    let mut drop = WorkerResponse::ok(8);
    drop.dropped = Some("nsfw".to_string());
    drop.nsfw_scores = Some(NsfwScores {
        head_yes: None,
        head_border: None,
        filter_nsfw: Some(0.875),
        filter_border: Some(0.125),
    });
    let j_drop = to_json_string(&drop).expect("ser drop");
    assert!(j_drop.contains("\"nsfwScores\":{\"filterNsfw\":0.875,\"filterBorder\":0.125}"), "{j_drop}");
    let back: WorkerResponse = serde_json::from_str(&j_drop).expect("de drop");
    assert_eq!(drop, back);
}

#[test]
fn audio_state_no_device_flags_serde() {
    let _why = br_testwhy::why!("documented: AgentStatus.audio omits false noOutputDevice/noMicDevice flags and reads older JSON (agents.md 2.2, 3.5)");
    let old: br_contracts::AudioState =
        serde_json::from_str(r#"{"system":true,"mic":false}"#).expect("de old audio state");
    assert!(!old.no_output_device && !old.no_mic_device);
    assert_eq!(
        r#"{"system":true,"mic":false}"#,
        to_json_string(&old).expect("ser old audio state")
    );

    let st = br_contracts::AudioState {
        no_output_device: true,
        no_mic_device: true,
        ..Default::default()
    };
    let j = to_json_string(&st).expect("ser audio state");
    assert!(j.contains("\"noOutputDevice\":true"), "{j}");
    assert!(j.contains("\"noMicDevice\":true"), "{j}");
    let back: br_contracts::AudioState = serde_json::from_str(&j).expect("de audio state");
    assert_eq!(st, back);
}

#[test]
fn capture_drops_serde_round_trip_and_old_status_compat() {
    let _why = br_testwhy::why!("documented: AgentStatus.captureDrops wire JSON omits empty guard map and remains backward-compatible with AgentStatus.json (agents.md 2.2, 3.5)");
    let drops = br_contracts::CaptureDrops {
        unchecked: 2,
        ocr_timeouts: 3,
        nsfw: 1,
        worker_busy: 4,
        superseded: 5,
        guard: std::collections::BTreeMap::new(),
        since: chrono::Utc::now(),
    };
    let j = to_json_string(&drops).expect("ser capture drops");
    assert!(!j.contains("\"guard\""), "{j}");
    let back: br_contracts::CaptureDrops = serde_json::from_str(&j).expect("de capture drops");
    assert_eq!(drops.unchecked, back.unchecked);
    assert_eq!(drops.ocr_timeouts, back.ocr_timeouts);
    assert_eq!(drops.nsfw, back.nsfw);
    assert_eq!(drops.worker_busy, back.worker_busy);
    assert_eq!(drops.superseded, back.superseded);

    let fixture_raw = fs::read_to_string(fixtures_dir().join("AgentStatus.json"))
        .expect("read AgentStatus.json");
    let st: AgentStatus = serde_json::from_str(&fixture_raw).expect("de AgentStatus without captureDrops");
    assert!(!st.ocr_not_installed);
    assert_eq!(None, st.capture_drops);
    assert_eq!(None, st.replay_text);
}

#[test]
fn replay_text_status_serde_round_trip() {
    let _why = br_testwhy::why!("documented: AgentStatus.replayText wire JSON uses lowercase reason enum and camelCase fields (agents.md 2.2, 3.5)");
    use br_contracts::{ReplayTextReason, ReplayTextStatus};
    let rt = ReplayTextStatus {
        reason: ReplayTextReason::Behind,
        unchecked_secs: 72,
        screens: 2,
    };
    let j = to_json_string(&rt).expect("ser replay text");
    assert!(j.contains("\"reason\":\"behind\""), "{j}");
    assert!(j.contains("\"uncheckedSecs\":72"), "{j}");
    assert!(j.contains("\"screens\":2"), "{j}");
    let back: ReplayTextStatus = serde_json::from_str(&j).expect("de replay text");
    assert_eq!(rt, back);
}

#[test]
fn audio_state_dropping_and_models_missing_serde() {
    let _why = br_testwhy::why!("documented: AgentStatus.audio dropping/modelsMissing wire JSON defaults false on older payloads (agents.md 2.2, 3.5)");
    let old: br_contracts::AudioState =
        serde_json::from_str(r#"{"system":true,"mic":false}"#).expect("de old audio state");
    assert!(!old.dropping && !old.models_missing);
    let st = br_contracts::AudioState {
        system: true,
        dropping: true,
        models_missing: true,
        ..Default::default()
    };
    let j = to_json_string(&st).expect("ser audio state");
    assert!(j.contains("\"dropping\":true"), "{j}");
    assert!(j.contains("\"modelsMissing\":true"), "{j}");
    let back: br_contracts::AudioState = serde_json::from_str(&j).expect("de audio state");
    assert_eq!(st, back);
}

#[test]
fn capture_info_round_trip_and_missing_optionals() {
    let _why = br_testwhy::why!("documented: info verb CaptureInfo wire JSON uses camelCase, omits None optionals and reads minimal payloads (agents.md 2.2, 3.5)");
    let info = br_contracts::CaptureInfo {
        id: "s_1".to_string(),
        exe: "chrome.exe".to_string(),
        monitor: 1,
        width: 1280,
        height: 720,
        change_pct: Some(12.5),
        is_switch: true,
        ocr_rev: Some("ppocr-v5".to_string()),
        image_mime: "image/webp".to_string(),
        image_bytes: 4096,
    };
    let j = serde_json::to_string(&info).expect("ser info");
    assert!(j.contains("\"changePct\":12.5") && j.contains("\"isSwitch\":true"), "{j}");
    let back: br_contracts::CaptureInfo = serde_json::from_str(&j).expect("de info");
    assert_eq!(info, back);
    let min: br_contracts::CaptureInfo =
        serde_json::from_str("{\"id\":\"s_2\",\"exe\":\"a.exe\",\"monitor\":0,\"width\":1,\"height\":1}")
            .expect("de minimal info");
    assert_eq!(None, min.change_pct);
    assert!(!min.is_switch && min.ocr_rev.is_none() && min.image_mime.is_empty());
    let none = br_contracts::CaptureInfo { id: "a".to_string(), ..Default::default() };
    let j = serde_json::to_string(&none).expect("ser none");
    assert!(!j.contains("changePct") && !j.contains("ocrRev"), "{j}");
}

#[test]
fn transcribe_result_without_speech_ms_deserialises() {
    let _why = br_testwhy::why!("documented: worker TranscribeResult defaults speechMs to 0 when reading older JSON payloads (agents.md 2.3, 3.5)");
    let r: br_contracts::models::TranscribeResult = serde_json::from_str(
        r#"{"speech":true,"text":"hi","language":"en","segments":[],"ms":5}"#,
    )
    .unwrap();
    assert_eq!(0, r.speech_ms);
    let back = serde_json::to_value(&r).unwrap();
    assert_eq!(0, back["speechMs"]);
}

#[test]
fn new_audio_capture_without_fg_app_deserialises() {
    let _why = br_testwhy::why!("documented: NewAudioCapture wire JSON defaults missing fgApp to empty string for backward compatibility (agents.md 3.5)");
    let c: br_contracts::NewAudioCapture = serde_json::from_str(
        r#"{"ts":"2026-12-09T01:00:00Z","source":"system","durationMs":4200,"text":"hi","language":"en","app":"teams"}"#,
    )
    .unwrap();
    assert_eq!("", c.fg_app);
}

#[test]
fn capture_recheck_and_wgc_border_serde() {
    let _why = br_testwhy::why!("documented: capture recheck reply and AgentStatus.wgcBorder wire JSON format omit None and round-trip (agents.md 2.2, 3.5)");
    let r = br_contracts::CaptureRecheck {
        borderless: "allowed".to_string(),
    };
    let j = to_json_string(&r).expect("ser capture recheck");
    assert_eq!(r#"{"borderless":"allowed"}"#, j);
    let back: br_contracts::CaptureRecheck = serde_json::from_str(&j).expect("de capture recheck");
    assert_eq!(r, back);

    let fixture_raw = fs::read_to_string(fixtures_dir().join("AgentStatus.json"))
        .expect("read AgentStatus.json");
    let mut st: AgentStatus = serde_json::from_str(&fixture_raw).expect("de AgentStatus");
    assert_eq!(None, st.wgc_border);
    assert!(!to_json_string(&st).unwrap().contains("wgcBorder"));
    st.wgc_border = Some("off-user".to_string());
    let sj = to_json_string(&st).unwrap();
    assert!(sj.contains(r#""wgcBorder":"off-user""#), "{sj}");
    let st_back: AgentStatus = serde_json::from_str(&sj).unwrap();
    assert_eq!(Some("off-user"), st_back.wgc_border.as_deref());
}

#[test]
fn index_queue_long_rule() {
    let _why = br_testwhy::why!("documented: IndexQueueStatus long-queue hysteresis thresholds (600/300 s wait, 500/250 count) and camelCase JSON format (agents.md 3.5)");
    use br_contracts::index_queue_long as f;
    assert!(f(10, Some(601), false));
    assert!(!f(10, Some(600), false));
    assert!(f(10, Some(400), true));
    assert!(!f(10, Some(299), true));
    assert!(!f(10, None, true));
    assert!(!f(10, None, false));
    assert!(f(501, None, false));
    assert!(!f(500, None, false));
    assert!(f(300, Some(10), true));
    assert!(!f(249, Some(10), true));
    let q = br_contracts::IndexQueueStatus { waiting_new: 7, backlog: 2, jobs_per_min: None, wait_secs: None, long: false };
    let j = serde_json::to_string(&q).unwrap();
    assert_eq!(r#"{"waitingNew":7,"backlog":2,"long":false}"#, j);
    let back: br_contracts::IndexQueueStatus = serde_json::from_str(&j).unwrap();
    assert_eq!(q, back);
}

#[test]
fn ocr_bench_rows_round_trip_and_old_json_reads() {
    let _why = br_testwhy::why!("documented: BenchResult.ocr OcrBenchRow wire/cache JSON format and backward compatibility with old BenchResult JSON (agents.md 2.3, 3.5)");
    let row = br_contracts::OcrBenchRow {
        engine: "br".into(),
        model: Some("lite".into()),
        precision: Some("int8".into()),
        device: "cpu".into(),
        ms: 6_020.5,
        mem_mb: Some(310.0),
        ok: true,
        error: None,
        languages_covered: true,
        meets_target: false,
        picked: true,
    };
    let j = serde_json::to_string(&row).unwrap();
    assert!(j.contains("\"languagesCovered\":true") && j.contains("\"memMb\""), "{j}");
    assert!(!j.contains("meetsTarget"), "{j}");
    let back: br_contracts::OcrBenchRow = serde_json::from_str(&j).unwrap();
    assert_eq!(row, back);
    let old = r#"{"chosen":"CPU","devices":[]}"#;
    let b: br_contracts::BenchResult = serde_json::from_str(old).unwrap();
    assert!(b.ocr.is_none());
    assert!(!br_contracts::to_json_string(&b).unwrap().contains("ocr"));
}

#[test]
fn ocr_pick_applies_to_auto_settings_only() {
    let _why = br_testwhy::why!("documented: OCR benchmark pick applies only to auto settings while explicit user choices win (agents.md 3.10, System Capabilities)");
    use br_contracts::model_pick::{ModelPick, PickKey, PickSource};
    use br_contracts::ocr_models::apply_pick;
    let p = ModelPick {
        kind: "ocr".into(),
        class: "medium".into(),
        precision: Some("fp32".into()),
        device: "cpu".into(),
        ms_or_rtf: 900.0,
        mem_mb: None,
        meets_target: true,
        key: PickKey::default(),
        measured_utc: String::new(),
    };
    assert_eq!(
        ("medium".to_string(), "fp32".to_string(), "cpu".to_string(), PickSource::Auto),
        apply_pick("auto", "auto", "auto", Some(&p))
    );
    assert_eq!(
        ("lite".to_string(), "int8".to_string(), "igpu".to_string(), PickSource::User),
        apply_pick("lite", "int8", "igpu", Some(&p))
    );
    assert_eq!(
        ("auto".to_string(), "auto".to_string(), "auto".to_string(), PickSource::Auto),
        apply_pick("auto", "auto", "auto", None)
    );
    assert_eq!(br_contracts::ocr_models::OcrModel::Medium, br_contracts::ocr_models::OcrModel::resolve("medium", true));
}

