// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! OCR benchmark rows from fake OCR backends.

use std::cell::Cell;

use br_contracts::ocr_models::{OcrModel, OcrPrecision};
use br_worker::models::image_pipeline::RgbImage;
use br_worker::models::ocr::bench::{
    OcrBenchId, OcrBenchInput, OcrBenchLoad, OcrBenchTarget, candidates, expected_text,
    languages_covered, measure,
};

struct Fake {
    present: bool,
    fail_load: bool,
    text: String,
    reads: usize,
    device: &'static str,
}

impl Fake {
    fn new(device: &'static str) -> Self {
        Self {
            present: true,
            fail_load: false,
            text: "hello world".to_string(),
            reads: 0,
            device,
        }
    }
}

impl OcrBenchTarget for Fake {
    fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
        if !self.present {
            return Err(OcrBenchLoad::Absent);
        }
        if self.fail_load {
            return Err(OcrBenchLoad::Failed("load failed".to_string()));
        }
        Ok(OcrBenchId {
            model: Some("lite".to_string()),
            precision: Some("int8".to_string()),
            device: self.device.to_string(),
        })
    }

    fn read(&mut self, _img: &RgbImage) -> Result<String, String> {
        self.reads += 1;
        std::thread::sleep(std::time::Duration::from_millis(2));
        Ok(self.text.clone())
    }
}

fn img() -> RgbImage {
    RgbImage {
        width: 4,
        height: 4,
        rgb: vec![255; 48],
    }
}

fn input<'a>(
    img: &'a RgbImage,
    private: &'a dyn Fn() -> i64,
    headroom: &'a dyn Fn() -> bool,
) -> OcrBenchInput<'a> {
    OcrBenchInput {
        samples: std::slice::from_ref(img),
        expected: Some("Hello world"),
        private_mb: private,
        headroom_ok: headroom,
        best_ms: Box::leak(Box::new(Cell::new(None))),
    }
}

#[test]
fn warm_up_over_ten_times_the_best_skips_the_runs() {
    let _why = br_testwhy::why!("bcec984: slow OCR candidates wasted bench time across all samples; warm-up over 10x best skips remaining samples and timed runs (45d28fd, O2e)");
    let private = || 0i64;
    let yes = || true;
    let image = img();
    let best = Cell::new(Some(0.1));
    let inp = OcrBenchInput {
        samples: std::slice::from_ref(&image),
        expected: Some("Hello world"),
        private_mb: &private,
        headroom_ok: &yes,
        best_ms: &best,
    };
    let mut slow = Fake::new("cpu");
    let r = measure("br", true, &mut slow, &inp).unwrap();
    assert_eq!(1, slow.reads, "warm-up only");
    assert!(r.ok && r.error.as_deref() == Some(br_worker::models::ocr::bench::OCR_TOO_SLOW));
    let unset = Cell::new(None);
    let fresh = OcrBenchInput { best_ms: &unset, ..inp };
    let mut first = Fake::new("cpu");
    let r = measure("br", true, &mut first, &fresh).unwrap();
    assert_eq!(4, first.reads);
    assert_eq!(Some(r.ms), unset.get().map(|v| (v * 10.0).round() / 10.0));
    let three = [img(), img(), img()];
    let many = OcrBenchInput { samples: &three, ..inp };
    let mut slow_many = Fake::new("cpu");
    let r = measure("br", true, &mut slow_many, &many).unwrap();
    assert_eq!(1, slow_many.reads, "a slow first sample stops before the other samples");
    assert_eq!(Some(br_worker::models::ocr::bench::OCR_TOO_SLOW), r.error.as_deref());
}

#[test]
fn bench_samples_add_small_text_and_jpeg() {
    let _why = br_testwhy::why!("d0599c3: OCR bench needs 4 realistic samples (3 at 1280x720 incl. JPEG plus 1920x1080 full-HD text) so timing reflects real screens (45d28fd, O2e)");
    let s = br_worker::models::ocr::bench::ocr_bench_samples().expect("samples");
    assert_eq!(4, s.len());
    assert!(s[..3].iter().all(|i| (i.width, i.height) == (1280, 720)));
    assert_eq!((1920, 1080), (s[3].width, s[3].height), "a full-HD screen of text is timed too");
    assert_ne!(s[0].rgb, s[2].rgb, "the JPEG sample differs from the clean one");
}

struct BySize(usize);

impl OcrBenchTarget for BySize {
    fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
        Ok(OcrBenchId {
            model: Some("lite".to_string()),
            precision: Some("fp32".to_string()),
            device: "igpu".to_string(),
        })
    }

    fn read(&mut self, img: &RgbImage) -> Result<String, String> {
        self.0 += 1;
        std::thread::sleep(std::time::Duration::from_millis(if img.width > 4 { 40 } else { 2 }));
        Ok("hello world".to_string())
    }
}

#[test]
fn row_time_is_the_slowest_sample_not_the_average() {
    let _why = br_testwhy::why!("d0599c3: averaging OCR bench samples hid full-HD latency; row time must equal the slowest sample across warm-up + 3 runs");
    let private = || 0i64;
    let yes = || true;
    let small = img();
    let screen = RgbImage {
        width: 8,
        height: 4,
        rgb: vec![255; 96],
    };
    let samples = [small.clone(), small.clone(), small, screen];
    let unset = Cell::new(None);
    let inp = OcrBenchInput {
        samples: &samples,
        expected: Some("Hello world"),
        private_mb: &private,
        headroom_ok: &yes,
        best_ms: &unset,
    };
    let mut t = BySize(0);
    let r = measure("br", true, &mut t, &inp).unwrap();
    assert!(r.ok && r.error.is_none());
    assert_eq!(4 + 4 * 3, t.0);
    assert!(r.ms >= 40.0, "the full screen sets the time per capture: {}", r.ms);
}

#[test]
fn bench_fills_both_rows_with_fake_backends() {
    let _why = br_testwhy::why!("documented: O1/O2 (56c27fd) OCR bench runs warm-up + 3 timed reads for BetterRecall and Windows OCR and records memory and ms (agents.md 3.3)");
    let mem = Cell::new(1_000i64);
    let private = || {
        let v = mem.get();
        mem.set(v + 250);
        v
    };
    let yes = || true;
    let image = img();
    let inp = input(&image, &private, &yes);
    let mut br = Fake::new("cpu");
    let mut win = Fake::new("cpu");
    let rows: Vec<_> = [
        measure("br", true, &mut br, &inp),
        measure("windows", true, &mut win, &inp),
    ]
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(2, rows.len());
    assert_eq!(4, br.reads);
    assert_eq!(4, win.reads);
    assert!(rows.iter().all(|r| r.ok && r.ms >= 1.0), "{rows:?}");
    assert_eq!(Some(250.0), rows[0].mem_mb);
    assert_eq!(Some("int8"), rows[0].precision.as_deref());
    assert_eq!("windows", rows[1].engine);
}

#[test]
fn no_windows_pack_gives_no_windows_row() {
    let _why = br_testwhy::why!("documented: O1/O2 (56c27fd) absent Windows OCR language pack produces no Windows bench row and zero reads (agents.md 3.3)");
    let private = || 0i64;
    let yes = || true;
    let image = img();
    let mut win = Fake::new("cpu");
    win.present = false;
    assert!(measure("windows", true, &mut win, &input(&image, &private, &yes)).is_none());
    assert_eq!(0, win.reads);
}

#[test]
fn failed_load_wrong_text_and_low_memory_fail_the_row() {
    let _why = br_testwhy::why!("documented: O1/O2 (56c27fd) OCR bench fails rows on load error, garbled text mismatch, or low memory headroom without running reads (agents.md 3.3)");
    let private = || 0i64;
    let yes = || true;
    let no = || false;
    let image = img();
    let mut br = Fake::new("igpu");
    br.fail_load = true;
    let r = measure("br", true, &mut br, &input(&image, &private, &yes)).unwrap();
    assert!(!r.ok);
    assert_eq!(Some("load failed"), r.error.as_deref());
    let mut garbled = Fake::new("igpu");
    garbled.text = "xx".to_string();
    let r = measure("br", true, &mut garbled, &input(&image, &private, &yes)).unwrap();
    assert!(!r.ok && r.error.as_deref().is_some_and(|e| e.starts_with("text check failed")));
    let mut tight = Fake::new("cpu");
    let r = measure("br", true, &mut tight, &input(&image, &private, &no)).unwrap();
    assert_eq!(Some("not enough free memory"), r.error.as_deref());
    assert_eq!(0, tight.reads);
}

#[test]
fn candidates_cover_both_families_on_every_device() {
    let _why = br_testwhy::why!("bcec984: OCR bench must order cheapest CPU candidates first (lite int8, lite fp32, medium int8, medium fp32) and exclude unsupported device precisions");
    let all = candidates(|_| true);
    let has = |d: &str, m: OcrModel, p: OcrPrecision| {
        all.iter().any(|c| c.device == d && c.model == m && c.precision == p)
    };
    assert!(has("cpu", OcrModel::Lite, OcrPrecision::Int8));
    assert!(has("cpu", OcrModel::Medium, OcrPrecision::Fp32), "Full fp32 on the CPU is measured too");
    assert!(!has("cpu", OcrModel::Medium, OcrPrecision::Fp16));
    assert!(has("igpu", OcrModel::Medium, OcrPrecision::Fp16));
    assert!(!has("npu", OcrModel::Lite, OcrPrecision::Int8));
    let cpu: Vec<(OcrModel, OcrPrecision)> =
        all.iter().filter(|c| c.device == "cpu").map(|c| (c.model, c.precision)).collect();
    assert_eq!(
        vec![
            (OcrModel::Lite, OcrPrecision::Int8),
            (OcrModel::Lite, OcrPrecision::Fp32),
            (OcrModel::Medium, OcrPrecision::Int8),
            (OcrModel::Medium, OcrPrecision::Fp32),
        ],
        cpu,
        "cheapest first, so a slow candidate stops after one read"
    );
    let lite_only = candidates(|f| f.starts_with("rec-br-lite"));
    assert!(lite_only.iter().all(|c| c.model == OcrModel::Lite));
}

#[test]
fn languages_are_covered_only_when_every_code_has_a_pack() {
    let _why = br_testwhy::why!("documented: O1/O2 (56c27fd) Windows OCR covers user languages only when every non-empty language code has an installed pack (agents.md 3.3)");
    let codes = vec!["en-US".to_string(), "vi-VN".to_string()];
    assert!(languages_covered(&codes, |_| true));
    assert!(!languages_covered(&codes, |c| c == "en-US"));
    assert!(!languages_covered(&[], |_| true));
}

#[test]
fn bench_text_image_is_screen_sized() {
    let _why = br_testwhy::why!("documented: O1/O2 (56c27fd) OCR bench GDI reference image is 1280x720 with rendered dark text matching expected_text (agents.md 3.3)");
    let img = br_worker::models::ocr::bench::ocr_bench_image().expect("gdi text image");
    assert_eq!((1280, 720), (img.width, img.height));
    let dark = img.rgb.chunks(3).filter(|p| p[0] < 128).count();
    assert!(dark > 1_000 && dark < 200_000, "{dark}");
    assert!(expected_text().contains("Quarterly report"));
}

struct AmdFake {
    text: String,
    reference: Option<Option<String>>,
    first: Option<String>,
}

impl OcrBenchTarget for AmdFake {
    fn load(&mut self) -> Result<OcrBenchId, OcrBenchLoad> {
        Ok(OcrBenchId {
            model: Some("medium".to_string()),
            precision: Some("fp16".to_string()),
            device: "npu".to_string(),
        })
    }

    fn read(&mut self, _img: &RgbImage) -> Result<String, String> {
        Ok(self.text.clone())
    }

    fn cpu_reference(&self) -> Option<Option<String>> {
        self.reference.clone()
    }

    fn first_read(&mut self, text: &str) {
        self.first = Some(text.to_string());
    }
}

#[test]
fn amd_rows_must_match_the_cpu_reference_text() {
    let _why = br_testwhy::why!("documented: AMD experimental OCR bench fails closed without CPU reference and rejects text mismatch against CPU (88d0161, agents.md 3.3)");
    use br_worker::models::ocr::bench::NO_CPU_REFERENCE;
    let private = || 0i64;
    let yes = || true;
    let image = img();
    let inp = OcrBenchInput {
        expected: None,
        ..input(&image, &private, &yes)
    };
    let amd = |text: &str, reference: Option<&str>| AmdFake {
        text: text.to_string(),
        reference: Some(reference.map(str::to_string)),
        first: None,
    };

    let mut same = amd("Quarterly report 2026", Some("Quarterly report 2026"));
    let r = measure("br", true, &mut same, &inp).unwrap();
    assert!(r.ok && r.error.is_none(), "{r:?}");
    assert_eq!(Some("Quarterly report 2026"), same.first.as_deref());

    let mut wrong = amd("Qxxxxxxxx rxxxxx 2026", Some("Quarterly report 2026"));
    let r = measure("br", true, &mut wrong, &inp).unwrap();
    assert!(!r.ok);
    assert!(r.error.as_deref().unwrap().starts_with("CPU reference check failed"), "{r:?}");
    assert!(wrong.first.is_none());

    let mut alone = amd("Quarterly report 2026", None);
    let r = measure("br", true, &mut alone, &inp).unwrap();
    assert!(!r.ok);
    assert_eq!(Some(NO_CPU_REFERENCE), r.error.as_deref());

    let mut cpu = Fake::new("cpu");
    let r = measure("br", true, &mut cpu, &inp).unwrap();
    assert!(r.ok, "rows that are not AMD need no reference: {r:?}");
}
