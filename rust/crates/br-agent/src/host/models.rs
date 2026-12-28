// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Model catalog inspection and verified Hugging Face downloads for the Models page (R7, stage I4).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, ModelComponent, ModelFileList, ModelsList, ModelsProgress, NeededModel};
use br_core::{AgentError, CancelToken, CommandProcessor};
use br_contracts::Edition;
use br_fetch::{
    Catalog, Component, ComponentState, Downloader, FetchError, FetchProgress, InstallOptions,
    LITE_EMBEDDER, ModelSet, available_disk_space, install_components, installed_state,
    remaining_bytes, remaining_bytes_with,
};

use crate::util::AgentLog;
use crate::worker::WorkerSupervisor;

const COMPONENT_META: [(&str, &str, &str); 10] = [
    ("embeddinggemma-2", "BetterRecall Embedding 1.2", "Search"),
    (
        "embeddinggemma-2-lite",
        "BetterRecall Embedding 1.0 Lite",
        "Text search (BetterRecall Lite)",
    ),
    ("nsfw-filter", "Celarvel NSFW Filter 1.1", "Explicit-image filter"),
    ("ocr", "BetterRecall OCR", "On-screen text"),
    ("ner", "BetterRecall NER 1.0", "Redaction of names, addresses and other personal data"),
    ("siglip2-base", "SigLIP 2", "NPU image search fallback"),
    ("whisper-large-v3-turbo", "Whisper", "Audio transcription"),
    ("whisper-small", "Whisper small", "Audio transcription (smaller, CPU-friendly)"),
    ("whisper-base", "Whisper base", "Audio transcription (smallest)"),
    ("silero-vad", "Silero VAD", "Speech detection for transcription"),
];

const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);

pub fn audio_components(
    settings: &br_contracts::Settings,
    installed: &dyn Fn(&str) -> bool,
) -> Vec<&'static str> {
    use br_contracts::whisper_models as wm;
    let model = wm::audio_model(&settings.audio.whisper_model, settings.budget.whisper_rule, installed);
    vec![wm::VAD_COMPONENT, wm::component_id(model)]
}

pub fn settings_needs(models_dir: &Path, catalog: &Catalog, s: &br_contracts::Settings) -> ModelFileList {
    let mut out = ModelFileList::default();
    let absent = |id: &str| {
        catalog.component(id).is_some() && !models_dir.join(id).join("manifest.json").is_file()
    };
    if Edition::parse(&s.inference.edition) != Edition::Lite {
        let w = s.audio.whisper_model.trim().to_ascii_lowercase();
        if (s.audio.system || s.audio.mic) && br_contracts::whisper_models::MODELS.contains(&w.as_str()) {
            for id in [
                br_contracts::whisper_models::VAD_COMPONENT,
                br_contracts::whisper_models::component_id(&w),
            ] {
                if absent(id) {
                    out.add(id, &[]);
                }
            }
        }
        let emb = match s.inference.embedding_model.trim() {
            "siglip2" => Some(br_fetch::selection::SIGLIP),
            "betterrecall" => Some(br_contracts::embedding_models::COMPONENT_FULL),
            _ => None,
        };
        if let Some(id) = emb
            && absent(id)
        {
            out.add(id, &[]);
        }
    }
    let p = s.privacy.nsfw_precision.trim();
    let id = br_contracts::nsfw::FILTER_COMPONENT;
    let filter_wanted = br_contracts::nsfw::filter_model_wanted(s);
    if filter_wanted && absent(id) {
        out.add(id, &[]);
    } else if filter_wanted && matches!(p, "fp32" | "fp16" | "int8") {
        let f = br_contracts::nsfw::filter_file(p);
        let listed = catalog
            .component(id)
            .is_some_and(|c| c.files.iter().any(|x| x.path == f));
        if listed && !models_dir.join(id).join(&f).is_file() {
            out.add(id, &[f.as_str()]);
        }
    }
    out
}

pub fn runtime_setting_needs(
    models_dir: &Path,
    catalog: &Catalog,
    s: &br_contracts::Settings,
    intel_npu: bool,
    intel_gpu: bool,
) -> ModelFileList {
    let mut out = ModelFileList::default();
    let missing = |id: &str, files: &[&str]| -> Vec<String> {
        let Some(comp) = catalog.component(id) else {
            return Vec::new();
        };
        let dir = models_dir.join(id);
        if !dir.join("manifest.json").is_file() {
            return Vec::new();
        }
        files
            .iter()
            .filter(|f| comp.files.iter().any(|x| x.path == **f))
            .filter(|f| !dir.join(f).is_file())
            .map(|f| (*f).to_string())
            .collect()
    };
    // PRIVACY: without this file the filter cannot use the NPU and may be left with a weaker version.
    let npu_filter = intel_npu
        && br_contracts::nsfw::filter_model_wanted(s)
        && matches!(s.privacy.nsfw_device.trim(), "" | "auto" | "npu");
    if npu_filter {
        let file = br_contracts::nsfw::filter_file(br_contracts::nsfw::NPU_PRECISION);
        if !missing(br_contracts::nsfw::FILTER_COMPONENT, &[&file]).is_empty() {
            out.add(br_contracts::nsfw::FILTER_COMPONENT, &[&file]);
        }
    }
    if !s.ocr.enabled {
        return out;
    }
    if s.ocr.engine.trim() != "windows" && s.ocr.model.trim() != "auto" {
        let lite = Edition::parse(&s.inference.edition) == Edition::Lite;
        let wanted = br_contracts::ocr_models::wanted_files(
            &s.ocr.model,
            &s.ocr.precision,
            &s.ocr.device,
            lite,
            intel_npu,
            intel_gpu,
        );
        let files = missing("ocr", &wanted);
        if !files.is_empty() {
            let refs: Vec<&str> = files.iter().map(String::as_str).collect();
            out.add("ocr", &refs);
        }
    }
    let ner_file = match s.inference.ner_precision.trim() {
        "full" => Some(br_contracts::ner_models::FULL_FILE),
        "int8" => Some(br_contracts::ner_models::CPU_FILE),
        _ => None,
    };
    if let Some(f) = ner_file {
        let files = missing("ner", &[f]);
        if !files.is_empty() {
            let refs: Vec<&str> = files.iter().map(String::as_str).collect();
            out.add("ner", &refs);
        }
    }
    out
}

pub fn audio_models_ready_in(states: &[(String, ComponentState)], needed: &[&str]) -> bool {
    needed.iter().all(|id| {
        states
            .iter()
            .any(|(cid, st)| cid == id && *st == ComponentState::Complete)
    })
}

pub fn component_meta(id: &str) -> (&str, &str) {
    for &(cid, title, desc) in &COMPONENT_META {
        if cid == id {
            return (title, desc);
        }
    }
    (id, "")
}

pub fn component_meta_in<'a>(models_dir: &Path, id: &'a str) -> (&'a str, &'a str) {
    let (title, desc) = component_meta(id);
    if id == br_contracts::embedding_models::COMPONENT_FULL
        || id == br_contracts::embedding_models::COMPONENT_LITE
    {
        let manifest_path = models_dir.join(id).join("manifest.json");
        if let Ok(raw) = std::fs::read_to_string(&manifest_path)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(model_id) = val.get("id").and_then(|v| v.as_str())
        {
            let release = val.get("release").and_then(|v| v.as_str());
            let lite = id == br_contracts::embedding_models::COMPONENT_LITE;
            return (
                br_contracts::embedding_models::display_name_for_release(model_id, release, lite),
                desc,
            );
        }
    }
    (title, desc)
}

pub fn listed_title<'a>(models_dir: &Path, id: &'a str, state: ComponentState) -> (&'a str, &'a str, bool) {
    let (disk_title, desc) = component_meta_in(models_dir, id);
    let (catalog_title, _) = component_meta(id);
    let embedding = id == br_contracts::embedding_models::COMPONENT_FULL
        || id == br_contracts::embedding_models::COMPONENT_LITE;
    if embedding && state == ComponentState::Partial && disk_title != catalog_title {
        (catalog_title, desc, true)
    } else {
        (disk_title, desc, false)
    }
}

fn state_str(state: ComponentState) -> &'static str {
    match state {
        ComponentState::Missing => "missing",
        ComponentState::Partial => "partial",
        ComponentState::Complete => "complete",
    }
}

pub const NOT_NEEDED: &str = "not-needed";

fn left_to_fetch(models_dir: &Path, comp: &Component, selection: &br_fetch::Selection) -> u64 {
    let by_length = remaining_bytes_with(models_dir, comp, selection, false);
    let dir = models_dir.join(&comp.id);
    if !dir.join("manifest.json").is_file() {
        return by_length;
    }
    let outdated = br_fetch::outdated_files(models_dir, comp);
    if !outdated.contains(&"manifest.json") {
        return by_length;
    }
    // A new version of a file can have the length of the old one.
    let same_length = |f: &&br_fetch::CatalogFile| std::fs::metadata(dir.join(&f.path)).is_ok_and(|m| m.len() == f.size);
    let changed: u64 = comp.files.iter().filter(|f| outdated.contains(&f.path.as_str())).filter(same_length).map(|f| f.size).sum();
    by_length + changed
}

pub fn set_bytes(
    models_dir: &Path,
    catalog: &Catalog,
    set: ModelSet,
    selection: &br_fetch::Selection,
) -> u64 {
    let mut plain = selection.clone();
    plain.exclude_components.remove(br_contracts::nsfw::FILTER_COMPONENT);
    let everything = plain == br_fetch::Selection::default();
    let absent = |id: &str| {
        std::fs::read_dir(models_dir.join(id)).map_or(true, |mut d| d.next().is_none())
    };
    catalog
        .components_for(set)
        .into_iter()
        .map(|c| {
            if everything && selection.wants_component(&c.id) && absent(&c.id) {
                c.bytes
            } else {
                left_to_fetch(models_dir, c, selection)
            }
        })
        .fold(0u64, u64::saturating_add)
}

pub fn list_models(
    models_dir: &Path,
    catalog: &Catalog,
    downloading: bool,
    needed: &ModelFileList,
) -> ModelsList {
    let states: HashMap<String, ComponentState> = installed_state(models_dir, catalog)
        .into_iter()
        .collect();
    let selection = br_fetch::Selection::load(models_dir);
    let components = catalog
        .components
        .iter()
        .map(|c| {
            let state = states
                .get(&c.id)
                .copied()
                .unwrap_or(ComponentState::Missing);
            let (title, desc, update_pending) = listed_title(models_dir, &c.id, state);
            ModelComponent {
                id: c.id.clone(),
                title: title.to_string(),
                description: desc.to_string(),
                sets: c.sets.clone(),
                bytes: if state == ComponentState::Partial {
                    left_to_fetch(models_dir, c, &selection)
                } else {
                    c.bytes
                },
                state: if state == ComponentState::Missing && !selection.wants_component(&c.id) {
                    NOT_NEEDED.to_string()
                } else {
                    state_str(state).to_string()
                },
                update_pending,
            }
        })
        .collect();

    ModelsList {
        models_dir: models_dir.to_string_lossy().into_owned(),
        repo: catalog.repo.clone(),
        revision: catalog.revision.clone(),
        components,
        full_bytes: 0,
        minimal_bytes: 0,
        lite_bytes: 0,
        variant_bytes: 0,
        free_bytes: available_disk_space(models_dir).unwrap_or(0),
        downloading,
        needed: needed_models(models_dir, catalog, needed),
        waits_for_unmetered: Vec::new(),
        agent_download: None,
    }
}

pub fn needed_for_edition(mut list: ModelFileList, catalog: &Catalog, lite: bool) -> ModelFileList {
    if lite {
        list.components.retain(|id, _| {
            catalog
                .component(id)
                .is_some_and(|c| c.sets.iter().any(|s| s == br_fetch::ModelSet::Lite.as_str()))
        });
    }
    list
}

pub fn auto_fetch_ocr(
    needed: &ModelFileList,
    catalog: &Catalog,
    lite: bool,
    downloading: bool,
    applying: bool,
    already_tried: &HashSet<Vec<String>>,
) -> Option<Vec<String>> {
    if downloading || applying {
        return None;
    }
    let filtered = needed_for_edition(needed.clone(), catalog, lite);
    let files = filtered.components.get("ocr")?;
    if files.is_empty() {
        return None;
    }
    let list: Vec<String> = files.iter().cloned().collect();
    if already_tried.contains(&list) {
        return None;
    }
    Some(list)
}

pub fn put_off(needed: &ModelFileList, id: &str) -> bool {
    needed.later_added.contains(id) && needed.components.get(id).is_some_and(|f| f.is_empty())
}

pub fn needed_models(
    models_dir: &Path,
    catalog: &Catalog,
    needed: &ModelFileList,
) -> Vec<NeededModel> {
    needed
        .components
        .iter()
        .filter_map(|(id, files)| {
            let comp = catalog.component(id)?;
            if put_off(needed, id) {
                let bytes = remaining_bytes(models_dir, comp, false);
                let (title, _) = component_meta_in(models_dir, id);
                return (bytes > 0).then(|| NeededModel {
                    id: id.clone(),
                    title: title.to_string(),
                    files: Vec::new(),
                    bytes,
                    later: true,
                });
            }
            let dir = models_dir.join(id);
            let installed = dir.join("manifest.json").is_file();
            let missing: Vec<&br_fetch::CatalogFile> = comp
                .files
                .iter()
                .filter(|f| {
                    if files.is_empty() || !installed {
                        true
                    } else {
                        files.contains(&f.path)
                    }
                })
                .filter(|f| {
                    !std::fs::metadata(dir.join(&f.path))
                        .is_ok_and(|m| m.is_file() && m.len() == f.size)
                })
                .collect();
            if missing.is_empty() {
                return None;
            }
            let (title, _) = component_meta_in(models_dir, id);
            Some(NeededModel {
                id: id.clone(),
                title: title.to_string(),
                files: if files.is_empty() || !installed {
                    Vec::new()
                } else {
                    missing.iter().map(|f| f.path.clone()).collect()
                },
                bytes: missing.iter().map(|f| f.size).sum(),
                later: false,
            })
        })
        .collect()
}

fn resolve_target<'a>(
    catalog: &'a Catalog,
    target: &str,
    audio: &[&str],
) -> Option<Vec<&'a Component>> {
    for set in [ModelSet::Full, ModelSet::Minimal, ModelSet::Lite] {
        if target.eq_ignore_ascii_case(set.as_str()) {
            return Some(catalog.components_for(set));
        }
    }
    if target.eq_ignore_ascii_case("audio") {
        let comps: Vec<&Component> = audio
            .iter()
            .filter_map(|id| catalog.component(id))
            .collect();
        return (!comps.is_empty()).then_some(comps);
    }
    catalog.component(target).map(|c| vec![c])
}

pub fn remove_empty_dir_tree(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut empty = true;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !(is_dir && remove_empty_dir_tree(&path)) {
            empty = false;
        }
    }
    empty && std::fs::remove_dir(dir).is_ok()
}

fn left_out(models_dir: &Path) -> std::collections::BTreeSet<String> {
    let sel = br_fetch::Selection::load(models_dir);
    let filter = br_contracts::nsfw::FILTER_COMPONENT;
    let mut out = sel.removed_components.clone();
    if !sel.wants_component(filter) {
        out.insert(filter.to_string());
    }
    out
}

pub fn stale_components(models_dir: &Path, catalog: &Catalog, edition: Edition) -> Vec<String> {
    let state: HashMap<String, ComponentState> =
        installed_state(models_dir, catalog).into_iter().collect();
    let complete = |id: &str| state.get(id) == Some(&ComponentState::Complete);
    let present = |id: &str| state.get(id).is_some_and(|s| *s != ComponentState::Missing);
    let full_embedder = "embeddinggemma-2";
    match edition {
        Edition::Lite => {
            let in_lite = |c: &&br_fetch::Component| c.sets.iter().any(|s| s == ModelSet::Lite.as_str());
            let removed = left_out(models_dir);
            let done = |id: &str| complete(id) || (removed.contains(id) && !present(id));
            if !catalog.components.iter().filter(in_lite).all(|c| done(&c.id)) {
                return Vec::new();
            }
            catalog
                .components
                .iter()
                .filter(|c| !in_lite(c))
                .filter(|c| present(&c.id))
                .filter(|c| c.id != full_embedder || complete(LITE_EMBEDDER))
                .map(|c| c.id.clone())
                .collect()
        }
        Edition::Full => {
            if present(LITE_EMBEDDER) && complete(full_embedder) {
                vec![LITE_EMBEDDER.to_string()]
            } else {
                Vec::new()
            }
        }
    }
}

// PRIVACY: Nothing is fetched on its own on a PC where models were left for later.
pub fn any_model_here(models_dir: &Path, catalog: &Catalog) -> bool {
    installed_state(models_dir, catalog)
        .iter()
        .any(|(_, s)| *s != ComponentState::Missing)
}

// PRIVACY: A filter model the user removed stays removed.
pub fn filter_removed(models_dir: &Path, catalog: &Catalog) -> bool {
    let filter = br_contracts::nsfw::FILTER_COMPONENT;
    let missing = installed_state(models_dir, catalog)
        .iter()
        .any(|(c, s)| c == filter && *s == ComponentState::Missing);
    missing && br_fetch::Selection::load(models_dir).removed_components.contains(filter)
}

pub fn search_model_without_head(models_dir: &Path, s: &br_contracts::Settings) -> bool {
    let usable = |id: &str| models_dir.join(id).join("manifest.json").is_file();
    s.privacy.nsfw_filter
        && br_contracts::nsfw::head_possible(s)
        && (usable(br_contracts::embedding_models::COMPONENT_FULL) || usable(br_fetch::selection::SIGLIP))
}

pub fn head_update(models_dir: &Path, catalog: &Catalog) -> Option<Component> {
    use br_contracts::embedding_models::{COMPONENT_FULL, EmbeddingPrecision, choice_files, files_for_precision};
    let mut part = catalog.component(COMPONENT_FULL)?.clone();
    let dir = models_dir.join(COMPONENT_FULL);
    let here = |f: &str| dir.join(f).is_file();
    let is_head = |f: &str| f.starts_with("nsfw_head.");
    let ready: Vec<&str> = EmbeddingPrecision::ALL
        .into_iter()
        .map(|p| files_for_precision(p, false))
        .filter(|files| files.iter().all(|f| is_head(f) || here(f)))
        .flatten()
        .collect();
    if ready.is_empty() || !here("manifest.json") {
        return None;
    }
    let choices = choice_files(false);
    part.files.retain(|f| {
        let path = f.path.as_str();
        !choices.contains(&path) || ready.contains(&path) || here(path)
    });
    part.bytes = part.files.iter().map(|f| f.size).sum();
    let outdated = br_fetch::outdated_files(models_dir, &part);
    let only_head = !outdated.is_empty() && outdated.iter().all(|f| *f == "manifest.json" || is_head(f));
    only_head.then_some(part)
}

pub fn setup_mode_after_download(
    models_dir: &Path,
    catalog: &Catalog,
    lite: bool,
    target: &str,
    stored: Option<&str>,
) -> Option<&'static str> {
    if target.eq_ignore_ascii_case(ModelSet::Full.as_str()) {
        return Some(ModelSet::Full.as_str());
    }
    let set = if lite { ModelSet::Lite } else { ModelSet::Minimal };
    let picked = stored.is_some_and(|s| ["full", "minimal"].iter().any(|m| s.eq_ignore_ascii_case(m)));
    let states = installed_state(models_dir, catalog);
    let skipped = left_out(models_dir);
    let mut wanted = catalog.components_for(set);
    wanted.retain(|c| c.id != br_contracts::nsfw::FILTER_COMPONENT || !skipped.contains(&c.id));
    let complete = !wanted.is_empty()
        && wanted.iter().all(|c| states.iter().any(|(id, s)| *id == c.id && *s == ComponentState::Complete));
    (!picked && complete).then_some(ModelSet::Minimal.as_str())
}

pub fn edition_set_missing(models_dir: &Path, catalog: &Catalog, edition: Edition) -> Vec<String> {
    let removed = left_out(models_dir);
    let states: HashMap<String, ComponentState> = installed_state(models_dir, catalog).into_iter().collect();
    let set = if edition == Edition::Lite { ModelSet::Lite } else { ModelSet::Full };
    catalog
        .components_for(set)
        .into_iter()
        .filter(|c| states.get(&c.id) != Some(&ComponentState::Complete) && !removed.contains(&c.id))
        .map(|c| c.id.clone())
        .collect()
}

pub fn edition_set_pending(models_dir: &Path, catalog: &Catalog, edition: Edition) -> bool {
    let state: HashMap<String, ComponentState> =
        installed_state(models_dir, catalog).into_iter().collect();
    let present = |id: &str| state.get(id).is_some_and(|s| *s != ComponentState::Missing);
    let removed = left_out(models_dir);
    let complete = |id: &str| {
        state.get(id) == Some(&ComponentState::Complete) || (removed.contains(id) && !present(id))
    };
    let full_embedder = "embeddinggemma-2";
    match edition {
        Edition::Lite => {
            let in_lite = |c: &&br_fetch::Component| c.sets.iter().any(|s| s == ModelSet::Lite.as_str());
            let incomplete = !catalog.components.iter().filter(in_lite).all(|c| complete(&c.id));
            let full_only_present =
                catalog.components.iter().filter(|c| !in_lite(c)).any(|c| present(&c.id));
            incomplete && full_only_present
        }
        Edition::Full => {
            catalog.component(full_embedder).is_some()
                && !complete(full_embedder)
                && present(LITE_EMBEDDER)
        }
    }
}

pub struct DownloadFlagGuard<'a> {
    flag: &'a AtomicBool,
}

impl Drop for DownloadFlagGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

pub(crate) struct ThrottledSink<'a> {
    emit: RefCell<&'a mut dyn FnMut(ModelsProgress)>,
    done: RefCell<u64>,
    total: RefCell<u64>,
    file: RefCell<Option<String>>,
    file_base: RefCell<u64>,
    last_emit: RefCell<Option<Instant>>,
}

impl<'a> ThrottledSink<'a> {
    pub(crate) fn new(emit: &'a mut dyn FnMut(ModelsProgress)) -> Self {
        Self {
            emit: RefCell::new(emit),
            done: RefCell::new(0),
            total: RefCell::new(0),
            file: RefCell::new(None),
            file_base: RefCell::new(0),
            last_emit: RefCell::new(None),
        }
    }

    fn emit_now(&self, p: ModelsProgress) {
        (self.emit.borrow_mut())(p);
        *self.last_emit.borrow_mut() = Some(Instant::now());
    }

    fn snapshot(&self) -> (u64, u64, Option<String>) {
        (
            *self.done.borrow(),
            *self.total.borrow(),
            self.file.borrow().clone(),
        )
    }
}

impl FetchProgress for ThrottledSink<'_> {
    fn total(&self, bytes: u64) {
        *self.total.borrow_mut() = bytes;
        if bytes > 0 {
            self.emit_now(ModelsProgress {
                phase: "downloading".to_string(),
                done_bytes: 0,
                total_bytes: bytes,
                file: self.file.borrow().clone(),
                error: None,
            });
        }
    }

    fn file(&self, rel_path: &str) {
        *self.file.borrow_mut() = Some(rel_path.to_string());
        *self.file_base.borrow_mut() = *self.done.borrow();
    }

    fn position(&self, offset: u64) {
        let base = *self.file_base.borrow();
        *self.done.borrow_mut() = base.saturating_add(offset);
    }

    fn bytes(&self, delta: u64) {
        let done = {
            let mut d = self.done.borrow_mut();
            *d = d.saturating_add(delta);
            *d
        };
        let due = self
            .last_emit
            .borrow()
            .is_none_or(|t| t.elapsed() >= PROGRESS_MIN_INTERVAL);
        if due {
            let total = *self.total.borrow();
            let file = self.file.borrow().clone();
            self.emit_now(ModelsProgress {
                phase: "downloading".to_string(),
                done_bytes: done,
                total_bytes: total,
                file,
                error: None,
            });
        }
    }
}

fn sanitize_error(err: &FetchError) -> String {
    match err {
        FetchError::Http { status, .. } => format!("Download failed (HTTP {status})."),
        FetchError::Verify { path } => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            format!("File verification failed for {name}.")
        }
        FetchError::NotEnoughSpace { .. } => "Not enough free disk space.".to_string(),
        FetchError::Offline => "No internet connection.".to_string(),
        FetchError::Cancelled => "Download cancelled.".to_string(),
        FetchError::Io { context, .. } => format!("Disk error while {context}."),
        FetchError::Catalog(msg) => format!("Invalid model catalog: {msg}"),
        FetchError::InUse => {
            "Another model download is running (BetterRecall Setup or this page). Try again when it ends."
                .to_string()
        }
        FetchError::FileOpen { .. } => {
            "A model file is in use. Restart BetterRecall and try again.".to_string()
        }
    }
}

pub struct DownloadContext<'a> {
    pub models_dir: &'a Path,
    pub catalog: &'a Catalog,
    pub fast_retries: bool,
    pub downloading_flag: &'a AtomicBool,
    pub update_downloading_flag: Option<&'a AtomicBool>,
    pub update_applying: Option<&'a dyn Fn() -> bool>,
    pub needed: Option<&'a [String]>,
    pub audio: &'a [&'a str],
    pub worker: Option<&'a Arc<WorkerSupervisor>>,
}

pub fn resolve_download<'a>(
    ctx: &DownloadContext<'a>,
    target: &str,
) -> Result<Vec<&'a Component>, AgentError> {
    let resolved = match ctx.needed {
        Some(ids) if target.eq_ignore_ascii_case("needed") => Some(
            ids.iter()
                .filter_map(|id| ctx.catalog.component(id))
                .collect::<Vec<_>>(),
        ),
        _ => resolve_target(ctx.catalog, target, ctx.audio),
    };
    resolved.ok_or_else(|| AgentError::InvalidOperation(CommandProcessor::USAGE_MODELS.to_string()))
}

// LOCK: Claim downloading_flag atomically before checking update flags so model downloads and app updates do not run concurrently.
pub fn claim_download<'a>(ctx: &DownloadContext<'a>) -> Result<DownloadFlagGuard<'a>, AgentError> {
    if ctx
        .downloading_flag
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(AgentError::InvalidOperation(
            CommandProcessor::ERR_MODELS_BUSY.to_string(),
        ));
    }
    let guard = DownloadFlagGuard {
        flag: ctx.downloading_flag,
    };
    if let Some(update_flag) = ctx.update_downloading_flag
        && update_flag.load(Ordering::Acquire)
    {
        return Err(AgentError::InvalidOperation(
            CommandProcessor::ERR_UPDATE_RUNNING_FOR_MODELS.to_string(),
        ));
    }
    if ctx.update_applying.is_some_and(|f| f()) {
        return Err(AgentError::InvalidOperation(
            CommandProcessor::ERR_UPDATE_APPLYING_FOR_MODELS.to_string(),
        ));
    }
    Ok(guard)
}

pub fn download_models(
    ctx: &DownloadContext<'_>,
    target: &str,
    emit: &mut dyn FnMut(ModelsProgress),
    ct: &CancelToken,
    on_fetched: impl FnOnce(),
) -> Result<(), AgentError> {
    let components = resolve_download(ctx, target)?;
    let guard = claim_download(ctx)?;
    download_claimed(ctx, target, &components, guard, emit, ct, on_fetched)
}

pub fn download_claimed(
    ctx: &DownloadContext<'_>,
    target: &str,
    components: &[&Component],
    _guard: DownloadFlagGuard<'_>,
    emit: &mut dyn FnMut(ModelsProgress),
    ct: &CancelToken,
    on_fetched: impl FnOnce(),
) -> Result<(), AgentError> {
    AgentLog::info(&format!("models download start: target={target}"));

    let sink = ThrottledSink::new(emit);
    sink.emit_now(ModelsProgress {
        phase: "checking".to_string(),
        done_bytes: 0,
        total_bytes: 0,
        file: None,
        error: None,
    });

    let mut opts = InstallOptions::for_catalog(ctx.catalog);
    if ctx.fast_retries {
        opts = opts.with_downloader(
            Downloader::new().with_retry_delays(vec![Duration::from_millis(10)]),
        );
    }

    if let Some(worker) = ctx.worker {
        let worker = Arc::clone(worker);
        opts = opts.switching_with(move |switch| {
            AgentLog::info("models: stopping the worker to put the new model files in place");
            let _hold = worker.hold_stopped();
            switch();
        });
    }

    let before: HashMap<String, ComponentState> = installed_state(ctx.models_dir, ctx.catalog)
        .into_iter()
        .collect();
    let any_completed = || {
        installed_state(ctx.models_dir, ctx.catalog)
            .into_iter()
            .any(|(id, state)| {
                state == ComponentState::Complete
                    && before.get(&id).copied() != Some(ComponentState::Complete)
            })
    };

    let cancel = || ct.is_cancelled();
    let result = install_components(ctx.models_dir, components, &opts, &sink, &cancel);
    for c in components.iter() {
        if before.get(&c.id).copied() != Some(ComponentState::Complete) {
            remove_empty_dir_tree(&ctx.models_dir.join(&c.id));
        }
    }
    match result {
        Ok(report) => {
            AgentLog::info(&format!(
                "models download done: target={target}, fetched={} files, skipped={} files, bytes={}",
                report.downloaded_files, report.skipped_files, report.bytes_downloaded
            ));
            if report.downloaded_files > 0 {
                on_fetched();
            }
            let (_, total, _) = sink.snapshot();
            sink.emit_now(ModelsProgress {
                phase: "done".to_string(),
                done_bytes: total,
                total_bytes: total,
                file: None,
                error: None,
            });
        }
        Err(FetchError::Cancelled) => {
            AgentLog::info(&format!("models download cancelled: target={target}"));
            if any_completed() {
                on_fetched();
            }
            let (done, total, file) = sink.snapshot();
            sink.emit_now(ModelsProgress {
                phase: "cancelled".to_string(),
                done_bytes: done,
                total_bytes: total,
                file,
                error: None,
            });
        }
        Err(FetchError::Offline) => {
            AgentLog::warn(&format!("models download offline: target={target}"));
            if any_completed() {
                on_fetched();
            }
            let (done, total, file) = sink.snapshot();
            sink.emit_now(ModelsProgress {
                phase: "offline".to_string(),
                done_bytes: done,
                total_bytes: total,
                file,
                error: Some("No internet connection.".to_string()),
            });
        }
        Err(e) => {
            let msg = sanitize_error(&e);
            AgentLog::warn(&format!(
                "models download failed: target={target}, error={msg}"
            ));
            if any_completed() {
                on_fetched();
            }
            let (done, total, file) = sink.snapshot();
            sink.emit_now(ModelsProgress {
                phase: "failed".to_string(),
                done_bytes: done,
                total_bytes: total,
                file,
                error: Some(msg),
            });
        }
    }
    Ok(())
}

pub fn kind_of_component(id: &str) -> Option<&'static str> {
    use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
    match id {
        "embeddinggemma-2" | LITE_EMBEDDER => Some(KIND_EMBEDDER),
        "ocr" => Some(KIND_OCR),
        "ner" => Some(KIND_NER),
        br_contracts::nsfw::FILTER_COMPONENT => Some(KIND_NSFW),
        _ if id.starts_with("whisper-") => Some(KIND_WHISPER),
        _ => None,
    }
}

pub fn benchmarked_kinds(home: &Path, models_dir: &Path) -> Vec<String> {
    let path = DataPaths::balance_cache(home);
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(bench_at) = mtime(&path) else {
        return Vec::new();
    };
    let Some(v) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return Vec::new();
    };
    let mut kinds: Vec<String> = v["rows"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r["kind"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    kinds.sort();
    kinds.dedup();
    let newer_install = |kind: &str| {
        std::fs::read_dir(models_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .and_then(kind_of_component)
                    .is_some_and(|k| k == kind)
            })
            .filter_map(|e| mtime(&e.path().join("manifest.json")))
            .any(|installed| installed > bench_at)
    };
    let at_load = |kind: &str| {
        v["atLoad"]
            .as_array()
            .is_some_and(|l| l.iter().any(|k| k.as_str() == Some(kind)))
    };
    kinds.retain(|k| !at_load(k) && !newer_install(k));
    kinds
}

pub fn whisper_keep(home: &Path, catalog: &Catalog) -> Option<Vec<String>> {
    let pick = br_contracts::model_pick::read_pick_of_kind(
        &DataPaths::whisper_cache(home),
        br_contracts::model_pick::KIND_WHISPER,
    )?;
    let picked = br_contracts::whisper_models::component_id(&pick.class).to_string();
    catalog.component(&picked)?;
    let mut keep = vec![picked];
    let base = br_contracts::whisper_models::component_id(br_contracts::whisper_models::BASE).to_string();
    if !keep.contains(&base) {
        keep.push(base);
    }
    Some(keep)
}

pub fn ocr_pick_files(home: &Path, lite: bool) -> Vec<&'static str> {
    br_contracts::model_pick::read_pick_of_kind(&DataPaths::ocr_cache(home), br_contracts::model_pick::KIND_OCR)
        .and_then(|p| br_contracts::ocr_models::pick_files("auto", "auto", "auto", lite, &p))
        .map(|f| f.to_vec())
        .unwrap_or_default()
}

pub fn nsfw_pick_file(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(DataPaths::nsfw_cache(home)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let precision = v["pick"]["precision"]
        .as_str()
        .or_else(|| v["chosen"]["precision"].as_str())?
        .trim();
    (!precision.is_empty()).then(|| br_contracts::nsfw::filter_file(precision))
}

pub fn variant_components<'a>(models_dir: &Path, catalog: &'a Catalog, lite: bool) -> Vec<&'a Component> {
    let set = if lite { ModelSet::Lite } else { ModelSet::Full };
    let states: HashMap<String, ComponentState> =
        installed_state(models_dir, catalog).into_iter().collect();
    let present = |id: &str| states.get(id).is_some_and(|s| *s != ComponentState::Missing);
    let any_whisper = catalog
        .components
        .iter()
        .any(|c| c.id.starts_with("whisper-") && present(&c.id));
    catalog
        .components_for(set)
        .into_iter()
        .filter(|c| c.id != br_fetch::selection::SIGLIP)
        .filter(|c| present(&c.id) || (any_whisper && c.id.starts_with("whisper-")))
        .collect()
}

pub fn variant_missing_bytes(models_dir: &Path, catalog: &Catalog, lite: bool) -> u64 {
    let saved = br_fetch::Selection::load(models_dir);
    let all = br_fetch::Selection {
        backends: saved.backends.clone(),
        ..Default::default()
    };
    variant_components(models_dir, catalog, lite)
        .iter()
        .flat_map(|c| c.files.iter().map(move |f| (c, f)))
        .filter(|(c, f)| all.wants_file(&c.id, f))
        .map(|(c, f)| {
            let dest = models_dir.join(&c.id).join(&f.path);
            if std::fs::metadata(&dest).is_ok_and(|m| m.is_file() && m.len() == f.size) {
                0
            } else {
                f.size
            }
        })
        .fold(0u64, u64::saturating_add)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_model_set_fetched_in_the_app_is_told_to_setup() {
        let _why = br_testwhy::why!("Setup preselects the stored model set, and only Setup wrote it: after 'models later' and a download in the app it still offered 'later', and after Full it offered Minimal");
        let dir = std::env::temp_dir().join(format!("br-setup-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut catalog = embedding_catalog(b"manifest");
        catalog.components[0].sets.push("minimal".to_string());
        let after = |target: &str, stored: Option<&str>| setup_mode_after_download(&dir, &catalog, false, target, stored);
        assert_eq!(Some("full"), after("full", Some("later")));
        assert_eq!(Some("full"), after("full", Some("minimal")));
        assert_eq!(None, after("ocr", Some("later")), "the set is not complete");
        let comp = dir.join(&catalog.components[0].id);
        std::fs::create_dir_all(&comp).unwrap();
        for f in &catalog.components[0].files {
            let data = if f.path == "manifest.json" { b"manifest".to_vec() } else { vec![0; f.size as usize] };
            std::fs::write(comp.join(&f.path), data).unwrap();
        }
        assert_eq!(Some("minimal"), after("ocr", Some("later")));
        assert_eq!(None, after("ocr", Some("full")), "Full stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_models_ready_needs_vad_and_whisper_complete() {
        let _why = br_testwhy::why!("documented: enabling audio capture requires both Silero VAD and Whisper complete, else Audio models are not installed (743fc5d, agents.md 2.2)");
        let needed = audio_components(&br_contracts::Settings::default(), &|_| false);
        let st = |w: ComponentState, v: Option<ComponentState>| {
            let mut out = vec![("whisper-large-v3-turbo".to_string(), w)];
            if let Some(v) = v {
                out.push(("silero-vad".to_string(), v));
            }
            out
        };
        assert!(!audio_models_ready_in(&st(ComponentState::Missing, Some(ComponentState::Complete)), &needed));
        assert!(!audio_models_ready_in(&st(ComponentState::Partial, Some(ComponentState::Complete)), &needed));
        assert!(!audio_models_ready_in(&st(ComponentState::Complete, None), &needed));
        assert!(audio_models_ready_in(&st(ComponentState::Complete, Some(ComponentState::Complete)), &needed));
    }

    use super::*;

    #[test]
    fn audio_components_follow_the_chosen_or_installed_whisper() {
        let _why = br_testwhy::why!("C-4/C-8 (edaf4e3): audio component checks ignored chosen or installed Whisper models; audio_components must follow whisperModel, WhisperRule, or installed Whisper");
        let mut s = br_contracts::Settings::default();
        let none = |_: &str| false;
        assert_eq!(vec!["silero-vad", "whisper-large-v3-turbo"], audio_components(&s, &none));
        let small_only = |id: &str| id == "whisper-small";
        assert_eq!(vec!["silero-vad", "whisper-small"], audio_components(&s, &small_only));
        s.audio.whisper_model = "base".to_string();
        assert_eq!(vec!["silero-vad", "whisper-base"], audio_components(&s, &small_only));
        s.audio.whisper_model = "auto".to_string();
        s.budget.whisper_rule = br_contracts::performance::WhisperRule::Base;
        assert_eq!(vec!["silero-vad", "whisper-base"], audio_components(&s, &small_only));
    }

    #[test]
    fn settings_needs_lists_a_chosen_model_that_is_not_installed() {
        let _why = br_testwhy::why!("C-5/D-1 (edaf4e3): needed models missed settings-chosen models or listed Whisper while audio was off; settings_needs must list missing active speech and embedding models");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("models-settings-needs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut cat = test_catalog(false);
        for id in ["silero-vad", "whisper-small", "siglip2-base"] {
            let mut c = cat.components[0].clone();
            c.id = id.to_string();
            cat.components.push(c);
        }
        let mut s = br_contracts::Settings::default();
        assert!(settings_needs(&base, &cat, &s).components.is_empty());
        s.audio.whisper_model = "small".to_string();
        s.audio.system = false;
        s.audio.mic = false;
        assert!(
            settings_needs(&base, &cat, &s).components.is_empty(),
            "no speech model is needed while audio is off"
        );
        s.audio.mic = true;
        s.inference.embedding_model = "siglip2".to_string();
        let n = settings_needs(&base, &cat, &s);
        let ids: Vec<&str> = n.components.keys().map(String::as_str).collect();
        assert_eq!(vec!["siglip2-base", "silero-vad", "whisper-small"], ids);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn runtime_setting_needs_lists_chosen_ocr_and_ner_files_that_are_missing() {
        let _why = br_testwhy::why!("C-5/D-1 (94a0082): saved-setting OCR/NER file needs waited for worker start; runtime_setting_needs must record missing chosen files immediately");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("models-runtime-needs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let file = |path: &str| br_fetch::CatalogFile {
            path: path.to_string(),
            size: 1,
            sha256: "d".repeat(64),
            backend: None,
        };
        let mut cat = test_catalog(false);
        cat.components[0].files = vec![file("rec-br.onnx"), file("rec-br.int8.onnx"), file("dict-vi.txt")];
        let mut ner = cat.components[0].clone();
        ner.id = "ner".to_string();
        ner.files = vec![file("model.onnx"), file("model.int8.onnx")];
        cat.components.push(ner);
        let mut s = br_contracts::Settings::default();
        s.ocr.enabled = true;
        s.ocr.engine = "onnx".to_string();
        s.ocr.model = "medium".to_string();
        s.ocr.precision = "fp32".to_string();
        s.ocr.device = "cpu".to_string();
        s.inference.ner_precision = "int8".to_string();
        assert!(
            runtime_setting_needs(&base, &cat, &s, false, false).components.is_empty(),
            "nothing is listed for a component that is not installed"
        );
        for id in ["ocr", "ner"] {
            std::fs::create_dir_all(base.join(id)).unwrap();
            std::fs::write(base.join(id).join("manifest.json"), b"{}").unwrap();
        }
        std::fs::write(base.join("ocr").join("dict-vi.txt"), b"d").unwrap();
        let n = runtime_setting_needs(&base, &cat, &s, false, false);
        let ocr: Vec<&str> = n.components["ocr"].iter().map(String::as_str).collect();
        assert_eq!(vec!["rec-br.onnx"], ocr);
        let ner: Vec<&str> = n.components["ner"].iter().map(String::as_str).collect();
        assert_eq!(vec!["model.int8.onnx"], ner);
        s.ocr.model = "auto".to_string();
        s.inference.ner_precision = "auto".to_string();
        assert!(runtime_setting_needs(&base, &cat, &s, false, false).components.is_empty());
        s.ocr.model = "medium".to_string();
        s.ocr.enabled = false;
        assert!(runtime_setting_needs(&base, &cat, &s, false, false).components.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_pc_with_an_npu_asks_for_the_fp16_filter() {
        let _why = br_testwhy::why!("2026-12-29: the clean-up had kept only the int8 filter, which the NPU may not use, so the filter was left with int8 on the processor; the fp16 file is asked for again");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("models-npu-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let id = br_contracts::nsfw::FILTER_COMPONENT;
        let mut cat = test_catalog(false);
        cat.components[0].id = id.to_string();
        cat.components[0].files = ["int8", "fp16", "fp32"]
            .map(|p| br_fetch::CatalogFile {
                path: br_contracts::nsfw::filter_file(p),
                size: 1,
                sha256: "d".repeat(64),
                backend: None,
            })
            .to_vec();
        let dir = base.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), b"{}").unwrap();
        std::fs::write(dir.join(br_contracts::nsfw::filter_file("int8")), b"m").unwrap();
        let mut s = br_contracts::Settings::default();
        s.ocr.enabled = false;
        s.privacy.nsfw_filter = true;
        s.privacy.nsfw_level = "strongest".to_string();
        assert!(br_contracts::nsfw::filter_model_wanted(&s));
        let asked = |s: &br_contracts::Settings, npu: bool| {
            let n = runtime_setting_needs(&base, &cat, s, npu, false);
            n.components.get(id).map(|f| f.iter().cloned().collect::<Vec<_>>())
        };
        assert_eq!(Some(vec!["model.fp16.onnx".to_string()]), asked(&s, true));
        assert_eq!(None, asked(&s, false));
        s.privacy.nsfw_device = "cpu".to_string();
        assert_eq!(None, asked(&s, true));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_target_audio_lists_vad_and_whisper() {
        let _why = br_testwhy::why!("documented: models download audio resolves to Silero VAD plus active Whisper component (7eb976e, agents.md 2.2, 3.2)");
        let mut cat = test_catalog(false);
        let audio = ["silero-vad", "whisper-large-v3-turbo"];
        assert!(resolve_target(&cat, "audio", &audio).is_none());
        for id in audio {
            let mut c = cat.components[0].clone();
            c.id = id.to_string();
            cat.components.push(c);
        }
        let ids: Vec<&str> = resolve_target(&cat, "audio", &audio)
            .expect("audio target")
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(vec!["silero-vad", "whisper-large-v3-turbo"], ids);
    }

    fn embedding_catalog(manifest: &[u8]) -> Catalog {
        use sha2::Digest as _;
        let sha: String = sha2::Sha256::digest(manifest).iter().map(|b| format!("{b:02x}")).collect();
        let mut cat = test_catalog(false);
        cat.components = vec![Component {
            id: br_contracts::embedding_models::COMPONENT_FULL.to_string(),
            sets: vec!["full".to_string()],
            bytes: manifest.len() as u64 + 64,
            files: vec![
                br_fetch::CatalogFile {
                    path: "manifest.json".to_string(),
                    size: manifest.len() as u64,
                    sha256: sha,
                    backend: None,
                },
                br_fetch::CatalogFile {
                    path: "model.onnx".to_string(),
                    size: 64,
                    sha256: "d".repeat(64),
                    backend: None,
                },
            ],
        }];
        cat
    }

    #[test]
    fn partial_embedding_update_shows_new_name() {
        let _why = br_testwhy::why!("documented: list_models sets updatePending and shows the new embedding model title while an update is partially downloaded (12aa188, agents.md 2.2)");
        let base = std::env::var_os("BR_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("models-update-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let comp_dir = base.join(br_contracts::embedding_models::COMPONENT_FULL);
        std::fs::create_dir_all(&comp_dir).unwrap();
        let old = br#"{"id":"google/embeddinggemma-2"}"#;
        std::fs::write(comp_dir.join("manifest.json"), old).unwrap();
        std::fs::write(comp_dir.join("model.onnx.part"), [0u8; 10]).unwrap();
        let none = ModelFileList::default();

        let new = br#"{"id":"celarvel/betterrecall-embedding-1.0","release":"1.2"}"#;
        let list = list_models(&base, &embedding_catalog(new), false, &none);
        let c = &list.components[0];
        assert_eq!("partial", c.state);
        assert_eq!("BetterRecall Embedding 1.2", c.title);
        assert!(c.update_pending);

        std::fs::write(comp_dir.join("model.onnx"), [0u8; 64]).unwrap();
        let list = list_models(&base, &embedding_catalog(old), false, &none);
        let c = &list.components[0];
        assert_eq!("complete", c.state);
        assert_eq!("EmbeddingGemma 2", c.title);
        assert!(!c.update_pending);

        std::fs::remove_file(comp_dir.join("manifest.json")).unwrap();
        let list = list_models(&base, &embedding_catalog(new), false, &none);
        let c = &list.components[0];
        assert_eq!("partial", c.state);
        assert_eq!("BetterRecall Embedding 1.2", c.title);
        assert!(!c.update_pending);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn test_catalog(ocr_in_lite: bool) -> Catalog {
        let mut ocr_sets = vec!["full".to_string(), "minimal".to_string()];
        if ocr_in_lite {
            ocr_sets.push("lite".to_string());
        }
        Catalog {
            repo: "Celarvel/BetterRecall-models".to_string(),
            revision: "0".repeat(40),
            base_url: "https://huggingface.co/Celarvel/BetterRecall-models/resolve/test"
                .to_string(),
            components: vec![
                Component {
                    id: "ocr".to_string(),
                    sets: ocr_sets,
                    bytes: 20,
                    files: vec![
                        br_fetch::CatalogFile {
                            path: "rec-br.onnx".to_string(),
                            size: 12,
                            sha256: "a".repeat(64),
                            backend: None,
                        },
                        br_fetch::CatalogFile {
                            path: "dict-vi.txt".to_string(),
                            size: 8,
                            sha256: "b".repeat(64),
                            backend: None,
                        },
                    ],
                },
                Component {
                    id: "siglip2-base".to_string(),
                    sets: vec!["full".to_string()],
                    bytes: 40,
                    files: vec![br_fetch::CatalogFile {
                        path: "model.onnx".to_string(),
                        size: 40,
                        sha256: "c".repeat(64),
                        backend: None,
                    }],
                },
            ],
        }
    }

    #[test]
    fn auto_fetch_ocr_decision_rules() {
        let _why = br_testwhy::why!("38df243: OCR stopped after fallback on fresh install until manual Download; agent must auto-fetch missing OCR files once per set/run when allowed");
        let cat = test_catalog(true);
        let mut tried: HashSet<Vec<String>> = HashSet::new();

        let mut ocr_needed = ModelFileList::default();
        ocr_needed.add("ocr", &["rec-br.onnx", "dict-vi.txt"]);
        let want = vec!["dict-vi.txt".to_string(), "rec-br.onnx".to_string()];
        assert_eq!(
            Some(want.clone()),
            auto_fetch_ocr(&ocr_needed, &cat, false, false, false, &tried)
        );

        let mut mixed = ocr_needed.clone();
        mixed.add("siglip2-base", &[]);
        assert_eq!(
            Some(want.clone()),
            auto_fetch_ocr(&mixed, &cat, false, false, false, &tried)
        );

        let mut other_only = ModelFileList::default();
        other_only.add("siglip2-base", &[]);
        assert_eq!(
            None,
            auto_fetch_ocr(&other_only, &cat, false, false, false, &tried)
        );

        let mut whole_ocr = ModelFileList::default();
        whole_ocr.add("ocr", &[]);
        assert_eq!(
            None,
            auto_fetch_ocr(&whole_ocr, &cat, false, false, false, &tried)
        );

        assert_eq!(
            None,
            auto_fetch_ocr(&ocr_needed, &cat, false, true, false, &tried)
        );

        assert_eq!(
            None,
            auto_fetch_ocr(&ocr_needed, &cat, false, false, true, &tried)
        );

        let cat_no_lite_ocr = test_catalog(false);
        assert_eq!(
            None,
            auto_fetch_ocr(&ocr_needed, &cat_no_lite_ocr, true, false, false, &tried)
        );
        assert_eq!(
            Some(want.clone()),
            auto_fetch_ocr(&mixed, &cat, true, false, false, &tried)
        );

        tried.insert(want);
        assert_eq!(
            None,
            auto_fetch_ocr(&ocr_needed, &cat, false, false, false, &tried)
        );

        let mut other_ocr = ModelFileList::default();
        other_ocr.add("ocr", &["rec-th.onnx", "dict-th.txt"]);
        assert_eq!(
            Some(vec!["dict-th.txt".to_string(), "rec-th.onnx".to_string()]),
            auto_fetch_ocr(&other_ocr, &cat, false, false, false, &tried)
        );
    }
}
