// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::fmt::Write as _;

pub const WEBSITE: &str = "https://celarvel.com";
pub const GITHUB: &str = "https://github.com/Celarvel/BetterRecall";
pub const RELEASES: &str = "https://github.com/Celarvel/BetterRecall/releases";
pub const MODELS: &str = "https://huggingface.co/Celarvel/BetterRecall-models";
pub const LICENCES: &str = "https://github.com/Celarvel/BetterRecall/blob/main/LICENSING.md";
pub const ISSUES_NEW: &str = "https://github.com/Celarvel/BetterRecall/issues/new";
pub const ISSUES: &str = "https://github.com/Celarvel/BetterRecall/issues";
pub const FEEDBACK_MAIL: &str = "mailto:br-feedback@celarvel.com";
pub const USER_GUIDE: &str = "https://github.com/Celarvel/BetterRecall/blob/main/docs/user-guide.md";
pub const DONATE: &str = "https://celarvel.com/BetterRecall/donations";

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

pub fn build_bug_report_url(version: &str, windows_build: &str) -> String {
    format!(
        "{ISSUES_NEW}?template=bug_report.yml&version={}&windows={}",
        percent_encode(version),
        percent_encode(windows_build)
    )
}

pub fn may_open(url: &str) -> bool {
    ["https://", "ms-settings:"].iter().any(|s| url.starts_with(s)) || url == FEEDBACK_MAIL
}

pub fn open_url(url: &str, no_shell: bool) -> Result<(), String> {
    if !may_open(url) {
        return Err(crate::i18n::tr("BetterRecall doesn't open addresses of this kind.").to_string());
    }
    if no_shell {
        eprintln!("open-url {url}");
        return Ok(());
    }
    #[cfg(windows)]
    {
        crate::platform::shell::open_url(url)
    }
    #[cfg(not(windows))]
    {
        Err("open_url is only supported on Windows".to_string())
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiagnosticsState {
    pub connected: bool,
    pub device: String,
    pub capture: String,
    pub instant_replay: bool,
    pub warnings: Vec<String>,
    pub replay_text: Option<br_contracts::ReplayTextStatus>,
}

pub fn format_diagnostics(
    version: &str,
    windows_build: &str,
    theme_mode: &str,
    motion_mode: &str,
    state: &DiagnosticsState,
) -> String {
    let mut out = format!(
        "BetterRecall Diagnostics\n\
         Version: {version}\n\
         Windows: {windows_build}\n\
         Theme: {theme_mode}\n\
         Motion: {motion_mode}\n"
    );
    if !state.connected {
        out.push_str("Agent: not connected\n");
        return out;
    }
    let device = if state.device.is_empty() { "unknown" } else { state.device.as_str() };
    let _ = writeln!(out, "Worker device: {device}");
    let _ = writeln!(out, "Capture: {}", state.capture);
    let _ = writeln!(out, "Instant replay: {}", if state.instant_replay { "On" } else { "Off" });
    if state.warnings.is_empty() {
        out.push_str("Warnings: none\n");
    } else {
        let _ = writeln!(out, "Warnings: {}", state.warnings.join(", "));
    }
    if let Some(rt) = &state.replay_text {
        let reason = match rt.reason {
            br_contracts::ReplayTextReason::Failing => "failing",
            br_contracts::ReplayTextReason::Starting => "starting",
            br_contracts::ReplayTextReason::Behind => "behind",
        };
        let _ = writeln!(
            out,
            "Replay text: {reason}, unchecked {} s, {} screen(s)",
            rt.unchecked_secs, rt.screens
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bug_report_url_encodes_only_version_and_windows() {
        let _why = br_testwhy::why!("documented: Report a problem URL carries only URL-encoded version and Windows build, never paths or user data (agents.md 2.1, 3.12)");
        let url = build_bug_report_url("0.4.0-dev+abc", "10.0.26100.2314 (24H2)&foo=bar");
        assert!(url.starts_with(ISSUES_NEW));
        let query = url.split_once('?').expect("query string").1;
        let params: Vec<(&str, &str)> = query
            .split('&')
            .map(|pair| pair.split_once('=').expect("k=v"))
            .collect();
        assert_eq!(params.len(), 3);
        assert_eq!(params[0], ("template", "bug_report.yml"));
        assert_eq!(params[1], ("version", "0.4.0-dev%2Babc"));
        assert_eq!(
            params[2],
            ("windows", "10.0.26100.2314%20%2824H2%29%26foo%3Dbar")
        );
    }

    #[test]
    fn diagnostics_contains_no_paths_or_drive_letters() {
        let _why = br_testwhy::why!("Dc10 (d0538e8): Copy diagnostics must format real agent state in English without file paths, drive letters, or mock text (agents.md 3.12)");
        let state = DiagnosticsState {
            connected: true,
            device: "CPU".to_string(),
            capture: "Paused: by you".to_string(),
            instant_replay: false,
            warnings: vec!["ocr-failing".to_string()],
            replay_text: Some(br_contracts::ReplayTextStatus {
                reason: br_contracts::ReplayTextReason::Behind,
                unchecked_secs: 75,
                screens: 1,
            }),
        };
        let text = format_diagnostics("0.4.0-dev", "10.0.26100.2314", "Dark", "System", &state);
        assert!(!text.contains('\\'), "diagnostics must not contain backslashes");
        assert!(!text.contains("C:"), "diagnostics must not contain C:");
        assert!(!text.contains("c:"), "diagnostics must not contain c:");
        assert!(text.contains("0.4.0-dev"));
        assert!(text.contains("10.0.26100.2314"));
        assert!(!text.contains("mock") && !text.contains("[WARN]"), "{text}");
        assert!(text.contains("Worker device: CPU"));
        assert!(text.contains("Capture: Paused: by you"));
        assert!(text.contains("Instant replay: Off"));
        assert!(text.contains("Replay text: behind, unchecked 75 s, 1 screen(s)"), "{text}");

        assert!(text.contains("Warnings: ocr-failing"));
        let off = format_diagnostics("v", "w", "t", "m", &DiagnosticsState::default());
        assert!(off.contains("Agent: not connected") && !off.contains("Capture:"));
    }

    #[test]
    fn only_known_addresses_open_d74() {
        let _why = br_testwhy::why!("D-74, verified behavior: the feedback address is the only mailto that opens, without subject or other parts, so nothing typed can go into it");
        assert!(may_open(FEEDBACK_MAIL) && may_open(ISSUES) && may_open("ms-settings:privacy"));
        for bad in ["mailto:someone@example.com", "mailto:br-feedback@celarvel.com?subject=x", "MAILTO:br-feedback@celarvel.com", "file:///C:/x", "http://example.com", ""] {
            assert!(!may_open(bad) && open_url(bad, true).is_err(), "{bad}");
        }
    }
}
