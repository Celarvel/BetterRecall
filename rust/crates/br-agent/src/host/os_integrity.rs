// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! OS Integrity runs in the agent (0.4.2 item 1): at start, once a day, on demand.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use br_contracts::{OsIntegrityFinding, OsIntegrityRow, OsIntegrityState};
use br_osintegrity::{
    CHECKS, IgnoreList, Outcome, Report, Severity, SystemProvider, WindowsProvider, findings,
    run_all,
};

use crate::util::AgentLog;

pub type ProviderFactory = Arc<dyn Fn() -> Box<dyn SystemProvider> + Send + Sync>;

pub struct OsIntegrityService {
    dir: PathBuf,
    provider: ProviderFactory,
    // LOCK: Lock order is run_lock -> report -> ignore; never acquire report while holding ignore.
    report: Mutex<Option<Report>>,
    ignore: Mutex<IgnoreList>,
    running: AtomicBool,
    run_lock: Mutex<()>,
    last_auto: Mutex<Option<Instant>>,
}

impl OsIntegrityService {
    pub const AUTO_BUDGET: Duration = Duration::from_secs(10);
    pub const MANUAL_BUDGET: Duration = Duration::from_secs(30);
    pub const DAILY: Duration = Duration::from_secs(24 * 3600);

    pub fn new(home: &Path, provider: ProviderFactory) -> Self {
        let dir = Self::dir_for(home);
        let ignore = IgnoreList::load(&dir.join("ignored.json"));
        Self {
            dir,
            provider,
            report: Mutex::new(None),
            ignore: Mutex::new(ignore),
            running: AtomicBool::new(false),
            run_lock: Mutex::new(()),
            last_auto: Mutex::new(None),
        }
    }

    pub fn windows(home: &Path) -> Self {
        Self::new(home, Arc::new(|| Box::new(WindowsProvider)))
    }

    pub fn dir_for(home: &Path) -> PathBuf {
        home.join("os-integrity")
    }

    fn ignore_file(&self) -> PathBuf {
        self.dir.join("ignored.json")
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn auto_due(&self) -> bool {
        self.last_auto
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none_or(|t| t.elapsed() >= Self::DAILY)
    }

    pub fn run_if_due(&self) -> bool {
        if !self.auto_due() {
            return false;
        }
        *self.last_auto.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.run(Self::AUTO_BUDGET)
    }

    pub fn run(&self, budget: Duration) -> bool {
        let _one = self.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        let before = self.critical_open();
        self.running.store(true, Ordering::Release);
        let provider = (self.provider)();
        let report = run_all(provider.as_ref(), budget);
        self.running.store(false, Ordering::Release);
        Self::log_report(&report);
        {
            let mut ig = self.ignore.lock().unwrap_or_else(|e| e.into_inner());
            let n = ig.len();
            ig.prune_to(&report);
            if ig.len() != n
                && let Err(e) = ig.save(&self.ignore_file())
            {
                AgentLog::warn_err("os-integrity: ignore list not saved", &e.to_string());
            }
        }
        *self.report.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
        before != self.critical_open()
    }

    fn log_report(report: &Report) {
        let mut parts = Vec::new();
        for r in &report.results {
            match &r.outcome {
                Outcome::Clean | Outcome::NotPresent => {}
                Outcome::Findings(v) => parts.push(format!("{} {}", r.check, v.len())),
                Outcome::NotChecked(why) => parts.push(format!("{} not checked ({why})", r.check)),
            }
        }
        AgentLog::info(&format!(
            "os-integrity: {} checks in {} ms{}{}",
            report.results.len(),
            report.elapsed_ms,
            if parts.is_empty() { "" } else { "; " },
            parts.join(", ")
        ));
    }

    pub fn critical_open(&self) -> bool {
        let rep = self.report.lock().unwrap_or_else(|e| e.into_inner());
        let ig = self.ignore.lock().unwrap_or_else(|e| e.into_inner());
        rep.as_ref().is_some_and(|r| {
            findings(r).any(|f| f.severity == Severity::Critical && !ig.is_ignored(f))
        })
    }

    pub fn state(&self, enabled: bool) -> OsIntegrityState {
        let rep = self
            .report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let ig = self
            .ignore
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut st = OsIntegrityState {
            enabled,
            running: self.running(),
            ..Default::default()
        };
        let Some(report) = rep else {
            return st;
        };
        st.last_run = Some(report.started.clone());
        st.elapsed_ms = report.elapsed_ms;
        for r in &report.results {
            let spec = CHECKS.iter().find(|c| c.id == r.check);
            let mut row = OsIntegrityRow {
                check: r.check.as_str().to_string(),
                title: spec.map(|c| c.title).unwrap_or_default().to_string(),
                severity: severity_str(spec.map_or(Severity::Info, |c| c.severity)).to_string(),
                ..Default::default()
            };
            match &r.outcome {
                Outcome::Clean => row.state = "clean".into(),
                Outcome::NotPresent => row.state = "notPresent".into(),
                Outcome::NotChecked(why) => {
                    row.state = "notChecked".into();
                    row.reason = Some(why.clone());
                }
                Outcome::Findings(v) => {
                    row.state = "findings".into();
                    for f in v {
                        let ignored = ig.is_ignored(f);
                        if !ignored {
                            match f.severity {
                                Severity::Critical => st.critical_open += 1,
                                Severity::Warning => st.warning_open += 1,
                                Severity::Info => st.info_open += 1,
                            }
                        }
                        row.findings.push(OsIntegrityFinding {
                            severity: severity_str(f.severity).to_string(),
                            title: f.title.clone(),
                            detail: f.detail.clone(),
                            fingerprint: f.value_fingerprint.clone(),
                            manual: f.manual_steps.map(str::to_string),
                            ignored,
                        });
                    }
                }
            }
            st.rows.push(row);
        }
        st
    }

    pub fn set_ignored(
        &self,
        check: &str,
        fingerprint: &str,
        ignored: bool,
    ) -> Result<bool, String> {
        let mut ig = self.ignore.lock().unwrap_or_else(|e| e.into_inner());
        let before = ig.clone();
        if ignored {
            if !ig.add(check, fingerprint) {
                return Err("Unknown check or fingerprint.".to_string());
            }
        } else {
            ig.remove(check, fingerprint);
        }
        if *ig == before {
            return Ok(false);
        }
        if let Err(e) = ig.save(&self.ignore_file()) {
            *ig = before;
            AgentLog::warn_err("os-integrity: ignore list not saved", &e.to_string());
            return Err("The ignore list could not be saved.".to_string());
        }
        AgentLog::info(&format!(
            "os-integrity: {check} {}",
            if ignored {
                "ignored"
            } else {
                "no longer ignored"
            }
        ));
        Ok(true)
    }

    pub fn ignore_all(&self) -> Result<usize, String> {
        let rep = self
            .report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(report) = rep else {
            return Ok(0);
        };
        let mut ig = self.ignore.lock().unwrap_or_else(|e| e.into_inner());
        let before = ig.clone();
        let n = ig.add_all(&report);
        if let Err(e) = ig.save(&self.ignore_file()) {
            *ig = before;
            AgentLog::warn_err("os-integrity: ignore list not saved", &e.to_string());
            return Err("The ignore list could not be saved.".to_string());
        }
        AgentLog::info(&format!("os-integrity: ignore all ({n})"));
        Ok(n)
    }
}

pub fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "critical",
        Severity::Warning => "warning",
        Severity::Info => "info",
    }
}
