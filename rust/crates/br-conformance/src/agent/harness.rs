// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! One test's agents, data folders and UI driver (`AgentHarness.cs`).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use br_contracts::{AgentStatus, DataPaths, PipeNames, Settings, UnlockReply};
use br_core::PipeConnectResult;
use serde_json::{Value, json};

use crate::layout::{new_dir, random_hex, try_delete_tree};
use super::install::Install;
use super::mcp::McpProcessClient;
use super::pipe::PipeClient;
use super::process;
use super::ui_driver::{CREATE_NO_WINDOW, UiDriverClient};

#[derive(Clone)]
pub struct Agent {
    pid: u32,
    child: Arc<Mutex<Child>>,
}

impl Agent {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn pid_i32(&self) -> i32 {
        self.pid as i32
    }

    fn lock(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.lock().try_wait().ok().flatten().map(|s| s.code().unwrap_or(-1))
    }

    pub fn has_exited(&self) -> bool {
        self.exit_code().is_some()
    }

    pub fn wait_for_exit(&self, timeout: Duration) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(c) = self.exit_code() {
                return Some(c);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill(&self) {
        let mut c = self.lock();
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();
    SERIAL
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub struct AgentHarness {
    install: &'static Install,
    pub home: PathBuf,
    pub passphrase: String,
    pub password: String,
    agents: Mutex<Vec<(Agent, PathBuf)>>,
    extra_homes: Mutex<Vec<PathBuf>>,
    ui: OnceLock<UiDriverClient>,
    _serial: MutexGuard<'static, ()>,
}

impl AgentHarness {
    pub fn new(install: &'static Install, configure: impl FnOnce(&mut Settings)) -> Self {
        let serial = serial();
        let home = new_dir("home");
        Self::write_settings(&home, configure);
        Self {
            install,
            home,
            passphrase: format!("br-conf-pass-{}", random_hex(12)),
            password: format!("br-conf-pw-{}", random_hex(10)),
            agents: Mutex::new(Vec::new()),
            extra_homes: Mutex::new(Vec::new()),
            ui: OnceLock::new(),
            _serial: serial,
        }
    }

    pub fn install(&self) -> &'static Install {
        self.install
    }

    pub fn new_extra_home(&self, configure: impl FnOnce(&mut Settings)) -> PathBuf {
        let extra = new_dir("home");
        self.extra_homes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(extra.clone());
        Self::write_settings(&extra, configure);
        extra
    }

    pub fn write_settings(home: &Path, configure: impl FnOnce(&mut Settings)) {
        let mut s = Settings::default();
        s.capture.consented = false;
        s.capture.enabled = false;
        s.capture.event_triggers = false;
        s.keyframes.enabled = false;
        s.replay.enabled = false;
        s.replay.audio = false;
        s.replay.notify = false;
        s.audio.system = false;
        s.audio.mic = false;
        s.ocr.enabled = false;
        s.privacy.nsfw_filter = false;
        s.privacy.redact_passwords = false;
        s.privacy.redact_cards = false;
        s.privacy.redact_ids = false;
        s.privacy.redact_birth_dates = false;
        s.hotkeys.search = String::new();
        s.hotkeys.pause = String::new();
        s.hotkeys.replay = String::new();
        s.hotkeys.panic = String::new();
        s.hotkeys.timeline = String::new();
        s.hotkeys.home = String::new();
        s.hotkeys.lock = String::new();
        s.ui.start_minimized = true;
        s.ai.enabled = false;
        s.inference.fake = true;
        s.inference.model_dir = home.join("models").to_string_lossy().into_owned();
        s.security.key_protection = "passphrase".to_string();
        s.security.unlock_method = "password".to_string();
        s.security.require_unlock = true;
        configure(&mut s);
        std::fs::create_dir_all(home).expect("create home");
        std::fs::write(
            DataPaths::settings_file(home),
            serde_json::to_vec_pretty(&s).expect("serialize settings"),
        )
        .expect("write settings.json");
    }

    pub fn ui(&self) -> &UiDriverClient {
        self.ui.get_or_init(|| UiDriverClient::start(&self.install.ui_exe()))
    }

    fn home_or<'a>(&'a self, home: Option<&'a Path>) -> &'a Path {
        home.unwrap_or(&self.home)
    }

    pub fn start_agent(&self, home: Option<&Path>, extra_args: &[&str]) -> Agent {
        use std::os::windows::process::CommandExt;
        let home = self.home_or(home).to_path_buf();
        let child = Command::new(self.install.agent_exe())
            .arg("--no-autostart")
            .args(extra_args)
            .current_dir(&self.install.install_dir)
            .env(DataPaths::HOME_ENV, &home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("start BetterRecall.Agent.exe");
        let agent = Agent {
            pid: child.id(),
            child: Arc::new(Mutex::new(child)),
        };
        self.agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((agent.clone(), home));
        agent
    }

    pub fn start_and_connect_ui(&self, conn: &str, home: Option<&Path>) -> (Agent, i32) {
        let home = self.home_or(home).to_path_buf();
        let agent = self.start_agent(Some(&home), &[]);
        let pid = self.ui().wait_for_connect(conn, &home, Duration::from_secs(15));
        (agent, pid)
    }

    pub fn setup_passphrase_and_wait_store(&self, conn: &str, passphrase: Option<&str>) {
        let r = self
            .ui()
            .request(conn, &format!("unlock {}", passphrase.unwrap_or(&self.passphrase)));
        let reply: UnlockReply = r.expect_ok("unlock");
        assert!(reply.unlocked);
        self.wait_for_store_open(conn, Duration::from_secs(10));
    }

    pub fn wait_for_store_open(&self, conn: &str, limit: Duration) {
        let start = Instant::now();
        loop {
            let r = self.ui().request(conn, r#"search {"q":"warmup","mode":"text"}"#);
            if r.ok {
                return;
            }
            if start.elapsed() >= limit {
                panic!(
                    "Store did not open within {:.1} s (last error={:?}).",
                    limit.as_secs_f64(),
                    r.error
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn wait_for_worker_warm(&self, conn: &str, limit: Duration) {
        let start = Instant::now();
        loop {
            let st: AgentStatus = self.ui().request(conn, "status").expect_ok("status");
            if !st.device.eq_ignore_ascii_case("none") && !st.device.eq_ignore_ascii_case("starting") {
                return;
            }
            if start.elapsed() >= limit {
                panic!("Worker did not finish prewarm within {:.1} s.", limit.as_secs_f64());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn set_unlock_password(&self, conn: &str, password: Option<&str>) {
        let body = json!({"new": password.unwrap_or(&self.password)});
        let r = self.ui().request(conn, &format!("password set {body}"));
        assert!(r.ok, "password set: {:?}", r.error);
    }

    pub fn read_access(&self, conn: &str) -> Value {
        let r = self.ui().request(conn, "read-access");
        assert!(r.ok, "read-access: {:?}", r.error);
        r.data
    }

    pub fn wait_for_read_question(&self, conn: &str, mcp: bool) -> Value {
        let start = Instant::now();
        loop {
            let state = self.read_access(conn);
            let waiting = state["waiting"].as_array().expect("waiting rows");
            if let [row] = waiting.as_slice() {
                assert_eq!(row["mcp"].as_bool(), Some(mcp), "{row}");
                assert_eq!(row["canAllow"].as_bool(), Some(true), "{row}");
                return row.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no question for the user: {state}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn allow_waiting_reader(&self, conn: &str, mcp: bool) {
        let row = self.wait_for_read_question(conn, mcp);
        let allow = format!("read-access allow {}", row["id"].as_str().expect("row id"));
        let r = self.ui().request(conn, &format!("confirm-presence {}", self.password));
        assert!(r.ok, "confirm-presence: {:?}", r.error);
        let r = self.ui().request(conn, &allow);
        assert!(r.ok, "{allow}: {:?}", r.error);
        assert_eq!(r.data["allowed"].as_array().map(Vec::len), Some(1), "{}", r.data);
        assert_eq!(r.data["waiting"].as_array().map(Vec::len), Some(0), "{}", r.data);
    }

    pub fn connect_public(
        &self,
        timeout_ms: u32,
        pipe_base: &str,
        home: Option<&Path>,
    ) -> (PipeConnectResult, Option<PipeClient>) {
        let sid = PipeNames::user_sid().expect("user SID");
        let name = PipeNames::public(pipe_base, &sid, self.home_or(home));
        PipeClient::connect(&name, &self.install.agent_exe(), timeout_ms)
    }

    pub fn wait_for_public_connect(&self, limit: Duration) -> PipeClient {
        let start = Instant::now();
        loop {
            match self.connect_public(500, "BetterRecall", None) {
                (PipeConnectResult::Ok, Some(c)) => return c,
                (PipeConnectResult::NotTrusted, _) => panic!("Public pipe server trust check failed."),
                _ => {}
            }
            if start.elapsed() >= limit {
                panic!("Public pipe did not open within {:.1} s.", limit.as_secs_f64());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn wait_for_public_closed(&self, limit: Duration) {
        let start = Instant::now();
        loop {
            let (res, client) = self.connect_public(300, "BetterRecall", None);
            drop(client);
            if res == PipeConnectResult::NotRunning {
                return;
            }
            if start.elapsed() >= limit {
                panic!("Public pipe did not close within {:.1} s.", limit.as_secs_f64());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn run_cli(&self, args: &[&str]) -> (i32, String, String) {
        use std::os::windows::process::CommandExt;
        let child = Command::new(self.install.cli_exe())
            .args(args)
            .current_dir(&self.install.install_dir)
            .env(DataPaths::HOME_ENV, &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("start betterrecall.exe");
        let pid = child.id();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok(out)) => (
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ),
            Ok(Err(e)) => panic!("betterrecall.exe failed: {e}"),
            Err(_) => {
                process::kill_pid(pid);
                panic!("betterrecall.exe {args:?} did not exit within 15 s");
            }
        }
    }

    pub fn start_mcp(&self) -> McpProcessClient {
        McpProcessClient::start(&self.install.mcp_exe(), &self.home, &[])
    }

    pub fn signal_quit_event(&self, home: Option<&Path>) -> bool {
        process::signal_quit_event(self.home_or(home))
    }

    pub fn quit_agent(&self, agent: &Agent, home: Option<&Path>) {
        let home = self.home_or(home);
        let children = process::descendant_pids(agent.id());
        if !agent.has_exited() {
            self.signal_quit_event(Some(home));
            agent.wait_for_exit(Duration::from_secs(10));
        }
        if !agent.has_exited() {
            for &c in &children {
                process::kill_pid(c);
            }
            agent.kill();
        }
        for c in children {
            if !process::wait_for_exit_by_pid(c, 3000) {
                process::kill_pid(c);
            }
        }
    }
}

impl Drop for AgentHarness {
    fn drop(&mut self) {
        drop(self.ui.take());
        let agents = std::mem::take(&mut *self.agents.lock().unwrap_or_else(|e| e.into_inner()));
        for (agent, home) in agents.into_iter().rev() {
            self.quit_agent(&agent, Some(&home));
        }
        for extra in std::mem::take(&mut *self.extra_homes.lock().unwrap_or_else(|e| e.into_inner())) {
            try_delete_tree(&extra);
        }
        try_delete_tree(&self.home);
    }
}
