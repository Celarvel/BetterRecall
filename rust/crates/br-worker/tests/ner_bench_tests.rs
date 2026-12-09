// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! NER benchmark rows from fake detectors.

use br_contracts::ner_models::{BENCH_SPANS, BENCH_TEXT};
use br_worker::models::ner::bench::{NerBenchInput, NerBenchTarget, measure};

struct Fake {
    fail_load: bool,
    spans: Vec<(i32, i32)>,
    calls: usize,
}

impl Fake {
    fn finds_all() -> Self {
        let spans = BENCH_SPANS
            .iter()
            .map(|w| (BENCH_TEXT.find(w).unwrap() as i32, w.len() as i32))
            .collect();
        Self {
            fail_load: false,
            spans,
            calls: 0,
        }
    }
}

impl NerBenchTarget for Fake {
    fn load(&mut self) -> Result<(), String> {
        if self.fail_load {
            Err("load failed".to_string())
        } else {
            Ok(())
        }
    }

    fn find(&mut self, _text: &str) -> Result<Vec<(i32, i32)>, String> {
        self.calls += 1;
        Ok(self.spans.clone())
    }
}

#[test]
fn ner_rows_measure_check_entities_and_fail_cleanly() {
    let mem = std::cell::Cell::new(10i64);
    let private = || {
        let v = mem.get();
        mem.set(v + 200);
        v
    };
    let yes = || true;
    let no = || false;
    let input = NerBenchInput {
        private_mb: &private,
        headroom_ok: &yes,
    };
    let mut good = Fake::finds_all();
    let row = measure("int8", "cpu", &mut good, &input);
    assert!(row.ok, "{row:?}");
    assert_eq!(4, good.calls);
    assert_eq!(Some(200.0), row.mem_mb);

    let mut blind = Fake::finds_all();
    blind.spans.clear();
    let row = measure("full", "igpu", &mut blind, &input);
    assert_eq!(Some("entity check failed"), row.error.as_deref());

    let mut broken = Fake::finds_all();
    broken.fail_load = true;
    assert_eq!(Some("load failed"), measure("full", "gpu", &mut broken, &input).error.as_deref());

    let tight = NerBenchInput {
        private_mb: &private,
        headroom_ok: &no,
    };
    let mut fake = Fake::finds_all();
    let row = measure("full", "cpu", &mut fake, &tight);
    assert_eq!(Some("not enough free memory"), row.error.as_deref());
    assert_eq!(0, fake.calls);
}
