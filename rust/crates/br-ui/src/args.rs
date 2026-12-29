// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use br_contracts::InstallLayout;
use chrono::{DateTime, Utc};

#[cfg(any(test, mock_agent))]
use crate::mock::MockOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    Timeline,
    Chat,
    Replays,
    Bench,
    Danger,
    Audit,
    Shortcuts,
    Consent,
    Settings,
    Player,
    Mcp,
    Gate,
    About,
    Help,
}

impl Page {
    pub fn from_nav_id(id: &str) -> Option<Self> {
        Some(match id {
            "home" => Self::Home,
            "timeline" => Self::Timeline,
            "chat" => Self::Chat,
            "replays" => Self::Replays,
            "bench" => Self::Bench,
            "danger" => Self::Danger,
            "audit" => Self::Audit,
            "shortcuts" => Self::Shortcuts,
            "consent" => Self::Consent,
            "settings" => Self::Settings,
            "player" => Self::Player,
            "mcp" => Self::Mcp,
            "gate" => Self::Gate,
            "about" => Self::About,
            "help" => Self::Help,
            _ => return None,
        })
    }

    pub fn parse_spec(spec: &str) -> (Self, Option<String>) {
        let spec = spec.trim().trim_matches('"');
        let mut parts = spec.splitn(2, ':');
        let key = parts.next().unwrap_or("").to_ascii_lowercase();
        let page = Self::from_nav_id(&key).unwrap_or(Self::Home);
        let sub = parts.next().filter(|s| !s.is_empty()).map(|s| {
            if page == Self::Replays {
                s.to_owned()
            } else {
                s.to_ascii_lowercase()
            }
        });
        if page == Self::Settings {
            use crate::views::settings_schema::{page_of_route, resolve_route};
            if sub.as_deref() == Some("update") {
                return (Self::About, None);
            }
            if let Some(own) = page_of_route(resolve_route(sub.as_deref())) {
                return own;
            }
        }
        (page, sub)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionArg {
    System,
    Full,
    Limited,
}

pub const BACKUP_STATES: [&str; 7] = ["new", "on", "running", "failed", "restoring", "restored", "not-restored"];

#[derive(Debug, Clone)]
pub struct LaunchArgs {
    pub mock: bool,
    pub mock_capturable: bool,
    pub mock_capture_flip: bool,
    pub mock_locked: bool,
    pub mock_password: bool,
    pub mock_passphrase: bool,
    pub mock_firstrun: bool,
    pub mock_storage: bool,
    pub mock_reindex: bool,
    pub mock_index_queue: bool,
    pub mock_bench_running: bool,
    pub mock_gate_rejected: bool,
    pub mock_gate_callers: bool,
    pub mock_access: bool,
    pub mock_bypass: bool,
    pub mock_program_ask: Option<String>,
    pub mock_approval_prompt: Option<String>,
    pub mock_key_state: Option<String>,
    pub mock_os_integrity: Option<String>,
    pub mock_backup: Option<String>,
    pub mock_ocr: Option<String>,
    pub mock_update: Option<String>,
    pub mock_capture_border: Option<String>,
    pub mock_onboarding: Option<String>,
    pub mock_edition: Option<String>,
    pub mock_build: Option<u32>,
    pub mock_query: Option<String>,
    pub mock_menu: bool,
    pub mock_calendar: bool,
    pub mock_dialog: bool,
    pub mock_gate_editor: bool,
    pub mock_whats_new: bool,
    pub mock_now: Option<DateTime<Utc>>,
    pub hidden: bool,
    pub show: bool,
    pub page: Page,
    pub page_explicit: bool,
    pub settings_group: Option<String>,
    pub replay_link: Option<String>,
    pub help_target: Option<String>,
    pub stats: bool,
    pub video: Option<PathBuf>,
    pub offset_ms: u64,
    pub motion: MotionArg,
    pub assets_dir: Option<PathBuf>,
    pub mock_no_shell: bool,
    pub mock_mcp_home: Option<PathBuf>,
    pub mock_days_used: u32,
    pub mock_tips: bool,
    pub mock_theme: Option<String>,
    pub mock_accent: Option<String>,
    pub mock_lang: Option<String>,
    pub help: bool,
}

impl Default for LaunchArgs {
    fn default() -> Self {
        Self {
            mock: false,
            mock_capturable: false,
            mock_capture_flip: false,
            mock_locked: false,
            mock_password: false,
            mock_passphrase: false,
            mock_firstrun: false,
            mock_storage: false,
            mock_reindex: false,
            mock_index_queue: false,
            mock_bench_running: false,
            mock_gate_rejected: false,
            mock_gate_callers: false,
            mock_access: false,
            mock_bypass: false,
            mock_program_ask: None,
            mock_approval_prompt: None,
            mock_key_state: None,
            mock_os_integrity: None,
            mock_backup: None,
            mock_ocr: None,
            mock_update: None,
            mock_capture_border: None,
            mock_onboarding: None,
            mock_edition: None,
            mock_build: None,
            mock_query: None,
            mock_menu: false,
            mock_calendar: false,
            mock_dialog: false,
            mock_gate_editor: false,
            mock_whats_new: false,
            mock_now: None,
            hidden: false,
            show: false,
            page: Page::Home,
            page_explicit: false,
            settings_group: None,
            replay_link: None,
            help_target: None,
            stats: false,
            video: None,
            offset_ms: 0,
            motion: MotionArg::System,
            assets_dir: None,
            mock_no_shell: false,
            mock_mcp_home: None,
            mock_days_used: 0,
            mock_tips: false,
            mock_theme: None,
            mock_accent: None,
            mock_lang: None,
            help: false,
        }
    }
}

#[cfg(any(test, mock_agent))]
impl LaunchArgs {
    pub fn mock_options(&self) -> MockOptions {
        MockOptions {
            start_locked: self.mock_locked || self.mock_password,
            passphrase: self.mock_passphrase,
            first_run: self.mock_firstrun,
            capturable: self.mock_capturable,
            seed: 42,
            password_unlock: self.mock_password,
            storage_paused: self.mock_storage,
            key_state: self.mock_key_state.clone(),
            os_integrity: self.mock_os_integrity.clone(),
            backup: self.mock_backup.clone(),
            onboarded: match self.mock_onboarding.as_deref() {
                Some("new") => Some("0.4.1".to_string()),
                Some(_) => Some(String::new()),
                None => None,
            },
            edition: self.mock_edition.clone(),
            ocr: self.mock_ocr.clone(),
            update: self.mock_update.clone(),
            capture_border: self.mock_capture_border.clone(),
            reindex: self.mock_reindex,
            index_queue: self.mock_index_queue,
            battery: false,
            processor_only: false,
            bench_running: self.mock_bench_running,
            gate_rejected: self.mock_gate_rejected,
            gate_callers: self.mock_gate_callers,
            access: self.mock_access || self.mock_bypass || self.mock_program_ask.is_some(),
            bypass: self.mock_bypass,
        }
    }
}

pub const USAGE: &str = "Usage: br-ui --mock [--page home|timeline|chat|replays|bench|danger|audit|shortcuts|consent|settings[:category|group|key]|player|mcp|about|help] \
    [--replays] [--settings] [--hidden] [--mock-capturable] [--mock-locked] [--mock-password] [--mock-passphrase] \
    [--mock-firstrun] [--mock-storage] [--mock-reindex] [--mock-index-queue] [--mock-bench-running] [--mock-gate-rejected] [--mock-gate-callers] [--mock-access] [--mock-bypass] [--mock-program-ask a1|a2|over] [--mock-approval-prompt hello|password] 
[--mock-key-state at-risk|dpapi|keylost|wrong-account|recovery-set] [--mock-os-integrity on|clean] [--mock-update VERSION] [--mock-ocr failing|no-models|ner|behind|starting] [--mock-capture-border allowed|off-device|off-user|off-desktop|off-policy]
 [--mock-onboarding 1-8|new] [--mock-page <route>] [--mock-edition lite|full] [--mock-build <n>] [--mock-query <text>] [--mock-menu] [--mock-gate-editor] [--mock-calendar] [--mock-dialog] [--mock-whats-new] [--mock-capture-flip] [--mock-now <iso-8601>] [--video <abs-path>] [--offset-ms <n>] \
    [--motion system|full|limited] [--assets <abs-path>] [--stats] [--mock-mcp-home <abs-path>] \
    [--mock-no-shell] [--mock-days-used <n>] [--mock-tips] [--mock-theme <ui.theme>] [--mock-accent <name>] [--mock-lang <code>]";

fn next_value(flag: &str, it: &mut impl Iterator<Item = String>) -> Result<String, String> {
    match it.next() {
        None => Err(format!("{flag} requires a value")),
        Some(val) if val.trim().trim_matches('"').starts_with("--") => {
            Err(format!("{flag} requires a value (got flag '{val}')"))
        }
        Some(val) => Ok(val.trim_matches('"').to_string()),
    }
}

fn next_abs_path(flag: &str, it: &mut impl Iterator<Item = String>) -> Result<PathBuf, String> {
    let val = next_value(flag, it)?;
    let path = PathBuf::from(&val);
    if !path.is_absolute() {
        return Err(format!("{flag} requires an absolute path (got '{val}')"));
    }
    Ok(path)
}

fn refuse_mock(raw: &[String], release_build: bool) -> Result<(), String> {
    let mock = raw
        .iter()
        .find(|a| a.trim().trim_matches('"').to_ascii_lowercase().starts_with("--mock"));
    match mock {
        Some(flag) if release_build => Err(format!("{flag} works only in development builds")),
        _ => Ok(()),
    }
}

static STATS: AtomicBool = AtomicBool::new(false);

pub fn stats_enabled() -> bool {
    STATS.load(Ordering::Relaxed)
}

impl LaunchArgs {
    pub fn may_hide(&self) -> bool {
        !self.show && self.settings_group.is_none() && self.replay_link.is_none() && self.help_target.is_none()
    }

    pub fn parse_from_env() -> Self {
        let raw: Vec<String> = std::env::args().skip(1).collect();
        let parsed = refuse_mock(&raw, br_core::install_integrity::is_release_build())
            .and_then(|()| Self::try_parse(raw));
        match parsed {
            Ok(args) if args.help => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            Ok(args) => {
                STATS.store(args.stats, Ordering::Relaxed);
                args
            }
            Err(err) => {
                eprintln!("error: {err}\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    pub fn try_parse<I: IntoIterator<Item = String>>(iter: I) -> Result<Self, String> {
        let mut args = Self::default();
        let mut it = iter.into_iter();
        while let Some(raw) = it.next() {
            let arg = raw.trim().trim_matches('"').to_ascii_lowercase();
            match arg.as_str() {
                "--mock" => args.mock = true,
                "--mock-capturable" => {
                    args.mock = true;
                    args.mock_capturable = true;
                }
                "--mock-capture-flip" => {
                    args.mock = true;
                    args.mock_capture_flip = true;
                }
                "--mock-locked" => {
                    args.mock = true;
                    args.mock_locked = true;
                }
                "--mock-password" => {
                    args.mock = true;
                    args.mock_locked = true;
                    args.mock_password = true;
                }
                "--mock-passphrase" => {
                    args.mock = true;
                    args.mock_passphrase = true;
                }
                "--mock-firstrun" => {
                    args.mock = true;
                    args.mock_firstrun = true;
                }
                "--mock-storage" => {
                    args.mock = true;
                    args.mock_storage = true;
                }
                "--mock-reindex" => {
                    args.mock = true;
                    args.mock_reindex = true;
                }
                "--mock-index-queue" => {
                    args.mock = true;
                    args.mock_index_queue = true;
                }
                "--mock-bench-running" => {
                    args.mock = true;
                    args.mock_bench_running = true;
                }
                "--mock-gate-rejected" => {
                    args.mock = true;
                    args.mock_gate_rejected = true;
                }
                "--mock-gate-callers" => {
                    args.mock = true;
                    args.mock_gate_callers = true;
                }
                "--mock-access" => {
                    args.mock = true;
                    args.mock_access = true;
                }
                "--mock-bypass" => {
                    args.mock = true;
                    args.mock_bypass = true;
                }
                "--mock-program-ask" => {
                    args.mock = true;
                    args.mock_program_ask = Some(next_value("--mock-program-ask", &mut it)?);
                }
                "--mock-approval-prompt" => {
                    args.mock = true;
                    let val = next_value("--mock-approval-prompt", &mut it)?;
                    if !matches!(val.as_str(), "hello" | "password") {
                        return Err(format!("--mock-approval-prompt expects hello or password (got '{val}')"));
                    }
                    args.mock_approval_prompt = Some(val);
                }
                "--mock-onboarding" => {
                    args.mock = true;
                    let val = next_value("--mock-onboarding", &mut it)?;
                    let pages = crate::views::onboarding::MOCK_PAGES.len();
                    let page_ok = val.parse::<usize>().is_ok_and(|n| (1..=pages).contains(&n));
                    if !page_ok && val != "new" {
                        return Err(format!("--mock-onboarding expects 1-{pages} or new (got '{val}')"));
                    }
                    args.mock_onboarding = Some(val);
                }
                "--mock-edition" => {
                    args.mock = true;
                    let val = next_value("--mock-edition", &mut it)?;
                    if !matches!(val.as_str(), "lite" | "full") {
                        return Err(format!("--mock-edition expects lite or full (got '{val}')"));
                    }
                    args.mock_edition = Some(val);
                }
                "--mock-build" => {
                    args.mock = true;
                    let val = next_value("--mock-build", &mut it)?;
                    let build = val
                        .parse::<u32>()
                        .ok()
                        .filter(|b| (10240..100_000).contains(b))
                        .ok_or_else(|| format!("--mock-build expects a Windows build number (got '{val}')"))?;
                    args.mock_build = Some(build);
                }
                "--mock-os-integrity" => {
                    args.mock = true;
                    let val = next_value("--mock-os-integrity", &mut it)?;
                    if !matches!(val.as_str(), "on" | "clean") {
                        return Err(format!(
                            "--mock-os-integrity expects on or clean (got '{val}')"
                        ));
                    }
                    args.mock_os_integrity = Some(val);
                }
                "--mock-backup" => {
                    args.mock = true;
                    let val = next_value("--mock-backup", &mut it)?;
                    if !BACKUP_STATES.contains(&val.as_str()) {
                        return Err(format!(
                            "--mock-backup expects one of {} (got '{val}')",
                            BACKUP_STATES.join(", ")
                        ));
                    }
                    args.mock_backup = Some(val);
                }
                "--mock-ocr" => {
                    args.mock = true;
                    let val = next_value("--mock-ocr", &mut it)?;
                    if !matches!(val.as_str(), "failing" | "no-models" | "ner" | "behind" | "starting") {
                        return Err(format!(
                            "--mock-ocr expects failing, no-models, ner, behind or starting (got '{val}')"
                        ));
                    }
                    args.mock_ocr = Some(val);
                }
                "--mock-update" => {
                    args.mock = true;
                    args.mock_update = Some(next_value("--mock-update", &mut it)?);
                }
                "--mock-capture-border" => {
                    args.mock = true;
                    let val = next_value("--mock-capture-border", &mut it)?;
                    if !matches!(
                        val.as_str(),
                        "allowed" | "off-device" | "off-user" | "off-desktop" | "off-policy"
                    ) {
                        return Err(format!(
                            "--mock-capture-border expects allowed, off-device, off-user, off-desktop or off-policy (got '{val}')"
                        ));
                    }
                    args.mock_capture_border = Some(val);
                }
                "--mock-key-state" => {
                    args.mock = true;
                    let val = next_value("--mock-key-state", &mut it)?;
                    if !matches!(
                        val.as_str(),
                        "at-risk" | "dpapi" | "keylost" | "wrong-account" | "recovery-set"
                    ) {
                        return Err(format!(
                            "--mock-key-state expects at-risk, dpapi, keylost, wrong-account or recovery-set (got '{val}')"
                        ));
                    }
                    args.mock_key_state = Some(val);
                }
                "--mock-menu" => {
                    args.mock = true;
                    args.mock_menu = true;
                }
                "--mock-dialog" => {
                    args.mock = true;
                    args.mock_dialog = true;
                }
                "--mock-calendar" => {
                    args.mock = true;
                    args.mock_calendar = true;
                    args.page = Page::Timeline;
                }
                "--mock-gate-editor" => {
                    args.mock = true;
                    args.mock_gate_editor = true;
                }
                "--mock-whats-new" => {
                    args.mock = true;
                    args.mock_whats_new = true;
                }
                "--mock-now" => {
                    args.mock = true;
                    let val = next_value("--mock-now", &mut it)?;
                    let parsed = DateTime::parse_from_rfc3339(&val).map_err(|_| {
                        format!("--mock-now expects an ISO 8601 / RFC 3339 timestamp (got '{val}')")
                    })?;
                    args.mock_now = Some(parsed.with_timezone(&Utc));
                }
                "--mock-theme" => {
                    args.mock = true;
                    args.mock_theme = Some(next_value("--mock-theme", &mut it)?);
                }
                "--mock-lang" => {
                    args.mock = true;
                    args.mock_lang = Some(next_value("--mock-lang", &mut it)?);
                }
                "--mock-accent" => {
                    args.mock = true;
                    args.mock_accent = Some(next_value("--mock-accent", &mut it)?);
                }
                "--mock-query" => {
                    args.mock = true;
                    let raw = next_value("--mock-query", &mut it)?;
                    args.mock_query = Some(raw.trim().trim_matches('"').trim().to_string());
                }
                "--replays" => {
                    args.page = Page::Replays;
                    args.page_explicit = true;
                    args.settings_group = None;
                }
                "--settings" => {
                    args.page = Page::Settings;
                    args.page_explicit = true;
                    args.settings_group = None;
                }
                "--help" | "-h" | "/?" => args.help = true,
                "--hidden" => args.hidden = true,
                InstallLayout::UI_SHOW_FLAG => args.show = true,
                "--stats" => args.stats = true,
                "--mock-no-shell" => args.mock_no_shell = true,
                "--mock-tips" => args.mock_tips = true,
                "--mock-page" => {
                    args.mock = true;
                    let val = next_value("--mock-page", &mut it)?;
                    let (page, param) = crate::views::settings_schema::parse_page_route(&val)
                        .ok_or_else(|| format!("--mock-page: unknown route '{val}'"))?;
                    args.page = page;
                    args.page_explicit = true;
                    args.settings_group = if page == Page::Settings { param } else { None };
                    args.replay_link = None;
                    args.help_target = None;
                }
                "--page" => {
                    let val = next_value("--page", &mut it)?;
                    let (page, group) = Page::parse_spec(&val);
                    args.page = page;
                    args.page_explicit = true;
                    args.settings_group = if page == Page::Settings {
                        group.clone()
                    } else {
                        None
                    };
                    args.help_target = if page == Page::Help { group.clone() } else { None };
                    args.replay_link = if page == Page::Replays { group } else { None };
                }
                "--mock-mcp-home" => {
                    args.mock_mcp_home = Some(next_abs_path("--mock-mcp-home", &mut it)?);
                }
                "--mock-days-used" => {
                    let val = next_value("--mock-days-used", &mut it)?;
                    args.mock_days_used = val.parse::<u32>().map_err(|_| {
                        format!("--mock-days-used expects a non-negative integer (got '{val}')")
                    })?;
                }
                "--video" => {
                    args.video = Some(next_abs_path("--video", &mut it)?);
                }
                "--offset-ms" => {
                    let val = next_value("--offset-ms", &mut it)?;
                    args.offset_ms = val.parse::<u64>().map_err(|_| {
                        format!("--offset-ms expects a non-negative integer (got '{val}')")
                    })?;
                }
                "--motion" => {
                    let val = next_value("--motion", &mut it)?;
                    args.motion = match val.to_ascii_lowercase().as_str() {
                        "full" => MotionArg::Full,
                        "limited" => MotionArg::Limited,
                        _ => MotionArg::System,
                    };
                }
                "--assets" => {
                    args.assets_dir = Some(next_abs_path("--assets", &mut it)?);
                }
                _ => {}
            }
        }
        Ok(args)
    }
}

pub fn resolve_demo_assets_dir(explicit: Option<&PathBuf>) -> Option<PathBuf> {
    explicit.filter(|dir| dir.is_dir()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_by_setup_or_the_agent_never_hides_the_window() {
        let _why = br_testwhy::why!("F5 0.8.0 Lite sandbox: after an update both Setup and the agent asked for Home; the second request found it in front and hid the window, so it did not come back. Only the tray and hotkey requests toggle");
        let args = |a: &[&str]| parse_slice(a).unwrap();
        let home = args(&InstallLayout::UI_SHOW_HOME);
        assert!(home.page == Page::Home && home.page_explicit && !home.may_hide());
        assert!(args(&["--page", "home"]).may_hide(), "the hotkey still toggles");
        assert!(!args(&["--page", "settings:storage"]).may_hide());
    }

    fn parse_slice(items: &[&str]) -> Result<LaunchArgs, String> {
        LaunchArgs::try_parse(items.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn parses_all_winui_and_extra_pages() {
        let _why = br_testwhy::why!("N3 (8d46ade): --page replays:<id>@<ms> lost clip id case; CLI page parser must keep clip id case and route all documented --page specs (agents.md 3.12)");
        assert_eq!(parse_slice(&["--page", "home"]).unwrap().page, Page::Home);
        assert_eq!(parse_slice(&["--page", "timeline"]).unwrap().page, Page::Timeline);
        assert_eq!(parse_slice(&["--page", "chat"]).unwrap().page, Page::Chat);
        assert_eq!(parse_slice(&["--page", "replays"]).unwrap().page, Page::Replays);
        assert_eq!(parse_slice(&["--page", "bench"]).unwrap().page, Page::Bench);
        assert_eq!(parse_slice(&["--page", "danger"]).unwrap().page, Page::Danger);
        assert_eq!(parse_slice(&["--page", "audit"]).unwrap().page, Page::Audit);
        assert_eq!(parse_slice(&["--page", "shortcuts"]).unwrap().page, Page::Shortcuts);
        assert_eq!(parse_slice(&["--page", "consent"]).unwrap().page, Page::Consent);
        assert_eq!(parse_slice(&["--page", "settings"]).unwrap().page, Page::Settings);
        assert_eq!(parse_slice(&["--page", "player"]).unwrap().page, Page::Player);
        assert_eq!(parse_slice(&["--page", "mcp"]).unwrap().page, Page::Mcp);
        assert_eq!(parse_slice(&["--page", "about"]).unwrap().page, Page::About);
        assert_eq!(parse_slice(&["--page", "help"]).unwrap().page, Page::Help);
        assert_eq!(parse_slice(&["--page", "MCP"]).unwrap().page, Page::Mcp);

        let sg = parse_slice(&["--page", "settings:storage"]).unwrap();
        assert_eq!(sg.page, Page::Settings);
        assert_eq!(sg.settings_group.as_deref(), Some("storage"));
        assert_eq!(sg.replay_link, None);

        let rl = parse_slice(&["--page", "replays:r_001@45000"]).unwrap();
        assert_eq!(rl.page, Page::Replays);
        assert_eq!(rl.replay_link.as_deref(), Some("r_001@45000"));
        assert_eq!(rl.settings_group, None);

        let up = parse_slice(&["--page", "Replays:20261129T110628323Z@5000"]).unwrap();
        assert_eq!(up.page, Page::Replays);
        assert_eq!(up.replay_link.as_deref(), Some("20261129T110628323Z@5000"));
        let sg_up = parse_slice(&["--page", "Settings:Storage"]).unwrap();
        assert_eq!(sg_up.settings_group.as_deref(), Some("storage"));

        let sk = parse_slice(&["--page", "settings:privacy.nsfwFilter"]).unwrap();
        assert_eq!(sk.page, Page::Settings);
        assert_eq!(sk.settings_group.as_deref(), Some("privacy.nsfwfilter"));

        let mp = parse_slice(&["--mock-page", "settings/privacy-security/redaction"]).unwrap();
        assert!(mp.mock && mp.page_explicit);
        assert_eq!((mp.page, mp.settings_group.as_deref()), (Page::Settings, Some("redaction")));
        let mb = parse_slice(&["--mock-page", "settings/diagnostic-feedback/bench"]).unwrap();
        assert_eq!((mb.page, mb.settings_group.as_deref()), (Page::Settings, Some("performance")));
        assert!(parse_slice(&["--mock-page", "settings/nowhere"]).is_err());
        assert!(parse_slice(&["--mock-onboarding", "8"]).is_ok());
        assert!(parse_slice(&["--mock-onboarding", "10"]).is_err());
        let br = parse_slice(&["--mock-bench-running"]).unwrap();
        assert!(br.mock && br.mock_options().bench_running);

        let su = parse_slice(&["--page", "settings:update"]).unwrap();
        assert_eq!(su.page, Page::About);
        assert_eq!(su.settings_group, None);
        let su_up = parse_slice(&["--page", "Settings:Update"]).unwrap();
        assert_eq!(su_up.page, Page::About);
        assert_eq!(su_up.settings_group, None);

        assert_eq!(parse_slice(&["--replays"]).unwrap().page, Page::Replays);
        assert_eq!(parse_slice(&["--settings"]).unwrap().page, Page::Settings);
    }

    #[test]
    fn winui_mock_flags_imply_mock_mode() {
        let _why = br_testwhy::why!("documented: every --mock-* flag must imply mock mode so .mock instance names never touch live agent or real data (agents.md 2.1, 3.12)");
        let a = parse_slice(&["--mock-capturable", "--page", "home"]).unwrap();
        assert!(a.mock);
        assert!(a.mock_capturable);

        let b = parse_slice(&["--mock-locked"]).unwrap();
        assert!(b.mock && b.mock_locked && !b.mock_password);

        let c = parse_slice(&["--mock-password"]).unwrap();
        assert!(c.mock && c.mock_locked && c.mock_password);

        let d = parse_slice(&["--mock-passphrase"]).unwrap();
        assert!(d.mock && d.mock_passphrase);

        let e = parse_slice(&["--mock-storage"]).unwrap();
        assert!(e.mock && e.mock_storage);

        let o = parse_slice(&["--mock-ocr", "no-models"]).unwrap();
        assert!(o.mock);
        assert_eq!(o.mock_options().ocr.as_deref(), Some("no-models"));
        assert!(parse_slice(&["--mock-ocr", "broken"]).is_err());
        assert!(parse_slice(&["--mock-ocr"]).is_err());

        let b = parse_slice(&["--mock-capture-border", "off-desktop"]).unwrap();
        assert!(b.mock);
        assert_eq!(b.mock_options().capture_border.as_deref(), Some("off-desktop"));
        assert!(parse_slice(&["--mock-capture-border", "on"]).is_err());

        let f = parse_slice(&["--mock-query", "invoice", "--mock-menu"]).unwrap();
        assert!(f.mock && f.mock_menu);
        assert_eq!(f.mock_query.as_deref(), Some("invoice"));

        let g = parse_slice(&["--mock-query", " "]).unwrap();
        assert!(g.mock);
        assert_eq!(g.mock_query.as_deref(), Some(""));

        let h = parse_slice(&["--mock-now", "2026-11-28T20:20:25+07:00"]).unwrap();
        assert!(h.mock);
        assert!(h.mock_now.is_some());
        assert!(parse_slice(&["--mock-now", "not-a-timestamp"]).is_err());
        assert!(parse_slice(&["--mock-now"]).is_err());
    }

    #[test]
    fn release_builds_refuse_mock_mode_d31() {
        let _why = br_testwhy::why!("D31: a signed release could be started with --mock and showed made-up data as if it were real; release builds refuse every --mock option, dev and unsigned builds keep them");
        let args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        for flag in ["--mock", "--MOCK", "\"--mock-locked\"", "--mock-tips", "--mock-now"] {
            assert!(refuse_mock(&args(&["--page", "home", flag]), true).is_err(), "{flag}");
            assert!(refuse_mock(&args(&[flag]), false).is_ok(), "{flag}");
        }
        assert!(refuse_mock(&args(&["--hidden", "--page", "replays:mock@5"]), true).is_ok());
    }

    #[test]
    fn rejects_flag_swallowed_as_value() {
        let _why = br_testwhy::why!("03873f1: value flags previously swallowed a following flag as their argument; parser must reject flag-like values (agents.md 3.12)");
        assert!(parse_slice(&["--mock-mcp-home", "--mock-no-shell"]).is_err());
        assert!(parse_slice(&["--video", "--stats"]).is_err());
        assert!(parse_slice(&["--assets", "--mock"]).is_err());
        assert!(parse_slice(&["--page", "--mock"]).is_err());
        assert!(parse_slice(&["--mock-query", "--hidden"]).is_err());
        assert!(parse_slice(&["--mock-days-used", "--mock"]).is_err());
        assert!(parse_slice(&["--offset-ms", "--stats"]).is_err());
        assert!(parse_slice(&["--motion", "--mock"]).is_err());
        assert!(parse_slice(&["--mock-mcp-home"]).is_err());
    }

    #[test]
    fn requires_absolute_paths_for_path_flags() {
        let _why = br_testwhy::why!("03873f1: path CLI flags (--mock-mcp-home, --video, --assets) must reject relative paths and require absolute paths (agents.md 3.12)");
        assert!(parse_slice(&["--mock-mcp-home", r"relative\dir"]).is_err());
        assert!(parse_slice(&["--video", "clip.mp4"]).is_err());
        assert!(parse_slice(&["--assets", r"assets\demo"]).is_err());

        let ok = parse_slice(&[
            "--mock",
            "--mock-mcp-home",
            r"K:\scratch\mcp",
            "--video",
            r"K:\scratch\clip.mp4",
            "--assets",
            r"K:\scratch\assets",
        ])
        .expect("absolute paths should succeed");
        assert_eq!(ok.mock_mcp_home, Some(PathBuf::from(r"K:\scratch\mcp")));
        assert_eq!(ok.video, Some(PathBuf::from(r"K:\scratch\clip.mp4")));
        assert_eq!(ok.assets_dir, Some(PathBuf::from(r"K:\scratch\assets")));
    }

    #[test]
    fn usage_matches_mock_onboarding_range_s19_a16() {
        let _why = br_testwhy::why!("S19-A-16: --help said --mock-onboarding 1-8 while 9 pages parse; USAGE follows the number of pages");
        let pages = crate::views::onboarding::MOCK_PAGES.len();
        assert!(USAGE.contains(&format!("--mock-onboarding 1-{pages}|new")));
    }

    #[test]
    fn help_flags_request_usage_s19_t03() {
        let _why = br_testwhy::why!("S19-T-03: plain --help started the app; --help, -h and /? now set help so USAGE prints and the app exits 0");
        for flag in ["--help", "-h", "/?", "--HELP"] {
            assert!(parse_slice(&[flag]).unwrap().help, "{flag}");
        }
        assert!(!parse_slice(&["--mock"]).unwrap().help);
    }
    #[test]
    fn a_settings_section_with_its_own_page_opens_that_page_first() {
        let _why = br_testwhy::why!("first page: --page settings:shortcuts as the first page stayed on Settings, so the shell never loaded the Shortcuts page and it showed the default shortcuts; the section now opens as its own page, as it does later from inside the app");
        for (spec, page) in [
            ("settings:shortcuts", Page::Shortcuts),
            ("settings:audit", Page::Audit),
            ("settings:gateRules", Page::Gate),
            ("settings:mcpClients", Page::Mcp),
        ] {
            let args = parse_slice(&["--page", spec]).unwrap();
            assert_eq!((page, None), (args.page, args.settings_group), "{spec}");
        }
        for section in ["models", "gate", "mcptools", "osintegrity", "integrations", "ui.theme"] {
            let args = parse_slice(&["--page", &format!("settings:{section}")]).unwrap();
            assert_eq!((Page::Settings, Some(section)), (args.page, args.settings_group.as_deref()));
        }
    }
    #[test]
    fn a_help_page_and_heading_are_kept_at_start_r5() {
        let _why = br_testwhy::why!("0.8.0 round 5: --page help:<page>#<heading> opened only the overview at start; the target is kept and given to the Help page");
        let args = parse_slice(&["--page", "help:network#when-it-connects"]).unwrap();
        assert_eq!((Page::Help, Some("network#when-it-connects")), (args.page, args.help_target.as_deref()));
        assert!(!args.may_hide());
        assert_eq!(None, parse_slice(&["--page", "help"]).unwrap().help_target);
    }
}
