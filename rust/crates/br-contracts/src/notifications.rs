// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.7.0 notification catalog (plan section 23): every Windows notification BetterRecall can send,
//! with a stable id for `notifications.muted`, and the quiet-during-full-screen decision.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Notification {
    CapturePaused,
    CaptureStalled,
    ReplaySaved,
    ReplayFailed,
    Privacy,
    OcrDropped,
    FallbackCapture,
    FallbackOcr,
    FallbackWhisper,
    FallbackDevice,
    FallbackOther,
    RecallGate,
    Panic,
    DeveloperMode,
    SecurityUpdate,
    ModelUpdate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationDef {
    pub kind: Notification,
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

const fn n(
    kind: Notification,
    id: &'static str,
    label: &'static str,
    description: &'static str,
) -> NotificationDef {
    NotificationDef { kind, id, label, description }
}

pub const NOTIFICATIONS: &[NotificationDef] = &[
    n(Notification::CapturePaused, "capturePaused", "Capture paused", "Capture paused because the disk is almost full or the storage limit was reached."),
    n(Notification::CaptureStalled, "captureStalled", "Screen capture stopped", "Windows stopped giving BetterRecall screen images."),
    n(Notification::ReplaySaved, "replaySaved", "Replay saved", "An instant replay was saved. Instant replay > Notify after saving must also be on."),
    n(Notification::ReplayFailed, "replayFailed", "Replay not saved", "An instant replay could not be saved."),
    n(Notification::Privacy, "privacy", "Privacy restored or changed", "Privacy settings were changed outside BetterRecall and restored, or privacy protection was lowered."),
    n(Notification::OcrDropped, "ocrDropped", "New screens dropped", "Text recognition keeps failing, so new screens are not saved."),
    n(Notification::FallbackCapture, "fallbackCapture", "Fallback: screen capture", "Windows screen capture stands in for desktop duplication."),
    n(Notification::FallbackOcr, "fallbackOcr", "Fallback: text recognition", "Windows OCR stands in for BetterRecall OCR."),
    n(Notification::FallbackWhisper, "fallbackWhisper", "Fallback: speech to text", "The speech model won't load, so audio is not turned into text."),
    n(Notification::FallbackDevice, "fallbackDevice", "Fallback: graphics device", "An AI model kept failing on a device and now runs on another one."),
    n(Notification::FallbackOther, "fallbackOther", "Fallback: other", "Another part of BetterRecall keeps failing and runs on a fallback."),
    n(Notification::RecallGate, "recallGate", "Recall Gate", "Rule notify steps, rules restored or set aside, blocked steps and rules waiting for unlock."),
    n(Notification::Panic, "panic", "Panic shortcut", "What the panic shortcut did."),
    n(Notification::DeveloperMode, "developerMode", "Developer Mode", "Developer Mode was turned on or off."),
    n(Notification::SecurityUpdate, "securityUpdate", "Security update", "An update that replaces a withdrawn signing key is downloading on a metered connection."),
    n(Notification::ModelUpdate, "modelUpdate", "New AI models", "An automatic update downloads new AI models. They replace the old ones."),
];

impl Notification {
    pub fn def(self) -> &'static NotificationDef {
        NOTIFICATIONS
            .iter()
            .find(|d| d.kind == self)
            .unwrap_or(&NOTIFICATIONS[NOTIFICATIONS.len() - 1])
    }

    pub fn id(self) -> &'static str {
        self.def().id
    }

    pub fn for_fallback(component: &str) -> Self {
        match component {
            "capture-wgc" => Self::FallbackCapture,
            "ocr-windows" => Self::FallbackOcr,
            "whisper-off" => Self::FallbackWhisper,
            c if c.starts_with("device-") => Self::FallbackDevice,
            _ => Self::FallbackOther,
        }
    }
}

pub fn notification_def(id: &str) -> Option<&'static NotificationDef> {
    NOTIFICATIONS.iter().find(|d| d.id == id)
}

pub const MUTED_MAX: usize = 64;

pub const GUARDED_IDS: &[&str] = &["privacy", "developerMode", "recallGate"];

pub fn decide_for(s: &NotificationsSettings, n: Notification, fullscreen_now: bool) -> NotifyDecision {
    decide(s, n, fullscreen_now && n != Notification::Panic)
}

pub fn valid_muted_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationsSettings {
    pub muted: Vec<String>,
    pub quiet_fullscreen: bool,
}

impl Default for NotificationsSettings {
    fn default() -> Self {
        Self { muted: Vec::new(), quiet_fullscreen: true }
    }
}

impl NotificationsSettings {
    pub fn is_on(&self, n: Notification) -> bool {
        self.id_on(n.id())
    }

    pub fn id_on(&self, id: &str) -> bool {
        !self.muted.iter().any(|m| m == id)
    }

    pub fn set_on(&mut self, id: &str, on: bool) {
        self.muted.retain(|m| m != id);
        if !on {
            self.muted.push(id.to_string());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyDecision {
    Show,
    Muted,
    Held,
}

pub fn decide(s: &NotificationsSettings, n: Notification, fullscreen_now: bool) -> NotifyDecision {
    if !s.is_on(n) {
        NotifyDecision::Muted
    } else if s.quiet_fullscreen && fullscreen_now {
        NotifyDecision::Held
    } else {
        NotifyDecision::Show
    }
}

pub fn held_summary(held: u32) -> Option<(&'static str, String)> {
    match held {
        0 => None,
        1 => Some(("BetterRecall", "1 notification while you were in full screen or presentation mode. Open BetterRecall to see it.".to_string())),
        n => Some(("BetterRecall", format!("{n} notifications while you were in full screen or presentation mode. Open BetterRecall to see them."))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(n: Notification) -> bool {
        match n {
            Notification::CapturePaused
            | Notification::CaptureStalled
            | Notification::ReplaySaved
            | Notification::ReplayFailed
            | Notification::Privacy
            | Notification::OcrDropped
            | Notification::FallbackCapture
            | Notification::FallbackOcr
            | Notification::FallbackWhisper
            | Notification::FallbackDevice
            | Notification::FallbackOther
            | Notification::RecallGate
            | Notification::Panic
            | Notification::DeveloperMode
            | Notification::SecurityUpdate
            | Notification::ModelUpdate => NOTIFICATIONS.iter().filter(|d| d.kind == n).count() == 1,
        }
    }

    #[test]
    fn every_notification_kind_has_one_stable_id() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: every notification sender picks a Notification kind; each kind has exactly one catalog entry with a unique valid id (switch id guard)");
        for d in NOTIFICATIONS {
            assert!(listed(d.kind), "{} listed twice or missing", d.id);
            assert_eq!(d.id, d.kind.id());
            assert!(valid_muted_id(d.id), "{}", d.id);
            assert_eq!(1, NOTIFICATIONS.iter().filter(|o| o.id == d.id).count(), "{}", d.id);
        }
    }

    #[test]
    fn muted_held_and_shown_decisions() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: muted id = no notification; quietFullscreen on + full screen = held; missing settings = all on, quiet on");
        let s: NotificationsSettings = serde_json::from_str("{}").unwrap();
        assert!(s.quiet_fullscreen && s.muted.is_empty());
        assert_eq!(NotifyDecision::Show, decide(&s, Notification::Privacy, false));
        assert_eq!(NotifyDecision::Held, decide(&s, Notification::Privacy, true));
        let mut m = s.clone();
        m.set_on("privacy", false);
        assert_eq!(NotifyDecision::Muted, decide(&m, Notification::Privacy, true));
        assert_eq!(NotifyDecision::Show, decide(&m, Notification::Panic, false));
        m.set_on("privacy", true);
        assert!(m.muted.is_empty());
        m.quiet_fullscreen = false;
        assert_eq!(NotifyDecision::Show, decide(&m, Notification::RecallGate, true));
        assert_eq!(None, held_summary(0));
        assert!(held_summary(3).unwrap().1.starts_with("3 notifications while you were in full screen"));
        assert_eq!(Notification::FallbackDevice, Notification::for_fallback("device-ocr"));
        assert_eq!(Notification::FallbackOther, Notification::for_fallback("something-new"));
    }

    #[test]
    fn panic_feedback_is_never_held() {
        let _why = br_testwhy::why!("s23 verified 2026-12-21: panic shortcut feedback shows during full screen (time-limited instruction) but still honours its mute switch");
        let s = NotificationsSettings::default();
        assert_eq!(NotifyDecision::Show, decide_for(&s, Notification::Panic, true));
        assert_eq!(NotifyDecision::Held, decide_for(&s, Notification::Privacy, true));
        let mut m = NotificationsSettings::default();
        m.set_on("panic", false);
        assert_eq!(NotifyDecision::Muted, decide_for(&m, Notification::Panic, true));
    }
}
