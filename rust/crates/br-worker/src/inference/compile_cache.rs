// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! First-compile markers in `cache\compiled\<model>-<id>\`. OpenVINO names its blobs by a hash of
//! the graph and the compile properties, so the worker cannot tell from them which graph a blob
//! belongs to. After a compile succeeds with a cache dir, the worker writes
//! `<graph stem>-<device>[-<shape hash>].compiled` there: a later compile of the same graph finds
//! the marker and is expected to load the blob. One model's dir holds several graphs (vision,
//! text at four lengths, OCR detector and recognisers), so the marker names the graph, the
//! device and the static shapes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// How a compile went against the compiled cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileCacheUse {
    /// No marker: nothing was compiled for this graph with this cache dir yet.
    First,
    /// Marker present and the compile was quick: the blob was loaded.
    Reused,
    /// Marker present but the compile still took [`CompileCache::SLOW_REUSE`] or longer: the blob
    /// was not loaded (the cache problem seen on a real slow-iGPU PC).
    MarkerPresentButSlow,
    /// No cache dir for this compile.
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
    /// A compile with a marker present that takes this long did not load its blob.
    pub const SLOW_REUSE: Duration = Duration::from_secs(20);
    pub const MARKER_EXT: &'static str = "compiled";
    pub const BLOB_EXT: &'static str = "blob";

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

    /// Marker of `model_path` compiled for `device_id` with `static_shapes` in `cache_dir`. Pure.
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

    /// 0.4.6 M4: exported OpenVINO blob path for `model_path`, `device_id`, `static_shapes`. Pure.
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

    /// `name=1x64x512, name2=1x64` sorted by input name; `None` without static shapes. Pure.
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

    /// `<model folder>/<graph file>[ [shapes]]` for the compile log line. Pure.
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

    /// Classifies a finished compile. Pure.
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

    /// Whether a compile runs at full speed (EcoQoS and background mode lifted): a cache dir and
    /// no marker yet, so it is a real compile and nothing on disk will shorten it. Pure.
    pub const fn full_speed(has_cache_dir: bool, marker_exists: bool) -> bool {
        has_cache_dir && !marker_exists
    }

    /// Files and bytes in `dir`, not recursive (OpenVINO writes its blobs flat).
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

/// Keeps ASCII letters, digits, `.` and `-`; anything else becomes `_`.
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
}
