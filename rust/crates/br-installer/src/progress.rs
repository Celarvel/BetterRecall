// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Progress reporting and cooperative cancellation for install, modify, and uninstall.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Step {
    Verifying = 1,
    Extracting = 2,
    Closing = 3,
    Swapping = 4,
    Registering = 5,
    SavingSettings = 6,
    Unregistering = 7,
    RemovingFiles = 8,
    DeletingData = 9,
    Done = 10,
    DownloadingModels = 11,
    RemovingModels = 12,
    CheckingSpeed = 13,
    StagingModels = 14,
}

impl Step {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Verifying),
            2 => Some(Self::Extracting),
            3 => Some(Self::Closing),
            4 => Some(Self::Swapping),
            5 => Some(Self::Registering),
            6 => Some(Self::SavingSettings),
            7 => Some(Self::Unregistering),
            8 => Some(Self::RemovingFiles),
            9 => Some(Self::DeletingData),
            10 => Some(Self::Done),
            11 => Some(Self::DownloadingModels),
            12 => Some(Self::RemovingModels),
            13 => Some(Self::CheckingSpeed),
            14 => Some(Self::StagingModels),
            _ => None,
        }
    }
}

pub trait Progress {
    fn step(&self, step: Step);
    fn bytes(&self, done: u64, total: u64);
    fn cancelled(&self) -> bool;
    fn commit(&self) -> bool {
        !self.cancelled()
    }
    fn speed_checked(&self, _check: &crate::hwcheck::SpeedCheck) {}
    fn stop_models_requested(&self) -> bool {
        self.cancelled()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Cancel,
    StopDownload,
    Ignored,
}

// LOCK: phase transitions once under SeqCst from OPEN to COMMITTED or CANCELLED; commit is the point of no return.
#[derive(Debug, Default)]
pub struct CancelGate {
    phase: std::sync::atomic::AtomicU8,
    stop_models: std::sync::atomic::AtomicBool,
    downloading: std::sync::atomic::AtomicBool,
}

const GATE_OPEN: u8 = 0;
const GATE_COMMITTED: u8 = 1;
const GATE_CANCELLED: u8 = 2;

impl CancelGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn press(&self) -> Press {
        use std::sync::atomic::Ordering::SeqCst;
        if self.downloading.load(SeqCst) {
            self.stop_models.store(true, SeqCst);
            return Press::StopDownload;
        }
        match self
            .phase
            .compare_exchange(GATE_OPEN, GATE_CANCELLED, SeqCst, SeqCst)
        {
            Ok(_) | Err(GATE_CANCELLED) => Press::Cancel,
            Err(_) => Press::Ignored,
        }
    }

    pub fn commit(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        matches!(
            self.phase
                .compare_exchange(GATE_OPEN, GATE_COMMITTED, SeqCst, SeqCst),
            Ok(_) | Err(GATE_COMMITTED)
        )
    }

    pub fn cancelled(&self) -> bool {
        self.phase.load(std::sync::atomic::Ordering::SeqCst) == GATE_CANCELLED
    }

    pub fn stop_models_requested(&self) -> bool {
        self.stop_models.load(std::sync::atomic::Ordering::SeqCst) || self.cancelled()
    }

    pub fn on_step(&self, step: Step) {
        self.downloading.store(
            matches!(step, Step::DownloadingModels | Step::CheckingSpeed),
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl Progress for NoProgress {
    fn step(&self, _step: Step) {}

    fn bytes(&self, _done: u64, _total: u64) {}

    fn cancelled(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_before_commit_aborts() {
        let _why = br_testwhy::why!("c6eec8e (C1, X1): Cancel before swap must abort commit so swap cannot run after Cancel (LOCK progress.rs:65)");
        let g = CancelGate::new();
        assert_eq!(g.press(), Press::Cancel);
        assert!(g.cancelled());
        assert!(!g.commit());
        assert!(g.stop_models_requested());
    }

    #[test]
    fn cancel_after_commit_is_ignored() {
        let _why = br_testwhy::why!("c6eec8e (C1, X1): once worker commits point of no return, Cancel must be ignored without cancelling or stopping models (LOCK progress.rs:65)");
        let g = CancelGate::new();
        assert!(g.commit());
        assert_eq!(g.press(), Press::Ignored);
        assert!(!g.cancelled());
        assert!(!g.stop_models_requested());
        assert!(g.commit());
    }

    #[test]
    fn press_while_downloading_stops_models_only() {
        let _why = br_testwhy::why!("c6eec8e (C1, X2): Stop download must only stop models during DownloadingModels and revert to Ignored once download finishes");
        let g = CancelGate::new();
        assert!(g.commit());
        g.on_step(Step::DownloadingModels);
        assert_eq!(g.press(), Press::StopDownload);
        assert!(g.stop_models_requested());
        assert!(!g.cancelled());
        g.on_step(Step::Closing);
        assert_eq!(g.press(), Press::Ignored);
    }

    #[test]
    fn press_while_checking_speed_skips_only_the_check() {
        let _why = br_testwhy::why!("8d46ade (C2): stage 2 speed check had no skip path; pressing Skip during CheckingSpeed sets stop_models without failing install");
        let g = CancelGate::new();
        assert!(g.commit());
        g.on_step(Step::CheckingSpeed);
        assert_eq!(g.press(), Press::StopDownload);
        assert!(g.stop_models_requested());
        assert!(!g.cancelled());
    }
}
