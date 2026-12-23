// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Writes which graphics adapter draws the window, and which ones failed, to the UI log.

use log::{LevelFilter, Metadata, Record};

struct GraphicsLog;

fn wanted(target: &str) -> bool {
    target == "gpui_ce_windows::directx_devices"
}

impl log::Log for GraphicsLog {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // PRIVACY: gpui logs input, clipboard and paths elsewhere; only the module that picks the adapter gets into the log.
        metadata.level() <= LevelFilter::Info && wanted(metadata.target())
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!("graphics: {}", record.args());
        match record.level() {
            log::Level::Error | log::Level::Warn => br_core::Log::warn(&line),
            _ => br_core::Log::info(&line),
        }
    }

    fn flush(&self) {}
}

pub fn install() {
    if log::set_logger(&GraphicsLog).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_adapter_module_reaches_the_log() {
        let _why = br_testwhy::why!("D-6: the log did not say which graphics adapter draws the window; its module is logged, every other gpui line stays out");
        let enabled = |target: &str, level| {
            log::Log::enabled(&GraphicsLog, &Metadata::builder().target(target).level(level).build())
        };
        assert!(enabled("gpui_ce_windows::directx_devices", log::Level::Info));
        assert!(!enabled("gpui_ce_windows::directx_devices", log::Level::Debug));
        assert!(!enabled("gpui_ce_windows::clipboard", log::Level::Error));
        assert!(!enabled("gpui", log::Level::Warn));
    }
}
