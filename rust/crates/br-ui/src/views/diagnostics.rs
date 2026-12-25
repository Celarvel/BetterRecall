// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body_strong, caption};
use crate::i18n::{tr, trf};
use crate::links;
use crate::motion;
use crate::platform;
use crate::theme::NativeThemeInfo;

pub struct DiagnosticsView {
    no_shell: bool,
    windows_build: String,
    status_message: Option<(bool, String)>,
    exporting_logs: bool,
    agent: std::sync::Arc<dyn crate::mock::AgentApi>,
}

impl DiagnosticsView {
    pub fn new(no_shell: bool, agent: std::sync::Arc<dyn crate::mock::AgentApi>) -> Self {
        #[cfg(windows)]
        let windows_build = platform::shell::windows_build_string();
        #[cfg(not(windows))]
        let windows_build = "unknown".to_string();

        Self {
            no_shell,
            windows_build,
            status_message: None,
            exporting_logs: false,
            agent,
        }
    }

    fn export_logs(&mut self, cx: &mut Context<Self>) {
        if self.exporting_logs {
            return;
        }
        let agent = self.agent.clone();
        let name = format!(
            "betterrecall-logs-{}.tar.gz",
            chrono::Local::now().format("%Y%m%d-%H%M")
        );
        let dir = platform::save_dialog_dir(None);
        let picked = cx.prompt_for_new_path(&dir, Some(&name));
        self.exporting_logs = true;
        cx.notify();
        cx.spawn(async move |weak, cx| {
            let path = match picked.await {
                Ok(Ok(Some(p))) => Some(logs_bundle_path(p)),
                Ok(Err(e)) => {
                    let msg = trf("Could not open the save dialog: {0}", &[&e]);
                    let _ = weak.update(cx, |this, cx| {
                        this.exporting_logs = false;
                        this.status_message = Some((true, msg));
                        cx.notify();
                    });
                    return;
                }
                _ => None,
            };
            let Some(path) = path else {
                let _ = weak.update(cx, |this, cx| {
                    this.exporting_logs = false;
                    cx.notify();
                });
                return;
            };
            if agent.is_live() {
                let refresh_agent = agent.clone();
                cx.background_spawn(async move { refresh_agent.refresh_status() })
                    .await;
            }
            let Ok(ui_text) = weak.update(cx, |this, cx| this.diagnostics_text(cx)) else {
                return;
            };
            let shown = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let path_s = path.to_string_lossy().into_owned();
            let res = cx
                .background_spawn(async move {
                    use crate::mock::AgentErrorKind;
                    let live = agent.is_live();
                    if !(live && agent.connection_state() == AgentErrorKind::NotRunning) {
                        let r = agent.export_logs(&path_s, &ui_text);
                        if !(live && r.as_ref().is_err_and(|e| e.kind == AgentErrorKind::NotRunning)) {
                            return r.map(|v| (v, false)).map_err(|e| e.message);
                        }
                    }
                    let home = br_contracts::DataPaths::home();
                    local_logs_bundle(
                        &br_contracts::DataPaths::logs_dir(&home),
                        std::path::Path::new(&path_s),
                        &ui_text,
                    )
                    .map(|v| (v, true))
                    .map_err(|e| e.to_string())
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.exporting_logs = false;
                this.status_message = Some(match res {
                    Ok(((bytes, files), false)) => (
                        false,
                        trf(
                            "Saved {0} ({1} KB, {2} log files).",
                            &[&shown, &crate::views::settings_schema::size_in(bytes, 1024.0, 1, 0), &files],
                        ),
                    ),
                    Ok(((bytes, files), true)) => (
                        false,
                        trf(
                            "Saved {0} ({1} KB, {2} log files). BetterRecall is not running, so the file was made without its system report.",
                            &[&shown, &crate::views::settings_schema::size_in(bytes, 1024.0, 1, 0), &files],
                        ),
                    ),
                    Err(e) => (true, trf("Could not export the logs: {0}", &[&e])),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn diagnostics_state(&self) -> links::DiagnosticsState {
        use crate::mock::AgentErrorKind;
        let conn = self.agent.connection_state();
        let connected = self.agent.has_status()
            && !matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
        if !connected {
            return links::DiagnosticsState::default();
        }
        let st = self.agent.status();
        links::DiagnosticsState {
            connected,
            device: st.device.clone(),
            capture: crate::mock::types::status_state_parts(&st, self.agent.now()).join(", "),
            instant_replay: crate::views::edition::is_on(
                br_contracts::Feature::InstantReplay,
                &self.agent.settings(),
            ) && self.agent.settings().replay.enabled,
            warnings: st.warnings.clone(),
            replay_text: st.replay_text.clone(),
        }
    }

    fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            self.write_diagnostics(cx);
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            cx.background_spawn(async move { agent.refresh_status() })
                .await;
            let _ = weak.update(cx, |this, cx| this.write_diagnostics(cx));
        })
        .detach();
    }

    fn write_diagnostics(&mut self, cx: &mut Context<Self>) {
        let text = self.diagnostics_text(cx);
        self.copy_text(text, cx);
    }

    fn diagnostics_text(&self, cx: &Context<Self>) -> String {
        crate::i18n::in_english(|| self.diagnostics_text_en(cx))
    }

    fn diagnostics_text_en(&self, cx: &Context<Self>) -> String {
        let theme_mode = match cx.try_global::<NativeThemeInfo>() {
            Some(NativeThemeInfo { label: Some(l), .. }) => l,
            Some(i) if i.high_contrast => "High Contrast",
            Some(i) if i.is_dark => "Dark",
            Some(_) => "Light",
            None => "Unknown",
        };
        let motion_mode = motion::current_mode(cx).as_str();
        links::format_diagnostics(
            env!("CARGO_PKG_VERSION"),
            &self.windows_build,
            theme_mode,
            motion_mode,
            &self.diagnostics_state(),
        )
    }

    fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        let result = platform::clipboard::copy_text_excluded(&text);
        if self.no_shell {
            eprintln!("clipboard-diagnostics {} bytes", text.len());
        }
        match result {
            Ok(()) => {
                self.status_message = Some((
                    false,
                    tr("Copied diagnostics to clipboard (excluded from clipboard history).")
                        .to_string(),
                ));
            }
            Err(e) => {
                self.status_message = Some((true, trf("Clipboard error: {0}", &[&e])));
            }
        }
        cx.notify();
    }
}

impl Render for DiagnosticsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        v_flex()
            .w_full()
            .gap(px(8.0))
            .child(
                fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap(px(16.0))
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(240.0))
                                .gap(px(2.0))
                                .child(body_strong(tr("Diagnostics")).text_color(t.text_primary))
                                .child(
                                    caption(tr(
                                        "Copies versions, theme and motion mode, capture state and warning codes, with no paths, titles, or secrets. Export logs saves the last 3 days of logs and this information as a .tar.gz file.",
                                    ))
                                    .text_color(t.text_secondary),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .child(
                                    FluentButton::new("diag-export-logs")
                                        .label(tr("Export logs"))
                                        .disabled(self.exporting_logs)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.export_logs(cx);
                                        })),
                                )
                                .child(
                                    FluentButton::new("diag-copy-diagnostics")
                                        .accent()
                                        .label(tr("Copy diagnostics"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_diagnostics(cx);
                                        })),
                                ),
                        ),
                ),
            )
            .when_some(self.status_message.clone(), |col, (is_err, msg)| {
                col.child(
                    FluentInfoBar::new(
                        "diag-status-bar",
                        if is_err {
                            InfoBarSeverity::Error
                        } else {
                            InfoBarSeverity::Informational
                        },
                        "",
                        msg,
                    )
                    .closable(true)
                    .on_close(cx.listener(|this, _, _, cx| {
                        this.status_message = None;
                        cx.notify();
                    })),
                )
            })
    }
}

const LOCAL_BUNDLE_NOTE: &str = "The BetterRecall agent was not running. The app window made this file from the logs folder, without the agent's system report.";

fn local_logs_bundle(
    logs_dir: &std::path::Path,
    dest: &std::path::Path,
    ui_text: &str,
) -> std::io::Result<(u64, usize)> {
    let ui: String = ui_text.chars().take(64 * 1024).collect();
    let r = br_core::log_export::write_bundle(logs_dir, dest, LOCAL_BUNDLE_NOTE, &ui, env!("CARGO_PKG_VERSION"))?;
    Ok((r.bytes, r.log_files))
}

pub(crate) fn logs_bundle_path(mut p: std::path::PathBuf) -> std::path::PathBuf {
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") {
        return p;
    }
    let stem = lower
        .strip_suffix(".gz")
        .or_else(|| lower.strip_suffix(".tar"))
        .map(|s| name[..s.len()].to_string())
        .unwrap_or(name);
    p.set_file_name(format!("{stem}.tar.gz"));
    p
}

#[cfg(test)]
mod logs_tests {
    use super::logs_bundle_path;
    use std::path::PathBuf;

    #[test]
    fn logs_bundle_path_always_ends_in_tar_gz() {
        let _why = br_testwhy::why!("documented: diagnostic log export bundle uses gzipped tar (.tar.gz) format and normalizes user-picked filenames to .tar.gz (agents.md 2.2, 3.12)");
        for (given, want) in [
            (r"C:\d\logs.tar.gz", r"C:\d\logs.tar.gz"),
            (r"C:\d\logs", r"C:\d\logs.tar.gz"),
            (r"C:\d\logs.gz", r"C:\d\logs.tar.gz"),
            (r"C:\d\logs.tar", r"C:\d\logs.tar.gz"),
            (r"C:\d\Logs.TAR.GZ", r"C:\d\Logs.TAR.GZ"),
        ] {
            assert_eq!(PathBuf::from(want), logs_bundle_path(PathBuf::from(given)));
        }
    }

    #[test]
    fn logs_export_without_agent_reads_only_logs_s19_c10() {
        let _why = br_testwhy::why!("S19-C-10: Export logs wrote nothing while the agent was stopped; local_logs_bundle builds the .tar.gz from *.log files only");
        let base = std::env::var("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(format!("br-ui-c10-{}", std::process::id()));
        let logs = base.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("ui-20261219.log"), "ui started\n").unwrap();
        std::fs::write(logs.join("store.db"), "not a log").unwrap();
        let dest = base.join("out.tar.gz");
        let (bytes, files) = super::local_logs_bundle(&logs, &dest, "ui text").unwrap();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(files, 1);
        assert!(bytes > 0);
    }
}
