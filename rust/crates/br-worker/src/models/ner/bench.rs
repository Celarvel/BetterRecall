// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! NER benchmark row: load, entity check on the bench sentence, median time and memory (0.4.6 O4).

use std::time::Instant;

use br_contracts::NerBenchRow;
use br_contracts::ner_models::{BENCH_SPANS, BENCH_TEXT, spans_found};

pub const NER_BENCH_RUNS: usize = 3;

pub const NO_CPU_REFERENCE: &str = "no CPU reference to check against";
pub const REFERENCE_MISMATCH: &str = "CPU reference check failed: entities differ";

pub trait NerBenchTarget {
    fn load(&mut self) -> Result<(), String>;
    fn find(&mut self, text: &str) -> Result<Vec<(i32, i32)>, String>;
    fn cpu_reference(&self) -> Option<Option<Vec<(i32, i32)>>> {
        None
    }
    fn first_find(&mut self, _spans: &[(i32, i32)]) {}
}

pub fn spans_match_reference(reference: Option<&[(i32, i32)]>, got: &[(i32, i32)]) -> Result<(), String> {
    let Some(reference) = reference else {
        return Err(NO_CPU_REFERENCE.to_string());
    };
    let mut a = reference.to_vec();
    let mut b = got.to_vec();
    a.sort_unstable();
    b.sort_unstable();
    if a == b {
        Ok(())
    } else {
        Err(REFERENCE_MISMATCH.to_string())
    }
}

pub struct NerBenchInput<'a> {
    pub private_mb: &'a dyn Fn() -> i64,
    pub headroom_ok: &'a dyn Fn() -> bool,
}

pub fn measure(
    precision: &str,
    device: &str,
    target: &mut dyn NerBenchTarget,
    input: &NerBenchInput<'_>,
) -> NerBenchRow {
    let mut row = NerBenchRow {
        precision: precision.to_string(),
        device: device.to_string(),
        ..Default::default()
    };
    let before = crate::memory::bench_before((input.private_mb)());
    if let Err(e) = target.load() {
        row.error = Some(e);
        return row;
    }
    row.mem_mb = Some(((input.private_mb)() - before).max(0) as f64);
    if !(input.headroom_ok)() {
        row.error = Some("not enough free memory".to_string());
        return row;
    }
    match target.find(BENCH_TEXT) {
        Ok(spans) if spans_found(BENCH_TEXT, &BENCH_SPANS, &spans) => {
            if let Some(reference) = target.cpu_reference()
                && let Err(e) = spans_match_reference(reference.as_deref(), &spans)
            {
                row.error = Some(e);
                return row;
            }
            target.first_find(&spans);
        }
        Ok(_) => {
            row.error = Some("entity check failed".to_string());
            return row;
        }
        Err(e) => {
            row.error = Some(e);
            return row;
        }
    }
    let mut times = Vec::with_capacity(NER_BENCH_RUNS);
    for _ in 0..NER_BENCH_RUNS {
        let t = Instant::now();
        if let Err(e) = target.find(BENCH_TEXT) {
            row.error = Some(e);
            return row;
        }
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    row.ms = (times[times.len() / 2] * 10.0).round() / 10.0;
    let after_runs = ((input.private_mb)() - before).max(0) as f64;
    row.mem_mb = Some(row.mem_mb.map_or(after_runs, |m| m.max(after_runs)));
    row.ok = true;
    row
}
