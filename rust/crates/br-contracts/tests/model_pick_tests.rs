// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The memory that has to stay free.

use br_contracts::model_pick::headroom_ok;

#[test]
fn headroom_is_the_larger_of_1_5_gb_and_15_percent() {
    let _why = br_testwhy::why!("documented: model pick memory headroom threshold is max(1536 MB, 15% RAM) (agents.md 3.5)");
    assert!(headroom_ok(2_000.0, 8_000.0));
    assert!(!headroom_ok(1_400.0, 8_000.0));
    assert!(!headroom_ok(4_000.0, 32_768.0));
    assert!(headroom_ok(5_000.0, 32_768.0));
    assert!(headroom_ok(0.0, 0.0));
}
