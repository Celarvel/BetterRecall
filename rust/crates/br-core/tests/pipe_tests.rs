// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Ported `PipeTests.cs` + pipe/trust/throttle/StepClock/AgentPresence/CliPurge tests from
//! BatchHCoreTests, Sweep2Tests, Sweep3KTests, Sweep3LCoreTests, Sweep4LTests, Sweep5LTests.

mod common;

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::{CaptureKind, CaptureMeta, Envelope, PipeNames, Settings};
use br_core::{
    AuditThrottle, CancelToken, CommandDeps, CommandProcessor, KeyVault, PeerInfo, PipeClient,
    PipeConnectResult, PipeKind, PipeManager, PipeServer, ProcessInfo, SettingsStore,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::core::{PCWSTR, PWSTR};

use common::a3::{FakeAgent, FakeEmbedder, FakeThumbs, test_pipe_name};
use common::{TempHome, TempStore};

unsafe fn read_kernel_sddl(handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_KERNEL_OBJECT,
    };
    use windows::Win32::Security::{
        DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR,
    };
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::core::PWSTR;

    let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: caller guarantees handle is a valid kernel handle; sd receives a LocalAlloc security descriptor freed below.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            info,
            None,
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    if status.0 != 0 || sd.0.is_null() {
        return None;
    }
    let mut out_str = PWSTR::null();
    // SAFETY: sd is a valid security descriptor from GetSecurityInfo and out_str receives a LocalAlloc wide string.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            info,
            &mut out_str,
            None,
        )
    };
    // SAFETY: sd was allocated by GetSecurityInfo and is freed once here.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if ok.is_err() || out_str.0.is_null() {
        return None;
    }
    // SAFETY: out_str is a non-null LocalAlloc NUL-terminated UTF-16 string from ConvertSecurityDescriptorToStringSecurityDescriptorW, freed here.
    let result = unsafe {
        let mut len = 0usize;
        while *out_str.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(out_str.0, len);
        let s = OsString::from_wide(slice).to_string_lossy().into_owned();
        let _ = LocalFree(Some(HLOCAL(out_str.0.cast::<c_void>())));
        s
    };
    Some(result)
}

struct PipeFixture {
    _store_tmp: TempStore,
    store: Arc<br_core::EncryptedStore>,
    _home: TempHome,
    tag: String,
    settings: Arc<SettingsStore>,
    _vault: Arc<KeyVault>,
    agent: Arc<FakeAgent>,
    embedder: Arc<FakeEmbedder>,
    pipes: PipeManager,
    processor: Arc<CommandProcessor>,
}

impl PipeFixture {
    fn new() -> Self {
        let mut store_tmp = TempStore::new();
        let store = Arc::new(store_tmp.store.take().expect("store"));
        let home = TempHome::new(Some("dpapi"));
        let tag = test_pipe_name("pt");
        let settings = Arc::new(SettingsStore::load(home.path()));
        common::a3::let_test_programs_read(&settings);
        assert!(
            settings
                .try_update(&serde_json::json!({"ipc": {"enabled": true}}))
                .is_none()
        );
        let s_for_vault = settings.clone();
        let vault = Arc::new(KeyVault::new(
            home.path(),
            move || s_for_vault.current(),
            None,
            false,
        ));
        let agent = Arc::new(FakeAgent::new());
        let embedder = Arc::new(FakeEmbedder::new());
        let st_for_proc = store.clone();
        let processor = Arc::new(CommandProcessor::new(CommandDeps {
            settings: settings.clone(),
            store: Arc::new(move || Some(st_for_proc.clone())),
            keys: vault.clone(),
            agent: agent.clone(),
            embedder: embedder.clone(),
            thumbnailer: Arc::new(FakeThumbs::new()),
            purge_all: Arc::new(|_| 0),
            purge_all_undeleted: None,
            blobs: None,
            home: None,
            password: None,
            ai_key: None,
            describer: None,
            redactor: None,
            chat_http: None,
            chat_providers: None,
        }));
        processor.attach();
        let tag_for_names = tag.clone();
        let st_for_pm = store.clone();
        let pipes = PipeManager::new(
            settings.clone(),
            processor.clone(),
            Path::new(r"C:\NotTheInstallDir"),
            Arc::new(move || Some(st_for_pm.clone())),
            Some(Arc::new(move |k, s| match k {
                PipeKind::Ui => format!("{tag_for_names}.ui"),
                PipeKind::Mcp => format!("{tag_for_names}.mcp"),
                PipeKind::Public => format!("{tag_for_names}.{}", s.ipc.pipe_name),
            })),
        );
        pipes.start();
        Self {
            processor,
            _store_tmp: store_tmp,
            store,
            _home: home,
            tag,
            settings,
            _vault: vault,
            agent,
            embedder,
            pipes,
        }
    }

    fn name(&self, k: PipeKind) -> String {
        match k {
            PipeKind::Ui => format!("{}.ui", self.tag),
            PipeKind::Mcp => format!("{}.mcp", self.tag),
            PipeKind::Public => format!("{}.{}", self.tag, self.settings.current().ipc.pipe_name),
        }
    }

    fn set(&self, json: serde_json::Value) {
        assert!(self.settings.try_update(&json).is_none());
    }

    fn connect(&self, k: PipeKind) -> PipeClient {
        let self_exe = ProcessInfo::current_image().expect("current image");
        let (r, c) = PipeClient::connect(&self.name(k), &self_exe, 2000, &CancelToken::none());
        assert_eq!(PipeConnectResult::Ok, r);
        c.expect("client")
    }
}

impl Drop for PipeFixture {
    fn drop(&mut self) {
        self.pipes.stop();
    }
}

fn wait_for(cond: impl Fn() -> bool) {
    for _ in 0..100 {
        if cond() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(cond());
}

#[test]
fn public_pipe_round_trip_with_client_trust_check() {
    let _why = br_testwhy::why!("documented: PipeClient verifies server PID and image path on connect, exchanges JSON lines, and server writes connect audit row (agents.md 2.2)");
    let f = PipeFixture::new();
    let mut c = f.connect(PipeKind::Public);
    assert_eq!(ProcessInfo::current_pid(), c.server_pid());
    let line = c.request("ping", &CancelToken::none()).unwrap().unwrap();
    let (ok, d, _) = Envelope::parse(&line).unwrap();
    assert!(ok);
    assert!(d.unwrap()["pong"].as_bool().unwrap());

    let line2 = c.request("VERSION", &CancelToken::none()).unwrap().unwrap();
    assert!(Envelope::parse(&line2).unwrap().0);
    let audit = f.store.read_audit(5).unwrap();
    assert!(audit.iter().any(|a| {
        a.verb == "connect" && a.pipe == "ipc" && a.client_pid == ProcessInfo::current_pid()
    }));
}

#[test]
fn client_rejects_wrong_server_image_and_reports_not_running() {
    let _why = br_testwhy::why!("documented: PipeClient rejects a server whose executable does not match expected agent image with NotTrusted and missing pipe with NotRunning (agents.md 2.2)");
    let f = PipeFixture::new();
    let self_exe = ProcessInfo::current_image().unwrap();
    let (r, c) = PipeClient::connect(
        &f.name(PipeKind::Public),
        r"C:\Program Files\BetterRecall\BetterRecall.Agent.exe",
        2000,
        &CancelToken::none(),
    );
    assert_eq!(PipeConnectResult::NotTrusted, r);
    assert!(c.is_none());

    let (r, c) = PipeClient::connect(
        &format!("{}.nothing", f.tag),
        &self_exe,
        300,
        &CancelToken::none(),
    );
    assert_eq!(PipeConnectResult::NotRunning, r);
    assert!(c.is_none());
}

#[test]
fn ui_pipe_rejects_other_images() {
    let _why = br_testwhy::why!("documented: UI pipe rejects any process other than ui/BetterRecall.UI.exe with Client not allowed. and closes immediately (agents.md 2.1, 2.2)");
    let f = PipeFixture::new();
    let mut c = f.connect(PipeKind::Ui);
    let line = c.read_line(&CancelToken::none()).unwrap().unwrap();
    assert_eq!("{\"ok\":false,\"error\":\"Client not allowed.\"}", line);
    assert!(c.read_line(&CancelToken::none()).unwrap().is_none());
    wait_for(|| {
        f.store
            .read_audit(10)
            .unwrap()
            .iter()
            .any(|a| a.verb == "rejected" && a.pipe == "ui")
    });
}

#[test]
fn allow_clients_narrows_the_public_pipe() {
    let _why = br_testwhy::why!("documented: non-empty ipc.allowClients restricts public pipe access to listed executable paths only (agents.md 2.1, 3.10)");
    let f = PipeFixture::new();
    let self_exe = ProcessInfo::current_image().unwrap();
    f.set(serde_json::json!({"ipc": {"allowClients": [r"C:\Tools\other.exe"]}}));
    {
        let mut c = f.connect(PipeKind::Public);
        let line = c.read_line(&CancelToken::none()).unwrap().unwrap();
        assert_eq!(
            Some("Client not allowed.".to_string()),
            Envelope::parse(&line).unwrap().2
        );
    }
    f.set(serde_json::json!({"ipc": {"allowClients": [self_exe.to_uppercase()]}}));
    {
        let mut c = f.connect(PipeKind::Public);
        let line = c.request("ping", &CancelToken::none()).unwrap().unwrap();
        assert!(Envelope::parse(&line).unwrap().0);
    }
}

#[test]
fn security_descriptor_has_deny_network_user_only_and_medium_label() {
    let _why = br_testwhy::why!("documented: named pipe SDDL enforces current-user-only protected DACL, denies NETWORK (NU), and sets medium integrity label (ME) (agents.md 2.2); SDDL prints well-known accounts as aliases (built-in Administrator = LA, as on GitHub runners), so the user is matched in SDDL form");
    let probe = PipeServer::new(
        &test_pipe_name("sddl"),
        PipeKind::Public,
        |_| true,
        |_, _| {},
        None,
    );
    let inst = probe.create_instance(true).expect("create instance");
    // SAFETY: inst holds an open named pipe handle owned for the duration of read_sddl.
    let sddl = unsafe { read_kernel_sddl(inst.raw_handle()) }.expect("read_sddl");
    let sid = PipeNames::user_sid().unwrap();
    let user = sddl_trustee(&sid);
    assert!(sddl.contains(&format!("O:{user}")), "sddl={sddl}");
    assert!(sddl.contains("(D;;FA;;;NU)"), "sddl={sddl}");
    assert!(sddl.contains("D:P"), "sddl={sddl}");
    assert!(sddl.contains("(ML;;NWNR;;;ME)"), "sddl={sddl}");
    assert!(!sddl.contains(";;;SY)"), "sddl={sddl}");
    assert!(!sddl.contains(";;;BA)"), "sddl={sddl}");
}

#[test]
fn first_pipe_instance_flag_refuses_a_second_server() {
    let _why = br_testwhy::why!("documented: PipeServer uses FILE_FLAG_FIRST_PIPE_INSTANCE to stop pipe squatting by a second server (agents.md 2.2)");
    let f = PipeFixture::new();
    let other = PipeServer::new(
        &f.name(PipeKind::Public),
        PipeKind::Public,
        |_| true,
        |_, _| {},
        None,
    );
    other.start().expect_err("second server must fail");
}

#[test]
fn settings_toggle_pipes_live() {
    let _why = br_testwhy::why!("documented: PipeManager starts and stops public and MCP pipes live when ipc.enabled or mcp.enabled changes (agents.md 2.2)");
    let f = PipeFixture::new();
    let self_exe = ProcessInfo::current_image().unwrap();
    assert!(f.pipes.mcp().is_none());
    f.set(serde_json::json!({"mcp": {"enabled": true}}));
    wait_for(|| f.pipes.mcp().is_some());
    {
        let mut c = f.connect(PipeKind::Mcp);
        let line = c.read_line(&CancelToken::none()).unwrap().unwrap();
        assert_eq!(
            Some("Client not allowed.".to_string()),
            Envelope::parse(&line).unwrap().2
        );
    }
    let old_name = f.name(PipeKind::Public);
    f.set(serde_json::json!({"ipc": {"pipeName": "Renamed"}}));
    wait_for(|| f.pipes.public().is_some_and(|p| p.name().ends_with("Renamed")));
    assert_eq!(
        PipeConnectResult::NotRunning,
        PipeClient::connect(&old_name, &self_exe, 300, &CancelToken::none()).0
    );
    {
        let mut c = f.connect(PipeKind::Public);
        let line = c.request("ping", &CancelToken::none()).unwrap().unwrap();
        assert!(Envelope::parse(&line).unwrap().0);
    }
    f.set(serde_json::json!({"ipc": {"enabled": false}, "mcp": {"enabled": false}}));
    wait_for(|| f.pipes.public().is_none() && f.pipes.mcp().is_none());
    assert_eq!(
        PipeConnectResult::NotRunning,
        PipeClient::connect(&f.name(PipeKind::Public), &self_exe, 300, &CancelToken::none()).0
    );
}

#[test]
fn stop_does_not_wait_for_one_slow_pipe_before_the_others() {
    let _why = br_testwhy::why!("C4 (7ca50f3): sequential pipe stop let one slow client keep other pipes serving at shutdown; PipeManager must stop all pipes in parallel (agents.md 5)");
    let f = PipeFixture::new();
    let self_exe = ProcessInfo::current_image().unwrap();
    f.set(serde_json::json!({"mcp": {"enabled": true}}));
    wait_for(|| f.pipes.mcp().is_some());
    let entered = Arc::new(AtomicBool::new(false));
    let e2 = entered.clone();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let r2 = release.clone();
    *f.embedder.on_embed.lock().unwrap() = Some(Box::new(move |_q, _ct| {
        e2.store(true, Ordering::Release);
        let (lock, cv) = &*r2;
        let guard = lock.lock().unwrap();
        let _ = cv.wait_timeout_while(guard, Duration::from_secs(10), |done| !*done);
        Err(br_core::EmbedError::Cancelled)
    }));
    let mut c = f.connect(PipeKind::Public);
    let slow = thread::spawn(move || {
        let _ = c.request("search hello", &CancelToken::none());
    });
    wait_for(|| entered.load(Ordering::Acquire));
    let mcp_name = f.name(PipeKind::Mcp);
    assert_eq!(
        PipeConnectResult::Ok,
        PipeClient::connect(&mcp_name, &self_exe, 300, &CancelToken::none()).0
    );
    let started = Instant::now();
    thread::scope(|sc| {
        sc.spawn(|| f.pipes.stop());
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut mcp_stopped = false;
        while Instant::now() < deadline {
            if PipeClient::connect(&mcp_name, &self_exe, 100, &CancelToken::none()).0
                == PipeConnectResult::NotRunning
            {
                mcp_stopped = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        assert!(
            mcp_stopped,
            "MCP pipe still serving while the public pipe waits for its slow handler"
        );
    });
    assert!(started.elapsed() < Duration::from_secs(7));
    let _ = slow.join();
}

#[test]
fn four_concurrent_clients() {
    let _why = br_testwhy::why!("documented: public named pipe serves 4 concurrent client instances (agents.md 2.2)");
    let f = PipeFixture::new();
    let mut clients: Vec<PipeClient> = (0..4).map(|_| f.connect(PipeKind::Public)).collect();
    for c in &mut clients {
        let r = c.request("ping", &CancelToken::none()).unwrap().unwrap();
        assert!(Envelope::parse(&r).unwrap().0);
    }
}

#[test]
fn oversized_line_gets_error_and_close() {
    let _why = br_testwhy::why!("documented: public pipe request exceeding 4096 bytes returns Line exceeds 4096 bytes. and closes the connection (agents.md 2.2)");
    let f = PipeFixture::new();
    let mut c = f.connect(PipeKind::Public);
    let big = format!("search {}", "x".repeat(5000));
    let line = c.request(&big, &CancelToken::none()).unwrap().unwrap();
    assert_eq!("{\"ok\":false,\"error\":\"Line exceeds 4096 bytes.\"}", line);
    assert!(c.read_line(&CancelToken::none()).unwrap().is_none());
}

#[test]
fn bom_and_crlf_on_the_wire() {
    let _why = br_testwhy::why!("documented: pipe server strips leading UTF-8 BOM and CRLF line endings on the wire (agents.md 2.2)");
    let f = PipeFixture::new();
    let stream = PipeClient::connect_raw(&f.name(PipeKind::Public), 2000).expect("raw connect");
    let raw = [0xEFu8, 0xBB, 0xBF, b'p', b'i', b'n', b'g', b'\r', b'\n'];
    stream.write_all(&raw, None, &CancelToken::none()).unwrap();
    let mut reader = br_core::PipeLineReader::new(stream, 4096);
    let line = reader
        .read_line(1 << 20, Some(Duration::from_secs(5)), &CancelToken::none())
        .unwrap()
        .unwrap();
    assert!(Envelope::parse(&line).unwrap().0);
}

#[test]
fn subscribe_status_and_captures_streams() {
    let _why = br_testwhy::why!("documented: subscribe streams status updates and subscribe captures streams capture events without leaking full OCR text (agents.md 2.2)");
    let f = PipeFixture::new();
    let mut s = f.connect(PipeKind::Public);
    assert_eq!(
        "{\"ok\":true,\"data\":{\"subscribed\":true}}",
        s.request("subscribe", &CancelToken::none()).unwrap().unwrap()
    );
    f.agent.raise_status();
    let line = s
        .read_line_timeout(Duration::from_secs(5), &CancelToken::none())
        .unwrap()
        .unwrap();
    let (ok, d, _) = Envelope::parse(&line).unwrap();
    assert!(ok);
    assert!(d.unwrap()["capturing"].as_bool().unwrap());

    let mut c = f.connect(PipeKind::Public);
    assert_eq!(
        "{\"ok\":true,\"data\":{\"subscribed\":\"captures\"}}",
        c.request("subscribe captures", &CancelToken::none())
            .unwrap()
            .unwrap()
    );
    let ts = DateTime::parse_from_rfc3339("2026-11-10T07:40:12Z")
        .unwrap()
        .with_timezone(&Utc);
    f.agent.raise_capture(&CaptureMeta {
        id: "s_1".to_string(),
        ts,
        kind: CaptureKind::Screen,
        app: "chrome.exe".to_string(),
        title: "SECRET TITLE".to_string(),
        monitor: 0,
        duration_ms: 0,
        has_thumb: true,
        embedded: true,
        site: String::new(),
        replay_id: None,
        replay_offset_ms: None,
    });
    let ev = c
        .read_line_timeout(Duration::from_secs(5), &CancelToken::none())
        .unwrap()
        .unwrap();
    assert_eq!(
        "{\"ok\":true,\"data\":{\"id\":\"s_1\",\"ts\":\"2026-11-10T07:40:12Z\",\"kind\":\"screen\",\"app\":\"chrome.exe\"}}",
        ev
    );
    assert!(!ev.contains("SECRET"));
}

#[test]
fn a_capture_stream_ends_with_its_approval() {
    let _why = br_testwhy::why!("0.8.0 D-26: a program that subscribed to captures went on receiving them after its approval for 15 minutes had ended; the stream closes with the approval");
    let f = PipeFixture::new();
    f.settings.try_update(&serde_json::json!({ "ipc": { "allowClients": [] } }));
    f.agent.process_created.store(7, Ordering::Release);
    *f.agent.outside.lock().unwrap() = Some(br_core::ipc::gate_callers::OutsideCaller {
        process: Some("process:1:7".into()),
        ..br_core::ipc::gate_callers::OutsideCaller::unknown()
    });
    let mut c = f.connect(PipeKind::Public);
    let ask = |c: &mut PipeClient| c.request("subscribe captures", &CancelToken::none()).unwrap().unwrap();
    assert!(ask(&mut c).contains("approval_pending"));
    let t = Instant::now();
    while !ask(&mut c).contains("subscribed") {
        assert!(t.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(20));
    }
    let mut ui = br_core::ClientSession::new(PipeKind::Ui, 1, "ui.exe");
    let list = f.processor.handle(&mut ui, "read-access", &CancelToken::none()).line;
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let end = format!("read-access end {}", list["data"]["temporary"][0]["id"].as_str().unwrap());
    let line = f.processor.handle(&mut ui, &end, &CancelToken::none()).line;
    assert!(Envelope::parse(&line).unwrap().0, "{line}");
    let end = c.read_line_timeout(Duration::from_secs(5), &CancelToken::none());
    assert!(matches!(end, Ok(None)), "{end:?}");
}

#[test]
fn slow_subscriber_is_disconnected() {
    let _why = br_testwhy::why!("documented: subscribe drops slow subscribers once 64 queued events overflow instead of growing memory unboundedly (agents.md 2.2)");
    let f = PipeFixture::new();
    let mut s = f.connect(PipeKind::Public);
    assert!(
        Envelope::parse(&s.request("subscribe", &CancelToken::none()).unwrap().unwrap())
            .unwrap()
            .0
    );
    for _ in 0..5000 {
        f.agent.raise_status();
    }
    let mut lines = 0;
    while let Ok(Some(_)) = s.read_line_timeout(Duration::from_secs(10), &CancelToken::none()) {
        lines += 1;
        if lines >= 5000 {
            break;
        }
    }
    assert!(lines < 5000, "expected server disconnect, read {lines}");
}

#[test]
fn idle_connection_is_closed() {
    let _why = br_testwhy::why!("documented: non-UI pipe connections close after ipc.idleTimeoutS of inactivity (agents.md 2.2, 3.10)");
    let f = PipeFixture::new();
    f.pipes
        .set_idle_timeout_for_test(Some(Duration::from_millis(500)));
    let mut c = f.connect(PipeKind::Public);
    let sw = Instant::now();
    let res = c
        .read_line_timeout(Duration::from_secs(5), &CancelToken::none())
        .unwrap();
    assert!(res.is_none());
    let secs = sw.elapsed().as_secs_f64();
    assert!((0.3..=3.0).contains(&secs), "elapsed={secs}");
}

#[test]
fn server_check_rejects_a_peer_that_started_after_the_connection() {
    let _why = br_testwhy::why!("aea96af: PID reuse bypassed image-only pipe trust; PipeServer must reject peers whose process start time is after connect time (agents.md 2.2, 5)");
    let server = PipeServer::new(
        &test_pipe_name("b14"),
        PipeKind::Public,
        |_| true,
        |_, _| {},
        None,
    );
    let now = Utc::now();
    let peer = PeerInfo {
        pid: ProcessInfo::current_pid(),
        session: ProcessInfo::current_session(),
        sid: Some(ProcessInfo::current_sid().to_string()),
        integrity_rid: 0x2000,
        app_container: false,
        image: ProcessInfo::current_image(),
        created_utc: Some(now + ChronoDuration::seconds(5)),
    };
    assert_eq!(Some("pid reuse"), server.check(&peer, Some(now)));
    let older = PeerInfo {
        created_utc: Some(now - ChronoDuration::seconds(5)),
        ..peer
    };
    assert_eq!(None, server.check(&older, Some(now)));
}

#[test]
fn client_image_lookup_refuses_a_process_newer_than_the_connection() {
    let _why = br_testwhy::why!("aea96af: PID reuse guard on client image lookup rejects processes started after the connection timestamp bound (agents.md 2.2, 5)");
    let pid = ProcessInfo::current_pid();
    let past = Utc::now() - ChronoDuration::days(365);
    assert!(ProcessInfo::image_path_if_started_before(pid, past).is_none());
    let future = Utc::now() + ChronoDuration::seconds(5);
    assert!(ProcessInfo::image_path_if_started_before(pid, future).is_some());
}

#[test]
fn throttle_merges_repeats_per_key_and_caps_the_total() {
    let _why = br_testwhy::why!("aea96af: AuditThrottle merges repeated connect/reject events per key (case-insensitive) and enforces per-minute global cap (agents.md 2.2, 5)");
    let t = AuditThrottle::new(Duration::from_secs(60), 3, 512);
    let t0 = std::time::Instant::now();
    assert_eq!(1, t.admit("a", t0));
    for _ in 0..50 {
        assert_eq!(0, t.admit("a", t0 + Duration::from_secs(1)));
    }
    let t1 = t0 + Duration::from_secs(60);
    assert_eq!(51, t.admit("A", t1));
    assert_eq!(1, t.admit("b", t1));
    assert_eq!(1, t.admit("c", t1));
    assert_eq!(0, t.admit("d", t1));
    assert_eq!(2, t.admit("d", t0 + Duration::from_secs(180)));
}

#[test]
fn pipe_server_reject_throttle_uses_monotonic_clock_b4() {
    let _why = br_testwhy::why!("B4 (175c6aa): after system clock stepped back, rejected pipe connects stopped being audited; AuditThrottle must use monotonic clock (agents.md 5)");
    let name = format!("brtest.b4.{}", std::process::id());
    let rejects: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(Vec::new()));
    let rejects_cb = rejects.clone();
    let srv = PipeServer::new(
        &name,
        PipeKind::Public,
        |_| false,
        |_, _| {},
        Some(Arc::new(move |_, _, _, times| {
            rejects_cb.lock().unwrap().push(times);
        })),
    );
    let base = std::time::Instant::now();
    let fake_mono = Arc::new(Mutex::new(base));
    let fm = fake_mono.clone();
    srv.set_monotonic_now_for_test(move || *fm.lock().unwrap());
    srv.start().expect("start");

    let self_exe = ProcessInfo::current_image().unwrap();
    let connect_rejected = |pipe_name: &str| {
        let mut c = PipeClient::connect(pipe_name, &self_exe, 5_000, &CancelToken::none())
            .1
            .expect("connect");
        let line = c.read_line(&CancelToken::none()).unwrap().unwrap();
        assert!(line.contains("Client not allowed."));
    };

    connect_rejected(&name);
    connect_rejected(&name);
    connect_rejected(&name);
    assert_eq!(vec![1], *rejects.lock().unwrap());

    *fake_mono.lock().unwrap() = base + Duration::from_secs(61);
    connect_rejected(&name);
    assert_eq!(vec![1, 3], *rejects.lock().unwrap());

    drop(srv);
}

#[test]
fn revoked_means_a_permission_turned_off() {
    let _why = br_testwhy::why!("documented: turning off any public IPC permission switch triggers live connection drop via PipeManager::revoked (agents.md 2.2)");
    let on = br_contracts::IpcSettings {
        allow_control: true,
        allow_purge: true,
        allow_thumbnails: true,
        work_while_locked: true,
        ..Default::default()
    };
    assert!(!PipeManager::revoked(&on, &on));
    assert!(PipeManager::revoked(
        &on,
        &br_contracts::IpcSettings {
            allow_control: false,
            ..on.clone()
        }
    ));
    assert!(PipeManager::revoked(
        &on,
        &br_contracts::IpcSettings {
            allow_purge: false,
            ..on.clone()
        }
    ));
    assert!(PipeManager::revoked(
        &on,
        &br_contracts::IpcSettings {
            allow_thumbnails: false,
            ..on.clone()
        }
    ));
    assert!(PipeManager::revoked(
        &on,
        &br_contracts::IpcSettings {
            work_while_locked: false,
            ..on.clone()
        }
    ));
}

#[test]
fn removing_a_client_from_allow_clients_drops_its_live_connection() {
    let _why = br_testwhy::why!("aea96af: changing ipc.allowClients kept already-connected clients alive; removing a client must drop its live public connection immediately (agents.md 2.2, 5)");
    let f = PipeFixture::new();
    let self_exe = ProcessInfo::current_image().unwrap();
    f.set(serde_json::json!({"ipc": {"allowClients": [self_exe]}}));
    let mut c = f.connect(PipeKind::Public);
    assert!(
        Envelope::parse(&c.request("ping", &CancelToken::none()).unwrap().unwrap())
            .unwrap()
            .0
    );
    f.set(serde_json::json!({"ipc": {"allowClients": [r"C:\Tools\other.exe"]}}));
    let line = c
        .read_line_timeout(Duration::from_secs(5), &CancelToken::none())
        .unwrap();
    assert!(line.is_none());
}

#[test]
fn turning_a_permission_off_drops_live_connections() {
    let _why = br_testwhy::why!("documented: turning off a public IPC permission (such as ipc.allowControl) drops live public connections immediately (agents.md 2.2)");
    let f = PipeFixture::new();
    f.set(serde_json::json!({"ipc": {"allowControl": true}}));
    let mut c = f.connect(PipeKind::Public);
    assert!(
        Envelope::parse(&c.request("ping", &CancelToken::none()).unwrap().unwrap())
            .unwrap()
            .0
    );
    f.set(serde_json::json!({"ipc": {"allowControl": false}}));
    let line = c
        .read_line_timeout(Duration::from_secs(5), &CancelToken::none())
        .unwrap();
    assert!(line.is_none());
}

#[test]
fn pipe_manager_names_follow_home() {
    let _why = br_testwhy::why!("bbb4259: dev/test instances shared pipe names with installed home; PipeManager must scope UI, public and MCP pipe names to the data home (agents.md 2.4, 5)");
    let home = TempHome::new(Some("dpapi"));
    let s = Settings::default();
    let ui = PipeManager::default_name_for_home(PipeKind::Ui, &s, home.path());
    let pub_name = PipeManager::default_name_for_home(PipeKind::Public, &s, home.path());
    let mcp = PipeManager::default_name_for_home(PipeKind::Mcp, &s, home.path());
    let sid = PipeNames::user_sid().unwrap();
    assert_eq!(PipeNames::ui(&sid, home.path()), ui);
    assert_eq!(PipeNames::public(&s.ipc.pipe_name, &sid, home.path()), pub_name);
    assert_eq!(PipeNames::mcp(&sid, home.path()), mcp);
}

#[test]
fn same_install_file_fixed_install_and_home_shim() {
    let _why = br_testwhy::why!("B12 (7ca50f3), F3 (4e45a58): allowClients entries for 0.2.x versioned files and app/bin/betterrecall.cmd must map to the fixed install folder only (agents.md 2.2, 5)");
    let install = Path::new(r"C:\Users\u\AppData\Local\Programs\BetterRecall");
    let cli = Some(r"C:\Users\u\AppData\Local\Programs\BetterRecall\betterrecall.exe");
    let shim = r"C:\Users\u\AppData\Local\BetterRecall\app\bin\betterrecall.cmd";
    assert!(PipeManager::same_install_file(install, cli, shim));
    assert!(PipeManager::same_install_file(
        install,
        cli,
        r"C:\Users\u\AppData\Local\BetterRecall\app\0.2.3-dev-0123456789ab\betterrecall.exe"
    ));
    assert!(!PipeManager::same_install_file(
        install,
        Some(r"C:\Users\u\AppData\Local\Programs\BetterRecall\other.exe"),
        shim
    ));
    assert!(!PipeManager::same_install_file(install, Some(r"C:\Temp\betterrecall.exe"), shim));
    assert!(!PipeManager::same_install_file(
        install,
        cli,
        r"C:\Users\u\AppData\Local\BetterRecall\app\0.2.3-dev-0123456789ab\other.exe"
    ));
    assert!(!PipeManager::same_install_file(install, cli, r"C:\Tools\betterrecall.cmd"));
    assert!(!PipeManager::same_install_file(
        install,
        cli,
        r"C:\Users\u\AppData\Local\BetterRecall\app\tools\betterrecall.exe"
    ));
    let ui_client = Some(r"C:\Users\u\AppData\Local\Programs\BetterRecall\ui\BetterRecall.UI.exe");
    assert!(PipeManager::same_install_file(
        install,
        ui_client,
        r"C:\Users\u\AppData\Local\BetterRecall\app\0.2.3-aaaaaaaaaaaa\ui\BetterRecall.UI.exe"
    ));
    assert!(PipeManager::same_install_file(
        install,
        cli,
        r"C:\other\app\0.2.3-dev-0123456789ab\betterrecall.exe"
    ));
}

#[test]
fn pipe_stream_overlapped_read_cancellation_completes_cleanly_s3_12() {
    let _why = br_testwhy::why!("S3-12 (13f64ff, a82244e): overlapped cancel event was created after I/O started; event must be armed before ReadFile so cancellation returns Interrupted cleanly (agents.md 5)");
    use br_core::CancelSource;

    let f = PipeFixture::new();
    let self_exe = ProcessInfo::current_image().unwrap();
    f.set(serde_json::json!({"ipc": {"allowClients": [self_exe]}}));
    let mut c = f.connect(PipeKind::Public);
    let cts = CancelSource::new();
    let tok = cts.token();
    let killer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        cts.cancel();
    });
    let err = c
        .read_line_timeout(Duration::from_secs(5), &tok)
        .expect_err("cancelled overlapped read must return Err");
    killer.join().unwrap();
    assert!(
        matches!(err, br_contracts::LineError::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::Interrupted),
        "expected Interrupted io error, got {err:?}"
    );

    let pong = c
        .request("ping", &CancelToken::none())
        .expect("ping io")
        .expect("ping line");
    assert!(Envelope::parse(&pong).unwrap().0);
}

#[test]
fn audit_throttle_globally_capped_key_not_starved_next_window_s3_14() {
    let _why = br_testwhy::why!("S3-14 (13f64ff): globally capped audit key got a cooldown without a logged row and starved next window; must emit merged count in next window (agents.md 5)");
    let t = AuditThrottle::new(Duration::from_secs(60), 2, 512);
    let t0 = Instant::now();
    assert_eq!(1, t.admit("k1", t0));
    assert_eq!(1, t.admit("k2", t0));
    assert_eq!(0, t.admit("evil.exe", t0 + Duration::from_secs(59)));
    assert_eq!(2, t.admit("evil.exe", t0 + Duration::from_secs(61)));
}

#[test]
fn peer_gone_turns_true_when_the_client_end_closes_sweep11_c4() {
    let _why = br_testwhy::why!("C4 (34a400d): killed MCP client left its approval prompt blocking until 60 s timeout; PipeStream::peer_gone must detect client disconnect (agents.md 3.4, 5)");
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
    use windows::core::HSTRING;

    let name = HSTRING::from(format!(r"\\.\pipe\{}", test_pipe_name("peergone")));
    // SAFETY: name is a valid NUL-terminated UTF-16 pipe path; server handle is wrapped in PipeStream below.
    let server = unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_WAIT,
            1,
            4096,
            4096,
            0,
            None,
        )
    };
    assert!(!server.is_invalid(), "CreateNamedPipeW failed: {}", std::io::Error::last_os_error());
    // SAFETY: server was just created by CreateNamedPipeW with FILE_FLAG_OVERLAPPED and is uniquely owned here.
    let stream = unsafe { br_core::PipeStream::from_raw_handle(server) }.expect("wrap server");
    // SAFETY: name is a valid NUL-terminated UTF-16 pipe path; returned client handle is closed below.
    let client = unsafe {
        CreateFileW(
            &name,
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .expect("client connect");
    assert!(!stream.peer_gone(), "connected client must not count as gone");
    // SAFETY: client was opened by CreateFileW above and is closed exactly once here.
    unsafe { CloseHandle(client) }.expect("close client");
    assert!(stream.peer_gone(), "closed client must count as gone");
}

#[test]
fn a_long_message_is_read_in_parts_from_a_message_pipe_j13() {
    let _why = br_testwhy::why!("0.8.0 J13: PipeStream::read returned an error when a message was longer than the buffer (ERROR_MORE_DATA); the Gate pipe action uses this stream for other programs' message pipes, so the first part is returned and the next read goes on");
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
    };
    use windows::core::HSTRING;

    let name = HSTRING::from(format!(r"\\.\pipe\{}", test_pipe_name("moredata")));
    // SAFETY: name is a valid NUL-terminated UTF-16 pipe path; server handle is wrapped in PipeStream below.
    let server = unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
            1,
            4096,
            4096,
            0,
            None,
        )
    };
    assert!(!server.is_invalid(), "CreateNamedPipeW failed: {}", std::io::Error::last_os_error());
    // SAFETY: server was just created by CreateNamedPipeW with FILE_FLAG_OVERLAPPED and is uniquely owned here.
    let stream = unsafe { br_core::PipeStream::from_raw_handle(server) }.expect("wrap server");
    // SAFETY: name is a valid NUL-terminated UTF-16 pipe path; the client handle is owned by the stream below.
    let client = unsafe {
        CreateFileW(&name, (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None)
    }
    .expect("client connect");
    // SAFETY: client was just opened with FILE_FLAG_OVERLAPPED and is uniquely owned here.
    let client = unsafe { br_core::PipeStream::from_raw_handle(client) }.expect("wrap client");
    let ct = CancelToken::none();
    let wait = Some(Duration::from_secs(5));
    let mut buf = [0u8; 4];

    client.write_all(b"abcdefg", wait, &ct).unwrap();
    assert_eq!(4, stream.read(&mut buf, wait, &ct).expect("first part, message already there"));
    assert_eq!(b"abcd", &buf);
    assert_eq!(3, stream.read(&mut buf, wait, &ct).unwrap());

    let late = client.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        late.write_all(b"abcdefg", wait, &CancelToken::none()).unwrap();
    });
    assert_eq!(4, stream.read(&mut buf, wait, &ct).expect("first part, read was waiting"));
    assert_eq!(3, stream.read(&mut buf, wait, &ct).unwrap());
    writer.join().unwrap();
}

#[test]
fn image_moved_away_after_start_is_not_still_at_path() {
    let _why = br_testwhy::why!("F1r1 (2cba37b): renamed-away and replaced pipe client passed path/hash trust; pipe trust must compare volume and file ID of the running image (agents.md 3.4, 5)");
    let dir = common::test_tmp_root().join(format!("f1r1-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("client.exe");
    let away = dir.join("moved.exe");
    std::fs::copy(r"C:\Windows\System32\cmd.exe", &exe).unwrap();
    let mut child = std::process::Command::new(&exe)
        .args(["/c", "ping -n 30 127.0.0.1 >nul"])
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let path = exe.to_string_lossy().into_owned();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut first = None;
    while Instant::now() < deadline {
        first = br_core::ProcessInfo::image_still_at_path(pid, &path);
        if first.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let moved = (|| {
        std::fs::rename(&exe, &away).ok()?;
        std::fs::copy(r"C:\Windows\System32\cmd.exe", &exe).ok()?;
        br_core::ProcessInfo::image_still_at_path(pid, &path)
    })();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(Some(true), first, "the program runs from its own path");
    assert_eq!(Some(false), moved, "renamed away and replaced");
}

#[test]
fn local_api_starts_once_its_port_is_free() {
    let _why = br_testwhy::why!("s21 D16: when another program held the localhost API port at start, the API stayed off until the next settings change; listening is tried again with a growing wait");
    let f = PipeFixture::new();
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    f.set(serde_json::json!({ "gate": { "enabled": true }, "integrations": { "localApi": true, "localApiPort": port } }));
    drop(held);
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(20) && std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
}

#[test]
fn a_new_api_port_does_not_wait_for_the_old_ones_retry() {
    let _why = br_testwhy::why!("s21 review R8: failed tries of an old port counted for a new one, so its retry waited behind the old one for up to 5 minutes; the count and the wait belong to one port and end when the API is off");
    let f = PipeFixture::new();
    let hold = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (old, new) = (hold(), hold());
    let port = |l: &std::net::TcpListener| l.local_addr().unwrap().port();
    let set = |p: u16| f.set(serde_json::json!({ "gate": { "enabled": true }, "integrations": { "localApi": true, "localApiPort": p } }));
    let new_port = port(&new);
    set(port(&old));
    std::thread::sleep(Duration::from_millis(5_500));
    set(new_port);
    drop(new);
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(8) && std::net::TcpStream::connect(("127.0.0.1", new_port)).is_err() {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(started.elapsed() < Duration::from_millis(7_500), "{:?}", started.elapsed());
}

fn sddl_trustee(sid: &str) -> String {
    let wide: Vec<u16> = format!("O:{sid}").encode_utf16().chain(Some(0)).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string and `sd` is a valid stack out-pointer.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .expect("parse owner SDDL");
    let mut out = PWSTR::null();
    // SAFETY: `sd` was allocated by the call above and `out` is a valid stack out-pointer.
    let conv = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION,
            &mut out,
            None,
        )
    };
    let text = if conv.is_ok() {
        // SAFETY: the conversion succeeded and set `out` to a NUL-terminated UTF-16 string.
        unsafe { out.to_string().unwrap_or_default() }
    } else {
        String::new()
    };
    // SAFETY: `out` and `sd` were allocated by the Win32 calls above with LocalAlloc and are freed once here.
    unsafe {
        if !out.is_null() {
            let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    conv.expect("print owner SDDL");
    text.strip_prefix("O:").expect("owner SDDL").to_string()
}
