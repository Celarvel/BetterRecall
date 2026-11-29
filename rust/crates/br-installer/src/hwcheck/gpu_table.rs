// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Theoretical FP32 TFLOPS (shaders x 2 x boost clock, vendor reference specs) for discrete GPUs,
//! matched on the DXGI adapter name. Laptop parts use their typical boost clock, which varies with
//! the maker's power limit; stage 2's measured run corrects that. Names not listed return `None`.
//!
//! Matching: the name is lowercased, `(R)`/`(TM)` and punctuation are dropped, and the longest key
//! whose words appear in a row wins, so `RTX 3050 Ti Laptop GPU` picks `rtx 3050 ti laptop` over
//! `rtx 3050 ti` and `rtx 3050`.

/// `(key, TFLOPS)`. Keys are lowercase words separated by single spaces.
const TABLE: &[(&str, f64)] = &[
    // NVIDIA Maxwell
    ("gtx 750", 1.04),
    ("gtx 750 ti", 1.39),
    ("gtx 950", 1.83),
    ("gtx 960", 2.41),
    ("gtx 970", 3.92),
    ("gtx 980", 4.98),
    ("gtx 980 ti", 6.06),
    ("gtx titan x", 6.69),
    // NVIDIA Pascal
    ("gt 1030", 1.13),
    ("gtx 1050", 1.86),
    ("gtx 1050 ti", 2.14),
    ("gtx 1060 3gb", 3.94),
    ("gtx 1060", 4.38),
    ("gtx 1070", 6.46),
    ("gtx 1070 ti", 8.19),
    ("gtx 1080", 8.87),
    ("gtx 1080 ti", 11.34),
    ("mx150", 1.13),
    ("mx250", 1.21),
    ("mx330", 1.25),
    ("mx350", 1.25),
    // NVIDIA Turing GTX 16
    ("gtx 1630", 1.81),
    ("gtx 1650", 2.98),
    ("gtx 1650 super", 4.42),
    ("gtx 1650 ti", 3.19),
    ("gtx 1660", 5.03),
    ("gtx 1660 super", 5.03),
    ("gtx 1660 ti", 5.44),
    ("mx450", 1.69),
    // NVIDIA Turing RTX 20
    ("rtx 2060", 6.45),
    ("rtx 2060 super", 7.18),
    ("rtx 2070", 7.46),
    ("rtx 2070 super", 9.06),
    ("rtx 2080", 10.07),
    ("rtx 2080 super", 11.15),
    ("rtx 2080 ti", 13.45),
    ("titan rtx", 16.31),
    ("rtx 2060 laptop", 4.61),
    ("rtx 2070 laptop", 6.64),
    ("rtx 2080 laptop", 9.0),
    // NVIDIA Ampere
    ("mx550", 2.70),
    ("mx570", 3.10),
    ("rtx 2050", 5.0),
    ("rtx 3050 6gb", 6.77),
    ("rtx 3050", 9.10),
    ("rtx 3050 laptop", 5.50),
    ("rtx 3050 ti laptop", 7.60),
    ("rtx 3060", 12.74),
    ("rtx 3060 ti", 16.20),
    ("rtx 3060 laptop", 10.94),
    ("rtx 3070", 20.31),
    ("rtx 3070 ti", 21.75),
    ("rtx 3070 laptop", 15.97),
    ("rtx 3070 ti laptop", 16.6),
    ("rtx 3080", 29.77),
    ("rtx 3080 ti", 34.10),
    ("rtx 3080 laptop", 18.98),
    ("rtx 3080 ti laptop", 23.6),
    ("rtx 3090", 35.58),
    ("rtx 3090 ti", 40.0),
    // NVIDIA Ada
    ("rtx 4060", 15.11),
    ("rtx 4060 ti", 22.06),
    ("rtx 4070", 29.15),
    ("rtx 4070 super", 35.48),
    ("rtx 4070 ti", 40.09),
    ("rtx 4070 ti super", 44.10),
    ("rtx 4080", 48.74),
    ("rtx 4080 super", 52.22),
    ("rtx 4090", 82.58),
    ("rtx 4050 laptop", 8.99),
    ("rtx 4060 laptop", 11.61),
    ("rtx 4070 laptop", 15.62),
    ("rtx 4080 laptop", 33.85),
    ("rtx 4090 laptop", 32.98),
    // NVIDIA Blackwell
    ("rtx 5050", 13.2),
    ("rtx 5060", 19.18),
    ("rtx 5060 ti", 23.70),
    ("rtx 5070", 30.87),
    ("rtx 5070 ti", 43.94),
    ("rtx 5080", 56.28),
    ("rtx 5090", 104.8),
    ("rtx 5050 laptop", 10.0),
    ("rtx 5060 laptop", 13.0),
    ("rtx 5070 laptop", 15.0),
    ("rtx 5070 ti laptop", 22.0),
    ("rtx 5080 laptop", 29.0),
    ("rtx 5090 laptop", 32.0),
    // NVIDIA workstation
    ("t400", 1.09),
    ("t600", 1.71),
    ("t1000", 2.50),
    ("t1200", 3.69),
    ("rtx a2000", 7.99),
    ("rtx a4000", 19.17),
    ("rtx a5000", 27.77),
    ("rtx a6000", 38.71),
    // AMD Polaris / Vega
    ("rx 460", 2.15),
    ("rx 470", 4.94),
    ("rx 480", 5.83),
    ("rx 550", 1.21),
    ("rx 560", 2.60),
    ("rx 570", 5.10),
    ("rx 580", 6.17),
    ("rx 590", 7.12),
    ("rx vega 56", 10.54),
    ("rx vega 64", 12.66),
    ("radeon vii", 13.44),
    // AMD RDNA 1
    ("rx 5300", 4.2),
    ("rx 5500 xt", 5.20),
    ("rx 5500m", 4.67),
    ("rx 5600 xt", 7.19),
    ("rx 5600m", 5.30),
    ("rx 5700", 7.95),
    ("rx 5700 xt", 9.75),
    ("rx 5700m", 7.90),
    // AMD RDNA 2
    ("rx 6400", 3.57),
    ("rx 6500 xt", 5.77),
    ("rx 6500m", 4.84),
    ("rx 6600", 8.93),
    ("rx 6600 xt", 10.60),
    ("rx 6600m", 8.77),
    ("rx 6650 xt", 10.79),
    ("rx 6700", 11.30),
    ("rx 6700 xt", 13.21),
    ("rx 6700m", 11.0),
    ("rx 6750 xt", 13.31),
    ("rx 6800", 16.17),
    ("rx 6800 xt", 20.74),
    ("rx 6800m", 11.84),
    ("rx 6900 xt", 23.04),
    ("rx 6950 xt", 23.65),
    // AMD RDNA 3 (dual-issue counted, as AMD rates it)
    ("rx 7600", 21.75),
    ("rx 7600 xt", 22.57),
    ("rx 7600s", 17.9),
    ("rx 7600m xt", 20.0),
    ("rx 7700 xt", 35.17),
    ("rx 7800 xt", 37.32),
    ("rx 7900 gre", 45.98),
    ("rx 7900 xt", 51.48),
    ("rx 7900 xtx", 61.39),
    // AMD RDNA 4
    ("rx 9060 xt", 25.6),
    ("rx 9070", 36.1),
    ("rx 9070 xt", 48.7),
    // Intel Arc discrete
    ("arc a310", 3.07),
    ("arc a380", 4.20),
    ("arc a580", 12.29),
    ("arc a750", 17.20),
    ("arc a770", 19.66),
    ("arc a350m", 2.20),
    ("arc a370m", 4.10),
    ("arc a550m", 5.12),
    ("arc a730m", 9.83),
    ("arc a770m", 13.52),
    ("arc b570", 11.5),
    ("arc b580", 13.67),
];

/// Cards sold under one DXGI name with less memory and fewer shaders: `(key, most GB, TFLOPS)`.
const VRAM_VARIANTS: &[(&str, u64, f64)] = &[("rtx 3050", 6, 6.77), ("gtx 1060", 3, 3.94)];

/// [`theoretical_tflops`], with the smaller variant picked when the card has at most its memory.
pub fn theoretical_tflops_with_vram(name: &str, dedicated_vram: u64) -> Option<f64> {
    let (key, t) = best_match(name)?;
    let gb = dedicated_vram as f64 / (1024.0 * 1024.0 * 1024.0);
    Some(
        VRAM_VARIANTS
            .iter()
            .find(|&&(k, max_gb, _)| k == key && gb > 0.0 && gb <= max_gb as f64 + 0.25)
            .map_or(t, |&(_, _, vt)| vt),
    )
}

/// Lowercase words of a DXGI name, without `(R)`/`(TM)`/punctuation.
fn words(name: &str) -> Vec<String> {
    let lower = name
        .to_lowercase()
        .replace("(r)", " ")
        .replace("(tm)", " ")
        .replace(['®', '™'], " ");
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn contains_run(hay: &[String], key: &[&str]) -> bool {
    !key.is_empty()
        && hay
            .windows(key.len())
            .any(|w| w.iter().zip(key).all(|(a, b)| a == b))
}

/// Theoretical FP32 TFLOPS of the GPU named `name`, or `None` when it is not in the table.
pub fn theoretical_tflops(name: &str) -> Option<f64> {
    best_match(name).map(|(_, t)| t)
}

fn best_match(name: &str) -> Option<(&'static str, f64)> {
    let hay = words(name);
    TABLE
        .iter()
        .filter_map(|&(key, t)| {
            let k: Vec<&str> = key.split(' ').collect();
            contains_run(&hay, &k).then_some((k.len(), key, t))
        })
        .max_by_key(|&(len, _, _)| len)
        .map(|(_, key, t)| (key, t))
}

/// Names of integrated GPUs: Intel UHD/HD/Iris and Arc iGPUs (`Arc Graphics`, `Arc 140V`), AMD
/// `Radeon Graphics`, `Radeon Vega 8` and `Radeon 780M`-style APUs, Qualcomm Adreno.
pub fn is_integrated_name(name: &str) -> bool {
    let w = words(name);
    let has = |s: &str| w.iter().any(|x| x == s);
    let after = |s: &str| w.iter().position(|x| x == s).and_then(|i| w.get(i + 1));
    if has("adreno") || has("uhd") || has("iris") {
        return true;
    }
    if has("intel") && contains_run(&w, &["hd", "graphics"]) {
        return true;
    }
    if has("arc") {
        let next = after("arc").map(String::as_str).unwrap_or("");
        // Discrete Arc names start with a letter series (A770, B580); iGPUs are `Arc Graphics` or `Arc 140V`.
        return next == "graphics" || next.starts_with(|c: char| c.is_ascii_digit());
    }
    if has("radeon") && !has("rx") && !has("pro") && !has("vii") {
        let next = after("radeon").map(String::as_str).unwrap_or("");
        let apu_model = next.len() >= 4
            && next.starts_with(|c: char| c.is_ascii_digit())
            && next.ends_with(['m', 's']);
        return next == "graphics" || next == "vega" || apu_model;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_key_wins() {
        assert_eq!(theoretical_tflops("NVIDIA GeForce RTX 3050"), Some(9.10));
        assert_eq!(
            theoretical_tflops("NVIDIA GeForce RTX 3050 Laptop GPU"),
            Some(5.50)
        );
        assert_eq!(
            theoretical_tflops("NVIDIA GeForce RTX 3050 Ti Laptop GPU"),
            Some(7.60)
        );
        assert_eq!(
            theoretical_tflops("NVIDIA GeForce GTX 1650 SUPER"),
            Some(4.42)
        );
        assert_eq!(
            theoretical_tflops("NVIDIA GeForce GTX 1060 3GB"),
            Some(3.94)
        );
        assert_eq!(theoretical_tflops("AMD Radeon RX 7900 XTX"), Some(61.39));
        assert_eq!(theoretical_tflops("AMD Radeon RX 6600M"), Some(8.77));
        assert_eq!(theoretical_tflops("Radeon RX 580 Series"), Some(6.17));
        assert_eq!(
            theoretical_tflops("Intel(R) Arc(TM) A770 Graphics"),
            Some(19.66)
        );
        assert_eq!(theoretical_tflops("NVIDIA RTX A2000 12GB"), Some(7.99));
    }

    #[test]
    fn vram_picks_the_smaller_variant() {
        const GB: u64 = 1024 * 1024 * 1024;
        let n = "NVIDIA GeForce RTX 3050";
        assert_eq!(theoretical_tflops_with_vram(n, 6_293_553_152), Some(6.77));
        assert_eq!(theoretical_tflops_with_vram(n, 8 * GB), Some(9.10));
        assert_eq!(theoretical_tflops_with_vram(n, 0), Some(9.10));
        // The laptop part is its own key, so memory does not change it.
        assert_eq!(
            theoretical_tflops_with_vram("NVIDIA GeForce RTX 3050 Laptop GPU", 4 * GB),
            Some(5.50)
        );
        assert_eq!(
            theoretical_tflops_with_vram("NVIDIA GeForce GTX 1060", 3 * GB),
            Some(3.94)
        );
        assert_eq!(
            theoretical_tflops_with_vram("NVIDIA GeForce GTX 1060", 6 * GB),
            Some(4.38)
        );
    }

    #[test]
    fn unknown_names_are_none() {
        assert_eq!(theoretical_tflops("Contoso Compute 9000"), None);
        assert_eq!(theoretical_tflops(""), None);
        // A number alone must not match a longer model number.
        assert_eq!(theoretical_tflops("NVIDIA GeForce GTX 10500"), None);
    }

    #[test]
    fn keys_are_normalised_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for &(k, t) in TABLE {
            assert_eq!(k, words(k).join(" "), "key {k:?} must be normalised");
            assert!(seen.insert(k), "duplicate key {k:?}");
            assert!(t > 0.0);
        }
    }

    #[test]
    fn integrated_names() {
        for n in [
            "Intel(R) UHD Graphics 630",
            "Intel(R) HD Graphics 630",
            "Intel(R) Iris(R) Xe Graphics",
            "Intel(R) Arc(TM) Graphics",
            "Intel(R) Arc(TM) 140V GPU (16GB)",
            "AMD Radeon(TM) Graphics",
            "AMD Radeon 780M Graphics",
            "AMD Radeon(TM) 8060S Graphics",
            "AMD Radeon(TM) Vega 8 Graphics",
            "Qualcomm(R) Adreno(TM) X1-85 GPU",
        ] {
            assert!(is_integrated_name(n), "{n}");
        }
        for n in [
            "NVIDIA GeForce RTX 3050",
            "AMD Radeon RX 6600M",
            "Radeon RX Vega 56",
            "AMD Radeon VII",
            "AMD Radeon Pro W6600",
            "Intel(R) Arc(TM) A380 Graphics",
            "Intel(R) Arc(TM) B580 Graphics",
        ] {
            assert!(!is_integrated_name(n), "{n}");
        }
    }
}
