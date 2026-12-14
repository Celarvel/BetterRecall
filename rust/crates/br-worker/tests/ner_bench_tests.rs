// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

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
    let _why = br_testwhy::why!("a32852b: NER benchmark measured memory before runs; measure must run warm-up plus 3 reads, check BENCH_SPANS, enforce headroom, and read memory after runs");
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
    assert_eq!(Some(400.0), row.mem_mb, "memory is read after the runs, not just after the load");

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

struct AmdFake {
    inner: Fake,
    reference: Option<Option<Vec<(i32, i32)>>>,
    first: Option<Vec<(i32, i32)>>,
}

impl NerBenchTarget for AmdFake {
    fn load(&mut self) -> Result<(), String> {
        self.inner.load()
    }

    fn find(&mut self, text: &str) -> Result<Vec<(i32, i32)>, String> {
        self.inner.find(text)
    }

    fn cpu_reference(&self) -> Option<Option<Vec<(i32, i32)>>> {
        self.reference.clone()
    }

    fn first_find(&mut self, spans: &[(i32, i32)]) {
        self.first = Some(spans.to_vec());
    }
}

#[test]
fn amd_ner_rows_must_find_the_same_entities_as_the_cpu() {
    let _why = br_testwhy::why!("documented: AMD experimental NER bench fails closed without CPU reference and rejects span mismatch against CPU (88d0161, agents.md 3.3)");
    use br_worker::models::ner::bench::{NO_CPU_REFERENCE, REFERENCE_MISMATCH};
    let private = || 0i64;
    let yes = || true;
    let input = NerBenchInput {
        private_mb: &private,
        headroom_ok: &yes,
    };
    let cpu_spans = Fake::finds_all().spans;

    let mut same = AmdFake {
        inner: Fake::finds_all(),
        reference: Some(Some(cpu_spans.iter().rev().copied().collect())),
        first: None,
    };
    let row = measure("full", "npu", &mut same, &input);
    assert!(row.ok, "{row:?}");
    assert_eq!(Some(cpu_spans.clone()), same.first);

    let mut extra = Fake::finds_all();
    extra.spans.push((0, 3));
    let mut differs = AmdFake {
        inner: extra,
        reference: Some(Some(cpu_spans.clone())),
        first: None,
    };
    let row = measure("full", "npu", &mut differs, &input);
    assert_eq!(Some(REFERENCE_MISMATCH), row.error.as_deref());
    assert!(differs.first.is_none());

    let mut alone = AmdFake {
        inner: Fake::finds_all(),
        reference: Some(None),
        first: None,
    };
    let row = measure("full", "gpu", &mut alone, &input);
    assert_eq!(Some(NO_CPU_REFERENCE), row.error.as_deref());
}
