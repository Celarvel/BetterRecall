// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Which catalog files belong on this PC (0.4.3): `<models>\selection.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{Catalog, CatalogFile, Component, validate_component_id, validate_rel_path};

pub const SELECTION_FILE: &str = "selection.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Openvino,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HardwareProfile {
    pub intel_cpu: bool,
    pub intel_gpu: bool,
    pub intel_npu: bool,
    pub other_gpu: bool,
}

impl HardwareProfile {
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Selection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backends: Option<BTreeSet<Backend>>,
    pub exclude_components: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_components: BTreeSet<String>,
    pub exclude_files: BTreeMap<String, BTreeSet<String>>,
    pub include_files: BTreeMap<String, BTreeSet<String>>,
}

impl Selection {
    pub fn path(models_dir: &Path) -> PathBuf {
        models_dir.join(SELECTION_FILE)
    }

    pub fn load(models_dir: &Path) -> Self {
        Self::read(models_dir).unwrap_or_default()
    }

    fn read(models_dir: &Path) -> io::Result<Self> {
        let path = Self::path(models_dir);
        let mut tries = 0;
        loop {
            match fs::read_to_string(&path) {
                Ok(t) => return Ok(serde_json::from_str(&t).unwrap_or_default()),
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => {
                    return Ok(Self::default());
                }
                Err(_) if tries < 10 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(io::Error::new(e.kind(), format!("{SELECTION_FILE}: {e}"))),
            }
        }
    }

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

    pub fn update(models_dir: &Path, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        fs::create_dir_all(models_dir)?;
        let _lock = SelectionLock::acquire(models_dir)?;
        let mut sel = Self::read(models_dir)?;
        let before = sel.clone();
        change(&mut sel);
        if sel != before {
            sel.save(models_dir)?;
        }
        Ok(sel)
    }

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

    pub fn set_wanted_if_absent(&mut self, models_dir: &Path, catalog: &Catalog, comp_id: &str, wanted: bool) {
        if wanted {
            self.include(catalog, comp_id, Some(&[]));
        } else if !models_dir.join(comp_id).join("manifest.json").is_file() {
            self.exclude_components.insert(comp_id.to_string());
        }
    }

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

pub const SIGLIP: &str = "siglip2-base";

pub const SELECTION_LOCK_FILE: &str = "selection.lock";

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
                crate::download::remove_dir_patiently(&dir, crate::download::REMOVE_WAIT)?;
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

pub const PLACED_BY_HAND: &str = "adult-text";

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
        if !ft.is_dir() || name.starts_with('.') || name == PLACED_BY_HAND {
            continue;
        }
        let Some(comp) = catalog.component(&name) else {
            if entry.path().join("manifest.json").is_file() {
                if !dry_run {
                    crate::download::remove_dir_patiently(&entry.path(), crate::download::REMOVE_WAIT)?;
                }
                removed.push(format!("{name}/"));
            }
            continue;
        };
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

// PRIVACY: Uninstall runs this in a folder the user picked, which may hold other things. Only files whose name and size the catalog or the model's own manifest lists go; links are never followed. Returns true when a model folder is left.
pub fn remove_from_shared_folder(models_dir: &Path, catalog: &Catalog) -> bool {
    if !is_plain_dir(models_dir) {
        return fs::symlink_metadata(models_dir).is_ok();
    }
    for comp in &catalog.components {
        let dir = models_dir.join(&comp.id);
        if validate_component_id(&comp.id).is_ok() && is_plain_dir(&dir) {
            for staged in update_dirs(&dir) {
                let old = staged.join(crate::download::UPDATE_OLD_DIR);
                if is_plain_dir(&old) {
                    remove_listed_files(&old, comp);
                    let _ = fs::remove_dir(&old);
                }
                remove_listed_files(&staged, comp);
                let ready = staged.join(crate::download::UPDATE_READY_FILE);
                if fs::symlink_metadata(&ready).is_ok_and(|m| m.is_file() && m.len() == 0) {
                    let _ = fs::remove_file(&ready);
                }
                let _ = fs::remove_dir(&staged);
            }
            remove_listed_files(&dir, comp);
            let _ = fs::remove_dir(&dir);
        }
    }
    let left = fs::read_dir(models_dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let is_file = e.file_type().is_ok_and(|t| t.is_file());
            !is_file
                && (catalog.component(&e.file_name().to_string_lossy()).is_some()
                    || e.path().join("manifest.json").is_file())
        })
    });
    if !left {
        remove_own_state_files(models_dir);
        let _ = fs::remove_dir(models_dir);
    }
    left
}

fn is_plain_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

fn is_own_selection(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v.get("excludeComponents").is_some_and(|e| e.is_array()))
}

fn remove_listed_files(dir: &Path, comp: &Component) {
    let manifest = dir.join("manifest.json");
    let mut listed: Vec<(String, u64)> = fs::read_to_string(&manifest)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("files").and_then(|f| f.as_array().cloned()))
        .unwrap_or_default()
        .iter()
        .filter_map(|f| Some((f.get("file")?.as_str()?.to_string(), f.get("size")?.as_u64()?)))
        .collect();
    if !listed.is_empty()
        && let Ok(m) = fs::symlink_metadata(&manifest)
    {
        listed.push(("manifest.json".to_string(), m.len()));
    }
    listed.extend(comp.files.iter().map(|f| (f.path.clone(), f.size)));
    for (rel, size) in listed {
        if validate_rel_path(&rel).is_err() {
            continue;
        }
        let path = dir.join(&rel);
        let parents: Vec<&Path> = path.ancestors().skip(1).take_while(|p| *p != dir).collect();
        if !parents.iter().all(|p| is_plain_dir(p)) {
            continue;
        }
        let len_of = |p: &Path| fs::symlink_metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len());
        if len_of(&path) == Some(size) {
            let _ = fs::remove_file(&path);
        }
        let part = part_of(&path);
        if len_of(&part).is_some_and(|n| n <= size) {
            let _ = fs::remove_file(&part);
        }
        for p in parents {
            let _ = fs::remove_dir(p);
        }
    }
}

fn remove_own_state_files(models_dir: &Path) {
    let selection = Selection::path(models_dir);
    if is_own_selection(&selection) {
        let _ = fs::remove_file(&selection);
    }
    for name in [SELECTION_LOCK_FILE, crate::download::DOWNLOAD_LOCK_FILE] {
        let p = models_dir.join(name);
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() == 0) {
            let _ = fs::remove_file(&p);
        }
    }
}

pub(crate) fn update_dirs(comp_dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(comp_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name().to_string_lossy().starts_with(crate::download::UPDATE_DIR_PREFIX)
                && e.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|e| e.path())
        .collect()
}

pub(crate) fn old_manifest_in_use(dir: &Path, comp: &Component) -> bool {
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
                    crate::download::remove_dir_patiently(&entry.path(), crate::download::REMOVE_WAIT)?;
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
