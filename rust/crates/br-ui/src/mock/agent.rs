// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Deterministic in-process `MockAgent` ported from `MockAgent.cs` and `MockBench.cs`.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

use chrono::{DateTime, Duration, Local, TimeZone as _, Timelike, Utc};

use super::types::*;
use super::{AgentApi, AgentError, AgentErrors};
use crate::views::templates::stable_hash;

pub const WRONG_PASSPHRASE: &str = "wrong";

#[derive(Debug, Clone)]
pub struct MockOptions {
    pub start_locked: bool,
    pub passphrase: bool,
    pub first_run: bool,
    pub capturable: bool,
    pub seed: i32,
    pub password_unlock: bool,
    pub storage_paused: bool,
    pub key_state: Option<String>,
    pub os_integrity: Option<String>,
    pub backup: Option<String>,
    pub onboarded: Option<String>,
    pub edition: Option<String>,
    pub ocr: Option<String>,
    pub update: Option<String>,
    pub capture_border: Option<String>,
    pub reindex: bool,
    pub index_queue: bool,
    pub battery: bool,
    pub processor_only: bool,
    pub bench_running: bool,
    pub gate_rejected: bool,
    pub gate_callers: bool,
    pub access: bool,
    pub bypass: bool,
}

impl Default for MockOptions {
    fn default() -> Self {
        Self {
            start_locked: false,
            passphrase: false,
            first_run: false,
            capturable: false,
            seed: 42,
            password_unlock: false,
            storage_paused: false,
            key_state: None,
            os_integrity: None,
            backup: None,
            onboarded: None,
            edition: None,
            ocr: None,
            update: None,
            capture_border: None,
            reindex: false,
            index_queue: false,
            battery: false,
            processor_only: false,
            bench_running: false,
            gate_rejected: false,
            gate_callers: false,
            access: false,
            bypass: false,
        }
    }
}

fn mock_gate_callers(now: DateTime<Utc>) -> GateCallersReply {
    let call = |mins: i64, caller: &str, verb: &str, result: &str| GateOutsideCall {
        ts: (now - Duration::minutes(mins)).to_rfc3339(),
        caller: caller.to_string(),
        verb: verb.to_string(),
        result: result.to_string(),
    };
    GateCallersReply {
        pending: vec![
            GateCallerPrompt {
                id: "c3".to_string(),
                display: r"sync-notes.exe (C:\Tools\sync-notes.exe, not signed)".to_string(),
                script_host: false,
                can_pin: true,
            },
            GateCallerPrompt {
                id: "c4".to_string(),
                display: r"python.exe running C:\Users\demo\scripts\daily.py (signed by Python Software Foundation)".to_string(),
                script_host: true,
                can_pin: true,
            },
        ],
        recent: vec![
            call(2, r"C:\Users\demo\AppData\Local\Programs\Python\Python313\python.exe", "gate run", "asked"),
            call(3, r"C:\Tools\sync-notes.exe", "gate run", "asked"),
            call(18, r"C:\Program Files\BetterRecall\br.exe", "gate status", "ok"),
            call(19, r"C:\Program Files\BetterRecall\br.exe", "gate run", "ok"),
            call(55, r"C:\Users\demo\Downloads\helper.exe", "gate list", "blocked"),
            call(90, r"C:\Program Files\BetterRecall\br.exe", "gate history", "failed"),
        ],
        pinned: vec![
            "signer:Celarvel|br.exe".to_string(),
            "sha256:9f2c4a7be01d5c3e88a1f0b6d24c7e9a3b5f6d8c0e1a2b3c4d5e6f708192a3b4".to_string(),
            "script:4be1c09d7f3a2e5b6c8d9e0f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d".to_string(),
        ],
        blocked: vec!["sha256:0d3b7c2a9e8f1b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c".to_string()],
    }
}

pub const MOCK_RECOVERY_CODE: &str = "K7QX2-MZ4PA-9TRWE-HB3NC-YD6FV-LS8GJ";
const MOCK_WRONG_ACCOUNT: &str = "This BetterRecall data belongs to another Windows account.";

const MOCK_GATE_TOML: &str = r#"version = 1

[limits]
actions_per_minute = 60

[[rule]]
name = "invoice-alert"
enabled = true
[rule.trigger]
capture = { app = "Telegram.exe", text_contains = "invoice" }
[[rule.step]]
emit = "chat.seen"
payload = { app = "{{payload.app}}" }

[[rule]]
name = "daily-backup"
enabled = true
[rule.trigger]
schedule = { at = "08:00", days = ["mon", "tue", "wed", "thu", "fri"] }
[[rule.step]]
powershell = { file = "C:\\Scripts\\backup.ps1", args = ["{{now}}"] }
[[rule.step]]
notify = { title = "Backup", text = "Backup finished" }

[[rule]]
name = "notify-on-chat"
enabled = false
[rule.trigger]
message = "chat.seen"
[[rule.step]]
notify = { title = "Chat", text = "Seen in {{payload.app}}" }
"#;

const MOCK_GATE_REJECTED_TOML: &str = r#"version = 1

[[rule]]
name = "external-change"
enabled = true
[rule.trigger]
schedule = { every = "5m" }
[[rule.step]]
notify = { title = "External", text = "Edited outside BetterRecall" }
"#;

struct DotNetRandom {
    inext: usize,
    inextp: usize,
    seed_array: [i32; 56],
}

impl DotNetRandom {
    const MBIG: i32 = i32::MAX;
    const MSEED: i32 = 161_803_398;

    fn new(seed: i32) -> Self {
        let mut seed_array = [0i32; 56];
        let subtraction = if seed == i32::MIN {
            Self::MBIG
        } else {
            seed.abs()
        };
        let mut mj = Self::MSEED - subtraction;
        seed_array[55] = mj;
        let mut mk = 1i32;
        let mut ii = 0usize;
        for _ in 1..55 {
            ii += 21;
            if ii >= 55 {
                ii -= 55;
            }
            seed_array[ii] = mk;
            mk = mj - mk;
            if mk < 0 {
                mk += Self::MBIG;
            }
            mj = seed_array[ii];
        }
        for _ in 1..5 {
            for i in 1..56 {
                let mut n = i + 30;
                if n >= 55 {
                    n -= 55;
                }
                seed_array[i] = seed_array[i].wrapping_sub(seed_array[1 + n]);
                if seed_array[i] < 0 {
                    seed_array[i] = seed_array[i].wrapping_add(Self::MBIG);
                }
            }
        }
        Self {
            inext: 0,
            inextp: 21,
            seed_array,
        }
    }

    fn internal_sample(&mut self) -> i32 {
        let mut loc_inext = self.inext + 1;
        if loc_inext >= 56 {
            loc_inext = 1;
        }
        let mut loc_inextp = self.inextp + 1;
        if loc_inextp >= 56 {
            loc_inextp = 1;
        }
        let mut ret = self.seed_array[loc_inext] - self.seed_array[loc_inextp];
        if ret == Self::MBIG {
            ret -= 1;
        }
        if ret < 0 {
            ret += Self::MBIG;
        }
        self.seed_array[loc_inext] = ret;
        self.inext = loc_inext;
        self.inextp = loc_inextp;
        ret
    }

    fn sample(&mut self) -> f64 {
        f64::from(self.internal_sample()) * (1.0 / f64::from(Self::MBIG))
    }

    fn next_range(&mut self, max_exclusive: usize) -> usize {
        (self.sample() * max_exclusive as f64) as usize
    }

    fn next_between(&mut self, min_inclusive: i64, max_exclusive: i64) -> i64 {
        let span = (max_exclusive - min_inclusive).max(1);
        (self.sample() * span as f64) as i64 + min_inclusive
    }
}

#[derive(Debug, Clone)]
struct MockRow {
    meta: CaptureMeta,
    text: String,
}

struct MockState {
    clock_base: DateTime<Utc>,
    started_at: Instant,
    settings: Settings,
    rows: Vec<MockRow>,
    replays: Vec<ReplayClip>,
    audit: Vec<AuditEntry>,
    history: Vec<HistoryEntry>,
    chats: HashMap<String, ChatDetail>,
    last_bench: Option<BenchReport>,
    locked: bool,
    unlocked_until: Option<DateTime<Utc>>,
    paused: bool,
    pause_reason: Option<String>,
    paused_until: Option<DateTime<Utc>>,
    pending: i32,
    hello_available: bool,
    password_set: bool,
    password_failures: i32,
    password_blocked_until: Option<DateTime<Utc>>,
    ai_key_set: bool,
    integration_secrets: Vec<String>,
    local_api_token_set: bool,
    last_unlock: Option<DateTime<Utc>>,
    last_presence: Option<DateTime<Utc>>,
    #[cfg(test)]
    presence_calls: usize,
    #[cfg(test)]
    apply_calls: usize,
    mcp_approvals: Vec<McpStandingApproval>,
    access: super::access::MockAccess,
    purge_tokens: HashMap<String, (PurgeScope, DateTime<Utc>)>,
    describe_tokens: HashMap<String, (String, DateTime<Utc>)>,
    models_downloaded: HashSet<String>,
    update_last_check: Option<DateTime<Utc>>,
    token_seq: u64,
    key_state: Option<String>,
    recovery_set: bool,
    osi_clean: bool,
    osi_ran: bool,
    backup: br_contracts::backup::BackupStatus,
    backup_password: String,
    osi_ignored: HashSet<(String, String)>,
    ocr_state: Option<String>,
    offered: Option<String>,
    capture_border: Option<String>,
    reindex: Option<ReindexStatus>,
    reindex_ocr_target: i64,
    reindex_started_at: Option<Instant>,
    battery: bool,
    processor_only: bool,
    index_queue: bool,
    developer_mode_used: bool,
    dev_machine_flag: bool,
    gate_rules: Vec<GateRuleInfo>,
    gate_powerful: Vec<String>,
    gate_toml: String,
    gate_history: Vec<GateRunRecord>,
    gate_rejected: Vec<GateRejectedFile>,
    gate_rejected_toml: String,
    gate_run_seq: u64,
    gate_edit_nonce: Option<String>,
    gate_callers: GateCallersReply,
}

pub struct MockAgent {
    state: Mutex<MockState>,
}

const APPS: [(&str, &[&str]); 8] = [
    (
        "chrome.exe",
        &[
            "Acme invoice 4471 - Gmail",
            "Quarterly planning - Google Docs",
            "NavigationView class - Microsoft Learn",
            "Flights Hanoi to Tokyo - Google Flights",
            "Pull request #12: replay export - GitHub",
        ],
    ),
    (
        "Code.exe",
        &[
            "AgentClient.cs - BetterRecall - Visual Studio Code",
            "settings.json - BetterRecall - Visual Studio Code",
            "README.md - notes - Visual Studio Code",
        ],
    ),
    (
        "ms-teams.exe",
        &[
            "Daily standup | Microsoft Teams",
            "Chat | Design review | Microsoft Teams",
        ],
    ),
    (
        "explorer.exe",
        &["Downloads - File Explorer", "Pictures - File Explorer"],
    ),
    (
        "WINWORD.EXE",
        &[
            "Thesis draft v3.docx - Word",
            "Meeting notes 2026-11.docx - Word",
        ],
    ),
    ("EXCEL.EXE", &["Budget 2026.xlsx - Excel"]),
    (
        "WindowsTerminal.exe",
        &[
            "dotnet build - Windows Terminal",
            "git log - Windows Terminal",
        ],
    ),
    ("Spotify.exe", &["Spotify Premium"]),
];

const TRANSCRIPTS: [&str; 6] = [
    "Let's move the release to Friday and ship the replay buffer first.",
    "The invoice from Acme is due at the end of the month, can you check the amount?",
    "Can you share the slides from the quarterly planning meeting?",
    "The build is green again, the flaky test was the timeline paging.",
    "Remember to book the flight to Tokyo before the price goes up.",
    "Next sprint we focus on the settings page and the unlock flow.",
];

fn site_of(title: &str) -> &'static str {
    if title.ends_with("Gmail") {
        "mail.google.com"
    } else if title.ends_with("Google Docs") {
        "docs.google.com"
    } else if title.ends_with("Microsoft Learn") {
        "learn.microsoft.com"
    } else if title.ends_with("Google Flights") {
        "google.com"
    } else if title.ends_with("GitHub") {
        "github.com"
    } else {
        ""
    }
}

fn screen_text_for(title: &str) -> &str {
    match title {
        "Acme invoice 4471 - Gmail" => {
            "Inbox\nAcme Billing\nInvoice 4471\nAmount due: 1,240.00 EUR\nDue date: 30 November 2026\nPay by card:\nReply Forward"
        }
        "Quarterly planning - Google Docs" => {
            "Quarterly planning\nGoals: ship replay export, settings search and text recognition\nOwner: design team\nReview on Friday"
        }
        "Flights Hanoi to Tokyo - Google Flights" => {
            "Hanoi (HAN) to Tokyo (NRT)\nDeparture 14 Dec\nVietnam Airlines 6 h 05 min 412 USD\nJapan Airlines 5 h 50 min 455 USD"
        }
        "Budget 2026.xlsx - Excel" => {
            "Budget 2026\nCategory Q1 Q2 Q3 Q4\nHosting 1200 1200 1300 1300\nTravel 800 400 950 600\nTotal"
        }
        "Daily standup | Microsoft Teams" => {
            "Daily standup\nYesterday: fixed the timeline paging test\nToday: text recognition settings page\nBlockers: none"
        }
        _ => title,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn chat_source_of(m: &CaptureMeta) -> ChatSource {
    ChatSource {
        id: m.id.clone(),
        ts: m.ts,
        kind: m.kind,
        app: m.app.clone(),
        title: m.title.clone(),
        site: m.site.clone(),
        replay_id: m.replay_id.clone(),
        replay_offset_ms: m.replay_offset_ms,
        num: None,
    }
}

impl MockState {
    fn now(&self) -> DateTime<Utc> {
        let elapsed = Duration::from_std(self.started_at.elapsed()).unwrap_or_default();
        self.clock_base + elapsed
    }

    fn password_mode(&self) -> bool {
        self.settings
            .security
            .unlock_method
            .eq_ignore_ascii_case("password")
            || (!self.hello_available && self.password_set)
    }

    fn pass_mode(&self) -> bool {
        self.settings
            .security
            .key_protection
            .eq_ignore_ascii_case("passphrase")
    }
}

impl MockAgent {
    #[cfg(test)]
    pub fn call_counts(&self) -> (usize, usize) {
        let st = self.state.lock().unwrap();
        (st.presence_calls, st.apply_calls)
    }

    pub fn new(options: MockOptions) -> Self {
        Self::with_now(options, Utc::now())
    }

    pub fn with_now(options: MockOptions, now: DateTime<Utc>) -> Self {
        let mut settings = Settings::default();
        settings.capture.consented = !options.first_run;
        settings.security.key_protection = if options.passphrase {
            "passphrase".to_string()
        } else {
            "auto".to_string()
        };
        settings.security.exclude_own_windows = !options.capturable;
        if options.password_unlock {
            settings.security.unlock_method = "password".to_string();
        }
        settings.security.os_integrity = options.os_integrity.is_some();
        if let Some(ref e) = options.edition {
            settings.inference.edition = e.clone();
        }
        settings.ui.onboarded = options.onboarded.clone().unwrap_or_else(|| {
            if options.first_run {
                String::new()
            } else {
                env!("CARGO_PKG_VERSION").to_string()
            }
        });
        settings.ui.donate_shown = settings.ui.onboarded.clone();
        settings.ui.whats_new_seen = env!("CARGO_PKG_VERSION").to_string();
        settings.ai.enabled = !settings.ui.onboarded.is_empty();
        if options.gate_callers {
            settings.gate.enabled = true;
            settings.gate.allow_outside_trigger = true;
            let c = mock_gate_callers(Utc::now());
            settings.gate.outside_clients = c.pinned;
            settings.gate.outside_blocked = c.blocked;
        }

        let locked = options.start_locked;
        let key_lost = matches!(options.key_state.as_deref(), Some("keylost" | "wrong-account"));
        let (paused, pause_reason) = if options.bench_running {
            (true, Some("bench".to_string()))
        } else if options.storage_paused {
            (true, Some("storage".to_string()))
        } else if key_lost {
            (true, Some("keylost".to_string()))
        } else {
            (false, None)
        };
        let unlocked_until = if !locked {
            Some(now + Duration::minutes(15))
        } else {
            None
        };

        let mut rows = Vec::new();
        let mut replays = Vec::new();
        let mut audit = Vec::new();
        let mut history = Vec::new();
        let mut chats = HashMap::new();

        let mut rng = DotNetRandom::new(options.seed);
        let mut t = now - Duration::days(3);
        let mut n: usize = 0;

        while t < now {
            let local = t.with_timezone(&Local);
            let hour = local.hour();
            if (8..24).contains(&hour) {
                if rng.next_range(12) == 0 {
                    let text = TRANSCRIPTS[rng.next_range(TRANSCRIPTS.len())];
                    let src = if rng.next_range(2) == 0 {
                        "ms-teams.exe"
                    } else {
                        "chrome.exe"
                    };
                    let dur = (rng.next_between(5, 30) * 1000) as i32;
                    rows.push(MockRow {
                        meta: CaptureMeta {
                            id: format!("a_{n:06}"),
                            ts: t,
                            kind: CaptureKind::Audio,
                            app: src.to_string(),
                            title: String::new(),
                            monitor: 0,
                            duration_ms: dur,
                            has_thumb: false,
                            embedded: true,
                            site: String::new(),
                            replay_id: None,
                            replay_offset_ms: None,
                        },
                        text: text.to_string(),
                    });
                    n += 1;
                } else {
                    let (app, titles) = APPS[rng.next_range(APPS.len())];
                    let title = titles[rng.next_range(titles.len())];
                    let monitor = rng.next_range(2) as i32;
                    let has_thumb = rng.next_range(20) != 0;
                    let embedded = rng.next_range(30) != 0;
                    let site = if app == "chrome.exe" {
                        site_of(title).to_string()
                    } else {
                        String::new()
                    };
                    rows.push(MockRow {
                        meta: CaptureMeta {
                            id: format!("f_{n:06}"),
                            ts: t,
                            kind: CaptureKind::Screen,
                            app: app.to_string(),
                            title: title.to_string(),
                            monitor,
                            duration_ms: 0,
                            has_thumb,
                            embedded,
                            site,
                            replay_id: None,
                            replay_offset_ms: None,
                        },
                        text: screen_text_for(title).to_string(),
                    });
                    n += 1;
                }
            }
            t += Duration::seconds(rng.next_between(60, 420));
        }

        for (q, hours_ago) in [
            ("acme invoice", 2),
            ("flight to tokyo", 5),
            ("standup notes", 26),
            ("budget 2026", 49),
        ] {
            history.push(HistoryEntry {
                q: q.to_string(),
                ts: now - Duration::hours(hours_ago),
            });
        }

        for i in 0..4usize {
            let ts = now
                - Duration::hours((i as i64) * 7 + 1)
                - Duration::minutes(rng.next_range(60) as i64);
            let duration_ms = 120_000 - (i as i32) * 15_000;
            let bytes = 60_000_000 + rng.next_range(30_000_000) as i64;
            let encrypted = i != 2;
            let ext = if encrypted { ".enc" } else { "" };
            let clip = ReplayClip {
                id: format!("r_{i:03}"),
                ts,
                duration_ms,
                bytes,
                encrypted,
                path: format!(
                    r"C:\Users\you\AppData\Local\BetterRecall\replays\{}.mp4{ext}",
                    ts.format("%Y%m%d-%H%M%S")
                ),
            };
            let (rapp, rtitles) = APPS[rng.next_range(APPS.len())];
            let mut off = 0i32;
            while off < clip.duration_ms {
                let title = rtitles[((off / 5000) as usize) % rtitles.len()];
                let site = if rapp == "chrome.exe" {
                    site_of(title).to_string()
                } else {
                    String::new()
                };
                rows.push(MockRow {
                    meta: CaptureMeta {
                        id: format!("p_{n:06}"),
                        ts: clip.ts + Duration::milliseconds(i64::from(off - clip.duration_ms)),
                        kind: CaptureKind::Replay,
                        app: rapp.to_string(),
                        title: title.to_string(),
                        monitor: 0,
                        duration_ms: 0,
                        has_thumb: true,
                        embedded: true,
                        site,
                        replay_id: Some(clip.id.clone()),
                        replay_offset_ms: Some(off),
                    },
                    text: title.to_string(),
                });
                n += 1;
                off += 5000;
            }
            replays.push(clip);
        }

        rows.sort_by_key(|r| std::cmp::Reverse(r.meta.ts));

        let audit_verbs = ["search", "get", "thumb", "status", "timeline", "connect"];
        for i in 0..25usize {
            let pipe = if i % 7 == 0 {
                "mcp"
            } else if i % 5 == 0 {
                "ipc"
            } else {
                "ui"
            };
            let verb = audit_verbs[rng.next_range(audit_verbs.len())];
            let image = match pipe {
                "mcp" => r"C:\Program Files\BetterRecall\betterrecall-mcp.exe",
                "ipc" => r"C:\Program Files\BetterRecall\betterrecall.exe",
                _ => r"C:\Program Files\BetterRecall\ui\BetterRecall.UI.exe",
            };
            let client_pid = 4000 + rng.next_range(30_000) as i32;
            let count = if verb == "search" {
                rng.next_range(11) as i32
            } else {
                1
            };
            audit.push(AuditEntry {
                ts: now - Duration::minutes((i as i64) * 37),
                pipe: pipe.to_string(),
                client_pid,
                client_image: image.to_string(),
                verb: verb.to_string(),
                result_count: count,
                query_sha256: if verb == "search" {
                    sha256_hex(&(i as i32).to_le_bytes())
                } else {
                    String::new()
                },
            });
        }

        let sample_id = "mc_sample_tokyo".to_string();
        let sample_sources: Vec<ChatSource> = rows
            .iter()
            .filter(|r| r.meta.kind == CaptureKind::Screen)
            .take(2)
            .zip(1..)
            .map(|(r, n)| ChatSource { num: Some(n), ..chat_source_of(&r.meta) })
            .collect();
        let sample_summary = ChatSummary {
            id: sample_id.clone(),
            title: "Flight to Tokyo".to_string(),
            created: now - Duration::hours(2),
            updated: now - Duration::hours(2) + Duration::minutes(1),
            messages: 2,
        };
        let sample_msgs = vec![
            ChatMessage {
                seq: 1,
                ts: now - Duration::hours(2),
                role: "user".to_string(),
                text: "When is my flight to Tokyo?".to_string(),
                sources: Vec::new(),
                work: Default::default(),
            },
            ChatMessage {
                seq: 2,
                ts: now - Duration::hours(2) + Duration::minutes(1),
                role: "assistant".to_string(),
                text: "Your flight to Tokyo (JL005) departs at 11:20 AM based on your confirmation [S1]."
                    .to_string(),
                sources: sample_sources,
                work: Default::default(),
            },
        ];
        chats.insert(
            sample_id,
            ChatDetail {
                chat: sample_summary,
                messages: sample_msgs,
                approved: true,
                shared: Some("text".to_string()),
                bypass: false,
            },
        );

        let last_bench = if !options.first_run {
            Some(build_mock_bench(&settings, now - Duration::days(2), rows.len() as i64))
        } else {
            None
        };

        Self {
            state: Mutex::new(MockState {
                clock_base: now,
                started_at: Instant::now(),
                settings,
                rows,
                replays,
                audit,
                history,
                chats,
                last_bench,
                locked,
                unlocked_until,
                paused,
                pause_reason,
                paused_until: None,
                pending: 3,
                hello_available: !options.password_unlock,
                password_set: true,
                password_failures: 0,
                password_blocked_until: None,
                ai_key_set: true,
                integration_secrets: Vec::new(),
                local_api_token_set: false,
                last_unlock: None,
            last_presence: None,
            #[cfg(test)]
            presence_calls: 0,
            #[cfg(test)]
            apply_calls: 0,
                purge_tokens: HashMap::new(),
                describe_tokens: HashMap::new(),
                models_downloaded: ["embedder", "ocr"]
                    .into_iter()
                    .filter(|m| !(*m == "ocr" && options.ocr.as_deref() == Some("no-models")))
                    .map(String::from)
                    .collect(),
                update_last_check: Some(now - Duration::hours(3)),
                token_seq: 1,
                recovery_set: matches!(
                    options.key_state.as_deref(),
                    Some("recovery-set" | "keylost" | "wrong-account")
                ),
                key_state: options.key_state.clone(),
                osi_clean: options.os_integrity.as_deref() == Some("clean"),
                osi_ran: options.os_integrity.is_some(),
                backup: mock_backup(options.backup.as_deref().unwrap_or("new")),
                backup_password: "password".to_string(),
                osi_ignored: HashSet::new(),
                ocr_state: options.ocr.clone(),
                offered: options.update.clone(),
                capture_border: options.capture_border.clone(),
                reindex: options.reindex.then_some(ReindexStatus {
                    offer_ocr: 12_345,
                    offer_embed: 45_678,
                    active: false,
                    phase: None,
                    total: 0,
                    done: 0,
                    eta_secs: None,
                    state: None,
                }),
                reindex_ocr_target: if options.reindex { 12_345 } else { 0 },
                index_queue: options.index_queue,
                battery: options.battery,
                processor_only: options.processor_only,
                reindex_started_at: None,
                developer_mode_used: false,
                dev_machine_flag: false,
                access: super::access::MockAccess::new(options.access, options.bypass, now),
                mcp_approvals: vec![McpStandingApproval {
                    client: "signer:Anthropic, PBC|claude.exe".to_string(),
                    display: r"Claude (C:\Users\demo\AppData\Local\AnthropicClaude\claude.exe, signed by Anthropic, PBC)".to_string(),
                    tools: vec!["save_replay".to_string()],
                }],
                gate_rules: vec![
                    GateRuleInfo {
                        name: "invoice-alert".to_string(),
                        enabled: true,
                        trigger: "capture: Telegram.exe".to_string(),
                        last_run: Some((now - Duration::minutes(14)).timestamp_millis()),
                        last_result: Some("ok".to_string()),
                        running: 0,
                        locked_run: false,
                        while_locked: true,
                        while_locked_default: true,
                    },
                    GateRuleInfo {
                        name: "daily-backup".to_string(),
                        enabled: true,
                        trigger: "schedule: weekdays 08:00".to_string(),
                        last_run: Some((now - Duration::hours(2)).timestamp_millis()),
                        last_result: Some("ok".to_string()),
                        running: 0,
                        locked_run: true,
                        while_locked: true,
                        while_locked_default: true,
                    },
                    GateRuleInfo {
                        name: "notify-on-chat".to_string(),
                        enabled: false,
                        trigger: "message: chat.seen".to_string(),
                        last_run: None,
                        last_result: None,
                        running: 0,
                        locked_run: false,
                        while_locked: false,
                        while_locked_default: false,
                    },
                ],
                gate_powerful: vec!["daily-backup".to_string()],
                gate_toml: MOCK_GATE_TOML.to_string(),
                gate_history: vec![
                    GateRunRecord {
                        run_id: 2,
                        rule: "daily-backup".to_string(),
                        start: (now - Duration::hours(2)).timestamp_millis(),
                        end: (now - Duration::hours(2) + Duration::seconds(4)).timestamp_millis(),
                        result: "ok".to_string(),
                        dry: false,
                        trigger: "schedule: weekdays 08:00".to_string(),
                        steps: vec![
                            GateRunStep {
                                step: "powershell".to_string(),
                                result: "exit 0".to_string(),
                            },
                            GateRunStep {
                                step: "notify".to_string(),
                                result: "sent".to_string(),
                            },
                        ],
                    },
                    GateRunRecord {
                        run_id: 1,
                        rule: "daily-backup".to_string(),
                        start: (now - Duration::hours(26)).timestamp_millis(),
                        end: (now - Duration::hours(26) + Duration::seconds(1)).timestamp_millis(),
                        result: "dry".to_string(),
                        dry: true,
                        trigger: "manual".to_string(),
                        steps: vec![
                            GateRunStep {
                                step: "powershell".to_string(),
                                result: "dry-run skipped".to_string(),
                            },
                            GateRunStep {
                                step: "notify".to_string(),
                                result: "dry-run skipped".to_string(),
                            },
                        ],
                    },
                ],
                gate_rejected: if options.gate_rejected {
                    vec![GateRejectedFile {
                        name: "rules-20261217-120000.toml".to_string(),
                        time: (now - Duration::minutes(40)).timestamp(),
                    }]
                } else {
                    Vec::new()
                },
                gate_rejected_toml: MOCK_GATE_REJECTED_TOML.to_string(),
                gate_run_seq: 10,
                gate_edit_nonce: None,
                gate_callers: if options.gate_callers {
                    mock_gate_callers(now)
                } else {
                    GateCallersReply::default()
                },
            }),
        }
    }

    #[cfg(test)]
    pub fn resolved_image_tokens(&self) -> i32 {
        let st = self.state.lock().unwrap();
        resolve_ui_image_tokens(&st.settings, st.last_bench.as_ref())
    }
}

fn expire_unlock(st: &mut MockState, now: DateTime<Utc>) {
    if !st.locked
        && let Some(u) = st.unlocked_until
        && u <= now
    {
        st.locked = true;
        st.unlocked_until = None;
    }
}

fn mock_nsfw_engine(s: &Settings) -> br_contracts::NsfwEngineStatus {
    let lite = s.inference.edition.eq_ignore_ascii_case("lite");
    let head = !lite && !matches!(s.inference.embedding_model.as_str(), "siglip2" | "text");
    br_contracts::NsfwEngineStatus {
        level: s.privacy.nsfw_filter.then(|| {
            br_contracts::nsfw::effective_level(&s.privacy.nsfw_level, head).to_string()
        }),
        precision: s.privacy.nsfw_filter.then(|| match s.privacy.nsfw_precision.as_str() {
            "auto" => "fp16".to_string(),
            p => p.to_string(),
        }),
        device: s.privacy.nsfw_filter.then(|| "CPU".to_string()),
        head: Some(head),
    }
}

fn mock_index_queue() -> br_contracts::IndexQueueStatus {
    br_contracts::IndexQueueStatus {
        waiting_new: 1_840,
        backlog: 0,
        jobs_per_min: Some(92.0),
        wait_secs: Some(1_200),
        long: true,
    }
}

fn mock_gpu_yield() -> br_contracts::GpuYieldStatus {
    br_contracts::GpuYieldStatus {
        mode: "cpu".to_string(),
        programs: vec![br_contracts::GpuProgram {
            pid: 4_312,
            name: "blender.exe".to_string(),
            vram_mb: 3_100,
            runtime: "CUDA".to_string(),
        }],
        requested_until: None,
    }
}

fn mock_capture_drops(now: DateTime<Utc>) -> br_contracts::CaptureDrops {
    br_contracts::CaptureDrops {
        unchecked: 3,
        since: now - chrono::Duration::hours(2),
        ..Default::default()
    }
}

fn advance_mock_reindex(st: &mut MockState, paused: bool) -> Option<ReindexStatus> {
    let mut rx = st.reindex.clone()?;
    if !rx.active {
        return Some(rx);
    }
    if paused {
        rx.state = Some("paused".to_string());
        rx.eta_secs = None;
        st.reindex = Some(rx.clone());
        return Some(rx);
    }
    let elapsed_s = st
        .reindex_started_at
        .map(|t| t.elapsed().as_secs() as i64)
        .unwrap_or(0);
    let rate = 120i64;
    let done = (elapsed_s * rate).min(rx.total);
    if done >= rx.total && rx.total > 0 {
        st.reindex = None;
        st.reindex_started_at = None;
        return None;
    }
    rx.done = done;
    rx.phase = Some(if done < st.reindex_ocr_target { "ocr" } else { "embed" }.to_string());
    rx.state = Some("running".to_string());
    rx.eta_secs = Some(((rx.total - done) / rate).max(1));
    st.reindex = Some(rx.clone());
    Some(rx)
}

pub fn mock_capture_info(m: &CaptureMeta) -> br_contracts::CaptureInfo {
    let audio = m.kind == CaptureKind::Audio;
    let lower = m.app.to_lowercase();
    let exe = if lower.ends_with(".exe") {
        lower
    } else {
        format!("{}.exe", lower.replace(' ', ""))
    };
    br_contracts::CaptureInfo {
        id: m.id.clone(),
        exe,
        monitor: m.monitor,
        width: if audio { 0 } else { 1280 },
        height: if audio { 0 } else { 720 },
        change_pct: (!audio).then_some(12.5),
        is_switch: false,
        ocr_rev: None,
        image_mime: if audio { String::new() } else { "image/webp".to_string() },
        image_bytes: if audio { 0 } else { 96_000 },
    }
}

fn check_data_unlocked(st: &mut MockState, now: DateTime<Utc>) -> Result<(), AgentError> {
    expire_unlock(st, now);
    if st.locked && st.settings.security.require_unlock {
        Err(AgentError::locked())
    } else {
        Ok(())
    }
}

fn matches_purge_scope(scope: &PurgeScope, m: &CaptureMeta, now: DateTime<Utc>) -> bool {
    match scope {
        PurgeScope::Id(id) => m.id == *id,
        PurgeScope::App(app) => m.app.eq_ignore_ascii_case(app),
        PurgeScope::Site(site) => !m.site.is_empty() && m.site.eq_ignore_ascii_case(site),
        PurgeScope::Range { from, to } => m.ts >= *from && m.ts < *to,
        PurgeScope::Last(secs) => m.ts >= now - Duration::seconds(i64::from(*secs)),
        PurgeScope::All => true,
    }
}

impl AgentApi for MockAgent {
    fn now(&self) -> DateTime<Utc> {
        self.state.lock().unwrap().now()
    }

    fn status(&self) -> AgentStatus {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        expire_unlock(&mut st, now);
        let consented = st.settings.capture.consented;
        let paused = st.paused || !consented;
        let oldest = st.rows.last().map(|r| r.meta.ts);
        let newest = st.rows.first().map(|r| r.meta.ts);
        let rows_count = st.rows.len() as i64;
        let embedded_count = st.rows.iter().filter(|r| r.meta.embedded).count() as i64;
        let unlock_needs = if !st.locked {
            "none"
        } else if st
            .settings
            .security
            .unlock_method
            .eq_ignore_ascii_case("password")
        {
            if st.password_set { "password" } else { "hello" }
        } else if st
            .settings
            .security
            .key_protection
            .eq_ignore_ascii_case("passphrase")
        {
            "passphrase"
        } else {
            "hello"
        };

        let reindex = advance_mock_reindex(&mut st, paused);

        AgentStatus {
            capturing: !paused && st.settings.capture.enabled,
            paused,
            paused_until: st.paused_until,
            pause_reason: if !consented {
                Some("consent".to_string())
            } else {
                st.pause_reason.clone()
            },
            locked: st.locked,
            unlocked_until: if st.locked { None } else { st.unlocked_until },
            audio: AudioState {
                system: st.settings.audio.system,
                mic: st.settings.audio.mic,
                ..AudioState::default()
            },
            queue: QueueState {
                pending: st.pending,
            },
            device: "NPU".to_string(),
            store: StoreStats {
                rows: rows_count,
                bytes: rows_count * 41_000,
                thumb_bytes: 0,
                oldest,
                newest,
                pending_embeddings: st.pending,
                vectors: embedded_count,
            },
            retention_days: st.settings.retention.days,
            hotkeys_failed: Vec::new(),
            warnings: {
                let mut w = match st.key_state.as_deref() {
                    Some("at-risk") => vec!["tpm-key-at-risk".to_string()],
                    Some("dpapi") => vec!["key-protection-dpapi".to_string()],
                    _ => Vec::new(),
                };
                if st.settings.security.os_integrity && mock_os_integrity(&st).critical_open > 0 {
                    w.push("os-integrity".to_string());
                }
                w.extend(mock_ocr_warnings(&st));
                w.extend(mock_border_warning(&st));
                w
            },
            user_paused: st.paused && matches!(st.pause_reason.as_deref(), Some("user" | "ipc")),
            unlock_needs: unlock_needs.to_string(),
            pause_detail: match (st.pause_reason.as_deref(), st.key_state.as_deref()) {
                (Some("keylost"), Some("wrong-account")) => {
                    Some(MOCK_WRONG_ACCOUNT.to_string())
                }
                (Some("keylost"), _) => Some(
                    "The TPM no longer has the key that protects your data (code 0x8028400F)."
                        .to_string(),
                ),
                _ => None,
            },
            wrong_account: st.pause_reason.as_deref() == Some("keylost")
                && st.key_state.as_deref() == Some("wrong-account"),
            developer_mode_used: st.developer_mode_used,
            reindex,
            gpu_yield: st.index_queue.then(mock_gpu_yield),
            capture_drops: st.index_queue.then(|| mock_capture_drops(now)),
            replay_text: mock_replay_text(&st),
            index_queue: st.index_queue.then(mock_index_queue),
            nsfw_engine: Some(mock_nsfw_engine(&st.settings)),
            amd_ep: st
                .settings
                .inference
                .amd_experimental
                .then(|| br_contracts::AmdEpStatus::new(br_contracts::AMD_EP_DOWNLOADING, None)),
            fallbacks: Vec::new(),
            excluded_visible: false,
            bypass: st.access.active(now),
            bypass_programs: st.access.programs(now),
            update_offer: st.offered.clone().map(|version| br_contracts::UpdateOffer { version, urgent: None, put_back: false }),
            exits: Default::default(),
        }
    }

    fn settings(&self) -> Settings {
        self.state.lock().unwrap().settings.clone()
    }

    fn settings_effective(&self) -> Result<EffectiveSettingsReply, AgentError> {
        let st = self.state.lock().unwrap();
        let ctx = br_contracts::performance::PerfContext { has_battery: st.battery, ..Default::default() };
        let mut eff_c = br_contracts::edition::effective_settings(&st.settings, 26_100);
        br_contracts::performance::apply(&mut eff_c, &ctx);
        let active = br_contracts::performance::active_mode(&st.settings.performance, &ctx);
        let mut sources = std::collections::HashMap::new();
        for (k, _v, src) in br_contracts::performance::sources(&st.settings, &eff_c, &ctx) {
            sources.insert(k, src.api_str());
        }
        Ok(EffectiveSettingsReply {
            settings: eff_c,
            sources,
            active_mode: active.as_str().to_string(),
            on_battery: ctx.on_battery,
            has_battery: ctx.has_battery,
        })
    }

    fn model_measurements(&self) -> Result<br_contracts::ModelMeasurements, AgentError> {
        let (p, cpu_only) = {
            let st = self.state.lock().unwrap();
            (st.settings.performance.clone(), st.processor_only)
        };
        Ok(sample_measurements(&p, cpu_only))
    }

    fn performance_estimate(&self) -> Result<PerformanceEstimateReply, AgentError> {
        let st = self.state.lock().unwrap();
        let ctx = br_contracts::performance::PerfContext { has_battery: st.battery, ..Default::default() };
        let mut eff_c = br_contracts::edition::effective_settings(&st.settings, 26_100);
        br_contracts::performance::apply(&mut eff_c, &ctx);
        let recent = br_contracts::performance::RecentUse {
            captures: 1_200,
            keyframe_bytes: 180_000_000,
            hours_covered: 24.0,
        };
        let mut per_mode = std::collections::HashMap::new();
        for mode in br_contracts::performance::PerfMode::ALL {
            if let Some(bytes) =
                br_contracts::performance::estimate_per_day(&recent, &eff_c, mode)
            {
                per_mode.insert(mode.as_str().to_string(), bytes);
            }
        }
        Ok(PerformanceEstimateReply {
            per_mode,
            hours: recent.hours_covered,
            captures: recent.captures,
            hwcheck_weak: false,
            bench_duty: None,
        })
    }

    fn apply_settings(&self, mut next: Settings) -> Result<Settings, AgentError> {
        let mut st = self.state.lock().unwrap();
        #[cfg(test)]
        {
            st.apply_calls += 1;
        }
        if next.security.unlock_method == "password" && !st.password_set {
            return Err(AgentError::server(
                "No unlock password is set. Set one in Settings > Security first.",
            ));
        }
        if !matches!(next.inference.image_tokens, 0 | 70 | 140 | 280) {
            return Err(AgentError::server("Invalid inference.imageTokens."));
        }
        if !br_contracts::settings::UI_THEMES.contains(&next.ui.theme.as_str()) {
            return Err(AgentError::server("Invalid ui.theme."));
        }
        if !br_contracts::settings::CATPPUCCIN_ACCENTS.contains(&next.ui.catppuccin_accent.as_str()) {
            return Err(AgentError::server("Invalid ui.catppuccinAccent."));
        }
        if !br_contracts::settings::UI_MOTIONS.contains(&next.ui.motion.as_str()) {
            return Err(AgentError::server("Invalid ui.motion."));
        }
        if !br_contracts::settings::UI_LANGUAGES.contains(&next.ui.language.as_str()) {
            return Err(AgentError::server("Invalid ui.language."));
        }
        if next.ipc.default_results > next.ipc.max_results {
            return Err(AgentError::server("Invalid ipc.defaultResults."));
        }
        let pipe_lower = next.ipc.pipe_name.to_ascii_lowercase();
        if pipe_lower.starts_with("betterrecall.ui")
            || pipe_lower.starts_with("betterrecall.mcp")
            || pipe_lower.starts_with("betterrecall.worker")
        {
            return Err(AgentError::server("Invalid ipc.pipeName."));
        }
        if !br_contracts::performance::PERF_MODES.contains(&next.performance.mode.as_str()) {
            return Err(AgentError::server("Invalid performance.mode."));
        }
        if !br_contracts::performance::PERF_MODES.contains(&next.performance.battery_mode.as_str()) {
            return Err(AgentError::server("Invalid performance.batteryMode."));
        }
        next.capture.consented = st.settings.capture.consented;
        refuse_weakened(&st, &st.settings, &next)?;
        if !next.privacy.search_history {
            st.history.clear();
        }
        if next.developer.mode {
            st.developer_mode_used = true;
            st.locked = false;
        }
        if next.performance.custom == st.settings.performance.custom
            && let (Ok(ov), Ok(nv)) = (
                serde_json::to_value(&st.settings),
                serde_json::to_value(&next),
            )
        {
            for &full_key in br_contracts::performance::MODE_KEYS {
                if let Some((sec, field)) = full_key.split_once('.')
                    && ov.get(sec).and_then(|o| o.get(field)) != nv.get(sec).and_then(|o| o.get(field))
                    && !next.performance.custom.iter().any(|k| k == full_key)
                {
                    next.performance.custom.push(full_key.to_string());
                }
            }
        }
        st.settings = next.clone();
        Ok(next)
    }

    fn set_bool_setting(&self, key: &str, value: bool) -> Result<Settings, AgentError> {
        let mut st = self.state.lock().unwrap();
        if key == "capture.consented" && !value {
            st.settings.capture.consented = false;
            return Ok(st.settings.clone());
        }
        let before = st.settings.clone();
        let mut candidate = st.settings.clone();
        if key == "developer.mode" {
            candidate.developer.mode = value;
            refuse_weakened(&st, &before, &candidate)?;
            let changed = st.settings.developer.mode != value;
            st.settings.developer.mode = value;
            if value {
                st.developer_mode_used = true;
                st.locked = false;
            }
            if changed {
                let ts = st.now();
                st.audit.push(AuditEntry {
                    ts,
                    pipe: "ui".to_string(),
                    client_pid: 1000,
                    client_image: "BetterRecall.UI.exe".to_string(),
                    verb: if value {
                        "developer mode on".to_string()
                    } else {
                        "developer mode off".to_string()
                    },
                    result_count: 1,
                    query_sha256: String::new(),
                });
            }
            return Ok(st.settings.clone());
        }
        let s = &mut candidate;
        match key {
            "capture.enabled" => s.capture.enabled = value,
            "capture.eventTriggers" => s.capture.event_triggers = value,
            "capture.pauseOnFullscreen" => s.capture.pause_on_fullscreen = value,
            "keyframes.enabled" => s.keyframes.enabled = value,
            "replay.enabled" => s.replay.enabled = value,
            "replay.audio" => s.replay.audio = value,
            "replay.duringFullscreen" => s.replay.during_fullscreen = value,
            "replay.encryptExports" => s.replay.encrypt_exports = value,
            "replay.notify" => s.replay.notify = value,
            "replay.searchable" => s.replay.searchable = value,
            "storage.overwrite" => s.storage.overwrite = value,
            "audio.system" => s.audio.system = value,
            "audio.mic" => s.audio.mic = value,
            "privacy.honorDisplayAffinity" => s.privacy.honor_display_affinity = value,
            "privacy.pauseOnLock" => s.privacy.pause_on_lock = value,
            "privacy.browserBadgeDetection" => s.privacy.browser_badge_detection = value,
            "privacy.nsfwFilter" => s.privacy.nsfw_filter = value,
            "privacy.recordSite" => s.privacy.record_site = value,
            "privacy.searchHistory" => {
                s.privacy.search_history = value;
            }
            "privacy.redactPasswords" => s.privacy.redact_passwords = value,
            "privacy.redactCards" => s.privacy.redact_cards = value,
            "privacy.redactIds" => s.privacy.redact_ids = value,
            "privacy.redactBirthDates" => s.privacy.redact_birth_dates = value,
            "privacy.redactEmails" => s.privacy.redact_emails = value,
            "privacy.redactPhones" => s.privacy.redact_phones = value,
            "privacy.redactNames" => s.privacy.redact_names = value,
            "privacy.redactAddresses" => s.privacy.redact_addresses = value,
            "privacy.requireTextRecognition" => s.privacy.require_text_recognition = value,
            "inference.fake" => s.inference.fake = value,
            "governance.ecoQos" => s.governance.eco_qos = value,
            "governance.pauseOnBattery" => s.governance.pause_on_battery = value,
            "security.excludeOwnWindows" => s.security.exclude_own_windows = value,
            "security.requireUnlock" => s.security.require_unlock = value,
            "security.memoryIsolation" => s.security.memory_isolation = value,
            "security.lockOnSessionLock" => s.security.lock_on_session_lock = value,
            "security.osIntegrity" => s.security.os_integrity = value,
            "ipc.enabled" => s.ipc.enabled = value,
            "ipc.allowControl" => s.ipc.allow_control = value,
            "ipc.allowPurge" => s.ipc.allow_purge = value,
            "ipc.allowThumbnails" => s.ipc.allow_thumbnails = value,
            "ipc.workWhileLocked" => s.ipc.work_while_locked = value,
            "gate.enabled" => s.gate.enabled = value,
            "gate.allowOutsideTrigger" => s.gate.allow_outside_trigger = value,
            "gate.protectSystem" => s.gate.protect_system = value,
            "gate.screenshotsOut" => s.gate.screenshots_out = value,
            "gate.screenshotsOutConfirm" => s.gate.screenshots_out_confirm = value,
            "integrations.http" => s.integrations.http = value,
            "notifications.quietFullscreen" => s.notifications.quiet_fullscreen = value,
            "notifications.show.replaySaved" => {
                s.replay.notify = value;
                s.notifications.set_on("replaySaved", value);
            }
            k if k.starts_with("notifications.show.") => {
                s.notifications.set_on(&k["notifications.show.".len()..], value);
            }
            "integrations.webhooks" => s.integrations.webhooks = value,
            "integrations.homeAssistant" => s.integrations.home_assistant = value,
            "integrations.localApi" => s.integrations.local_api = value,
            "mcp.enabled" => s.mcp.enabled = value,
            "ui.searchAlwaysOnTop" => s.ui.search_always_on_top = value,
            "ui.startMinimized" => s.ui.start_minimized = value,
            "ui.donateHidden" => s.ui.donate_hidden = value,
            "ocr.enabled" => s.ocr.enabled = value,
            "ai.enabled" => s.ai.enabled = value,
            "ai.chatHistory" => s.ai.chat_history = value,
            "ai.askEnabled" => s.ai.ask_enabled = value,
            "ai.ruleAssist" => s.ai.rule_assist = value,
            "ai.localVision" => s.ai.local_vision = value,
            "ai.rulePlaceholders" => s.ai.rule_placeholders = value,
            "ai.fullImages" => s.ai.full_images = value,
            "mcp.fullImages" => s.mcp.full_images = value,
            k if k.starts_with("mcp.tools.") => {
                s.mcp.tools.insert(k["mcp.tools.".len()..].to_string(), value);
            }
            "update.auto" => s.update.auto = value,
            _ => return Err(AgentError::server(format!("Invalid {key}."))),
        }
        refuse_weakened(&st, &before, &candidate)?;
        if !candidate.privacy.search_history {
            st.history.clear();
        }
        st.settings = candidate;
        Ok(st.settings.clone())
    }

    fn set_string_setting(&self, key: &str, value: String) -> Result<Settings, AgentError> {
        let mut st = self.state.lock().unwrap();
        let password_set = st.password_set;
        let s = &mut st.settings;
        match key {
            "ui.theme" => s.ui.theme = value,
            "ui.catppuccinAccent" => s.ui.catppuccin_accent = value,
            "ui.language" => s.ui.language = value,
            "ui.motion" => s.ui.motion = value,
            "ui.onboarded" => s.ui.onboarded = value,
            "ui.donateShown" => s.ui.donate_shown = value,
            "ui.whatsNewSeen" => s.ui.whats_new_seen = value,
            "ui.settingsCollapsed" => s.ui.settings_collapsed = value,
            "ui.noticesHidden" => s.ui.notices_hidden = value,
            "ui.noticesSnoozed" => s.ui.notices_snoozed = value,
            "inference.edition" if br_contracts::edition::EDITIONS.contains(&value.as_str()) => {
                s.inference.edition = value
            }
            "ocr.model" if br_contracts::ocr_models::OCR_MODELS.contains(&value.as_str()) => {
                s.ocr.model = value
            }
            "ocr.precision"
                if br_contracts::ocr_models::OCR_PRECISIONS.contains(&value.as_str()) =>
            {
                s.ocr.precision = value
            }
            "inference.embeddingPrecision"
                if br_contracts::embedding_models::EMBEDDING_PRECISIONS
                    .contains(&value.as_str()) =>
            {
                s.inference.embedding_precision = value
            }
            "inference.nerPrecision"
                if br_contracts::ner_models::NER_PRECISIONS.contains(&value.as_str()) =>
            {
                s.inference.ner_precision = value
            }
            "hotkeys.search" => s.hotkeys.search = value,
            "hotkeys.pause" => s.hotkeys.pause = value,
            "hotkeys.replay" => s.hotkeys.replay = value,
            "hotkeys.panic" => s.hotkeys.panic = value,
            "hotkeys.timeline" => s.hotkeys.timeline = value,
            "hotkeys.home" => s.hotkeys.home = value,
            "hotkeys.lock" => s.hotkeys.lock = value,
            "ai.provider" => s.ai.provider = value,
            "ai.model" => s.ai.model = value,
            "ai.endpoint" => s.ai.endpoint = value,
            "ai.localApi" if matches!(value.as_str(), "openai" | "ollama") => s.ai.local_api = value,
            "integrations.homeAssistantUrl" => s.integrations.home_assistant_url = value,
            "security.unlockMethod" => {
                if value == "password" && !password_set {
                    return Err(AgentError::server("No password is set."));
                }
                s.security.unlock_method = value;
            }
            "security.keyProtection" => s.security.key_protection = value,
            _ => return Err(AgentError::server(format!("Invalid {key}."))),
        }
        Ok(st.settings.clone())
    }

    fn set_int_setting(&self, key: &str, value: i64) -> Result<Settings, AgentError> {
        let mut st = self.state.lock().unwrap();
        let s = &mut st.settings;
        match key {
            "retention.days" => s.retention.days = value as i32,
            "security.unlockTimeoutMin" => s.security.unlock_timeout_min = value as i32,
            "security.foregroundRelockMin" => s.security.foreground_relock_min = value as i32,
            "security.backgroundRelockMin" => s.security.background_relock_min = value as i32,
            "capture.intervalMs" => s.capture.interval_ms = value as i32,
            "replay.seconds" => s.replay.seconds = value as i32,
            "replay.fps" => s.replay.fps = value as i32,
            "replay.bitrateKbps" => s.replay.bitrate_kbps = value as i32,
            "integrations.localApiPort" => s.integrations.local_api_port = value as i32,
            _ => return Err(AgentError::server(format!("Invalid {key}."))),
        }
        Ok(st.settings.clone())
    }

    fn pauses(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<br_contracts::PauseSpan>, AgentError> {
        let st = self.state.lock().unwrap();
        let day = st.now().with_timezone(&Local).date_naive();
        let start = Local
            .from_local_datetime(&day.and_hms_opt(14, 5, 0).unwrap())
            .earliest()
            .map(|t| t.with_timezone(&Utc));
        Ok(start
            .map(|s| br_contracts::PauseSpan {
                from: s,
                to: s + Duration::minutes(30),
                by: "Claude Desktop".to_string(),
            })
            .filter(|p| p.from < to && p.to > from)
            .into_iter()
            .collect())
    }

    fn mcp_approvals(&self) -> Result<Vec<McpStandingApproval>, AgentError> {
        Ok(self.state.lock().unwrap().mcp_approvals.clone())
    }

    fn mcp_approval_remove(&self, client: &str) -> Result<Vec<McpStandingApproval>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let before = st.mcp_approvals.len();
        st.mcp_approvals.retain(|a| a.client != client);
        if st.mcp_approvals.len() == before {
            return Err(AgentError::server("No stored approvals for that program."));
        }
        Ok(st.mcp_approvals.clone())
    }

    fn mcp_temporary(&self) -> Result<Vec<McpTemporaryApproval>, AgentError> {
        Ok(self.state.lock().unwrap().access.mcp_temporary.clone())
    }

    fn mcp_approval_end(&self, id: &str) -> Result<(), AgentError> {
        self.state.lock().unwrap().access.mcp_temporary.retain(|a| a.id != id);
        Ok(())
    }

    fn bypass_state(&self) -> Result<br_contracts::bypass::BypassState, AgentError> {
        let st = self.state.lock().unwrap();
        let now = st.now();
        Ok(br_contracts::bypass::BypassState {
            active: st.access.active(now),
            programs: st.access.programs(now),
            can_turn_on: st.hello_available || st.password_set,
            minutes: br_contracts::bypass::BYPASS_MINUTES.to_vec(),
            long_from_minutes: br_contracts::bypass::BYPASS_LONG_FROM_MINUTES,
        })
    }

    fn bypass_on(
        &self,
        features: &[br_contracts::bypass::BypassFeature],
        minutes: i64,
        long_confirmed: bool,
    ) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if br_contracts::bypass::bypass_is_long(minutes) && !long_confirmed {
            return Err(AgentError::server("Confirm the long time first."));
        }
        need_presence(&st, br_contracts::bypass::BYPASS_KEY)?;
        let now = st.now();
        st.access.turn_on(features, minutes, now);
        Ok(())
    }

    fn bypass_off(&self, features: &[br_contracts::bypass::BypassFeature]) -> Result<(), AgentError> {
        self.state.lock().unwrap().access.turn_off(features);
        Ok(())
    }

    fn bypass_end(&self, program: &str) -> Result<(), AgentError> {
        self.state.lock().unwrap().access.programs.retain(|p| p.id != program);
        Ok(())
    }

    fn program_ask(&self, id: &str) -> Result<br_contracts::bypass::ProgramAsk, AgentError> {
        self.state.lock().unwrap().access.ask(id)
    }

    fn program_ask_answer(&self, id: &str, allow: bool) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        st.access.ask(id)?;
        if allow {
            need_presence(&st, br_contracts::bypass::BYPASS_KEY)?;
        }
        let now = st.now();
        st.access.answer(id, allow, now)
    }

    fn read_access(&self) -> Result<ReadAccessState, AgentError> {
        Ok(self.state.lock().unwrap().access.reads.clone())
    }

    fn read_access_resume(&self) -> Result<ReadAccessState, AgentError> {
        let mut st = self.state.lock().unwrap();
        st.access.resume();
        Ok(st.access.reads.clone())
    }

    fn read_access_change(&self, change: ReadAccessChange, id: &str) -> Result<ReadAccessState, AgentError> {
        let mut st = self.state.lock().unwrap();
        match change {
            ReadAccessChange::Allow => need_presence(&st, "ipc.readClients")?,
            ReadAccessChange::Unblock => need_presence(&st, "ipc.readBlocked")?,
            _ => {}
        }
        st.access.change(change, id)
    }

    fn pause(&self, seconds: Option<u32>) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        st.paused = true;
        st.pause_reason = Some("user".to_string());
        st.paused_until = seconds.map(|s| now + Duration::seconds(i64::from(s)));
        Ok(())
    }

    fn resume(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        st.paused = false;
        st.pause_reason = None;
        st.paused_until = None;
        Ok(())
    }

    fn lock(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        st.locked = true;
        st.unlocked_until = None;
        Ok(())
    }

    fn unlock(&self, secret: Option<&str>) -> Result<DateTime<Utc>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        let password_mode = st.password_mode();
        let pass_mode = st.pass_mode();

        if !password_mode && !pass_mode && !st.hello_available {
            return Err(AgentError::server(
                "Windows Hello is not available on this PC. Set an unlock password in Settings > Security.",
            ));
        }

        if password_mode {
            if !st.password_set {
                return Err(AgentError::server("No password is set."));
            }
            if let Some(until) = st.password_blocked_until
                && until > now
            {
                let wait = (until - now).num_seconds().max(1);
                return Err(AgentError::server(format!(
                    "Too many attempts. Try again in {wait} s."
                )));
            }
            let pw = secret.unwrap_or("");
            if pw.is_empty() || pw == WRONG_PASSPHRASE {
                st.password_failures += 1;
                if st.password_failures >= 5 {
                    st.password_blocked_until = Some(now + Duration::seconds(30));
                    return Err(AgentError::server("Too many attempts. Try again in 30 s."));
                }
                return Err(AgentError::server("Wrong password."));
            }
            st.password_failures = 0;
        } else if pass_mode {
            let pp = secret.unwrap_or("");
            if pp.is_empty() || pp == WRONG_PASSPHRASE {
                return Err(AgentError::server("Wrong passphrase."));
            }
        }

        let mins = i64::from(st.settings.security.unlock_timeout_min.max(1));
        let until = now + Duration::minutes(mins);
        st.locked = false;
        st.last_unlock = Some(now);
        st.unlocked_until = Some(until);
        Ok(until)
    }

    fn confirm_presence(&self, _secret: Option<&str>) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        st.last_presence = Some(now);
        #[cfg(test)]
        {
            st.presence_calls += 1;
        }
        Ok(())
    }

    fn consent(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if !has_fresh_presence(&st) && (st.hello_available || st.password_set) {
            return Err(AgentError::server(AgentErrors::PRESENCE_REQUIRED));
        }
        st.settings.capture.consented = true;
        Ok(())
    }

    fn panic_flush(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        st.pending = 0;
        Ok(())
    }

    fn search(&self, query: &SearchQuery) -> Result<SearchResponse, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let q = query.q.trim();
        if q.is_empty() || q.len() > 1024 {
            return Err(AgentError::server("Invalid q."));
        }
        if q.eq_ignore_ascii_case("error") {
            return Err(AgentError::server("Internal error."));
        }

        let q_lower = q.to_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let limit = query.limit.clamp(1, 200);
        let mut hits = Vec::new();

        for r in &st.rows {
            let m = &r.meta;
            if let Some(f) = query.from
                && m.ts < f
            {
                continue;
            }
            if let Some(t) = query.to
                && m.ts >= t
            {
                continue;
            }
            if let Some(ref app) = query.app
                && !m.app.eq_ignore_ascii_case(app)
            {
                continue;
            }
            if let Some(ref site) = query.site
                && !m.site.eq_ignore_ascii_case(site)
            {
                continue;
            }
            if let Some(ref kinds) = query.kinds
                && !kinds.contains(&m.kind)
            {
                continue;
            }
            if !m.embedded {
                continue;
            }
            let hay = format!("{} {} {}", m.title, m.app, r.text).to_lowercase();
            let matched = tokens.iter().filter(|tok| hay.contains(*tok)).count();
            let visual = matched == 0
                && m.kind == CaptureKind::Screen
                && m.has_thumb
                && stable_hash(&format!("{}|{q_lower}", m.id)).is_multiple_of(23);
            if matched == 0 && !visual {
                continue;
            }
            let age_days = (now - m.ts).num_seconds() as f64 / 86_400.0;
            let raw_score = if visual {
                0.4 + (stable_hash(&m.id) % 20) as f32 / 100.0
            } else {
                ((0.45 + 0.5 * (matched as f64 / tokens.len() as f64) - age_days * 0.02) * 1000.0)
                    .round() as f32
                    / 1000.0
            };
            let score = raw_score.clamp(0.0, 1.0);
            let title_lower = m.title.to_lowercase();
            let text_lower = r.text.to_lowercase();
            let shown = if m.kind == CaptureKind::Screen
                && (r.text == m.title
                    || tokens.iter().any(|tok| title_lower.contains(tok))
                    || !tokens.iter().any(|tok| text_lower.contains(tok)))
            {
                &m.title
            } else {
                &r.text
            };
            let snippet: String = shown.chars().take(300).collect();
            hits.push(SearchHit {
                id: m.id.clone(),
                ts: m.ts,
                kind: m.kind,
                app: m.app.clone(),
                title: m.title.clone(),
                score,
                snippet,
                has_thumb: m.has_thumb,
                duration_s: (m.kind == CaptureKind::Audio).then_some(m.duration_ms / 1000),
                cosine: Some(score),
                text_match: matched > 0,
                weak: matched == 0 && score < 0.5,
                site: m.site.clone(),
                replay_id: m.replay_id.clone(),
                replay_offset_ms: m.replay_offset_ms,
            });
        }

        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.ts.cmp(&a.ts))
        });

        let total = hits.len();
        let truncated = total > limit;
        let took_ms = 12 + (total as u64 % 30);
        hits.truncate(limit);
        let count = hits.len();

        st.audit.insert(
            0,
            AuditEntry {
                ts: now,
                pipe: "ui".to_string(),
                client_pid: std::process::id() as i32,
                client_image: r"C:\Program Files\BetterRecall\ui\BetterRecall.UI.exe".to_string(),
                verb: "search".to_string(),
                result_count: count as i32,
                query_sha256: sha256_hex(q.as_bytes()),
            },
        );

        Ok(SearchResponse {
            count,
            truncated,
            took_ms,
            results: hits,
            degraded: None,
        })
    }

    fn get_capture(&self, id: &str) -> Result<CaptureDetail, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let r = st
            .rows
            .iter()
            .find(|x| x.meta.id == id)
            .ok_or_else(|| AgentError::server("Not found."))?;
        let m = &r.meta;
        Ok(CaptureDetail {
            id: m.id.clone(),
            ts: m.ts,
            kind: m.kind,
            app: m.app.clone(),
            title: m.title.clone(),
            text: r.text.clone(),
            has_thumb: m.has_thumb,
            duration_s: (m.kind == CaptureKind::Audio).then_some(m.duration_ms / 1000),
            site: m.site.clone(),
            replay_id: m.replay_id.clone(),
            replay_offset_ms: m.replay_offset_ms,
            fg_app: if m.kind == CaptureKind::Audio && m.app == "chrome.exe" {
                "Code.exe".to_string()
            } else {
                String::new()
            },
        })
    }

    fn embedding_switch_estimate(
        &self,
        _family: &str,
    ) -> Result<Option<br_contracts::EmbeddingSwitchEstimate>, AgentError> {
        let captures = self.state.lock().unwrap().rows.len() as i64;
        Ok(Some(br_contracts::EmbeddingSwitchEstimate { captures, eta_s: captures / 4 }))
    }

    fn capture_info(&self, id: &str) -> Result<Option<br_contracts::CaptureInfo>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let Some(r) = st.rows.iter().find(|x| x.meta.id == id) else {
            return Ok(None);
        };
        Ok(Some(mock_capture_info(&r.meta)))
    }

    fn timeline_days(&self, starts: &[DateTime<Utc>]) -> Result<Vec<i64>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let shown = || st.rows.iter().filter(|r| r.meta.kind != CaptureKind::Replay).map(|r| r.meta.ts);
        let first = shown().min().unwrap_or(now);
        Ok(starts
            .windows(2)
            .enumerate()
            .map(|(i, d)| match shown().filter(|ts| *ts >= d[0] && *ts < d[1]).count() as i64 {
                0 if d[1] <= first => (i as i64 * 37) % 90,
                n => n,
            })
            .collect())
    }

    fn timeline(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<CaptureMeta>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if from >= to {
            return Err(AgentError::server("Invalid from."));
        }
        let items = st
            .rows
            .iter()
            .filter(|r| r.meta.ts >= from && r.meta.ts < to && r.meta.kind != CaptureKind::Replay)
            .take(limit.clamp(1, 5000))
            .map(|r| r.meta.clone())
            .collect();
        Ok(items)
    }

    fn facets(
        &self,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
    ) -> Result<FacetsReply, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let mut app_counts: HashMap<String, usize> = HashMap::new();
        let mut site_counts: HashMap<String, usize> = HashMap::new();
        for r in &st.rows {
            let m = &r.meta;
            if !m.embedded {
                continue;
            }
            if let Some(f) = from
                && m.ts < f
            {
                continue;
            }
            if let Some(t) = to
                && m.ts >= t
            {
                continue;
            }
            if !m.app.is_empty() {
                *app_counts.entry(m.app.clone()).or_default() += 1;
            }
            if !m.site.is_empty() {
                *site_counts.entry(m.site.clone()).or_default() += 1;
            }
        }
        let mut apps: Vec<FacetCount> = app_counts
            .into_iter()
            .map(|(name, count)| FacetCount { name, count })
            .collect();
        apps.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        apps.truncate(30);

        let mut sites: Vec<FacetCount> = site_counts
            .into_iter()
            .map(|(name, count)| FacetCount { name, count })
            .collect();
        sites.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
        sites.truncate(30);

        Ok(FacetsReply { apps, sites })
    }

    fn history(&self) -> Result<Vec<HistoryEntry>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if !st.settings.privacy.search_history {
            st.history.clear();
        }
        let mut items = st.history.clone();
        items.sort_by_key(|i| std::cmp::Reverse(i.ts));
        Ok(items)
    }

    fn history_add(&self, q: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let q = q.trim();
        if q.is_empty() {
            return Ok(());
        }
        if !st.settings.privacy.search_history {
            st.history.clear();
            return Ok(());
        }
        st.history.retain(|h| h.q != q);
        st.history.push(HistoryEntry {
            q: q.to_string(),
            ts: now,
        });
        Ok(())
    }

    fn history_delete(&self, q: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        st.history.retain(|h| h.q != q);
        Ok(())
    }

    fn history_clear(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        st.history.clear();
        Ok(())
    }

    fn purge_preview(&self, scope: PurgeScope) -> Result<PurgeConfirmReply, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if matches!(scope, PurgeScope::All) {
            let ok = st
                .last_unlock
                .is_some_and(|u| (now - u).num_seconds() <= 60);
            if !ok {
                return Err(AgentError::server(
                    "Unlock again to confirm, then retry.",
                ));
            }
        }
        let rows = match &scope {
            PurgeScope::All => None,
            other => Some(
                st.rows
                    .iter()
                    .filter(|r| matches_purge_scope(other, &r.meta, now))
                    .count(),
            ),
        };
        st.token_seq += 1;
        let token = format!("pt_{:08x}", st.token_seq);
        st.purge_tokens
            .insert(token.clone(), (scope, now + Duration::seconds(30)));
        Ok(PurgeConfirmReply {
            confirm: token,
            rows,
        })
    }

    fn purge_confirm(&self, token: &str) -> Result<usize, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let Some((scope, expires)) = st.purge_tokens.remove(token) else {
            return Err(AgentError::server("Invalid or expired token."));
        };
        if expires < now {
            return Err(AgentError::server("Invalid or expired token."));
        }
        let purged = if matches!(scope, PurgeScope::All) {
            let n = st.rows.len();
            st.rows.clear();
            st.replays.clear();
            n
        } else {
            let before = st.rows.len();
            st.rows.retain(|r| !matches_purge_scope(&scope, &r.meta, now));
            before - st.rows.len()
        };
        Ok(purged)
    }

    fn export_preview(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        app: Option<&str>,
        _jpeg: bool,
    ) -> Result<ExportResult, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if from >= to {
            return Err(AgentError::server("The start must be before the end."));
        }
        let app_filter = app.map(str::trim).filter(|s| !s.is_empty());
        let mut count = 0usize;
        let mut images = 0usize;
        for r in &st.rows {
            if r.meta.ts < from || r.meta.ts > to {
                continue;
            }
            if let Some(a) = app_filter {
                let name = app_name(&r.meta.app);
                if !r.meta.app.eq_ignore_ascii_case(a) && !name.eq_ignore_ascii_case(a) {
                    continue;
                }
            }
            count += 1;
            if r.meta.has_thumb && r.meta.kind != CaptureKind::Audio {
                images += 1;
            }
        }
        Ok(ExportResult { count, images })
    }

    fn purge_all(
        &self,
        secret: Option<&str>,
        wipe_locked: bool,
    ) -> Result<PurgeAllResult, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        if !wipe_locked {
            let pass_mode = st.pass_mode();
            let password_mode = st.password_mode();

            if pass_mode {
                let pp = secret.unwrap_or("");
                if pp.is_empty() || pp == WRONG_PASSPHRASE {
                    return Err(AgentError::server("That passphrase is not correct."));
                }
            } else if password_mode {
                if !st.password_set {
                    return Err(AgentError::server("No password is set."));
                }
                let pw = secret.unwrap_or("");
                if pw.is_empty() || pw == WRONG_PASSPHRASE {
                    return Err(AgentError::server("That password is not correct."));
                }
            } else if !st.hello_available {
                return Err(AgentError::server(
                    "Windows Hello is not available on this PC. Set an unlock password in Settings > Security first.",
                ));
            }
        }
        let purged = st.rows.len();
        st.rows.clear();
        st.replays.clear();
        st.chats.clear();
        st.history.clear();
        st.developer_mode_used = false;
        st.locked = false;
        st.unlocked_until = Some(now + Duration::minutes(i64::from(st.settings.security.unlock_timeout_min.max(1))));
        Ok(PurgeAllResult {
            purged,
            undeleted: 0,
        })
    }

    fn describe_preview(&self, id: &str) -> Result<DescribePreview, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if !st.settings.ai.enabled {
            return Err(AgentError::server(
                "Cloud describe is off. Turn it on in Settings > Cloud describe.",
            ));
        }
        if !st.ai_key_set && !matches!(st.settings.ai.provider.as_str(), "openai-compatible" | "local") {
            return Err(AgentError::server(
                "No API key is set for this provider. Add one in Settings > Cloud describe.",
            ));
        }
        let row = st
            .rows
            .iter()
            .find(|r| r.meta.id == id)
            .ok_or_else(|| AgentError::server("This capture has no image to describe."))?;
        if !row.meta.has_thumb || row.meta.kind == CaptureKind::Audio {
            return Err(AgentError::server(
                "This capture has no image to describe.",
            ));
        }
        let capture_id = row.meta.id.clone();
        let capture_title = row.meta.title.clone();
        let capture_app = row.meta.app.clone();
        let provider = st.settings.ai.provider.clone();
        let model = br_contracts::AiDefaults::effective_model(&st.settings.ai);
        let endpoint = br_contracts::AiDefaults::effective_endpoint(&st.settings.ai);
        st.token_seq += 1;
        let token = format!("dt_{:08x}", st.token_seq);
        st.describe_tokens
            .insert(token.clone(), (capture_id.clone(), now + Duration::seconds(120)));
        Ok(DescribePreview {
            token,
            provider,
            model,
            endpoint,
            mime: "image/png".to_string(),
            width: 960,
            height: 540,
            redacted: false,
            redaction: br_contracts::mcp_prompt::RedactionLevel::of(&st.settings.privacy),
            capture_id,
            capture_title,
            capture_app,
            bytes: None,
        })
    }

    fn describe_cancel(&self, token: &str) {
        self.state.lock().unwrap().describe_tokens.remove(token);
    }

    fn describe_send(&self, token: &str) -> Result<DescribeResult, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let Some((id, expires)) = st.describe_tokens.remove(token) else {
            return Err(AgentError::server("Invalid or expired token."));
        };
        if expires <= now {
            return Err(AgentError::server("Invalid or expired token."));
        }
        let (app, title) = st
            .rows
            .iter()
            .find(|r| r.meta.id == id)
            .map(|r| (r.meta.app.clone(), r.meta.title.clone()))
            .unwrap_or_else(|| ("an app".to_string(), String::new()));
        let provider = st.settings.ai.provider.clone();
        let model = br_contracts::AiDefaults::effective_model(&st.settings.ai);
        let app_clean = app_name(&app);
        let text = format!(
            "(Mock description) The screen shows {app_clean} with the window \"{title}\". The user appears to be reading and editing its content."
        );
        Ok(DescribeResult {
            text,
            provider,
            model,
            took_ms: 1200,
        })
    }

    fn replays(&self) -> Result<Vec<ReplayClip>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        Ok(st.replays.clone())
    }

    fn save_replay(&self) -> Result<ReplayClip, AgentError> {
        let mut st = self.state.lock().unwrap();
        if !st.settings.replay.enabled {
            return Err(AgentError::server("Replay is off."));
        }
        let ts = st.now();
        let clip = ReplayClip {
            id: format!("r_{:03}", st.replays.len() + 100),
            ts,
            duration_ms: st.settings.replay.seconds * 1000,
            bytes: 74_000_000,
            encrypted: st.settings.replay.encrypt_exports,
            path: format!(
                r"C:\Users\you\AppData\Local\BetterRecall\replays\{}.mp4.enc",
                ts.format("%Y%m%d-%H%M%S")
            ),
        };
        st.replays.insert(0, clip.clone());
        Ok(clip)
    }

    fn delete_replay(&self, id: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let before = st.replays.len();
        st.replays.retain(|r| r.id != id);
        if st.replays.len() == before {
            return Err(AgentError::server("Not found."));
        }
        st.rows.retain(|r| r.meta.replay_id.as_deref() != Some(id));
        Ok(())
    }

    fn replay_export(&self, id: &str, _path: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if !st.replays.iter().any(|r| r.id == id) {
            return Err(AgentError::server("Not found."));
        }
        Ok(())
    }

    fn audit(&self, limit: usize) -> Result<Vec<AuditEntry>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        Ok(st.audit.iter().take(limit.max(1)).cloned().collect())
    }

    fn bench_cancel(&self) {
        let mut st = self.state.lock().unwrap();
        if st.pause_reason.as_deref() == Some("bench") {
            st.paused = false;
            st.pause_reason = None;
        }
    }

    fn bench_last(&self) -> Result<Option<BenchReport>, AgentError> {
        Ok(self.state.lock().unwrap().last_bench.clone())
    }

    fn bench_remember(&self, undo: serde_json::Value) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if let Some(rep) = st.last_bench.as_mut() {
            rep.undo = Some(match rep.undo.take() {
                Some(prev) => br_core::recommender::merge_undo(prev, undo),
                None => undo,
            });
        }
        Ok(())
    }

    fn bench_undo(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let Some(undo) = st.last_bench.as_mut().and_then(|r| r.undo.take()) else {
            return Ok(());
        };
        let current = serde_json::to_value(&st.settings).unwrap_or(serde_json::Value::Null);
        let merged = br_core::recommender::merge_undo(undo, current);
        if let Ok(s) = serde_json::from_value(merged) {
            st.settings = s;
        }
        Ok(())
    }

    fn bench_run(&self) -> Result<BenchReport, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        let rep = build_mock_bench(&st.settings, now, st.rows.len() as i64);
        st.last_bench = Some(rep.clone());
        Ok(rep)
    }

    fn chats(&self) -> Result<Vec<ChatSummary>, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let mut list: Vec<ChatSummary> = st.chats.values().map(|c| c.chat.clone()).collect();
        list.sort_by_key(|c| std::cmp::Reverse(c.updated));
        Ok(list)
    }

    fn chat_detail(&self, id: &str) -> Result<ChatDetail, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        st.chats
            .get(id)
            .cloned()
            .ok_or_else(|| AgentError::server("Not found."))
    }

    fn chat_send(&self, chat_id: Option<&str>, text: &str) -> Result<ChatDetail, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        if !st.settings.ai.enabled {
            return Err(AgentError::server(
                "Cloud chat is off. Turning it on ends BetterRecall's no-network guarantee.",
            ));
        }
        let q = text.trim();
        if q.is_empty() {
            return Err(AgentError::server("Question is empty."));
        }
        let q_lower = q.to_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let mut matched: Vec<ChatSource> = st
            .rows
            .iter()
            .filter(|r| {
                r.meta.kind == CaptureKind::Screen
                    && tokens.iter().any(|tok| {
                        tok.len() >= 3
                            && (r.meta.title.to_lowercase().contains(tok)
                                || r.text.to_lowercase().contains(tok))
                    })
            })
            .take(2)
            .map(|r| chat_source_of(&r.meta))
            .collect();
        if matched.is_empty() {
            matched = st
                .rows
                .iter()
                .filter(|r| r.meta.kind == CaptureKind::Screen)
                .take(2)
                .map(|r| chat_source_of(&r.meta))
                .collect();
        }
        let reply_text = if let Some(first) = matched.first() {
            format!(
                "(Mock answer) Based on \"{}\" ({}), here is what matched \"{q}\" [S1].",
                first.title,
                app_name(&first.app)
            )
        } else {
            format!("(Mock answer) I searched your history for \"{q}\" and found no matching captures.")
        };

        let id = if let Some(cid) = chat_id
            && st.chats.contains_key(cid)
        {
            cid.to_string()
        } else {
            st.token_seq += 1;
            let new_id = format!("mc_{:06}", st.token_seq);
            let title: String = q.chars().take(48).collect();
            st.chats.insert(
                new_id.clone(),
                ChatDetail {
                    chat: ChatSummary {
                        id: new_id.clone(),
                        title,
                        created: now,
                        updated: now,
                        messages: 0,
                    },
                    messages: Vec::new(),
                    approved: true,
                    shared: None,
                    bypass: false,
                },
            );
            new_id
        };

        let detail = st.chats.get_mut(&id).unwrap();
        let seq1 = detail.messages.len() + 1;
        detail.messages.push(ChatMessage {
            seq: seq1,
            ts: now,
            role: "user".to_string(),
            text: q.to_string(),
            sources: Vec::new(),
            work: Default::default(),
        });
        detail.messages.push(ChatMessage {
            seq: seq1 + 1,
            ts: now,
            role: "assistant".to_string(),
            text: reply_text,
            sources: matched,
            work: Default::default(),
        });
        detail.chat.messages = detail.messages.len();
        detail.chat.updated = now;
        Ok(detail.clone())
    }

    fn chat_rename(&self, id: &str, title: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(AgentError::server("Title cannot be empty."));
        }
        let detail = st
            .chats
            .get_mut(id)
            .ok_or_else(|| AgentError::server("Not found."))?;
        detail.chat.title = trimmed.to_string();
        detail.chat.updated = now;
        Ok(())
    }

    fn chat_bypass(&self, id: Option<&str>, on: bool) -> Result<String, AgentError> {
        let mut st = self.state.lock().unwrap();
        if on {
            need_presence(&st, br_contracts::bypass::BYPASS_KEY)?;
        }
        let id = id.unwrap_or("mock-new-chat").to_string();
        if let Some(d) = st.chats.get_mut(&id) {
            d.bypass = on;
        }
        Ok(id)
    }

    fn chat_delete(&self, id: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        st.chats.remove(id);
        Ok(())
    }

    fn chat_clear(&self) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let now = st.now();
        check_data_unlocked(&mut st, now)?;
        st.chats.clear();
        Ok(())
    }

    fn password_status(&self) -> PasswordStatus {
        let st = self.state.lock().unwrap();
        let now = st.now();
        let wait = st
            .password_blocked_until
            .map(|u| (u - now).num_seconds().max(0) as i32)
            .unwrap_or(0);
        PasswordStatus {
            set: st.password_set,
            hello_available: st.hello_available,
            retry_after_s: wait,
        }
    }

    fn password_set(&self, current: Option<&str>, next: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if next.len() < 6 || next.len() > 256 {
            return Err(AgentError::server(
                "The password must be 6 to 256 characters.",
            ));
        }
        if st.password_set && current.unwrap_or("") == WRONG_PASSPHRASE {
            return Err(AgentError::server("That password is not correct."));
        }
        st.password_set = true;
        st.password_failures = 0;
        st.password_blocked_until = None;
        Ok(())
    }

    fn password_setup(&self, next: &str) -> Result<bool, AgentError> {
        let mut st = self.state.lock().unwrap();
        if st.password_set {
            return Err(AgentError::server(
                "An unlock password is already set. Use Forgot password to reset it.",
            ));
        }
        if next.chars().count() < 6 || next.chars().count() > 256 {
            return Err(AgentError::server(
                "The password must be 6 to 256 characters.",
            ));
        }
        st.password_set = true;
        st.settings.security.unlock_method = "password".to_string();
        st.locked = false;
        Ok(true)
    }

    fn password_reset(&self, code: Option<&str>, next: &str) -> Result<bool, AgentError> {
        if next.chars().count() < 6 || next.chars().count() > 256 {
            return Err(AgentError::server(
                "The password must be 6 to 256 characters.",
            ));
        }
        if let Some(code) = code {
            let norm: String = code
                .chars()
                .filter(|c| !c.is_ascii_whitespace() && *c != '-')
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if norm != MOCK_RECOVERY_CODE.replace('-', "") {
                return Err(AgentError::server("Wrong recovery code."));
            }
        }
        let mut st = self.state.lock().unwrap();
        st.password_set = true;
        st.password_failures = 0;
        st.password_blocked_until = None;
        st.locked = false;
        Ok(true)
    }

    fn password_clear(&self, current: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if st.settings.security.unlock_method.eq_ignore_ascii_case("password") {
            return Err(AgentError::server(
                crate::mock::friendly_server_error(Some(crate::mock::AgentErrors::PASSWORD_IN_USE)),
            ));
        }
        if current.is_empty() || current == WRONG_PASSPHRASE {
            return Err(AgentError::server("That password is not correct."));
        }
        st.password_set = false;
        Ok(())
    }

    fn verify_passphrase(&self, pass: &str, _key_protection: &str) -> Result<(), AgentError> {
        if pass.is_empty() || pass == WRONG_PASSPHRASE {
            return Err(AgentError::server("That passphrase is not correct."));
        }
        Ok(())
    }

    fn recovery_status(&self) -> RecoveryStatus {
        RecoveryStatus {
            set: self.state.lock().unwrap().recovery_set,
            retry_after_s: 0,
        }
    }

    fn recovery_create(&self) -> Result<String, AgentError> {
        self.state.lock().unwrap().recovery_set = true;
        Ok(MOCK_RECOVERY_CODE.to_string())
    }

    fn recovery_remove(&self) -> Result<(), AgentError> {
        self.state.lock().unwrap().recovery_set = false;
        Ok(())
    }

    fn recovery_unlock(&self, code: &str) -> Result<(), AgentError> {
        let norm: String = code
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if norm != MOCK_RECOVERY_CODE.replace('-', "") {
            return Err(AgentError::server("Wrong recovery code."));
        }
        let mut st = self.state.lock().unwrap();
        st.key_state = None;
        if st.pause_reason.as_deref() == Some("keylost") {
            st.paused = false;
            st.pause_reason = None;
        }
        st.locked = false;
        Ok(())
    }

    fn passphrase_rescue(&self, pass: &str) -> Result<(), AgentError> {
        if pass.chars().count() < 8 {
            return Err(AgentError::server("A new passphrase must be 8 to 1024 characters."));
        }
        let mut st = self.state.lock().unwrap();
        st.key_state = None;
        st.settings.security.key_protection = "passphrase".to_string();
        Ok(())
    }

    fn backup(&self, call: &crate::mock::BackupCall) -> Result<br_contracts::backup::BackupStatus, AgentError> {
        use crate::mock::BackupCall as C;
        use br_contracts::backup::{BackupMade, BackupPhase, BackupRunning};
        let mut st = self.state.lock().unwrap();
        let now = Utc::now().timestamp_millis();
        let guarded = match call {
            C::SetPassword(_) | C::Folder(_) | C::Now(_) | C::Restore { .. } | C::Undo(_) | C::Forget => true,
            C::Every(d) => *d > 0,
            _ => false,
        };
        if guarded {
            need_presence(&st, "backup")?;
        }
        match call {
            C::Status | C::Restart => {}
            C::SetPassword(p) => {
                st.backup_password = p.clone();
                st.backup.password_set_ms = Some(now);
            }
            C::CheckPassword(p) if *p != st.backup_password => return Err(AgentError::server("The password is wrong.")),
            C::CheckPassword(_) => {}
            C::RemovePassword => (st.backup.password_set_ms, st.backup.every_days) = (None, 0),
            C::Folder(f) => st.backup.folder = f.clone(),
            C::Every(d) => st.backup.every_days = *d,
            C::Now(_) => {
                st.backup.failed = None;
                st.backup.last = Some(BackupMade {
                    at_ms: now,
                    path: format!("{}\\BetterRecall.brarchive", st.backup.folder),
                    bytes: 5_400_000_000,
                    automatic: false,
                    months_left_out: 0,
                });
            }
            C::Cancel => st.backup.running = None,
            C::Restore { .. } => {
                st.backup.running = Some(BackupRunning { phase: BackupPhase::Restoring, done: 3, total: 10, automatic: false });
            }
            C::PasswordNoted => {
                if let Some(r) = &mut st.backup.restore {
                    r.no_password = false;
                }
            }
            C::RulesNoted => {
                if let Some(r) = &mut st.backup.restore {
                    r.rules_off = false;
                }
            }
            C::RecoveryNoted => {
                if let Some(r) = &mut st.backup.restore {
                    r.recovery = Default::default();
                }
            }
            C::Seen => {
                if let Some(r) = &mut st.backup.restore {
                    r.unread = false;
                }
            }
            C::Undo(p) if st.backup.restore.as_ref().is_some_and(|r| r.earlier_passphrase) && p != "password" => {
                return Err(AgentError::server("The passphrase of the earlier history is wrong."));
            }
            C::Undo(_) | C::Forget => st.backup.restore = None,
        }
        Ok(st.backup.clone())
    }

    fn backup_read(&self, _: &str, password: &str) -> Result<br_contracts::backup::BackupInfo, AgentError> {
        need_presence(&self.state.lock().unwrap(), "backup")?;
        if password != "password" {
            return Err(AgentError::server("The password is wrong."));
        }
        let now = Utc::now().timestamp_millis();
        Ok(br_contracts::backup::BackupInfo {
            created_ms: now - 5 * MOCK_DAY_MS,
            app_version: "0.8.0".to_string(),
            bytes: 5_400_000_000,
            captures: 48_210,
            oldest_ms: Some(now - 90 * MOCK_DAY_MS),
            newest_ms: Some(now - 5 * MOCK_DAY_MS),
            months_left_out: 0,
            retention_days: 30,
            passphrase_off: true,
            no_password: true,
            password_was_asked: true,
            recovery: br_contracts::backup::RecoveryCode::Gone,
            stricter_filter: true,
        })
    }

    fn os_integrity_state(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        Ok(mock_os_integrity(&self.state.lock().unwrap()))
    }

    fn os_integrity_run(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let mut st = self.state.lock().unwrap();
        st.osi_ran = true;
        Ok(mock_os_integrity(&st))
    }

    fn os_integrity_ignore(
        &self,
        check: &str,
        fingerprint: &str,
        ignore: bool,
    ) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let mut st = self.state.lock().unwrap();
        let key = (check.to_string(), fingerprint.to_string());
        if ignore {
            st.osi_ignored.insert(key);
        } else {
            st.osi_ignored.remove(&key);
        }
        Ok(mock_os_integrity(&st))
    }

    fn os_integrity_ignore_all(&self) -> Result<br_contracts::OsIntegrityState, AgentError> {
        let mut st = self.state.lock().unwrap();
        let all: Vec<(String, String)> = mock_os_integrity(&st)
            .rows
            .iter()
            .flat_map(|r| r.findings.iter().map(move |f| (r.check.clone(), f.fingerprint.clone())))
            .collect();
        st.osi_ignored.extend(all);
        Ok(mock_os_integrity(&st))
    }

    fn gate_list(&self) -> Result<GateListReply, AgentError> {
        let st = self.state.lock().unwrap();
        let enabled = st.gate_rules.iter().filter(|r| r.enabled).count() as u32;
        let running = st.gate_rules.iter().map(|r| r.running).sum();
        Ok(GateListReply {
            rules: st.gate_rules.clone(),
            status: Some(GateStatusInfo {
                rules: st.gate_rules.len() as u32,
                enabled,
                running,
                paused: st.locked && !st.settings.ipc.work_while_locked,
            }),
            rejected: st.gate_rejected.clone(),
            powerful: st.gate_powerful.clone(),
        })
    }

    fn gate_get(&self) -> Result<String, AgentError> {
        let mut st = self.state.lock().unwrap();
        check_data_unlocked(&mut st, Utc::now())?;
        Ok(st.gate_toml.clone())
    }

    fn gate_export(&self) -> Result<String, AgentError> {
        Ok(self.state.lock().unwrap().gate_toml.clone())
    }

    fn gate_set(&self, toml: &str, base: Option<&str>) -> Result<(), AgentError> {
        let encoded = serde_json::to_string(toml)
            .map_err(|_| AgentError::server("Invalid TOML string."))?;
        if encoded.len() > GATE_MAX_ENCODED_BYTES {
            return Err(AgentError::server(crate::i18n::tr(
                "This rules file is too large (limit 60 KB).",
            )));
        }
        let mut st = self.state.lock().unwrap();
        if base.is_some_and(|b| b != br_core::rules_hash(&st.gate_toml)) {
            return Err(AgentError::server(br_core::ERR_RULES_CHANGED));
        }
        st.gate_toml = toml.to_string();
        Ok(())
    }

    fn gate_run(&self, rule: &str, dry: bool) -> Result<u64, AgentError> {
        let mut st = self.state.lock().unwrap();
        let now_ts = (st.clock_base
            + Duration::milliseconds(st.started_at.elapsed().as_millis() as i64))
        .timestamp_millis();
        st.gate_run_seq += 1;
        let run_id = st.gate_run_seq;
        let result = if dry { "dry" } else { "ok" }.to_string();
        let Some(r) = st.gate_rules.iter_mut().find(|r| r.name == rule) else {
            return Err(AgentError::server(AgentErrors::NOT_FOUND));
        };
        r.last_run = Some(now_ts);
        r.last_result = Some(result.clone());
        st.gate_history.insert(
            0,
            GateRunRecord {
                run_id,
                rule: rule.to_string(),
                start: now_ts,
                end: now_ts + 1,
                result,
                dry,
                trigger: "manual".to_string(),
                steps: vec![GateRunStep {
                    step: "notify".to_string(),
                    result: if dry { "dry-run skipped" } else { "sent" }.to_string(),
                }],
            },
        );
        Ok(run_id)
    }

    fn gate_enable(&self, rule: &str, on: bool) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let Some(r) = st.gate_rules.iter_mut().find(|r| r.name == rule) else {
            return Err(AgentError::server(AgentErrors::NOT_FOUND));
        };
        r.enabled = on;
        Ok(())
    }

    fn gate_while_locked(&self, rule: &str, on: bool) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let Some(r) = st.gate_rules.iter_mut().find(|r| r.name == rule) else {
            return Err(AgentError::server(AgentErrors::NOT_FOUND));
        };
        r.while_locked = on;
        r.while_locked_default = false;
        Ok(())
    }

    fn gate_history(&self, rule: &str) -> Result<Vec<GateRunRecord>, AgentError> {
        let st = self.state.lock().unwrap();
        let matching: Vec<GateRunRecord> = st
            .gate_history
            .iter()
            .filter(|h| h.rule == rule)
            .cloned()
            .collect();
        if !matching.is_empty() {
            return Ok(matching);
        }
        Ok(st
            .gate_history
            .iter()
            .cloned()
            .map(|mut h| {
                h.rule = rule.to_string();
                h
            })
            .collect())
    }

    fn gate_rejected(&self) -> Result<GateRejectedReply, AgentError> {
        let st = self.state.lock().unwrap();
        let first = st.gate_rejected.first().map(|f| GateRejectedFirst {
            name: f.name.clone(),
            toml: st.gate_rejected_toml.clone(),
        });
        Ok(GateRejectedReply {
            files: st.gate_rejected.clone(),
            first,
        })
    }

    fn gate_accept_rejected(&self, name: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        st.gate_rejected.retain(|f| f.name != name);
        st.gate_toml = st.gate_rejected_toml.clone();
        Ok(())
    }

    fn gate_discard_rejected(&self, name: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        st.gate_rejected.retain(|f| f.name != name);
        Ok(())
    }

    fn gate_edit_begin(&self) -> Result<GateEditBeginReply, AgentError> {
        let mut st = self.state.lock().unwrap();
        let nonce = "mock-edit-1".to_string();
        st.gate_edit_nonce = Some(nonce.clone());
        Ok(GateEditBeginReply {
            nonce,
            path: r"C:\Users\demo\AppData\Local\BetterRecall\gate\edit\rules-mock-edit-1.toml"
                .to_string(),
        })
    }

    fn gate_edit_apply(&self, nonce: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if st.gate_edit_nonce.as_deref() != Some(nonce) {
            return Err(AgentError::server(AgentErrors::INVALID_TOKEN));
        }
        st.gate_edit_nonce = None;
        Ok(())
    }

    fn gate_edit_cancel(&self, nonce: &str) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        if st.gate_edit_nonce.as_deref() == Some(nonce) {
            st.gate_edit_nonce = None;
        }
        Ok(())
    }

    fn gate_callers(&self) -> Result<GateCallersReply, AgentError> {
        let st = self.state.lock().unwrap();
        Ok(GateCallersReply {
            pending: st.gate_callers.pending.clone(),
            recent: st.gate_callers.recent.clone(),
            pinned: st.settings.gate.outside_clients.clone(),
            blocked: st.settings.gate.outside_blocked.clone(),
        })
    }

    fn gate_caller_answer(&self, id: &str, answer: GateCallerAnswer) -> Result<(), AgentError> {
        let mut st = self.state.lock().unwrap();
        let Some(idx) = st.gate_callers.pending.iter().position(|p| p.id == id) else {
            return Err(AgentError::server("That request is gone or cannot be pinned."));
        };
        if matches!(answer, GateCallerAnswer::Allow | GateCallerAnswer::Never)
            && !st.gate_callers.pending[idx].can_pin
        {
            return Err(AgentError::server("That request is gone or cannot be pinned."));
        }
        st.gate_callers.pending.remove(idx);
        let key = format!("sha256:mock{id}");
        match answer {
            GateCallerAnswer::Allow => {
                if !st.settings.gate.outside_clients.contains(&key) {
                    st.settings.gate.outside_clients.push(key);
                }
            }
            GateCallerAnswer::Never => {
                if !st.settings.gate.outside_blocked.contains(&key) {
                    st.settings.gate.outside_blocked.push(key);
                }
            }
            GateCallerAnswer::AllowOnce | GateCallerAnswer::Deny => {}
        }
        Ok(())
    }

    fn capture_recheck(&self) -> Result<br_contracts::CaptureRecheck, AgentError> {
        let st = self.state.lock().unwrap();
        let borderless = st.capture_border.clone().unwrap_or_else(|| "unknown".to_string());
        Ok(br_contracts::CaptureRecheck { borderless })
    }

    fn ocr_retry(&self) -> Result<br_contracts::OcrRetry, AgentError> {
        let mut st = self.state.lock().unwrap();
        let mut models_missing = Vec::new();
        if !st.models_downloaded.contains("ocr") {
            models_missing.push("ocr".to_string());
        }
        if st.ocr_state.as_deref() == Some("ner") {
            models_missing.push("ner".to_string());
        }
        let retried = models_missing.iter().all(|m| m != "ocr");
        if retried && st.ocr_state.as_deref() == Some("failing") {
            st.ocr_state = None;
        }
        Ok(br_contracts::OcrRetry { retried, models_missing })
    }

    fn reindex_start(&self) -> Result<ReindexStatus, AgentError> {
        let mut st = self.state.lock().unwrap();
        let (ocr, embed) = st
            .reindex
            .as_ref()
            .map(|r| (r.offer_ocr, r.offer_embed))
            .unwrap_or((0, 0));
        let total = ocr + embed;
        if total == 0 {
            let empty = ReindexStatus {
                offer_ocr: 0,
                offer_embed: 0,
                active: false,
                phase: None,
                total: 0,
                done: 0,
                eta_secs: None,
                state: None,
            };
            st.reindex = None;
            return Ok(empty);
        }
        let next = ReindexStatus {
            offer_ocr: 0,
            offer_embed: 0,
            active: true,
            phase: Some(if ocr > 0 { "ocr" } else { "embed" }.to_string()),
            total,
            done: 0,
            eta_secs: Some((total / 120).max(1)),
            state: Some(if st.paused { "paused" } else { "running" }.to_string()),
        };
        st.reindex_ocr_target = ocr;
        st.reindex_started_at = Some(Instant::now());
        st.reindex = Some(next.clone());
        Ok(next)
    }

    fn reindex_stop(&self) -> Result<ReindexStatus, AgentError> {
        let mut st = self.state.lock().unwrap();
        let paused = st.paused;
        let _ = advance_mock_reindex(&mut st, paused);
        let next = if let Some(cur) = st.reindex.as_ref() {
            let rem_ocr = (st.reindex_ocr_target - cur.done).max(0);
            let rem_embed = (cur.total - cur.done - rem_ocr).max(0);
            ReindexStatus {
                offer_ocr: rem_ocr,
                offer_embed: rem_embed,
                active: false,
                phase: None,
                total: 0,
                done: 0,
                eta_secs: None,
                state: None,
            }
        } else {
            ReindexStatus {
                offer_ocr: 0,
                offer_embed: 0,
                active: false,
                phase: None,
                total: 0,
                done: 0,
                eta_secs: None,
                state: None,
            }
        };
        st.reindex_started_at = None;
        st.reindex = (next.offer_ocr + next.offer_embed > 0).then(|| next.clone());
        Ok(next)
    }

    fn notice_dismiss(&self, code: &str) {
        let mut st = self.state.lock().unwrap();
        if code == "key-protection-dpapi" && st.key_state.as_deref() == Some("dpapi") {
            st.key_state = None;
        }
    }

    fn ai_status(&self) -> AiStatus {
        let st = self.state.lock().unwrap();
        build_ai_status(&st)
    }

    fn ai_set_key(&self, key: &str) -> Result<AiStatus, AgentError> {
        if key.is_empty() || key.len() > 4096 || key.chars().any(char::is_whitespace) {
            return Err(AgentError::server(
                "That API key is not valid: no spaces, at most 4096 characters.",
            ));
        }
        let mut st = self.state.lock().unwrap();
        st.ai_key_set = true;
        Ok(build_ai_status(&st))
    }

    fn integration_secrets(&self) -> Result<Vec<String>, AgentError> {
        Ok(self.state.lock().unwrap().integration_secrets.clone())
    }

    fn set_integration_secret(&self, name: &str, value: &str) -> Result<Vec<String>, AgentError> {
        let name_ok = (1..=32).contains(&name.len())
            && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-');
        let value_ok = (1..=4096).contains(&value.len()) && value.chars().all(|c| c > ' ' && (c as u32) < 127);
        if !name_ok || !value_ok {
            return Err(AgentError::server(
                "That secret is not valid: name a-z, 0-9, _ and -, value without spaces.",
            ));
        }
        let mut st = self.state.lock().unwrap();
        if !st.integration_secrets.iter().any(|n| n == name) {
            st.integration_secrets.push(name.to_string());
            st.integration_secrets.sort();
        }
        Ok(st.integration_secrets.clone())
    }

    fn clear_integration_secret(&self, name: &str) -> Result<Vec<String>, AgentError> {
        let mut st = self.state.lock().unwrap();
        st.integration_secrets.retain(|n| n != name);
        Ok(st.integration_secrets.clone())
    }

    fn local_api_state(&self) -> Result<LocalApiState, AgentError> {
        let st = self.state.lock().unwrap();
        let on = st.settings.gate.enabled && st.settings.integrations.local_api;
        let port = u16::try_from(st.settings.integrations.local_api_port).unwrap_or(0);
        Ok(LocalApiState {
            token_set: st.local_api_token_set,
            listening: on && port != 0,
            port: if on { port } else { 0 },
            token: None,
        })
    }

    fn local_api_new_token(&self) -> Result<LocalApiState, AgentError> {
        self.state.lock().unwrap().local_api_token_set = true;
        let mut out = self.local_api_state()?;
        out.token = Some(format!("brla_{}", "0".repeat(64)));
        Ok(out)
    }

    fn ai_clear_key(&self) -> Result<AiStatus, AgentError> {
        let mut st = self.state.lock().unwrap();
        st.ai_key_set = false;
        Ok(build_ai_status(&st))
    }

    fn ai_probe(&self, target: &str, _key: Option<&str>) -> Result<LocalAiProbe, AgentError> {
        let t = target.trim();
        let port = t
            .parse::<u16>()
            .ok()
            .or_else(|| {
                let host = t.split("://").nth(1).unwrap_or(t);
                let authority = host.split('/').next().unwrap_or(host);
                authority.rsplit(':').next()?.parse::<u16>().ok()
            })
            .unwrap_or(11434);
        if port == 8080 {
            return Err(AgentError::server("No server answered on that port. Start your local AI server, then try again."));
        }
        Ok(LocalAiProbe {
            endpoint: format!("http://127.0.0.1:{port}/v1"),
            api: "openai".to_string(),
            server: "Ollama".to_string(),
            version: "0.12.3".to_string(),
            models: vec![
                LocalAiModel { id: "llama3.2:3b".to_string(), vision: false, leaves_pc: false, runs_here: true },
                LocalAiModel { id: "gemma3:4b".to_string(), vision: true, leaves_pc: false, runs_here: true },
                LocalAiModel { id: "gpt-oss:120b-cloud".to_string(), vision: false, leaves_pc: true, runs_here: false },
            ],
        })
    }

    fn ai_detect(&self) -> Result<Vec<LocalAiFound>, AgentError> {
        Ok(vec![
            LocalAiFound { port: 11434, preset: "Ollama".to_string(), found: true, probe: self.ai_probe("11434", None).ok(), error: None },
            LocalAiFound { port: 1234, preset: "LM Studio".to_string(), found: false, probe: None, error: Some("No server answered on that port.".to_string()) },
            LocalAiFound { port: 8080, preset: "llama.cpp".to_string(), found: false, probe: None, error: Some("No server answered on that port.".to_string()) },
        ])
    }

    fn ai_ruleassist_preview(&self, req: &serde_json::Value) -> Result<RuleAssistPreview, AgentError> {
        let ai = self.settings().ai;
        let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let rule = req.get("rule").and_then(|v| v.as_str()).unwrap_or("");
        let request = req.get("request").and_then(|v| v.as_str()).unwrap_or("").trim();
        if request.is_empty() {
            return Err(AgentError::server("Describe what you want the AI to create or change."));
        }
        let placeholders = br_contracts::AiDefaults::rule_placeholders(&ai);
        let red = br_core::ai::rule_assist::redact_for_send(
            name,
            rule,
            request,
            placeholders,
            &br_core::ai::BasicTextRedactor,
        );
        Ok(RuleAssistPreview {
            provider: ai.provider,
            system: br_core::ai::rule_assist::SYSTEM_PROMPT_SUMMARY.to_string(),
            docs_version: br_core::ai::rule_assist::docs_version(),
            rule: red.text.clone(),
            redacted: red.count,
            user_folder_hidden: red.hides_user_folder(),
            message: br_core::ai::rule_assist::user_message(&red),
        })
    }

    fn ai_ruleassist_send(&self, req: &serde_json::Value, _ct: &br_core::CancelToken) -> Result<RuleAssistAnswer, AgentError> {
        let name = req
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("ai-rule");
        let rule = req.get("rule").and_then(|v| v.as_str()).unwrap_or("");
        let request = req.get("request").and_then(|v| v.as_str()).unwrap_or("").trim();
        if request.contains('?') {
            return Ok(RuleAssistAnswer {
                text: "QUESTION: Which trigger should start this rule?".to_string(),
                dropped: Vec::new(),
                invented: Vec::new(),
                question: true,
            });
        }
        let text = if rule.trim().is_empty() {
            format!(
                "[[rule]]\nname = \"{name}\"\nenabled = true\n[rule.trigger]\nmanual = true\n[[rule.step]]\nnotify = {{ title = \"Recall Gate\", text = \"Created by AI Rule Assist\" }}\n"
            )
        } else {
            format!(
                "{}\n[[rule.step]]\nnotify = {{ title = \"Recall Gate\", text = \"Updated by AI Rule Assist\" }}\n",
                rule.trim_end()
            )
        };
        Ok(RuleAssistAnswer {
            text,
            dropped: Vec::new(),
            invented: Vec::new(),
            question: false,
        })
    }

    fn ai_ruleassist_result(&self, _name: &str, _accepted: bool) -> Result<(), AgentError> {
        Ok(())
    }

    fn models_list(&self) -> ModelsList {
        let st = self.state.lock().unwrap();
        build_models_list(&st)
    }

    fn models_download(&self, target: &str) -> Result<ModelsList, AgentError> {
        let mut st = self.state.lock().unwrap();
        match target {
            "minimal" => {
                st.models_downloaded.insert("embedder".to_string());
                st.models_downloaded.insert("ocr".to_string());
            }
            "full" => {
                st.models_downloaded.insert("embedder".to_string());
                st.models_downloaded.insert("ocr".to_string());
                st.models_downloaded.insert("whisper-large-v3-turbo".to_string());
                st.models_downloaded.insert("silero-vad".to_string());
            }
            "lite" => {
                st.models_downloaded.insert("ocr".to_string());
                st.models_downloaded.remove("whisper-large-v3-turbo");
                st.models_downloaded.remove("silero-vad");
                st.models_downloaded.remove("embedder");
            }
            "needed" => {
                let lite = st.settings.inference.edition.trim() == "lite";
                let whisper = st.settings.audio.whisper_model.trim().to_ascii_lowercase();
                let audio_on = st.settings.audio.system || st.settings.audio.mic;
                if !lite && audio_on && br_contracts::whisper_models::MODELS.contains(&whisper.as_str()) {
                    for id in [
                        br_contracts::whisper_models::VAD_COMPONENT,
                        br_contracts::whisper_models::component_id(&whisper),
                    ] {
                        st.models_downloaded.insert(id.to_string());
                    }
                }
                if !lite && st.settings.inference.embedding_model.trim() == "siglip2" {
                    st.models_downloaded.insert("siglip2-base".to_string());
                }
                let p = st.settings.privacy.nsfw_precision.trim().to_string();
                if st.settings.privacy.nsfw_filter && matches!(p.as_str(), "fp32" | "fp16" | "int8") {
                    st.models_downloaded.insert(br_contracts::nsfw::FILTER_COMPONENT.to_string());
                }
            }

            id => {
                st.models_downloaded.insert(id.to_string());
            }
        }
        Ok(build_models_list(&st))
    }

    fn models_remove(&self, id: &str) -> Result<ModelsList, AgentError> {
        let mut st = self.state.lock().unwrap();
        st.models_downloaded.remove(id);
        Ok(build_models_list(&st))
    }

    fn update_status(&self) -> UpdateStatus {
        let st = self.state.lock().unwrap();
        build_update_status(&st)
    }

    fn update_check(&self) -> Result<UpdateStatus, AgentError> {
        let mut st = self.state.lock().unwrap();
        st.update_last_check = Some(st.now());
        Ok(build_update_status(&st))
    }
}

fn build_ai_status(st: &MockState) -> AiStatus {
    let today = st.now().format("%Y-%m-%d").to_string();
    AiStatus {
        enabled: st.settings.ai.enabled,
        key_set: st.ai_key_set,
        provider: st.settings.ai.provider.clone(),
        model: br_contracts::AiDefaults::effective_model(&st.settings.ai),
        endpoint: br_contracts::AiDefaults::effective_endpoint(&st.settings.ai),
        usage: Some(AiUsage {
            day: today,
            requests: 12,
            tokens: 48_211,
            request_limit: st.settings.ai.daily_requests,
            token_limit: st.settings.ai.daily_tokens,
        }),
        local: br_contracts::AiDefaults::effective_endpoint(&st.settings.ai)
            .starts_with("http://localhost")
            || br_contracts::AiDefaults::effective_endpoint(&st.settings.ai)
                .starts_with("http://127.0.0.1"),
    }
}

fn build_models_list(st: &MockState) -> ModelsList {
    let state_of = |id: &str| {
        if st.models_downloaded.contains(id) {
            "complete".to_string()
        } else {
            "missing".to_string()
        }
    };
    ModelsList {
        models_dir: r"C:\Users\you\AppData\Local\BetterRecall\models".to_string(),
        repo: "Celarvel/BetterRecall-models".to_string(),
        revision: "main".to_string(),
        components: vec![
            ModelComponent {
                id: "embedder".to_string(),
                title: "BetterRecall Embedding 1.0".to_string(),
                description: "Multimodal embeddings for hybrid screen and text search.".to_string(),
                sets: vec!["minimal".to_string(), "full".to_string()],
                bytes: 420_000_000,
                state: state_of("embedder"),
                update_pending: false,
            },
            ModelComponent {
                id: "ocr".to_string(),
                title: "BetterRecall OCR".to_string(),
                description: "On-device text reading and sensitive-field redaction.".to_string(),
                sets: vec!["minimal".to_string(), "full".to_string()],
                bytes: 95_000_000,
                state: state_of("ocr"),
                update_pending: false,
            },
            ModelComponent {
                id: "ner".to_string(),
                title: "BetterRecall NER 1.0".to_string(),
                description: "Redaction of names, addresses and other personal data".to_string(),
                sets: vec!["minimal".to_string(), "full".to_string()],
                bytes: 132_300_000,
                state: state_of("ner"),
                update_pending: false,
            },
            ModelComponent {
                id: "whisper-large-v3-turbo".to_string(),
                title: "Speech transcription (Whisper)".to_string(),
                description: "Optional local transcription of system audio and microphone."
                    .to_string(),
                sets: vec!["full".to_string()],
                bytes: 480_000_000,
                state: state_of("whisper-large-v3-turbo"),
                update_pending: false,
            },
        ],
        full_bytes: 1_127_300_000,
        minimal_bytes: 647_300_000,
        lite_bytes: 450_000_000,
        variant_bytes: 0,
        free_bytes: 128_000_000_000,
        downloading: false,
        needed: Vec::new(),
        waits_for_unmetered: Vec::new(),
        agent_download: None,
    }
}

fn build_update_status(st: &MockState) -> UpdateStatus {
    UpdateStatus {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        latest_version: Some(st.offered.clone().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())),
        available: st.offered.is_some(),
        can_install: true,
        reason: None,
        notes_url: None,
        published_at: None,
        installer_bytes: None,
        state: "idle".to_string(),
        downloaded_version: None,
        last_check: st.update_last_check,
        auto: st.settings.update.auto,
        error: None,
        trust_version: Some(3),
        trust_expires: Some("2027-11-30T00:00:00Z".to_string()),
        trust_expiring_soon: false,
        installed_signed_by: Some("Jane Doe (@jdoe)".to_string()),
        latest_signed_by: Some("Jane Doe (@jdoe)".to_string()),
        waits_for_unmetered: false,
        metered_download: false,
        model_bytes: None,
        last_result: None,
    }
}

const ARC: &str = "Intel(R) Arc(TM) Graphics";
const RX: &str = "AMD Radeon RX 6600";
const RTX: &str = "NVIDIA GeForce RTX 3050";

fn mock_hardware() -> HardwareInfo {
    HardwareInfo {
        cpu: "Intel(R) Core(TM) Ultra 7 265K".to_string(),
        cores: 20,
        threads: 20,
        ram_mb: 32_768,
        has_battery: false,
        gpus: vec![
            GpuInfo {
                name: ARC.to_string(),
                vendor: "Intel".to_string(),
                integrated: true,
                vram_mb: 128,
                luid: "0x0000D3A1".to_string(),
                driver: "32.0.101.8132".to_string(),
                codecs: vec!["av1".to_string(), "hevc".to_string(), "h264".to_string()],
            },
            GpuInfo {
                name: RX.to_string(),
                vendor: "AMD".to_string(),
                integrated: false,
                vram_mb: 8_176,
                luid: "0x00011F42".to_string(),
                driver: "32.0.21025.1024".to_string(),
                codecs: vec!["hevc".to_string(), "h264".to_string()],
            },
            GpuInfo {
                name: RTX.to_string(),
                vendor: "NVIDIA".to_string(),
                integrated: false,
                vram_mb: 8_192,
                luid: "0x00012A07".to_string(),
                driver: "581.57".to_string(),
                codecs: vec!["hevc".to_string(), "h264".to_string()],
            },
        ],
        npu: Some(NpuInfo {
            name: "Intel(R) AI Boost".to_string(),
            driver: "32.0.100.4297".to_string(),
        }),
        monitors: vec![
            MonitorInfo {
                index: 0,
                width: 2560,
                height: 1440,
                refresh_hz: 165,
                adapter: RX.to_string(),
            },
            MonitorInfo {
                index: 1,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                adapter: RX.to_string(),
            },
            MonitorInfo {
                index: 2,
                width: 1920,
                height: 1080,
                refresh_hz: 75,
                adapter: RTX.to_string(),
            },
        ],
        os: "Windows 11 Pro 10.0.29704".to_string(),
    }
}

fn mock_bench_inference() -> BenchResult {
    BenchResult {
        chosen: "NPU".to_string(),
        devices: vec![
            BenchDevice {
                device: "NPU".to_string(),
                ep: "OpenVINO".to_string(),
                ok: true,
                image_ms: 388.4,
                text_ms: 14.1,
                cosine: 0.9996,
                error: None,
                model: Some("embeddinggemma-2".to_string()),
                compile_ms: Some(41_200.0),
                adapter: None,
                mem_mb: None,
            },
            BenchDevice {
                device: "GPU".to_string(),
                ep: "OpenVINO".to_string(),
                ok: true,
                image_ms: 94.7,
                text_ms: 6.2,
                cosine: 0.9999,
                error: None,
                model: Some("embeddinggemma-2".to_string()),
                compile_ms: Some(18_900.0),
                adapter: None,
                mem_mb: None,
            },
            BenchDevice {
                device: "CPU".to_string(),
                ep: "OpenVINO".to_string(),
                ok: true,
                image_ms: 1_212.0,
                text_ms: 37.5,
                cosine: 1.0,
                error: None,
                model: Some("embeddinggemma-2".to_string()),
                compile_ms: None,
                adapter: None,
                mem_mb: None,
            },
        ],
        tokens: vec![
            TokenBench { device: "NPU".to_string(), image_tokens: 70, image_ms: 206.3 },
            TokenBench { device: "NPU".to_string(), image_tokens: 140, image_ms: 388.4 },
            TokenBench { device: "NPU".to_string(), image_tokens: 280, image_ms: 771.9 },
            TokenBench { device: "GPU".to_string(), image_tokens: 70, image_ms: 51.8 },
            TokenBench { device: "GPU".to_string(), image_tokens: 140, image_ms: 94.7 },
            TokenBench { device: "GPU".to_string(), image_tokens: 280, image_ms: 181.0 },
            TokenBench { device: "CPU".to_string(), image_tokens: 70, image_ms: 640.2 },
            TokenBench { device: "CPU".to_string(), image_tokens: 140, image_ms: 1_212.0 },
            TokenBench { device: "CPU".to_string(), image_tokens: 280, image_ms: 2_377.5 },
        ],
        nsfw: ["fp32", "fp16", "int8"]
            .iter()
            .zip([21.4, 14.8, 9.6])
            .map(|(p, ms)| br_contracts::NsfwBenchRow {
                device: "cpu".to_string(),
                ep: "OpenVINO".to_string(),
                precision: p.to_string(),
                ok: true,
                ms,
                diff: None,
                error: None,
                chosen: *p == "fp16",
                mem_mb: None,
            })
            .collect(),
        ocr: vec![
            br_contracts::OcrBenchRow {
                engine: "br".to_string(),
                model: Some("lite".to_string()),
                precision: Some("int8".to_string()),
                device: "cpu".to_string(),
                ms: 6_020.0,
                picked: true,
                mem_mb: Some(310.0),
                ok: true,
                error: None,
                languages_covered: true,
                ..Default::default()
            },
            br_contracts::OcrBenchRow {
                engine: "br".to_string(),
                model: Some("lite".to_string()),
                precision: Some("fp32".to_string()),
                device: "igpu".to_string(),
                ms: 13_100.0,
                mem_mb: Some(1_450.0),
                ok: true,
                error: None,
                languages_covered: true,
                ..Default::default()
            },
            br_contracts::OcrBenchRow {
                engine: "windows".to_string(),
                model: Some("en-US".to_string()),
                device: "CPU".to_string(),
                ms: 186.0,
                mem_mb: Some(42.0),
                ok: true,
                error: None,
                languages_covered: true,
                ..Default::default()
            },
        ],
        whisper: vec![
            br_contracts::WhisperBenchRow {
                model: "large-v3-turbo".to_string(),
                device: "CPU".to_string(),
                rtf: 7.4,
                ms: 74_000.0,
                mem_mb: Some(1_900.0),
                ok: true,
                checked: true,
                ..Default::default()
            },
            br_contracts::WhisperBenchRow {
                model: "small".to_string(),
                device: "CPU".to_string(),
                rtf: 1.3,
                ms: 13_000.0,
                mem_mb: Some(620.0),
                ok: true,
                checked: true,
                picked: true,
                ..Default::default()
            },
        ],
        ner: vec![
            br_contracts::NerBenchRow {
                precision: "int8".to_string(),
                device: "cpu".to_string(),
                ms: 38.0,
                mem_mb: Some(140.0),
                ok: true,
                meets_target: true,
                ..Default::default()
            },
            br_contracts::NerBenchRow {
                precision: "full".to_string(),
                device: "cpu".to_string(),
                ms: 96.0,
                mem_mb: Some(410.0),
                ok: true,
                meets_target: true,
                picked: true,
                ..Default::default()
            },
        ],
    }
}

fn cost_per_mp(adapter: &str, codec: &str) -> Option<f64> {
    match (adapter, codec) {
        (ARC, "av1") => Some(0.75),
        (ARC, "hevc") => Some(0.65),
        (ARC, "h264") => Some(0.55),
        (RX, "hevc") => Some(0.90),
        (RX, "h264") => Some(0.70),
        (RTX, "hevc") => Some(0.80),
        (RTX, "h264") => Some(0.60),
        _ => None,
    }
}

fn mock_encoders() -> Vec<EncoderBench> {
    let sizes = [
        ("composited", 6400, 1440, 9.22),
        ("composited", 4800, 1080, 5.18),
        ("perMonitor", 2560, 1440, 8.83),
        ("perMonitor", 1920, 1080, 4.97),
    ];
    let mut list = Vec::new();
    for adapter in [ARC, RX, RTX] {
        for codec in ["av1", "hevc", "h264"] {
            for (layout, w, h, mp) in sizes {
                for fps in [30, 60, 165] {
                    let api = if adapter == ARC && codec == "av1" {
                        "vpl"
                    } else {
                        "mf"
                    };
                    let Some(cost) = cost_per_mp(adapter, codec) else {
                        list.push(EncoderBench {
                            adapter: adapter.to_string(),
                            codec: codec.to_string(),
                            api: api.to_string(),
                            layout: layout.to_string(),
                            width: w,
                            height: h,
                            fps,
                            ok: false,
                            encode_ms_p95: 0.0,
                            cpu_percent: 0.0,
                            working_set_mb: 0,
                            error: Some("No hardware AV1 encoder on this adapter.".to_string()),
                        });
                        continue;
                    };
                    let p95 = (mp
                        * cost
                        * if layout == "perMonitor" { 1.15 } else { 1.0 }
                        * (1.0 + f64::from(fps) / 1000.0)
                        * 10.0)
                        .round()
                        / 10.0;
                    let cpu = ((if layout == "composited" {
                        0.3 + f64::from(fps) * 0.006
                    } else {
                        0.5 + f64::from(fps) * 0.012
                    }) * 100.0)
                        .round()
                        / 100.0;
                    let mb = (if layout == "composited" {
                        70.0 + f64::from(fps) * 0.5
                    } else {
                        110.0 + f64::from(fps) * 0.9
                    }) as i64;
                    let error = if adapter == RTX && layout == "perMonitor" && fps == 165 && w == 2560
                    {
                        Some("Encoder session limit reached (MF_E_HW_MFT_FAILED_START_STREAMING).".to_string())
                    } else if adapter == RX
                        && codec == "hevc"
                        && layout == "composited"
                        && w == 6400
                        && fps == 165
                    {
                        Some("Encoder fell behind and was stopped.".to_string())
                    } else {
                        None
                    };
                    list.push(EncoderBench {
                        adapter: adapter.to_string(),
                        codec: codec.to_string(),
                        api: api.to_string(),
                        layout: layout.to_string(),
                        width: w,
                        height: h,
                        fps,
                        ok: error.is_none(),
                        encode_ms_p95: if error.is_none() { p95 } else { 0.0 },
                        cpu_percent: if error.is_none() { cpu } else { 0.0 },
                        working_set_mb: if error.is_none() { mb } else { 0 },
                        error,
                    });
                }
            }
        }
    }
    list
}

fn format_one_decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    if let Some(stripped) = s.strip_suffix(".0") {
        stripped.to_string()
    } else {
        s
    }
}

fn build_mock_bench(settings: &Settings, ts: DateTime<Utc>, rows: i64) -> BenchReport {
    let inference = mock_bench_inference();
    let encoders = mock_encoders();
    let mut recs = Vec::new();

    let av1 = encoders
        .iter()
        .find(|e| e.adapter == ARC && e.codec == "av1" && e.layout == "composited" && e.width == 6400 && e.fps == 60)
        .unwrap();

    let interval = f64::from(settings.capture.interval_ms.max(200));
    let kps = 3.0 * 0.3 / (interval / 1000.0);
    if settings.inference.image_tokens != 0 {
        for tok in [280i32, 140, 70] {
            if let Some(tb) = inference
                .tokens
                .iter()
                .find(|x| x.device == "NPU" && x.image_tokens == tok)
                && (tb.image_ms / 1000.0) * kps <= 0.5
            {
                if settings.inference.image_tokens != tok {
                    let kps_r = (kps * 1000.0).round() / 1000.0;
                    let load_r = ((tb.image_ms / 1000.0) * kps * 100.0 * 10.0).round() / 10.0;
                    recs.push(Recommendation {
                        key: "inference.imageTokens".to_string(),
                        value: tok.to_string(),
                        current: settings.inference.image_tokens.to_string(),
                        reason: "R_tokens_budget".to_string(),
                        args: vec![
                            tok.to_string(),
                            format_one_decimal(tb.image_ms),
                            format_one_decimal(kps_r),
                            format_one_decimal(load_r),
                        ],
                        needs_confirm: false,
                    });
                }
                break;
            }
        }
    }

    let frame_ms = format_one_decimal((1000.0_f64 / 60.0 * 10.0).round() / 10.0);
    if settings.replay.encoder != "av1" {
        recs.push(Recommendation {
            key: "replay.encoder".to_string(),
            value: "\"av1\"".to_string(),
            current: format!("\"{}\"", settings.replay.encoder),
            reason: "R_encoder_realtime".to_string(),
            args: vec![
                "AV1".to_string(),
                ARC.to_string(),
                format_one_decimal(av1.encode_ms_p95),
                frame_ms.clone(),
            ],
            needs_confirm: false,
        });
    }
    if settings.replay.encoder_adapter != ARC {
        recs.push(Recommendation {
            key: "replay.encoderAdapter".to_string(),
            value: format!("\"{ARC}\""),
            current: format!("\"{}\"", settings.replay.encoder_adapter),
            reason: "R_encoder_realtime".to_string(),
            args: vec![
                "AV1".to_string(),
                ARC.to_string(),
                format_one_decimal(av1.encode_ms_p95),
                frame_ms.clone(),
            ],
            needs_confirm: false,
        });
    }
    if settings.replay.fps != 60 {
        recs.push(Recommendation {
            key: "replay.fps".to_string(),
            value: "60".to_string(),
            current: settings.replay.fps.to_string(),
            reason: "R_fps_headroom".to_string(),
            args: vec![
                "60".to_string(),
                format_one_decimal(av1.encode_ms_p95),
                frame_ms,
                format_one_decimal(av1.cpu_percent),
            ],
            needs_confirm: false,
        });
    }
    if settings.replay.bitrate_kbps != 19_500 {
        recs.push(Recommendation {
            key: "replay.bitrateKbps".to_string(),
            value: "19500".to_string(),
            current: settings.replay.bitrate_kbps.to_string(),
            reason: "R_bitrate_quality".to_string(),
            args: vec![
                "19500".to_string(),
                "6400".to_string(),
                "1440".to_string(),
                "60".to_string(),
                "0.035".to_string(),
            ],
            needs_confirm: false,
        });
    }

    BenchReport {
        ts,
        took_ms: 214_000,
        hardware: mock_hardware(),
        inference: Some(inference),
        encoders,
        replay_skipped: false,
        capture: Some(CaptureBench {
            tick_ms: 0.8,
            keyframe_encode_ms: 6.4,
            cross_adapter_ms: 3.1,
            keyframe_encoder: Some("oneVPL AV1 VDENC on Intel(R) Graphics".to_string()),
        }),
        search: Some(SearchBench {
            rows,
            vector_ms: 38.5,
            hybrid_ms: 61.2,
        }),
        recommendations: recs,
        undo: None,
    }
}

const MOCK_OSI_CHECKS: [(&str, &str, &str); 22] = [
    ("accessibility-binary", "Accessibility binary integrity", "critical"),
    ("ifeo-debugger", "Image File Execution Options debugger", "critical"),
    ("winlogon", "Winlogon shell and logon hooks", "critical"),
    ("appinit-dlls", "AppInit_DLLs and AppCertDlls", "critical"),
    ("lsa-packages", "LSA authentication and security packages", "critical"),
    ("system-shell-service", "LocalSystem services running shells", "critical"),
    ("system-shell-task", "SYSTEM scheduled tasks running shells", "warning"),
    ("wmi-persistence", "WMI event consumers", "critical"),
    ("netsh-helper", "Netsh helper DLLs", "warning"),
    ("port-monitor", "Print port monitors", "warning"),
    ("builtin-admin", "Built-in Administrator and Guest", "warning"),
    ("admin-no-password", "Administrators without a password", "warning"),
    ("uac-off", "User Account Control", "warning"),
    ("wdigest", "WDigest credential caching", "warning"),
    ("lsa-protection", "LSA protection", "info"),
    ("defender-off", "Microsoft Defender protection", "warning"),
    ("firewall-off", "Windows Firewall profiles", "warning"),
    ("rdp-no-nla", "Remote Desktop without NLA", "warning"),
    ("smb1", "SMBv1 protocol", "warning"),
    ("secure-boot-off", "Secure Boot", "info"),
    ("os-out-of-support", "Windows support and updates", "warning"),
    ("hosts-redirect", "Hosts file redirects", "warning"),
];

type MockOsiSample = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

fn mock_border_warning(st: &MockState) -> Option<String> {
    let code = match st.capture_border.as_deref()? {
        "off-device" => "capture-border-off:device",
        "off-user" => "capture-border-off:apps",
        "off-desktop" => "capture-border-off:desktop",
        "off-policy" => "capture-border-policy",
        _ => return None,
    };
    Some(code.to_string())
}

fn mock_ocr_warnings(st: &MockState) -> Vec<String> {
    let codes: &[&str] = match st.ocr_state.as_deref() {
        Some("failing") => &["ocr-failing-dropping", "replay-text-unchecked"],
        Some("behind") => &["replay-text-behind"],
        Some("starting") => &["replay-text-starting"],
        Some("ner") => &["ner-unavailable"],
        Some("missing") => &["ocr-missing"],
        Some("missing-saving") => &["ocr-missing-saving"],
        Some("windows") => &["ocr-windows-language"],
        _ => &[],
    };
    codes.iter().map(|c| c.to_string()).collect()
}

fn mock_replay_text(st: &MockState) -> Option<br_contracts::ReplayTextStatus> {
    use br_contracts::ReplayTextReason;
    let (reason, unchecked_secs) = match st.ocr_state.as_deref() {
        Some("failing") => (ReplayTextReason::Failing, 12),
        Some("behind") => (ReplayTextReason::Behind, 75),
        Some("starting") => (ReplayTextReason::Starting, 95),
        _ => return None,
    };
    Some(br_contracts::ReplayTextStatus { reason, unchecked_secs, screens: 1 })
}

const MOCK_DAY_MS: i64 = 24 * 60 * 60 * 1000;
fn mock_backup(state: &str) -> br_contracts::backup::BackupStatus {
    use br_contracts::backup::{
        BackupFailed, BackupMade, BackupPhase, BackupRunning, BackupStatus, RestorePhase, RestoreState,
    };
    let now = Utc::now().timestamp_millis();
    if state == "new" {
        return BackupStatus { can_check_identity: true, ..Default::default() };
    }
    let mut st = BackupStatus {
        can_check_identity: true,
        password_set_ms: Some(now - 12 * MOCK_DAY_MS),
        folder: r"\\nas\OneDrive\Backups".to_string(),
        folder_network: true,
        folder_synced: true,
        every_days: 3,
        last: Some(BackupMade {
            at_ms: now - MOCK_DAY_MS,
            path: r"\\nas\OneDrive\Backups\BetterRecall.brarchive".to_string(),
            bytes: 5_400_000_000,
            automatic: true,
            months_left_out: 1,
        }),
        ..Default::default()
    };
    let restored = |phase, why: Option<&str>| RestoreState {
        phase,
        backup_ms: now - 5 * MOCK_DAY_MS,
        captures: 48_210,
        restored_ms: Some(now),
        earlier_kept: phase == RestorePhase::Restored,
        not_taken: ["ai.enabled", "mcp.enabled", "replay.exportDir"].map(str::to_string).to_vec(),
        rules_off: true,
        passphrase_off: true,
        no_password: true,
        password_was_asked: true,
        closed: false,
        earlier_passphrase: true,
        recovery: br_contracts::backup::RecoveryCode::Gone,
        recovery_mark: String::new(),
        unread: false,
        why: why.map(str::to_string),
        before: String::new(),
    };
    let running = |phase| Some(BackupRunning { phase, done: 42, total: 100, automatic: true });
    match state {
        "running" => st.running = running(BackupPhase::Writing),
        "restoring" => st.running = running(BackupPhase::Restoring),
        "failed" => {
            st.failed = Some(BackupFailed { at_ms: now, text: "The backup folder was not found.".to_string(), automatic: true });
        }
        "restored" => {
            st.every_days = 0;
            st.restore = Some(restored(RestorePhase::Restored, None));
        }
        "not-restored" => {
            st.restore = Some(restored(
                RestorePhase::Failed,
                Some(br_core::backup::restore::CHANGED),
            ));
        }
        _ => {}
    }
    st
}

fn mock_os_integrity(st: &MockState) -> br_contracts::OsIntegrityState {
    use br_contracts::{OsIntegrityFinding, OsIntegrityRow, OsIntegrityState};
    let mut out = OsIntegrityState {
        enabled: st.settings.security.os_integrity,
        ..Default::default()
    };
    if !st.osi_ran {
        return out;
    }
    out.last_run = Some("2026-11-30T09:15:02Z".to_string());
    out.elapsed_ms = 1620;
    let samples: [MockOsiSample; 4] = [
        (
            "winlogon",
            "critical",
            "Winlogon Shell is not explorer.exe",
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell = explorer.exe, C:\Users\Public\svc.exe",
            r"Set HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell back to explorer.exe.",
        ),
        (
            "uac-off",
            "warning",
            "User Account Control (EnableLUA) is off",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\EnableLUA = 0",
            "Enable User Account Control in Control Panel (requires a restart).",
        ),
        (
            "defender-off",
            "warning",
            "Defender real-time protection is off",
            "Real-time protection: off; tamper protection: on",
            "Turn real-time protection on in Windows Security > Virus & threat protection.",
        ),
        (
            "secure-boot-off",
            "info",
            "Secure Boot is off",
            r"HKLM\SYSTEM\CurrentControlSet\Control\SecureBoot\State\UEFISecureBootEnabled = 0",
            "Turn on Secure Boot in the PC's UEFI firmware settings.",
        ),
    ];
    for (i, (id, title, sev)) in MOCK_OSI_CHECKS.iter().enumerate() {
        let mut row = OsIntegrityRow {
            check: id.to_string(),
            title: title.to_string(),
            severity: sev.to_string(),
            state: "clean".to_string(),
            ..Default::default()
        };
        if *id == "wmi-persistence" {
            row.state = "notChecked".to_string();
            row.reason = Some("access denied: root\\subscription".to_string());
        }
        if !st.osi_clean {
            for (sid, fsev, ftitle, detail, manual) in samples.iter() {
                let fp = format!("{:064x}", i + 1);
                if sid != id {
                    continue;
                }
                let ignored = st.osi_ignored.contains(&(id.to_string(), fp.clone()));
                if !ignored {
                    match *fsev {
                        "critical" => out.critical_open += 1,
                        "warning" => out.warning_open += 1,
                        _ => out.info_open += 1,
                    }
                }
                row.state = "findings".to_string();
                row.findings.push(OsIntegrityFinding {
                    severity: fsev.to_string(),
                    title: ftitle.to_string(),
                    detail: detail.to_string(),
                    fingerprint: fp,
                    manual: Some(manual.to_string()),
                    ignored,
                });
            }
        }
        out.rows.push(row);
    }
    out
}

fn refuse_weakened(st: &MockState, old: &Settings, new: &Settings) -> Result<(), AgentError> {
    let weakened = br_contracts::weakened_keys(old, new);
    if weakened.is_empty() || has_fresh_presence(st) {
        return Ok(());
    }
    Err(AgentError::server(format!("{} ({})", AgentErrors::PRESENCE_REQUIRED, weakened.join(", "))))
}

fn need_presence(st: &MockState, key: &str) -> Result<(), AgentError> {
    if has_fresh_presence(st) {
        return Ok(());
    }
    Err(AgentError::server(format!("{} ({key})", AgentErrors::PRESENCE_REQUIRED)))
}

fn has_fresh_presence(st: &MockState) -> bool {
    if br_contracts::developer::active_with(st.settings.developer.mode, st.dev_machine_flag) {
        return true;
    }
    let now = st.now();
    let latest = match (st.last_unlock, st.last_presence) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    latest.is_some_and(|t| now - t <= Duration::seconds(60))
}

fn sample_measurements(p: &br_contracts::settings::PerformanceSettings, cpu_only: bool) -> br_contracts::ModelMeasurements {
    use br_contracts::placement::DeviceId;
    use br_contracts::placement_plan::{PlacementPlan, PlanState, PlannedMove};
    use br_contracts::{HardwareRow, HardwareState};
    let igpu = DeviceId::card(true, r"PCI\VEN_8086&DEV_7D55");
    let card = DeviceId::card(false, r"PCI\VEN_10DE&DEV_28A1");
    let row = |device: DeviceId, name: &str, own: Option<f64>, models: &[&str]| HardwareRow {
        state: if p.devices_off.iter().any(|o| o == device.as_str()) { HardwareState::Off } else { HardwareState::Used },
        device,
        name: name.to_string(),
        own_percent: own,
        models: models.iter().map(ToString::to_string).collect(),
    };
    let mut hardware = vec![
        row(DeviceId::npu(), "NPU", Some(22.0), &["embedder", "embedderText"]),
        row(igpu.clone(), "Intel Arc Graphics", Some(31.0), &["ocr"]),
        row(card, "NVIDIA GeForce RTX 4050 Laptop GPU", None, &[]),
        row(DeviceId::cpu(), "", Some(6.0), &["nsfw", "ner"]),
    ];
    if cpu_only {
        hardware.drain(..3);
        hardware[0].models = ["embedder", "ocr", "nsfw", "ner"].map(String::from).to_vec();
    }
    hardware.sort_by_key(|r| p.device_order.iter().position(|o| o == r.device.as_str()).unwrap_or(usize::MAX));
    let moves = vec![PlannedMove {
        at: chrono::Utc::now().timestamp() - 40 * 60,
        model: "ocr".into(),
        from: DeviceId::cpu(),
        to: igpu,
        reason: "too slow: cpu needs 130 % of what it may use".into(),
        now_percent: 130,
        after_percent: 31,
    }];
    br_contracts::ModelMeasurements {
        on: true,
        window_seconds: 300.0,
        worker_memory: Some(br_contracts::usage::ProcMem { ws_mb: 2_450, private_mb: 2_600, ..Default::default() }),
        plan: Some(PlacementPlan {
            state: PlanState::Fits,
            moves: if cpu_only { Vec::new() } else { moves },
            memory_limit_mb: 4_096,
            ..Default::default()
        }),
        hardware,
        total_memory_mb: 32_768,
        worker_running: true,
        next_in_seconds: Some(170),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::effective_unlock_mode;

    #[test]
    fn purge_confirm_fresh_asks_again_when_more_rows_match_and_purges_with_a_fresh_token() {
        let _why = br_testwhy::why!("50d74c6: purge and delete confirmation must fetch a fresh token post-dialog and re-confirm if more rows match (agents.md 3.6)");
        use crate::mock::{FreshPurge, purge_confirm_fresh};
        let agent = MockAgent::new(MockOptions::default());
        let app = agent.state.lock().unwrap().rows[0].meta.app.clone();
        let scope = PurgeScope::App(app);
        let n = agent.purge_preview(scope.clone()).unwrap().rows.unwrap();
        assert!(n > 1);
        match purge_confirm_fresh(&agent, scope.clone(), n - 1) {
            FreshPurge::More(rows) => assert_eq!(rows, n),
            other => panic!("expected More, got {other:?}"),
        }
        assert_eq!(agent.purge_preview(scope.clone()).unwrap().rows, Some(n));
        match purge_confirm_fresh(&agent, scope.clone(), n) {
            FreshPurge::Done(Ok(purged)) => assert_eq!(purged, n),
            other => panic!("expected Done(Ok), got {other:?}"),
        }
        assert_eq!(agent.purge_preview(scope).unwrap().rows, Some(0));
    }

    #[test]
    fn password_mode_without_hello_requires_password_for_purge_all_s8_6() {
        let _why = br_testwhy::why!("S8-6 (048fccd): without Windows Hello, effective_unlock_mode stays Password and purge_all requires the unlock password (agents.md 3.6)");
        let agent = MockAgent::new(MockOptions {
            password_unlock: true,
            ..Default::default()
        });
        let pw = agent.password_status();
        assert!(!pw.hello_available);
        assert!(pw.set);
        assert_eq!(effective_unlock_mode(&agent), EffectiveUnlockMode::Password);

        agent
            .set_string_setting("security.unlockMethod", "hello".to_string())
            .unwrap();
        assert_eq!(effective_unlock_mode(&agent), EffectiveUnlockMode::Password);
        assert!(agent.purge_all(None, false).is_err());
        assert!(agent.purge_all(Some(WRONG_PASSPHRASE), false).is_err());
        let res = agent.purge_all(Some("valid-pass"), false).unwrap();
        assert!(res.purged > 0);
        assert_eq!(agent.status().store.rows, 0);
    }

    #[test]
    fn password_unlock_method_beats_passphrase_setting_when_unlocked_s19_t06() {
        let _why = br_testwhy::why!("S19-T-06: Delete everything asked for a Passphrase while unlocked with unlockMethod=password and keyProtection=passphrase; agent verifies the unlock password there, so effective_unlock_mode now checks unlockMethod first");
        let agent = MockAgent::new(MockOptions {
            password_unlock: true,
            ..Default::default()
        });
        agent.unlock(Some("valid-pass")).unwrap();
        agent
            .set_string_setting("security.keyProtection", "passphrase".to_string())
            .unwrap();
        assert!(!agent.status().locked);
        assert_eq!(effective_unlock_mode(&agent), EffectiveUnlockMode::Password);
    }

    #[test]
    fn mock_accepts_automatic_image_tokens_and_resolves_from_bench() {
        let _why = br_testwhy::why!("documented: inference.imageTokens defaults to 0 (Auto), resolves from bench device, and rejects out-of-set values like 35 (752cf13, agents.md 3.10)");
        let agent = MockAgent::new(MockOptions::default());
        assert_eq!(agent.settings().inference.image_tokens, 0);
        assert_eq!(agent.resolved_image_tokens(), 280);
        let bench = agent.bench_last().unwrap().unwrap();
        assert!(!bench.recommendations.iter().any(|r| r.key == "inference.imageTokens"));

        let mut s = agent.settings();
        s.inference.device = "cpu".to_string();
        s.inference.image_tokens = 0;
        let saved = agent.apply_settings(s).unwrap();
        assert_eq!(saved.inference.image_tokens, 0);
        assert_eq!(agent.resolved_image_tokens(), 70);

        let mut bad = agent.settings();
        bad.inference.image_tokens = 35;
        assert!(agent.apply_settings(bad).is_err());
    }
}
