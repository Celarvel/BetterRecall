// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Shared harness for the black-box conformance tests: stages a built install layout and talks to
//! the real exes over their pipes. Replaces tests/BetterRecall.Agent.Conformance and
//! tests/BetterRecall.Worker.Tests (C#), removed in 0.4.3.

pub mod agent;
pub mod worker;
