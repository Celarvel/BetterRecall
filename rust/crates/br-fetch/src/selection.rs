// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Which catalog files belong on this PC (0.4.3): `<models>\selection.json`.
//!
//! Setup writes it from the hardware probe (graphs for backends this PC cannot run, SigLIP 2 when
//! there is no Intel NPU to need it); the agent adds to it when it prunes after a benchmark and
//! takes entries out again when the user downloads what the worker reported missing. Every
//! download goes through [`Selection::filter`], so a repair never brings back what was dropped.
//! No file, or an unreadable one, selects everything (installs before 0.4.3).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{Catalog, CatalogFile, Component, validate_component_id, validate_rel_path};

/// File name under the models folder.
pub const SELECTION_FILE: &str = "selection.json";

/// Inference runtime a graph file is built for. Untagged files are used by every backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// OpenVINO IR (`.xml` + `.bin`): Intel CPU, GPU and NPU.
    Openvino,
    /// ONNX graph: ONNX Runtime on DirectML GPUs and on non-Intel CPUs.
    Onnx,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openvino => "openvino",
            Self::Onnx => "onnx",
        }
    }
}

/// What the hardware probe found, reduced to what decides the selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HardwareProfile {
    pub intel_cpu: bool,
    pub intel_gpu: bool,
    pub intel_npu: bool,
    /// A GPU from another vendor (DirectML through ONNX Runtime).
    pub other_gpu: bool,
}

impl HardwareProfile {
    /// Backends the worker can pick on this PC: OpenVINO whenever it sees an Intel device (it is
    /// then the main backend), ONNX Runtime when OpenVINO is not used or a non-Intel GPU runs on
    /// DirectML next to it.
    pub fn backends(&self) -> BTreeSet<Backend> {
        let openvino = self.intel_cpu || self.intel_gpu || self.intel_npu;
        let mut set = BTreeSet::new();
        if openvino {
            set.insert(Backend::Openvino);
        }
        if !openvino || self.other_gpu {
            set.insert(Backend::Onnx);
        }
        set
    }
}

/// `<models>\selection.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Selection {
    /// Backends whose tagged graphs are kept. `None`: all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backends: Option<BTreeSet<Backend>>,
    /// Components left out entirely (e.g. `siglip2-base` without an Intel NPU).
    pub exclude_components: BTreeSet<String>,
    /// Files left out per component (pruned NSFW precision, OCR scripts nobody reads).
    pub exclude_files: BTreeMap<String, BTreeSet<String>>,
    /// Files of a backend outside `backends` that the user downloaded anyway (runtime failover).
    pub include_files: BTreeMap<String, BTreeSet<String>>,
}

impl Selection {
    pub fn path(models_dir: &Path) -> PathBuf {
        models_dir.join(SELECTION_FILE)
    }

    /// The selection in `models_dir`, or everything when there is none or it cannot be read.
    pub fn load(models_dir: &Path) -> Self {
        fs::read_to_string(Self::path(models_dir))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Writes the selection through a temporary file, so a reader never sees half of it. The
    /// temporary name is per process (sweep 13 N12: Setup and the agent wrote one name at once).
    /// Changes go through [`Self::update`], which holds the selection lock.
    pub fn save(&self, models_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(models_dir)?;
        let path = Self::path(models_dir);
        let tmp = models_dir.join(format!("{SELECTION_FILE}.{}.tmp", std::process::id()));
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    /// Sweep 13 N12: loads, changes and saves the selection under a lock shared by every process
    /// (Setup, the agent), so one writer's change is never lost to another's older copy. Saves
    /// only when `change` changed something; returns the selection as it is now on disk.
    pub fn update(models_dir: &Path, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        fs::create_dir_all(models_dir)?;
        let _lock = SelectionLock::acquire(models_dir)?;
        let mut sel = Self::load(models_dir);
        let before = sel.clone();
        change(&mut sel);
        if sel != before {
            sel.save(models_dir)?;
        }
        Ok(sel)
    }

    /// Selection Setup writes for a fresh probe: the backends the PC can use, and SigLIP 2 only
    /// where an Intel NPU may need it (it is added after the Stage 2 benchmark if so).
    pub fn for_hardware(hw: &HardwareProfile) -> Self {
        let mut s = Self {
            backends: Some(hw.backends()),
            ..Self::default()
        };
        s.exclude_components.insert(SIGLIP.to_string());
        s
    }

    pub fn wants_component(&self, id: &str) -> bool {
        !self.exclude_components.contains(id)
    }

    /// True when `file` of component `comp_id` belongs on disk. `manifest.json` and the licence
    /// always do, so a component stays readable whatever is left out.
    pub fn wants_file(&self, comp_id: &str, file: &CatalogFile) -> bool {
        if file.path == "manifest.json" || file.path == "LICENSE" {
            return true;
        }
        if !self.wants_component(comp_id) {
            return false;
        }
        if self
            .exclude_files
            .get(comp_id)
            .is_some_and(|s| s.contains(&file.path))
        {
            return false;
        }
        match (file.backend, &self.backends) {
            (Some(b), Some(set)) if !set.contains(&b) => self
                .include_files
                .get(comp_id)
                .is_some_and(|s| s.contains(&file.path)),
            _ => true,
        }
    }

    /// Copies of `components` holding only the wanted files; excluded components are dropped.
    pub fn filter(&self, components: &[&Component]) -> Vec<Component> {
        components
            .iter()
            .filter(|c| self.wants_component(&c.id))
            .map(|c| {
                let files: Vec<CatalogFile> = c
                    .files
                    .iter()
                    .filter(|f| self.wants_file(&c.id, f))
                    .cloned()
                    .collect();
                Component {
                    id: c.id.clone(),
                    sets: c.sets.clone(),
                    bytes: files.iter().map(|f| f.size).sum(),
                    files,
                }
            })
            .collect()
    }

    /// Leaves `files` of `comp_id` out from now on (`None`: the whole component).
    pub fn exclude(&mut self, comp_id: &str, files: Option<&[String]>) {
        match files {
            None => {
                self.exclude_components.insert(comp_id.to_string());
            }
            Some(list) => {
                let set = self.exclude_files.entry(comp_id.to_string()).or_default();
                set.extend(list.iter().cloned());
                if let Some(inc) = self.include_files.get_mut(comp_id) {
                    inc.retain(|f| !list.contains(f));
                }
            }
        }
    }

    /// 0.4.5-beta.part2: of `choices` (files of `comp_id` that settings choose between, such as
    /// the OCR recogniser variants), only `keep` belongs on this PC: the rest are left out and
    /// `keep` is taken back in. Other files of the component are not touched.
    pub fn keep_only_in(&mut self, comp_id: &str, choices: &[&str], keep: &[&str]) {
        let set = self.exclude_files.entry(comp_id.to_string()).or_default();
        for f in choices {
            if keep.contains(f) {
                set.remove(*f);
            } else {
                set.insert((*f).to_string());
            }
        }
        if set.is_empty() {
            self.exclude_files.remove(comp_id);
        }
    }

    /// Takes `files` of `comp_id` back in. `None`: the whole component, with the graphs of
    /// this PC's `backends` only (sweep 13 N3: it took every backend's graphs, up to 1.5 GB a PC
    /// never loads). Named files come even when they belong to another backend (a failover).
    pub fn include(&mut self, catalog: &Catalog, comp_id: &str, files: Option<&[String]>) {
        self.exclude_components.remove(comp_id);
        let Some(comp) = catalog.component(comp_id) else {
            return;
        };
        let wanted: Vec<String> = match files {
            Some(list) => list.to_vec(),
            None => comp.files.iter().map(|f| f.path.clone()).collect(),
        };
        if let Some(ex) = self.exclude_files.get_mut(comp_id) {
            ex.retain(|f| !wanted.contains(f));
            if ex.is_empty() {
                self.exclude_files.remove(comp_id);
            }
        }
        for f in &comp.files {
            if files.is_some()
                && wanted.contains(&f.path)
                && let (Some(b), Some(set)) = (f.backend, &self.backends)
                && !set.contains(&b)
            {
                self.include_files
                    .entry(comp_id.to_string())
                    .or_default()
                    .insert(f.path.clone());
            }
        }
    }
}

/// SigLIP 2: the image embedder used only when EmbeddingGemma 2 fails on an Intel NPU.
pub const SIGLIP: &str = "siglip2-base";

/// Name of the lock file next to `selection.json` (kept on disk; only its open handle locks).
pub const SELECTION_LOCK_FILE: &str = "selection.lock";

/// Exclusive open of `selection.lock`: Windows refuses a second open while one is held, across
/// processes. Waits up to 10 s, then reports the file as busy.
struct SelectionLock {
    _file: fs::File,
}

impl SelectionLock {
    fn acquire(models_dir: &Path) -> io::Result<Self> {
        let path = models_dir.join(SELECTION_LOCK_FILE);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let mut opts = fs::OpenOptions::new();
            opts.read(true).write(true).create(true).truncate(false);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                opts.share_mode(0);
            }
            match opts.open(&path) {
                Ok(f) => return Ok(Self { _file: f }),
                Err(e) if std::time::Instant::now() >= deadline => {
                    return Err(io::Error::new(e.kind(), format!("{SELECTION_LOCK_FILE} is busy: {e}")));
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
    }
}

/// Deletes files of installed components that `selection` leaves out, and the folders of
/// excluded components. The caller holds the [`crate::ModelsDirLock`] and keeps the worker
/// stopped. Returns `component/file` (or `component/`) for every path removed; with `dry_run`
/// nothing is deleted and the list says what would be.
pub fn prune_unwanted(
    models_dir: &Path,
    catalog: &Catalog,
    selection: &Selection,
    dry_run: bool,
) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    for comp in &catalog.components {
        if validate_component_id(&comp.id).is_err() {
            continue;
        }
        let dir = models_dir.join(&comp.id);
        if !dir.is_dir() {
            continue;
        }
        if !selection.wants_component(&comp.id) {
            if !dry_run {
                fs::remove_dir_all(&dir)?;
            }
            removed.push(format!("{}/", comp.id));
            continue;
        }
        for f in &comp.files {
            if selection.wants_file(&comp.id, f) || validate_rel_path(&f.path).is_err() {
                continue;
            }
            let p = dir.join(&f.path);
            if dry_run {
                if p.exists() || part_of(&p).exists() {
                    removed.push(format!("{}/{}", comp.id, f.path));
                }
                continue;
            }
            for q in [p.clone(), part_of(&p)] {
                match fs::remove_file(&q) {
                    Ok(()) if q == p => removed.push(format!("{}/{}", comp.id, f.path)),
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(removed)
}

/// Removes what earlier versions left in the models folder: component folders the catalog no
/// longer lists, and files inside listed components that it does not name (older graphs,
/// `.part` files of them). A `.part` of a listed file stays: the next download resumes it.
/// Top-level files (`selection.json`, the download lock) are left alone, and so is a folder the
/// catalog does not list unless it holds a `manifest.json` (`inference.modelDir` may point at a
/// folder with other things in it). The caller holds the [`crate::ModelsDirLock`] and keeps the
/// worker stopped. With `dry_run` nothing is deleted.
pub fn remove_old_models(
    models_dir: &Path,
    catalog: &Catalog,
    dry_run: bool,
) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    let entries = match fs::read_dir(models_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(removed),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let ft = entry.file_type()?;
        if !ft.is_dir() || name.starts_with('.') {
            continue;
        }
        let Some(comp) = catalog.component(&name) else {
            if entry.path().join("manifest.json").is_file() {
                if !dry_run {
                    fs::remove_dir_all(entry.path())?;
                }
                removed.push(format!("{name}/"));
            }
            continue;
        };
        // 0.4.5 part3: a component whose files are replaced by a new model (EmbeddingGemma 2 IR
        // -> BetterRecall Embedding 1.0 ONNX) keeps its old graphs until the new manifest.json is
        // in. The download writes manifest.json last, so until then the old manifest is the one
        // the worker loads, and deleting the files it names would leave the PC without a model.
        if old_manifest_in_use(&entry.path(), comp) {
            continue;
        }
        let keep: BTreeSet<String> = comp
            .files
            .iter()
            .flat_map(|f| [norm(&f.path), format!("{}.part", norm(&f.path))])
            .collect();
        sweep_dir(&entry.path(), "", &keep, &name, dry_run, &mut removed)?;
    }
    Ok(removed)
}

/// True when `dir` holds a `manifest.json` that is not the catalog's (an earlier model of this
/// component, still in use until the new one finishes downloading).
fn old_manifest_in_use(dir: &Path, comp: &Component) -> bool {
    let Some(want) = comp.files.iter().find(|f| f.path == "manifest.json") else {
        return false;
    };
    let path = dir.join("manifest.json");
    path.is_file()
        && !crate::download::file_matches_catalog(&path, want.size, &want.sha256, &|| false)
            .unwrap_or(false)
}

fn sweep_dir(
    dir: &Path,
    prefix: &str,
    keep: &BTreeSet<String>,
    comp: &str,
    dry_run: bool,
    removed: &mut Vec<String>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let rel = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            let sub = format!("{rel}/");
            if keep.iter().any(|k| k.starts_with(&sub)) {
                sweep_dir(&entry.path(), &sub, keep, comp, dry_run, removed)?;
            } else {
                if !dry_run {
                    fs::remove_dir_all(entry.path())?;
                }
                removed.push(format!("{comp}/{sub}"));
            }
        } else if !keep.contains(&rel) {
            if !dry_run {
                fs::remove_file(entry.path())?;
            }
            removed.push(format!("{comp}/{rel}"));
        }
    }
    Ok(())
}

fn norm(p: &str) -> String {
    p.replace('\\', "/")
}

fn part_of(p: &Path) -> PathBuf {
    let mut os = p.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}
