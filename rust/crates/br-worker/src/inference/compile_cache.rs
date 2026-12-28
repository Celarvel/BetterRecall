// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! First-compile markers in `cache\compiled\<model>-<id>\`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::hosting::Log;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileCacheUse {
    First,
    Reused,
    MarkerPresentButSlow,
    None,
}

impl CompileCacheUse {
    pub const fn label(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Reused => "reused",
            Self::MarkerPresentButSlow => "marker-present-but-slow",
            Self::None => "none",
        }
    }
}

pub struct CompileCache;

impl CompileCache {
    pub const SLOW_REUSE: Duration = Duration::from_secs(20);
    pub const MARKER_EXT: &'static str = "compiled";
    pub const BLOB_EXT: &'static str = "blob";
    pub const REFUSED_EXT: &'static str = "refused";
    pub const MAX_REFUSED: u32 = 2;

    fn cache_stem(
        model_path: &Path,
        device_id: &str,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> String {
        let stem = model_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "graph".to_string());
        let mut name = format!("{}-{}", safe(&stem), safe(device_id));
        if let Some(shapes) = Self::shape_key(static_shapes) {
            let d = Sha256::digest(shapes.as_bytes());
            name.push('-');
            for b in &d[..4] {
                name.push_str(&format!("{b:02x}"));
            }
        }
        name
    }

    pub fn marker(
        cache_dir: &Path,
        model_path: &Path,
        device_id: &str,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> PathBuf {
        let mut name = Self::cache_stem(model_path, device_id, static_shapes);
        name.push('.');
        name.push_str(Self::MARKER_EXT);
        cache_dir.join(name)
    }

    pub fn blob(
        cache_dir: &Path,
        model_path: &Path,
        device_id: &str,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> PathBuf {
        let mut name = Self::cache_stem(model_path, device_id, static_shapes);
        name.push('.');
        name.push_str(Self::BLOB_EXT);
        cache_dir.join(name)
    }

    pub fn device_tag(device_id: &str, device_name: &str, props: &[(&'static str, String)]) -> String {
        let mut parts = vec![device_name.trim().to_string()];
        parts.extend(
            props
                .iter()
                .filter(|(k, _)| *k == "INFERENCE_PRECISION_HINT")
                .map(|(k, v)| format!("{k}={v}")),
        );
        let d = Sha256::digest(parts.join("|").as_bytes());
        let mut tag = format!("{device_id}-");
        for b in &d[..4] {
            tag.push_str(&format!("{b:02x}"));
        }
        tag
    }

    pub fn refused_count(blob: &Path) -> u32 {
        std::fs::read_to_string(blob.with_extension(Self::REFUSED_EXT))
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0)
    }

    pub fn note_refused(blob: &Path) -> u32 {
        let n = Self::refused_count(blob).saturating_add(1);
        if let Err(e) = std::fs::write(blob.with_extension(Self::REFUSED_EXT), n.to_string()) {
            Log::warn(&format!("refused copy not noted: {}", e.kind()));
        }
        n
    }

    pub fn mark_used(blob: &Path) {
        if let Ok(f) = std::fs::File::options().write(true).open(blob) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    }

    pub fn shape_key(static_shapes: Option<&HashMap<String, Vec<i64>>>) -> Option<String> {
        let shapes = static_shapes?;
        if shapes.is_empty() {
            return None;
        }
        let mut items: Vec<String> = shapes
            .iter()
            .map(|(k, v)| {
                let dims: Vec<String> = v.iter().map(i64::to_string).collect();
                format!("{k}={}", dims.join("x"))
            })
            .collect();
        items.sort();
        Some(items.join(", "))
    }

    pub fn graph_label(
        model_path: &Path,
        static_shapes: Option<&HashMap<String, Vec<i64>>>,
    ) -> String {
        let file = model_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let model = model_path
            .parent()
            .and_then(Path::file_name)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        match Self::shape_key(static_shapes) {
            Some(k) => format!("{model}/{file} [{k}]"),
            None => format!("{model}/{file}"),
        }
    }

    pub fn classify(has_cache_dir: bool, marker_existed: bool, took: Duration) -> CompileCacheUse {
        if !has_cache_dir {
            CompileCacheUse::None
        } else if !marker_existed {
            CompileCacheUse::First
        } else if took >= Self::SLOW_REUSE {
            CompileCacheUse::MarkerPresentButSlow
        } else {
            CompileCacheUse::Reused
        }
    }

    pub const fn full_speed(has_cache_dir: bool, marker_exists: bool) -> bool {
        has_cache_dir && !marker_exists
    }

    pub fn dir_stats(dir: &Path) -> (usize, u64) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (0, 0);
        };
        rd.flatten()
            .filter_map(|e| e.metadata().ok())
            .filter(std::fs::Metadata::is_file)
            .fold((0, 0), |(n, b), m| (n + 1, b + m.len()))
    }
}

fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_naming_matches_marker_and_varies_with_shape() {
        let _why = br_testwhy::why!("documented: OpenVINO compile cache .blob path matches .compiled marker stem and varies with static input shapes (agents.md 3.3)");
        let dir = Path::new("C:/cache/compiled/emb-0123");
        let model = Path::new("C:/models/emb/text.onnx");
        let s64: HashMap<String, Vec<i64>> = [("input_ids".into(), vec![1, 64])].into();
        let s256: HashMap<String, Vec<i64>> = [("input_ids".into(), vec![1, 256])].into();

        let b1 = CompileCache::blob(dir, model, "NPU", Some(&s64));
        let b2 = CompileCache::blob(dir, model, "NPU", Some(&s64));
        let b3 = CompileCache::blob(dir, model, "NPU", Some(&s256));
        assert_eq!(b1, b2);
        assert_ne!(b1, b3);
        assert_eq!(Some("blob"), b1.extension().and_then(|e| e.to_str()));
        let marker = CompileCache::marker(dir, model, "NPU", Some(&s64));
        assert_eq!(marker.with_extension("blob"), b1);
    }

    #[test]
    fn a_copy_belongs_to_one_card_and_precision() {
        let _why = br_testwhy::why!("0.8.0 step A: a compiled copy was named only by GPU.0, so another card in its place or another precision would have read the wrong copy");
        let p = |v: &str| vec![("INFERENCE_PRECISION_HINT", v.to_string()), ("INFERENCE_NUM_THREADS", "4".to_string())];
        let a = CompileCache::device_tag("GPU.0", "Intel UHD 770", &p("f32"));
        assert_ne!(a, CompileCache::device_tag("GPU.0", "Radeon RX 6600", &p("f32")));
        assert_ne!(a, CompileCache::device_tag("GPU.0", "Intel UHD 770", &p("f16")));
        assert_eq!(a, CompileCache::device_tag("GPU.0", "Intel UHD 770", &p("f32")[..1]));
    }

    #[test]
    fn a_refused_copy_is_counted() {
        let _why = br_testwhy::why!("0.8.0 step A: a copy the driver refuses was written again at every worker start; after two refusals it is not saved any more");
        let dir = std::env::var_os("BR_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from).join(format!("br-copies-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blob = dir.join("vision-GPU_0.blob");
        assert_eq!(0, CompileCache::refused_count(&blob));
        assert_eq!(1, CompileCache::note_refused(&blob));
        assert_eq!(2, CompileCache::note_refused(&blob));
        assert!(CompileCache::refused_count(&blob) >= CompileCache::MAX_REFUSED);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
