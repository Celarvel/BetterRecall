// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! New models that come with an app update: loaded into `<models>\.staged-update` first, switched in after the update.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::{
    Catalog, CatalogFile, Component, ModelSet, is_sha256_lower_hex, join_base_url, validate_component_id,
    validate_rel_path,
};
use crate::download::{
    ComponentState, FetchProgress, InstallOptions, ModelsDirLock, REMOVE_WAIT, existing_part_len,
    file_matches_catalog, installed_state, is_replace_blocked, part_path, remove_dir_patiently,
};
use crate::error::FetchError;
use crate::selection::Selection;

pub const STAGED_DIR: &str = ".staged-update";
pub const PLAN_FORMAT: u32 = 1;
pub const MAX_PLAN_BYTES: u64 = 1024 * 1024;

const PLAN_FILE: &str = "plan.json";
const READY_FILE: &str = "ready";
const OLD_DIR: &str = ".old";
const DONE_DIR: &str = ".done";
const MANIFEST: &str = "manifest.json";
pub const STAGE_TIME_LIMIT: Duration = Duration::from_secs(30 * 60);
const STAGE_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
const KEEP_UNFINISHED_FOR: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const SWITCH_RETRY_FOR: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPlan {
    pub format: u32,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_dir: Option<PathBuf>,
    #[serde(default)]
    pub install_bytes: u64,
    pub repo: String,
    pub revision: String,
    pub components: Vec<PlanComponent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanComponent {
    pub id: String,
    pub files: Vec<CatalogFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leftover {
    Nothing,
    Switched(Vec<String>),
    Unfinished(ModelPlan),
    Kept,
    Dropped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staged {
    Ready,
    TimeUp,
}

impl ModelPlan {
    fn new(catalog: &Catalog, version: &str, components: Vec<PlanComponent>) -> Self {
        Self {
            format: PLAN_FORMAT,
            version: version.to_string(),
            models_dir: None,
            install_bytes: 0,
            repo: catalog.repo.clone(),
            revision: catalog.revision.clone(),
            components,
        }
    }

    pub fn from_json(raw: &[u8]) -> Result<Self, FetchError> {
        if raw.len() as u64 > MAX_PLAN_BYTES {
            return Err(FetchError::Catalog("model plan is too large".to_string()));
        }
        let plan: Self = serde_json::from_slice(raw)
            .map_err(|e| FetchError::Catalog(format!("failed to parse the model plan: {e}")))?;
        plan.validate()?;
        Ok(plan)
    }

    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.files().fold(0u64, |a, (_, f)| a.saturating_add(f.size))
    }

    fn files(&self) -> impl Iterator<Item = (&str, &CatalogFile)> {
        self.components.iter().flat_map(|c| c.files.iter().map(move |f| (c.id.as_str(), f)))
    }

    fn catalog(&self) -> Catalog {
        Catalog {
            repo: self.repo.clone(),
            revision: self.revision.clone(),
            base_url: format!("https://huggingface.co/{}/resolve/{}/", self.repo, self.revision),
            components: Vec::new(),
        }
    }

    pub fn install_options(&self) -> InstallOptions {
        InstallOptions::for_catalog(&self.catalog())
    }

    // PRIVACY: The plan holds no address, so files can only come from the model host the app itself knows.
    pub fn validate(&self) -> Result<(), FetchError> {
        let bad = |what: String| Err(FetchError::Catalog(format!("model plan: {what}")));
        if self.format != PLAN_FORMAT {
            return bad(format!("unknown format {}", self.format));
        }
        self.catalog().validate()?;
        let mut ids = HashSet::new();
        for comp in &self.components {
            validate_component_id(&comp.id)?;
            if comp.id.starts_with('.') || [PLAN_FILE, READY_FILE].contains(&comp.id.as_str()) {
                return bad(format!("invalid component id '{}'", comp.id));
            }
            if !ids.insert(comp.id.to_ascii_lowercase()) || comp.files.is_empty() {
                return bad(format!("component '{}' is listed twice or empty", comp.id));
            }
            let mut paths = HashSet::new();
            for file in &comp.files {
                validate_rel_path(&file.path)?;
                if !paths.insert(file.path.to_ascii_lowercase()) || !is_sha256_lower_hex(&file.sha256) {
                    return bad(format!("invalid file '{}/{}'", comp.id, file.path));
                }
            }
        }
        Ok(())
    }

    fn matches_catalog(&self, catalog: &Catalog) -> bool {
        self.files().all(|(id, f)| {
            catalog.component(id).is_some_and(|c| {
                c.files.iter().any(|x| x.path == f.path && x.size == f.size && x.sha256 == f.sha256)
            })
        })
    }
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn missing_files(
    models_dir: &Path,
    comp: &Component,
    selection: &Selection,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<PlanComponent>, FetchError> {
    let dir = models_dir.join(&comp.id);
    let mut files = Vec::new();
    for f in comp.files.iter().filter(|f| selection.wants_file(&comp.id, f)) {
        if !file_matches_catalog(&dir.join(&f.path), f.size, &f.sha256, cancel)? {
            files.push(CatalogFile { backend: None, ..f.clone() });
        }
    }
    Ok((!files.is_empty()).then(|| PlanComponent { id: comp.id.clone(), files }))
}

// PRIVACY: Only models that are on this PC are renewed. One the user removed or left for later is not fetched.
pub fn plan_for_installed(
    models_dir: &Path,
    catalog: &Catalog,
    set: ModelSet,
    selection: &Selection,
    version: &str,
) -> Result<ModelPlan, FetchError> {
    let mut out = Vec::new();
    for comp in catalog.components_for(set) {
        let dir = models_dir.join(&comp.id);
        let Some(manifest) = comp.files.iter().find(|f| f.path == MANIFEST) else {
            continue;
        };
        let path = dir.join(MANIFEST);
        if !selection.wants_component(&comp.id)
            || selection.removed_components.contains(&comp.id)
            || is_link(&dir)
            || !path.is_file()
            || file_matches_catalog(&path, manifest.size, &manifest.sha256, &|| false)?
        {
            continue;
        }
        out.extend(missing_files(models_dir, comp, selection, &|| false)?);
    }
    Ok(ModelPlan::new(catalog, version, out))
}

pub fn plan_for_set(
    models_dir: &Path,
    catalog: &Catalog,
    set: ModelSet,
    selection: &Selection,
    version: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<ModelPlan>, FetchError> {
    let states = installed_state(models_dir, catalog);
    let complete = |id: &str| states.iter().any(|(c, s)| c == id && *s == ComponentState::Complete);
    let mut out = Vec::new();
    for comp in catalog.components_for(set) {
        if !selection.wants_component(&comp.id) || complete(&comp.id) {
            continue;
        }
        if is_link(&models_dir.join(&comp.id)) {
            return Ok(None);
        }
        out.extend(missing_files(models_dir, comp, selection, cancel)?);
    }
    Ok(Some(ModelPlan::new(catalog, version, out)))
}

fn staged_dir(models_dir: &Path) -> PathBuf {
    models_dir.join(STAGED_DIR)
}

fn read_plan(dir: &Path) -> Option<ModelPlan> {
    if is_link(dir) {
        return None;
    }
    let path = dir.join(PLAN_FILE);
    if fs::metadata(&path).ok()?.len() > MAX_PLAN_BYTES {
        return None;
    }
    ModelPlan::from_json(&fs::read(path).ok()?).ok()
}

fn plan_mark(dir: &Path) -> Option<String> {
    let digest: [u8; 32] = Sha256::digest(fs::read(dir.join(PLAN_FILE)).ok()?).into();
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn is_ready(dir: &Path) -> bool {
    fs::read_to_string(dir.join(READY_FILE)).is_ok_and(|t| plan_mark(dir).is_some_and(|m| m == t))
}

pub fn staged_plan(models_dir: &Path) -> Option<(ModelPlan, bool)> {
    let dir = staged_dir(models_dir);
    read_plan(&dir).map(|p| (p, is_ready(&dir)))
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), FetchError> {
    let tmp = part_path(path);
    let write = || -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    };
    write().map_err(|e| FetchError::io(format!("writing {}", path.display()), e))
}

fn unlink(path: &Path) -> Result<(), FetchError> {
    fs::remove_dir(path)
        .or_else(|_| fs::remove_file(path))
        .map_err(|e| FetchError::io(format!("removing the link {}", path.display()), e))
}

fn gone(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

fn claim_dir(models_dir: &Path, plan: &ModelPlan, lock: &ModelsDirLock) -> Result<PathBuf, FetchError> {
    let dir = staged_dir(models_dir);
    if is_link(&dir) {
        unlink(&dir)?;
    }
    let old = read_plan(&dir);
    if old.is_some() {
        put_back_all(models_dir, &dir)?;
    } else {
        discard_staged(models_dir, lock)?;
    }
    let prepare = |e| FetchError::io(format!("preparing {}", dir.display()), e);
    fs::create_dir_all(&dir).map_err(prepare)?;
    gone(fs::remove_file(dir.join(READY_FILE))).map_err(prepare)?;
    let is_planned = |id: &str, f: &CatalogFile| {
        plan.files().any(|(i, n)| i == id && n.path == f.path && n.size == f.size && n.sha256 == f.sha256)
    };
    for (id, f) in old.iter().flat_map(ModelPlan::files).filter(|(id, f)| !is_planned(id, f)) {
        let path = dir.join(id).join(&f.path);
        gone(fs::remove_file(part_path(&path))).and_then(|()| gone(fs::remove_file(&path))).map_err(prepare)?;
    }
    let raw = serde_json::to_vec(plan).map_err(|e| FetchError::Catalog(e.to_string()))?;
    write_synced(&dir.join(PLAN_FILE), &raw)?;
    Ok(dir)
}

pub fn has_staged(models_dir: &Path) -> bool {
    let dir = staged_dir(models_dir);
    !is_link(&dir) && read_plan(&dir).is_some()
}

pub fn stage_later(models_dir: &Path, plan: &ModelPlan, lock: &ModelsDirLock) -> Result<(), FetchError> {
    plan.validate()?;
    claim_dir(models_dir, plan, lock).map(drop)
}

// LOCK: The caller holds the models folder lock, so no other download, switch or cleanup touches the staging folder.
pub fn stage(
    models_dir: &Path,
    plan: &ModelPlan,
    opts: &InstallOptions,
    lock: &ModelsDirLock,
    progress: &dyn FetchProgress,
    cancel: &dyn Fn() -> bool,
) -> Result<(), FetchError> {
    plan.validate()?;
    if let Some(c) = plan.components.iter().find(|c| is_link(&models_dir.join(&c.id))) {
        return Err(FetchError::Catalog(format!("the folder of model '{}' is a link", c.id)));
    }
    let dir = claim_dir(models_dir, plan, lock)?;
    let mut pending = Vec::new();
    let (mut total, mut to_fetch) = (0u64, 0u64);
    for (id, f) in plan.files() {
        let dest = dir.join(id).join(&f.path);
        let have = |p: &Path| file_matches_catalog(p, f.size, &f.sha256, cancel);
        if have(&dest)? || have(&models_dir.join(id).join(&f.path))? {
            continue;
        }
        let part = existing_part_len(&part_path(&dest))?;
        total = total.saturating_add(f.size);
        to_fetch = to_fetch.saturating_add(if part <= f.size { f.size - part } else { f.size });
        pending.push((id, f, dest));
    }
    if to_fetch > 0 {
        let needed = to_fetch.saturating_add(to_fetch.div_ceil(20)).saturating_add(plan.install_bytes);
        let available = (opts.free_space)(models_dir)?;
        if available < needed {
            return Err(FetchError::NotEnoughSpace { needed, available });
        }
    }
    progress.total(total);
    let online = Cell::new(false);
    let downloader = opts.downloader.clone().with_answer_timeout(STAGE_ANSWER_TIMEOUT);
    for (id, f, dest) in pending {
        let url = join_base_url(&opts.base_url, id, &f.path);
        progress.file(&format!("{id}/{}", f.path));
        let fetch = || {
            downloader
                .download_file_in_run(&url, &dest, f.size, &f.sha256, progress, cancel, &online)
        };
        let part = part_path(&dest);
        let resumed = part.exists();
        match fetch() {
            Err(FetchError::Verify { .. }) if resumed && !part.exists() => fetch()?,
            other => other?,
        }
    }
    for (id, f) in plan.files() {
        let path = dir.join(id).join(&f.path);
        if path.is_file() {
            OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|h| h.sync_all())
                .map_err(|e| FetchError::io(format!("flushing {}", path.display()), e))?;
        }
    }
    if cancel() {
        return Err(FetchError::Cancelled);
    }
    let mark = plan_mark(&dir).unwrap_or_default();
    write_synced(&dir.join(READY_FILE), mark.as_bytes())
}

#[allow(clippy::too_many_arguments)]
pub fn stage_within(
    limit: Duration,
    models_dir: &Path,
    plan: &ModelPlan,
    opts: &InstallOptions,
    lock: &ModelsDirLock,
    progress: &dyn FetchProgress,
    cancel: &dyn Fn() -> bool,
) -> Result<Staged, FetchError> {
    let started = Instant::now();
    match stage(models_dir, plan, opts, lock, progress, &|| cancel() || started.elapsed() >= limit) {
        Ok(()) => Ok(Staged::Ready),
        Err(FetchError::Cancelled) if !cancel() => Ok(Staged::TimeUp),
        Err(e) => Err(e),
    }
}

fn move_file(from: &Path, to: &Path, model_file: &Path, started: Instant) -> Result<(), FetchError> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| FetchError::io(format!("creating {}", parent.display()), e))?;
    }
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if is_replace_blocked(&e) => {
                if started.elapsed() >= SWITCH_RETRY_FOR {
                    return Err(FetchError::FileOpen { path: model_file.to_path_buf() });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(FetchError::io(format!("moving {} to {}", from.display(), to.display()), e)),
        }
    }
}

fn switch_in(models_dir: &Path, dir: &Path, comp: &PlanComponent) -> Result<(), FetchError> {
    let started = Instant::now();
    let (new_dir, now_dir, old_dir) = (dir.join(&comp.id), models_dir.join(&comp.id), dir.join(OLD_DIR).join(&comp.id));
    if !new_dir.exists() {
        return Ok(());
    }
    if !now_dir.exists() && !old_dir.exists() {
        return move_file(&new_dir, &now_dir, &now_dir, started);
    }
    let last = |f: &&CatalogFile| f.path == MANIFEST;
    for f in comp.files.iter().filter(|f| !last(f)).chain(comp.files.iter().filter(last)) {
        let (new, now, old) = (new_dir.join(&f.path), now_dir.join(&f.path), old_dir.join(&f.path));
        if !new.is_file() {
            continue;
        }
        if now.is_file() && !old.exists() {
            move_file(&now, &old, &now, started)?;
        }
        move_file(&new, &now, &now, started)?;
    }
    if old_dir.exists() {
        move_file(&old_dir, &dir.join(DONE_DIR).join(&comp.id), &now_dir, started)?;
    }
    Ok(())
}

fn put_back(old: &Path, now: &Path, new: &Path, started: Instant) -> Result<(), FetchError> {
    let list = match fs::read_dir(old) {
        Ok(l) => l,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(FetchError::io(format!("reading {}", old.display()), e)),
    };
    for entry in list {
        let entry = entry.map_err(|e| FetchError::io(format!("reading {}", old.display()), e))?;
        let (old, now, new) = (entry.path(), now.join(entry.file_name()), new.join(entry.file_name()));
        if old.is_dir() {
            put_back(&old, &now, &new, started)?;
            continue;
        }
        if now.is_file() && !new.exists() {
            move_file(&now, &new, &now, started)?;
        }
        move_file(&old, &now, &now, started)?;
    }
    let _ = fs::remove_dir(old);
    Ok(())
}

fn put_back_all(models_dir: &Path, dir: &Path) -> Result<(), FetchError> {
    put_back(&dir.join(OLD_DIR), models_dir, dir, Instant::now())
}

pub fn discard_staged(models_dir: &Path, _lock: &ModelsDirLock) -> Result<(), FetchError> {
    let dir = staged_dir(models_dir);
    if is_link(&dir) {
        return unlink(&dir);
    }
    if !dir.exists() {
        return Ok(());
    }
    put_back_all(models_dir, &dir)?;
    gone(fs::remove_file(dir.join(PLAN_FILE)))
        .and_then(|()| gone(remove_dir_patiently(&dir, REMOVE_WAIT)))
        .map_err(|e| FetchError::io(format!("removing {}", dir.display()), e))
}

pub fn wants_staged(catalog: &Catalog, set: ModelSet, selection: &Selection, id: &str) -> bool {
    selection.wants_component(id)
        && !selection.removed_components.contains(id)
        && catalog.components_for(set).iter().any(|c| c.id == id)
}

fn has_unchanged_files(
    models_dir: &Path,
    catalog: &Catalog,
    selection: &Selection,
    comp: &PlanComponent,
) -> Result<bool, FetchError> {
    let Some(all) = catalog.component(&comp.id) else {
        return Ok(false);
    };
    let dir = models_dir.join(&comp.id);
    for f in all.files.iter().filter(|f| selection.wants_file(&comp.id, f)) {
        if !comp.files.iter().any(|p| p.path == f.path)
            && !file_matches_catalog(&dir.join(&f.path), f.size, &f.sha256, &|| false)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

// LOCK: The caller holds the models folder lock and has closed every process that reads the models.
pub fn switch_staged(
    models_dir: &Path,
    catalog: &Catalog,
    version: &str,
    wanted: &dyn Fn(&str) -> bool,
    lock: &ModelsDirLock,
) -> Result<Vec<String>, FetchError> {
    let dir = staged_dir(models_dir);
    let Some(mut plan) = read_plan(&dir).filter(|p| p.version == version && is_ready(&dir)) else {
        return Ok(Vec::new());
    };
    let mut whole = plan.matches_catalog(catalog);
    if whole {
        let selection = Selection::load(models_dir);
        let mut kept = Vec::new();
        for comp in std::mem::take(&mut plan.components) {
            if wanted(&comp.id) && has_unchanged_files(models_dir, catalog, &selection, &comp)? {
                kept.push(comp);
                continue;
            }
            let (now, id) = (models_dir.join(&comp.id), Path::new(&comp.id));
            if now.exists() {
                put_back(&dir.join(OLD_DIR).join(id), &now, &dir.join(id), Instant::now())?;
            }
        }
        plan.components = kept;
    }
    for (id, f) in plan.files() {
        let place = |base: &Path| file_matches_catalog(&base.join(id).join(&f.path), f.size, &f.sha256, &|| false);
        whole = whole && !is_link(&models_dir.join(id)) && (place(&dir)? || place(models_dir)?);
    }
    if !whole {
        discard_staged(models_dir, lock)?;
        return Err(FetchError::Verify { path: dir });
    }
    for comp in &plan.components {
        if let Err(e) = switch_in(models_dir, &dir, comp) {
            let id = Path::new(&comp.id);
            put_back(&dir.join(OLD_DIR).join(id), &models_dir.join(id), &dir.join(id), Instant::now())?;
            return Err(e);
        }
    }
    let _ = fs::remove_file(dir.join(PLAN_FILE));
    let _ = remove_dir_patiently(&dir, REMOVE_WAIT);
    Ok(plan.components.into_iter().map(|c| c.id).collect())
}

pub fn settle_staged(
    models_dir: &Path,
    catalog: &Catalog,
    set: ModelSet,
    version: &str,
    is_for_offered_update: &dyn Fn(&str) -> bool,
) -> Result<Leftover, FetchError> {
    let dir = staged_dir(models_dir);
    if fs::symlink_metadata(&dir).is_err() {
        return Ok(Leftover::Nothing);
    }
    let Some(lock) = ModelsDirLock::try_acquire(models_dir)? else {
        return Ok(Leftover::Kept);
    };
    if let Some(plan) = read_plan(&dir) {
        if plan.version == version && plan.matches_catalog(catalog) {
            return if is_ready(&dir) {
                let selection = Selection::load(models_dir);
                let wanted = |id: &str| wants_staged(catalog, set, &selection, id);
                switch_staged(models_dir, catalog, version, &wanted, &lock).map(Leftover::Switched)
            } else {
                Ok(Leftover::Unfinished(plan))
            };
        }
        let is_old = fs::metadata(dir.join(PLAN_FILE))
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > KEEP_UNFINISHED_FOR));
        if is_for_offered_update(&plan.version) && (is_ready(&dir) || !is_old) {
            return Ok(Leftover::Kept);
        }
    }
    discard_staged(models_dir, &lock).map(|()| Leftover::Dropped)
}
