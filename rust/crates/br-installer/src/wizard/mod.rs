// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Owner-drawn Fluent Setup wizard (plan 0.7.0 section 1).

pub mod dark;
pub mod fluent;
pub mod ids;
pub mod model;
pub mod tour;
pub mod tour_player;
pub mod ui;

pub use ui::run_wizard;
