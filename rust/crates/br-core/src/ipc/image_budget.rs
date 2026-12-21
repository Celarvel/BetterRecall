// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Image bytes sent out of BetterRecall in the last minute, shared by MCP image replies and Recall Gate screenshots.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const IMAGE_BYTES_PER_MINUTE: usize = 12 * 1024 * 1024;

static SENT: LazyLock<Mutex<VecDeque<(Instant, usize)>>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

pub struct ImageBudget;

impl ImageBudget {
    fn prune(q: &mut VecDeque<(Instant, usize)>, now: Instant) -> usize {
        while q.front().is_some_and(|(t, _)| now.duration_since(*t) >= Duration::from_secs(60)) {
            q.pop_front();
        }
        q.iter().map(|(_, n)| *n).sum()
    }

    pub fn note(bytes: usize) {
        if bytes == 0 {
            return;
        }
        let now = Instant::now();
        let mut q = SENT.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut q, now);
        q.push_back((now, bytes));
    }

    // PRIVACY: Recall Gate screenshots are refused once MCP and gate images together pass 12 MiB in a minute.
    pub fn try_take(bytes: usize) -> bool {
        let now = Instant::now();
        let mut q = SENT.lock().unwrap_or_else(|e| e.into_inner());
        let used = Self::prune(&mut q, now);
        if used.saturating_add(bytes) > IMAGE_BYTES_PER_MINUTE {
            return false;
        }
        q.push_back((now, bytes));
        true
    }
}
