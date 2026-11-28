// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

use std::path::PathBuf;

use crate::mock::MockOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    // WinUI 3 MainWindow pages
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
    // Existing br-ui extra views (kept reachable via --page)
    Player,
    Mcp,
    About,
    Help,
}

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Timeline => "Timeline",
            Self::Chat => "Ask",
            Self::Replays => "Instant replays",
            Self::Bench => "Benchmark",
            Self::Danger => "Danger zone",
            Self::Audit => "Audit log",
            Self::Shortcuts => "Shortcuts",
            Self::Consent => "Before BetterRecall starts",
            Self::Settings => "Settings",
            Self::Player => "Replay Player",
            Self::Mcp => "MCP",
            Self::About => "About",
            Self::Help => "Help",
        }
    }

    pub fn nav_id(self) -> Option<&'static str> {
        Some(match self {
            Self::Home => "home",
            Self::Timeline => "timeline",
            Self::Chat => "chat",
            Self::Replays => "replays",
            Self::Bench => "bench",
            Self::Danger => "danger",
            Self::Audit => "audit",
            Self::Shortcuts => "shortcuts",
            Self::Settings => "settings",
            _ => return None,
        })
    }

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
            "about" => Self::About,
            "help" => Self::Help,
            _ => return None,
        })
    }

    /// Parse `--page <name[:group]>`, matching `MainWindow.xaml.cs` + br-ui extra page names.
    pub fn parse_spec(spec: &str) -> (Self, Option<String>) {
        let lower = spec.trim().trim_matches('"').to_ascii_lowercase();
        let mut parts = lower.splitn(2, ':');
        let key = parts.next().unwrap_or("");
        let sub = parts
            .next()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let page = Self::from_nav_id(key).unwrap_or(Self::Home);
        (page, sub)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionArg {
    System,
    Full,
    Limited,
}

#[derive(Debug, Clone)]
pub struct LaunchArgs {
    // WinUI AppArgs flags
    pub mock: bool,
    pub mock_capturable: bool,
    pub mock_locked: bool,
    pub mock_password: bool,
    pub mock_passphrase: bool,
    pub mock_firstrun: bool,
    pub mock_storage: bool,
    pub mock_query: Option<String>,
    pub mock_menu: bool,
    pub hidden: bool,
    pub page: Page,
    pub page_explicit: bool,
    pub settings_group: Option<String>,
    pub replay_link: Option<String>,
    // br-ui extra flags
    pub stats: bool,
    pub video: Option<PathBuf>,
    pub offset_ms: u64,
    pub motion: MotionArg,
    pub assets_dir: Option<PathBuf>,
    pub mock_no_shell: bool,
    pub mock_mcp_home: Option<PathBuf>,
    pub mock_days_used: u32,
    pub mock_tips: bool,
}

impl Default for LaunchArgs {
    fn default() -> Self {
        Self {
            mock: false,
            mock_capturable: false,
            mock_locked: false,
            mock_password: false,
            mock_passphrase: false,
            mock_firstrun: false,
            mock_storage: false,
            mock_query: None,
            mock_menu: false,
            hidden: false,
            page: Page::Home,
            page_explicit: false,
            settings_group: None,
            replay_link: None,
            stats: false,
            video: None,
            offset_ms: 0,
            motion: MotionArg::System,
            assets_dir: None,
            mock_no_shell: false,
            mock_mcp_home: None,
            mock_days_used: 0,
            mock_tips: false,
        }
    }
}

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
        }
    }
}

pub const USAGE: &str = "Usage: br-ui --mock [--page home|timeline|chat|replays|bench|danger|audit|shortcuts|consent|settings[:group]|player|mcp|about|help] \
    [--replays] [--settings] [--hidden] [--mock-capturable] [--mock-locked] [--mock-password] [--mock-passphrase] \
    [--mock-firstrun] [--mock-storage] [--mock-query <text>] [--mock-menu] [--video <abs-path>] [--offset-ms <n>] \
    [--motion system|full|limited] [--assets <abs-path>] [--stats] [--mock-mcp-home <abs-path>] \
    [--mock-no-shell] [--mock-days-used <n>] [--mock-tips]";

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

impl LaunchArgs {
    pub fn parse_from_env() -> Self {
        match Self::try_parse(std::env::args().skip(1)) {
            Ok(args) => args,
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
                "--mock-menu" => {
                    args.mock = true;
                    args.mock_menu = true;
                }
                "--mock-query" => {
                    args.mock = true;
                    let raw = next_value("--mock-query", &mut it)?;
                    // Matches WinUI AppArgs.cs: e.Current.Trim().Trim('"')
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
                "--hidden" => args.hidden = true,
                "--stats" => args.stats = true,
                "--mock-no-shell" => args.mock_no_shell = true,
                "--mock-tips" => args.mock_tips = true,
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

/// Find `assets\demo` either from `--assets` or by walking up from the executable path.
pub fn resolve_demo_assets_dir(explicit: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = explicit
        && dir.is_dir()
    {
        return Some(dir.clone());
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        while let Some(dir) = cur {
            let candidate = dir.join("assets").join("demo");
            if candidate.is_dir() {
                return Some(candidate);
            }
            cur = dir.parent();
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cur = Some(cwd.as_path());
        while let Some(dir) = cur {
            let candidate = dir.join("assets").join("demo");
            if candidate.is_dir() {
                return Some(candidate);
            }
            cur = dir.parent();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_slice(items: &[&str]) -> Result<LaunchArgs, String> {
        LaunchArgs::try_parse(items.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn parses_all_winui_and_extra_pages() {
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

        assert_eq!(parse_slice(&["--replays"]).unwrap().page, Page::Replays);
        assert_eq!(parse_slice(&["--settings"]).unwrap().page, Page::Settings);
    }

    #[test]
    fn winui_mock_flags_imply_mock_mode() {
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

        let f = parse_slice(&["--mock-query", "invoice", "--mock-menu"]).unwrap();
        assert!(f.mock && f.mock_menu);
        assert_eq!(f.mock_query.as_deref(), Some("invoice"));

        let g = parse_slice(&["--mock-query", " "]).unwrap();
        assert!(g.mock);
        assert_eq!(g.mock_query.as_deref(), Some(""));
    }

    #[test]
    fn parses_br_ui_extra_mock_flags() {
        let args = parse_slice(&[
            "--mock",
            "--mock-mcp-home",
            r"K:\scratch\mcp-test",
            "--mock-no-shell",
            "--mock-days-used",
            "21",
            "--mock-firstrun",
            "--mock-tips",
        ])
        .expect("valid args");
        assert!(args.mock);
        assert_eq!(
            args.mock_mcp_home,
            Some(PathBuf::from(r"K:\scratch\mcp-test"))
        );
        assert!(args.mock_no_shell);
        assert_eq!(args.mock_days_used, 21);
        assert!(args.mock_firstrun);
        assert!(args.mock_tips);
    }

    #[test]
    fn defaults_for_flags() {
        let args = parse_slice(&["--mock"]).expect("valid args");
        assert_eq!(args.mock_mcp_home, None);
        assert!(!args.mock_no_shell);
        assert_eq!(args.mock_days_used, 0);
        assert!(!args.mock_firstrun);
        assert!(!args.mock_tips);
        assert!(!args.mock_locked);
        assert!(!args.mock_password);
        assert!(!args.mock_storage);
        assert!(!args.hidden);
    }

    #[test]
    fn rejects_flag_swallowed_as_value() {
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
}
