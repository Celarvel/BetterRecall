// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Shared harness for the black-box conformance tests: stages a built install layout and talks to
//! the real exes over their pipes.

pub mod agent;
pub mod worker;
