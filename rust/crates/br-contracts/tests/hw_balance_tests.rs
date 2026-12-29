// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Memory budgets of the worker.

use br_contracts::hw_balance::{ram_budget_mb, ram_budget_now_mb};

#[test]
fn ram_budget_grows_with_the_pc_and_stays_inside_floor_and_ceiling() {
    let _why = br_testwhy::why!("documented: hardware balancer RAM budget scales with system RAM inside the 600 MB floor and 6144 MB cap (System Capabilities)");
    assert_eq!(600.0, ram_budget_mb(8192.0));
    assert_eq!(2560.0, ram_budget_mb(16384.0));
    assert_eq!(6144.0, ram_budget_mb(32768.0), "Full balancing stops at 6 GB");
    assert_eq!(6144.0, ram_budget_mb(65536.0));
    assert_eq!(600.0, ram_budget_mb(0.0));
}

#[test]
fn ram_budget_now_shrinks_when_free_memory_runs_low() {
    let _why = br_testwhy::why!("documented: live worker RAM budget shrinks to keep 15% free RAM headroom down to the 600 MB floor (System Capabilities)");
    let total = 16384.0;
    assert_eq!(2560.0, ram_budget_now_mb(total, 9000.0, 1000.0));
    let tight = ram_budget_now_mb(total, 2600.0, 1000.0);
    assert!((tight - (1000.0 + 2600.0 - 2457.6)).abs() < 0.01, "{tight}");
    assert_eq!(600.0, ram_budget_now_mb(total, 100.0, 100.0));
}
