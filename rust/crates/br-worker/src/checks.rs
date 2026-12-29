// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The built-in test pages of the AI models, what each model answered on the processor, and how far a
//! device may be off. Pages and answers come from `Scripts/make_model_checks.py`.

use std::sync::LazyLock;

use br_contracts::ModelSetup;
use br_contracts::model_pick::char_error_rate;
use br_contracts::whisper_models::transcript_error;
use serde::{Deserialize, Serialize};

use crate::models::image_pipeline::RgbImage;

const MIXED: &[u8] = include_bytes!("checks/mixed.webp");
const TABLE: &[u8] = include_bytes!("checks/table.webp");
const DARK: &[u8] = include_bytes!("checks/dark.webp");
const PICTURE: &[u8] = include_bytes!("checks/picture.webp");
const SHAPES: &[u8] = include_bytes!("checks/shapes.webp");

pub const SEARCH_TEXT: &str = "Stock list of the northern stores, bảng doanh thu tháng mười hai, Größere Bestellungen prüfen";
pub const NAME_LINES: [&str; 4] = [
    "Please call Maria Gonzalez at maria.gonzalez@example.com about the March invoice.",
    "The storage room opens at 8:30. Please bring the grey boxes to shelf 14.",
    "Anh Nguyễn Văn Bình ở số 12 đường Hoa Mai, điện thoại 0900 000 000.",
    "Frau Petra Schneider, Gartenweg 5, 01234 Musterstadt, geboren am 03.04.1985",
];

pub const MAX_TEXT_ERROR: f64 = 0.02;
pub const MIN_SIMILARITY: f64 = 0.999;
pub const MAX_SCORE_OFF: f64 = 0.05;
pub const MAX_SPEECH_ERROR: f64 = 0.10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Answer {
    Text(Vec<String>),
    Vectors { vectors: Vec<String>, scores: Vec<Score> },
    Scores(Vec<Score>),
    Spans(Vec<Vec<(i32, i32, String)>>),
    Speech(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Score(pub f64, pub f64, pub bool);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    pub model_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    pub answer: Answer,
}

#[cfg(debug_assertions)]
impl Answer {
    pub fn spoiled(self) -> Self {
        match self {
            Self::Text(pages) => Self::Text(pages.iter().map(|p| p.replace('e', "c")).collect()),
            Self::Vectors { vectors, scores } => {
                let shift = |v: String| v.replace('0', "2");
                Self::Vectors { vectors: vectors.into_iter().map(shift).collect(), scores }
            }
            Self::Scores(s) => Self::Scores(s.iter().map(|_| Score(0.0, 0.0, false)).collect()),
            Self::Spans(s) => Self::Spans(vec![Vec::new(); s.len()]),
            Self::Speech(_) => Self::Speech(String::new()),
        }
    }
}

impl Known {
    pub fn of(setup: &ModelSetup, answer: Answer) -> Self {
        Self {
            model: setup.model.clone(),
            variant: setup.variant.clone(),
            model_hash: setup.model_hash.clone(),
            precision: setup.precision.clone(),
            answer,
        }
    }

    fn is_of(&self, setup: &ModelSetup) -> bool {
        self.model == setup.model && self.variant == setup.variant && self.model_hash == setup.model_hash
    }

    #[cfg(debug_assertions)]
    pub fn is_for(&self, setup: &ModelSetup) -> bool {
        self.is_of(setup) && self.precision == setup.precision
    }
}

static KNOWN: LazyLock<Vec<Known>> =
    LazyLock::new(|| serde_json::from_str(include_str!("checks/results.json")).unwrap_or_default());

pub fn known_answer(setup: &ModelSetup) -> Option<&'static Answer> {
    let of = |precision: Option<&str>| {
        KNOWN.iter().find(|k| k.is_of(setup) && k.precision.as_deref() == precision)
    };
    let own = setup.precision.as_deref();
    of(own).or_else(|| of(Some("fp32")).filter(|_| own == Some("fp16"))).map(|k| &k.answer)
}

fn page(bytes: &[u8]) -> RgbImage {
    let im = image::load_from_memory_with_format(bytes, image::ImageFormat::WebP)
        .expect("a built-in page")
        .into_rgb8();
    RgbImage {
        width: im.width() as i32,
        height: im.height() as i32,
        rgb: im.into_raw(),
    }
}

pub fn text_pages(all: bool) -> Vec<RgbImage> {
    let pages: &[&[u8]] = if all { &[MIXED, TABLE, DARK] } else { &[MIXED] };
    pages.iter().map(|p| page(p)).collect()
}

pub fn filter_pages() -> Vec<RgbImage> {
    vec![page(SHAPES), page(PICTURE)]
}

pub fn search_pages(all: bool) -> Vec<RgbImage> {
    let pages: &[&[u8]] = if all { &[SHAPES, MIXED] } else { &[SHAPES] };
    pages.iter().map(|p| page(p)).collect()
}

pub fn compact(v: &[f32]) -> String {
    let top = v.iter().fold(0.0f32, |m, x| m.max(x.abs())).max(f32::MIN_POSITIVE);
    v.iter().map(|x| format!("{:02x}", (x / top * f32::from(i8::MAX)).round() as i8)).collect()
}

fn similarity(a: &str, b: &str) -> f64 {
    let numbers = |s: &str| -> Vec<f64> {
        s.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
            .map(|b| f64::from(b as i8))
            .collect()
    };
    let (a, b) = (numbers(a), numbers(b));
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
    let size = (dot(&a, &a) * dot(&b, &b)).sqrt();
    if a.len() != b.len() || size == 0.0 { 0.0 } else { dot(&a, &b) / size }
}

fn compare_scores(want: &[Score], got: &[Score], same_decision: bool) -> Result<String, String> {
    let mut worst = 0.0f64;
    for (w, g) in want.iter().zip(got) {
        let off = (w.0 - g.0).abs().max((w.1 - g.1).abs());
        if same_decision && w.2 != g.2 {
            return Err(format!("the filter decides differently (scores {:.2} and {:.2} instead of {:.2} and {:.2})", g.0, g.1, w.0, w.1));
        }
        if off.is_nan() || off > MAX_SCORE_OFF {
            return Err(format!("filter score off by {off:.3}"));
        }
        worst = worst.max(off);
    }
    Ok(format!("filter score off by {worst:.4}"))
}

pub fn compare(want: &Answer, got: &Answer) -> Result<String, String> {
    match (want, got) {
        (Answer::Text(w), Answer::Text(g)) => {
            let mut worst = 0.0f64;
            for (w, g) in w.iter().zip(g) {
                worst = worst.max(char_error_rate(w, g));
            }
            let line = format!("{:.2} % other characters", worst * 100.0);
            if worst <= MAX_TEXT_ERROR { Ok(line) } else { Err(line) }
        }
        (Answer::Vectors { vectors: w, scores: ws }, Answer::Vectors { vectors: g, scores: gs }) => {
            let least = w.iter().zip(g).map(|(w, g)| similarity(w, g)).fold(1.0, f64::min);
            let line = format!("similarity {least:.6}");
            if least < MIN_SIMILARITY {
                return Err(line);
            }
            compare_scores(ws, gs, false).map(|s| format!("{line}, {s}"))
        }
        (Answer::Scores(w), Answer::Scores(g)) => compare_scores(w, g, true),
        (Answer::Spans(w), Answer::Spans(g)) => {
            let found: usize = w.iter().map(Vec::len).sum();
            if w.iter().zip(g).all(|(w, g)| w == g) {
                Ok(format!("{found} of {found} places found"))
            } else {
                let same = w.iter().zip(g).flat_map(|(w, g)| w.iter().filter(|s| g.contains(s))).count();
                Err(format!("{same} of {found} places found, or others marked"))
            }
        }
        (Answer::Speech(w), Answer::Speech(g)) => {
            let err = transcript_error(w, g);
            let line = format!("{:.1} % wrong in the spoken text", err * 100.0);
            if err <= MAX_SPEECH_ERROR { Ok(line) } else { Err(line) }
        }
        _ => Err("another kind of answer".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use br_contracts::DeviceId;
    use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR};

    use super::*;

    fn all() -> Vec<Known> {
        serde_json::from_str(include_str!("checks/results.json")).unwrap()
    }

    #[test]
    fn a_broken_device_is_noticed_for_every_model() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): every shipped answer accepts itself and refuses the answer of a broken device; the filter on the NPU in int8 was caught this way (score 0.8 off)");
        for kind in ["ocr", "nsfw", "ner", "embedder"] {
            assert!(all().iter().any(|k| k.model == kind), "no answer for {kind}");
        }
        for k in all() {
            assert!(compare(&k.answer, &k.answer).is_ok(), "{} {:?}", k.model, k.precision);
            assert!(compare(&k.answer, &k.answer.clone().spoiled()).is_err(), "{} {:?}", k.model, k.precision);
        }
    }

    #[test]
    fn every_model_of_the_catalog_has_its_answers() {
        let _why = br_testwhy::why!("hand-check round 1 of 0.8.0: the stored answers were of the 0.7.1 models, so the checks of text recognition, search and the filter found no answer to compare with and nothing ever left the processor; after a model update run Scripts/make_model_checks.py results");
        let catalog: serde_json::Value = serde_json::from_str(include_str!("../../br-fetch/models-catalog.json")).unwrap();
        let hash = |id: &str| {
            let of = |list: &serde_json::Value, key: &str, name: &str| {
                list.as_array().unwrap().iter().find(|x| x[key] == name).cloned().unwrap_or_default()
            };
            let manifest = of(&of(&catalog["components"], "id", id)["files"], "path", "manifest.json");
            manifest["sha256"].as_str().unwrap()[..16].to_string()
        };
        let tokens: &[Option<&str>] = &[Some("70 tokens"), Some("140 tokens"), Some("280 tokens")];
        let wanted: [(&str, &str, &[Option<&str>], &str); 5] = [
            (KIND_OCR, "ocr", &[Some("medium"), Some("lite")], "fp32"),
            (KIND_NSFW, "nsfw-filter", &[None], "fp32"),
            (KIND_NER, "ner", &[None], "full"),
            (KIND_EMBEDDER, "embeddinggemma-2", tokens, "fp16"),
            (KIND_EMBEDDER, "embeddinggemma-2-lite", &[Some("0 tokens")], "fp16"),
        ];
        for (model, id, variants, precision) in wanted {
            for variant in variants {
                let setup = ModelSetup {
                    model: model.into(),
                    variant: variant.map(str::to_string),
                    model_hash: hash(id),
                    device: DeviceId::npu(),
                    precision: Some(precision.into()),
                    runtime: "OpenVINO".into(),
                    runtime_version: String::new(),
                    driver: String::new(),
                };
                assert!(known_answer(&setup).is_some(), "no stored answer for {id} {variant:?} {precision}");
            }
        }
    }

    #[test]
    fn rounding_is_no_fault() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): good devices differed by 0.26 % of the characters and by 0.011 in the filter score; that must pass, while another decision of the filter must not");
        let text = |s: String| Answer::Text(vec![s]);
        let page = "a".repeat(1000);
        assert!(compare(&text(page.clone()), &text(format!("{}bbb", &page[3..]))).is_ok());
        assert!(compare(&text(page.clone()), &text(format!("{}{}", &page[30..], "b".repeat(30)))).is_err());
        let score = |a: f64, blocked: bool| Answer::Scores(vec![Score(a, a, blocked)]);
        assert!(compare(&score(0.71, true), &score(0.70, true)).is_ok());
        assert!(compare(&score(0.71, true), &score(0.70, false)).is_err());
        let _why = br_testwhy::why!("0.8.0, answers of the 1.2 search model: one test page scores 0.516 of 0.5 on the second filter, which always runs on the processor; rounding of a good card would have blocked it for good");
        let search = |a: f64, blocked: bool| Answer::Vectors { vectors: vec![compact(&[1.0, 0.0])], scores: vec![Score(a, a, blocked)] };
        assert!(compare(&search(0.516, true), &search(0.495, false)).is_ok());
        assert!(compare(&search(0.516, true), &search(0.40, false)).is_err());
    }
}
