// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which verbs keep the app unlocked.

use br_core::CommandProcessor;

#[test]
fn only_history_reads_hold_the_ui_open() {
    let _why = br_testwhy::why!("N6/N7 (d9cd1f5): ui_busy held UI unlocked during model/update downloads and bench; holds_ui must cover history reads only (agents.md 5)");
    for line in ["export a.zip", "replay export 1 a.mp4", "chat send hi", "search cats", "describe send 3"] {
        assert!(CommandProcessor::holds_ui(line), "{line}");
    }
    for line in ["models download full", "update download", "update check", "bench full", "BENCH FULL"] {
        assert!(!CommandProcessor::holds_ui(line), "{line}");
    }
}
