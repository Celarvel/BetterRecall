// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The one rule for integrated and discrete graphics adapters, shared by Setup, agent and worker.

pub const INTEGRATED_MAX_VRAM_MB: u64 = 1024;
const VENDOR_MICROSOFT: u32 = 0x1414;

pub fn is_integrated_gpu(name: &str, dedicated_bytes: u64) -> bool {
    dedicated_bytes / 1_048_576 <= INTEGRATED_MAX_VRAM_MB || is_integrated_name(name)
}

pub fn is_discrete_adapter(name: &str, vendor_id: u32, dedicated_bytes: u64, software: bool) -> bool {
    !software && vendor_id != VENDOR_MICROSOFT && !is_integrated_gpu(name, dedicated_bytes)
}

pub fn words(name: &str) -> Vec<String> {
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

pub fn contains_run(hay: &[String], key: &[&str]) -> bool {
    !key.is_empty()
        && hay
            .windows(key.len())
            .any(|w| w.iter().zip(key).all(|(a, b)| a == b))
}

pub fn is_integrated_name(name: &str) -> bool {
    let w = words(name);
    let has = |s: &str| w.iter().any(|x| x == s);
    let after = |s: &str| w.iter().position(|x| x == s).and_then(|i| w.get(i + 1));
    if has("adreno") || has("uhd") {
        return true;
    }
    if has("iris") {
        return !contains_run(&w, &["xe", "max"]);
    }
    if has("intel") && contains_run(&w, &["hd", "graphics"]) {
        return true;
    }
    if has("arc") {
        let next = after("arc").map(String::as_str).unwrap_or("");
        return next == "graphics" || next.starts_with(|c: char| c.is_ascii_digit());
    }
    if has("radeon") && contains_run(&w, &["rx", "vega"]) {
        return after("vega").is_some_and(|n| ["3", "6", "8", "10", "11"].contains(&n.as_str()));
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

    const GB: u64 = 1 << 30;

    #[test]
    fn one_rule_uses_memory_and_name() {
        let _why = br_testwhy::why!("J1 four versions of the integrated graphics rule disagreed on AMD and large Intel integrated graphics; one shared rule by memory and name");
        for (name, vendor, bytes) in [
            ("AMD Radeon 780M Graphics", 0x1002, 4 * GB),
            ("AMD Radeon(TM) Graphics", 0x1002, GB / 2),
            ("Intel(R) Arc(TM) 140V GPU (16GB)", 0x8086, 2 * GB),
            ("Some new integrated GPU", 0x1002, GB),
            ("AMD Radeon(TM) RX Vega 10 Graphics", 0x1002, 2 * GB),
            ("AMD Radeon(TM) RX Vega 11 Graphics", 0x1002, 2 * GB),
            ("Intel(R) Iris(R) Xe Graphics", 0x8086, 2 * GB),
        ] {
            assert!(is_integrated_gpu(name, bytes), "{name}");
            assert!(!is_discrete_adapter(name, vendor, bytes, false), "{name}");
        }
        assert!(is_discrete_adapter("AMD Radeon RX 6600", 0x1002, 8 * GB, false));
        assert!(is_discrete_adapter("Intel(R) Arc(TM) A770 Graphics", 0x8086, 16 * GB, false));
        assert!(is_discrete_adapter("Radeon RX Vega 56", 0x1002, 8 * GB, false));
        assert!(is_discrete_adapter("Radeon RX Vega 64", 0x1002, 8 * GB, false));
        assert!(is_discrete_adapter("Radeon RX Vega M GH Graphics", 0x1002, 4 * GB, false));
        assert!(is_discrete_adapter("Intel(R) Iris(R) Xe MAX Graphics", 0x8086, 4 * GB, false));
    }
}
