// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5 GPU yield probe: which other programs run AI work on a graphics card now.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use br_contracts::GpuProgram;
use br_contracts::gpu_yield::{
    ai_runtime_of, is_compute_engine, pdh_instance_engtype, pdh_instance_pid, uses_gpu,
};
use br_contracts::usage::parse_luid;
use windows::Win32::Foundation::{CloseHandle, ERROR_BAD_LENGTH};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PERF_DETAIL_WIZARD, PdhEnumObjectsW, PdhOpenQueryW,
};
use windows::core::PCWSTR;

use br_contracts::placement::auto_placement_on;

use crate::native::{get_process_image_path_and_creation, tick_count64, to_wide_z};
use crate::util::AgentLog;

struct Known {
    name: String,
    runtime: Option<&'static str>,
    own: bool,
    checked_ms: i64,
}

pub(crate) struct GpuCounters {
    pub engines: Vec<(String, f64)>,
    pub memory: Option<Vec<(String, f64)>>,
    pub cards: Vec<(String, f64)>,
}

struct CounterQuery {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: Option<PDH_HCOUNTER>,
    cards: Option<PDH_HCOUNTER>,
    read_at: Instant,
    last: Option<Arc<GpuCounters>>,
    broken_since: Option<Instant>,
}

impl Drop for CounterQuery {
    fn drop(&mut self) {
        // SAFETY: self.query was opened by PdhOpenQueryW and is closed once here.
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

// SAFETY: PDH query and counter handles are not thread-affine, and every PDH call runs under the SHARED mutex.
unsafe impl Send for CounterQuery {}

pub(crate) enum GpuRead {
    Unavailable,
    Pending,
    Ready(Arc<GpuCounters>),
}

enum SharedQuery {
    Closed,
    Failed(Instant),
    Open(CounterQuery),
}

static SHARED: Mutex<SharedQuery> = Mutex::new(SharedQuery::Closed);
static OPENS: AtomicU32 = AtomicU32::new(0);
const RETRIES_WITH_NEW_LIST: u32 = 5;
const REOPEN_AFTER: Duration = Duration::from_secs(60);
const SHORTEST_AVERAGE: Duration = Duration::from_millis(100);
const SHARED_MAX_AGE: Duration = Duration::from_millis(2_500);
const LONGEST_AVERAGE: Duration = Duration::from_secs(60);

pub(crate) fn gpu_counters() -> GpuRead {
    // LOCK: SHARED is held while PDH collects so two readers never collect twice; no other lock is taken inside.
    let (read, change) = SHARED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .read(Instant::now(), || {
            if (1..=RETRIES_WITH_NEW_LIST).contains(&OPENS.fetch_add(1, Ordering::Relaxed)) {
                refresh_counter_list();
            }
            CounterQuery::open()
        });
    if let Some(line) = change {
        AgentLog::info(line);
    }
    read
}

impl SharedQuery {
    fn read(
        &mut self,
        now: Instant,
        open: impl FnOnce() -> Option<CounterQuery>,
    ) -> (GpuRead, Option<&'static str>) {
        let failed_before = match self {
            Self::Open(q) => {
                let read = q.read();
                if q.broken_since.is_none_or(|at| now.saturating_duration_since(at) < REOPEN_AFTER) {
                    return (read, None);
                }
                q.broken_since = Some(now);
                let works = !matches!(read, GpuRead::Unavailable);
                return match open() {
                    Some(new) if !works || new.memory.is_some() => {
                        *self = Self::Open(new);
                        (GpuRead::Pending, Some("GPU counters can be read again"))
                    }
                    None if !works => {
                        *self = Self::Failed(now);
                        (GpuRead::Unavailable, Some("GPU counters cannot be read, tried again every minute"))
                    }
                    _ => (read, None),
                };
            }
            Self::Failed(at) if now.saturating_duration_since(*at) < REOPEN_AFTER => {
                return (GpuRead::Unavailable, None);
            }
            Self::Failed(_) => true,
            Self::Closed => false,
        };
        if let Some(q) = open() {
            *self = Self::Open(q);
            (GpuRead::Pending, failed_before.then_some("GPU counters can be read again"))
        } else {
            *self = Self::Failed(now);
            (
                GpuRead::Unavailable,
                (!failed_before).then_some("GPU counters cannot be read, tried again every minute"),
            )
        }
    }
}

pub(crate) fn load_per_card(engines: &[(String, f64)], own_pids: &[u32]) -> HashMap<u64, (f64, f64)> {
    let mut per_engine: HashMap<(u64, &str), (f64, f64)> = HashMap::new();
    for (name, percent) in engines {
        let model_engine = pdh_instance_engtype(name).is_some_and(|t| is_compute_engine(t) || is_3d_or_npu(t));
        let (Some(luid), Some(pid), Some(at)) = (parse_luid(name), pdh_instance_pid(name), name.find("_eng_")) else {
            continue;
        };
        if model_engine {
            let e = per_engine.entry((luid, &name[at..])).or_default();
            if own_pids.contains(&pid) {
                e.0 += percent;
            } else {
                e.1 += percent;
            }
        }
    }
    let mut cards: HashMap<u64, (f64, f64)> = HashMap::new();
    for ((luid, _), (own, others)) in per_engine {
        let c = cards.entry(luid).or_default();
        *c = (c.0.max(own.min(100.0)), c.1.max(others.min(100.0)));
    }
    cards
}

fn is_3d_or_npu(engtype: &str) -> bool {
    let t = engtype.to_ascii_lowercase();
    t.starts_with("3d") || t.starts_with("neural")
}

pub(crate) fn memory_per_card(memory: &[(String, f64)], own_pids: &[u32]) -> HashMap<u64, (f64, f64)> {
    let mut cards: HashMap<u64, (f64, f64)> = HashMap::new();
    for (name, bytes) in memory {
        if let (Some(luid), Some(pid)) = (parse_luid(name), pdh_instance_pid(name)) {
            let c = cards.entry(luid).or_default();
            let mb = bytes.max(0.0) / 1_048_576.0;
            if own_pids.contains(&pid) {
                c.0 += mb;
            } else {
                c.1 += mb;
            }
        }
    }
    cards
}

pub(crate) fn no_more_than_in_use(memory: &mut HashMap<u64, (f64, f64)>, in_use: &[(String, f64)]) {
    for (name, bytes) in in_use {
        if let Some((own, others)) = parse_luid(name).and_then(|luid| memory.get_mut(&luid)) {
            *others = others.min((bytes.max(0.0) / 1_048_576.0 - *own).max(0.0));
        }
    }
}

fn cards_used_by(counters: &GpuCounters, pids: &[u32]) -> HashSet<u64> {
    let load = load_per_card(&counters.engines, pids);
    let memory = memory_per_card(counters.memory.as_deref().unwrap_or(&[]), pids);
    let busy = load.iter().filter(|(_, l)| l.0 >= GAME_3D_MIN_PERCENT).map(|(c, _)| *c);
    let full = memory.iter().filter(|(_, m)| m.0 >= GAME_VRAM_MIN_MB as f64).map(|(c, _)| *c);
    busy.chain(full).collect()
}

pub struct GpuApps {
    own_dir: String,
    cards: HashSet<u64>,
    known: HashMap<(u32, u64), Known>,
}

impl GpuApps {
    const RECHECK_MS: i64 = 60_000;

    pub fn new(install_dir: &Path) -> Self {
        let mut own_dir = install_dir.to_string_lossy().to_ascii_lowercase();
        if !own_dir.ends_with('\\') {
            own_dir.push('\\');
        }
        Self {
            own_dir,
            cards: HashSet::new(),
            known: HashMap::new(),
        }
    }

    pub fn cards(&self) -> HashSet<u64> {
        self.cards.clone()
    }

    pub fn scan(&mut self, fullscreen_pid: Option<u32>) -> Vec<GpuProgram> {
        self.cards.clear();
        let GpuRead::Ready(counters) = gpu_counters() else {
            return Vec::new();
        };
        let Some(memory) = &counters.memory else {
            return Vec::new();
        };
        let mut vram: HashMap<u32, u64> = HashMap::new();
        for (name, bytes) in memory {
            if let Some(pid) = pdh_instance_pid(name) {
                *vram.entry(pid).or_insert(0) += (bytes.max(0.0) as u64) / 1_048_576;
            }
        }
        let mut compute: HashMap<u32, f64> = HashMap::new();
        let mut graphics: HashMap<u32, f64> = HashMap::new();
        let mut video: HashSet<u32> = HashSet::new();
        for (name, pct) in &counters.engines {
            let Some(engtype) = pdh_instance_engtype(name) else {
                continue;
            };
            let Some(pid) = pdh_instance_pid(name) else {
                continue;
            };
            if *pct >= VIDEO_MIN_PERCENT && plays_video(engtype) {
                video.insert(pid);
            }
            let map = if is_compute_engine(engtype) {
                &mut compute
            } else if engtype.to_ascii_lowercase().starts_with("3d") {
                &mut graphics
            } else {
                continue;
            };
            let e = map.entry(pid).or_insert(0.0);
            *e = e.max(*pct);
        }
        let me = std::process::id();
        let now = tick_count64();
        let helpers = match fullscreen_pid {
            Some(front) if graphics.iter().any(|(pid, pct)| *pid != front && *pct >= HELPER_3D_MIN_PERCENT) => {
                helpers_of(front, &crate::native::process_parents())
            }
            _ => HashSet::new(),
        };
        let mut pids: Vec<u32> = vram
            .keys()
            .chain(compute.keys())
            .chain(fullscreen_pid.iter())
            .chain(helpers.iter())
            .copied()
            .collect();
        pids.sort_unstable();
        pids.dedup();
        let mut out = Vec::new();
        let mut alive = Vec::new();
        for pid in pids {
            let mb = vram.get(&pid).copied().unwrap_or(0);
            let pct = compute.get(&pid).copied().unwrap_or(0.0);
            let drawn = graphics.get(&pid).copied().unwrap_or(0.0);
            let game = (fullscreen_pid == Some(pid) && fullscreen_uses_gpu(mb, drawn))
                || (helpers.contains(&pid) && helper_draws_a_game(drawn, video.contains(&pid)));
            if pid == me || pid <= 4 || !(game || uses_gpu(mb, pct)) {
                continue;
            }
            let Some((path, created)) = get_process_image_path_and_creation(pid) else {
                continue;
            };
            let key = (pid, created.unwrap_or(0));
            alive.push(key);
            let stale = self
                .known
                .get(&key)
                .is_none_or(|k| k.runtime.is_none() && now - k.checked_ms >= Self::RECHECK_MS);
            if stale {
                let own = path.to_ascii_lowercase().starts_with(&self.own_dir);
                let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
                if own {
                    self.known.insert(
                        key,
                        Known {
                            name,
                            runtime: None,
                            own: true,
                            checked_ms: now,
                        },
                    );
                } else {
                    self.known.insert(
                        key,
                        Known {
                            name,
                            runtime: ai_runtime_of_process(pid).unwrap_or(None),
                            own: false,
                            checked_ms: now,
                        },
                    );
                }
            }
            if let Some(k) = self.known.get(&key)
                && !k.own
                && let Some(runtime) = k.runtime.or(game.then_some(GAME_RUNTIME))
            {
                out.push(GpuProgram {
                    pid,
                    name: k.name.clone(),
                    vram_mb: mb,
                    runtime: runtime.to_string(),
                });
            }
        }
        self.known.retain(|k, _| alive.contains(k));
        let pids: Vec<u32> = out.iter().map(|p| p.pid).collect();
        self.cards = cards_used_by(&counters, &pids);
        out
    }
}

impl CounterQuery {
    fn open() -> Option<Self> {
        let mut q = PDH_HQUERY::default();
        // SAFETY: Null data source opens a real-time PDH query and q is a valid out-pointer.
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut q) } != 0 {
            return None;
        }
        let add = |path: &str| -> Option<PDH_HCOUNTER> {
            let mut c = PDH_HCOUNTER::default();
            let w = to_wide_z(path);
            // SAFETY: q is an open PDH query, w is NUL-terminated UTF-16 alive for the call, and c is a valid out-pointer.
            (unsafe { PdhAddEnglishCounterW(q, PCWSTR(w.as_ptr()), 0, &mut c) } == 0).then_some(c)
        };
        let engines = add(r"\GPU Engine(*)\Utilization Percentage");
        let memory = add(r"\GPU Process Memory(*)\Dedicated Usage");
        let cards = auto_placement_on().then(|| add(r"\GPU Adapter Memory(*)\Dedicated Usage")).flatten();
        // SAFETY: q is a valid open PDH query.
        let Some(engines) = engines.filter(|_| unsafe { PdhCollectQueryData(q) } == 0) else {
            // SAFETY: q was opened by PdhOpenQueryW above and is closed once on this error path.
            unsafe {
                let _ = PdhCloseQuery(q);
            }
            return None;
        };
        Some(Self {
            query: q,
            engines,
            memory,
            cards,
            read_at: Instant::now(),
            last: None,
            broken_since: memory.is_none().then(Instant::now),
        })
    }

    fn read(&mut self) -> GpuRead {
        match &self.last {
            Some(last) if self.read_at.elapsed() < SHARED_MAX_AGE => return GpuRead::Ready(last.clone()),
            None if self.read_at.elapsed() < SHORTEST_AVERAGE => return GpuRead::Pending,
            _ => {}
        }
        // SAFETY: self.query is a valid open PDH query owned by self.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            self.broken_since.get_or_insert_with(Instant::now);
            return GpuRead::Unavailable;
        }
        if self.memory.is_some() {
            self.broken_since = None;
        }
        let average_over = self.read_at.elapsed();
        self.read_at = Instant::now();
        if average_over > LONGEST_AVERAGE {
            self.last = None;
            return GpuRead::Pending;
        }
        let counters = Arc::new(GpuCounters {
            engines: read_array(self.engines),
            memory: self.memory.map(read_array),
            cards: self.cards.map(read_array).unwrap_or_default(),
        });
        self.last = Some(counters.clone());
        GpuRead::Ready(counters)
    }
}

fn refresh_counter_list() {
    let mut size = 0u32;
    // SAFETY: a null buffer with size 0 only asks for the size; the refresh flag makes PDH read the list of counters again.
    unsafe {
        PdhEnumObjectsW(PCWSTR::null(), PCWSTR::null(), None, &mut size, PERF_DETAIL_WIZARD, true);
    }
}

fn read_array(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let mut size = 0u32;
    let mut count = 0u32;
    // SAFETY: Passing None queries the required buffer byte size into size and item count into count for counter.
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None)
    };
    if rc != PDH_MORE_DATA || size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: buf is 8-byte aligned (>= align_of::<PDH_FMT_COUNTERVALUE_ITEM_W>()) and at least size writable bytes long.
    let rc = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            Some(buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()),
        )
    };
    if rc != 0 {
        return Vec::new();
    }
    // SAFETY: PdhGetFormattedCounterArrayW succeeded and initialized count PDH_FMT_COUNTERVALUE_ITEM_W entries at the start of 8-byte-aligned buf.
    let items = unsafe {
        std::slice::from_raw_parts(
            buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count as usize,
        )
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if item.szName.is_null() || item.FmtValue.CStatus > 1 {
            continue;
        }
        // SAFETY: PDH_FMT_DOUBLE was requested and CStatus <= 1 confirms doubleValue is the active union field.
        let val = unsafe { item.FmtValue.Anonymous.doubleValue };
        if !val.is_finite() {
            continue;
        }
        // SAFETY: item.szName is non-null and points to a NUL-terminated UTF-16 string stored inside buf, which stays alive for this loop.
        let name = unsafe {
            let mut len = 0usize;
            while *item.szName.0.add(len) != 0 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(item.szName.0, len))
                .to_string_lossy()
                .into_owned()
        };
        out.push((name, val));
    }
    out
}

pub fn retry_on_bad_length<T, E>(
    max_attempts: usize,
    is_bad_length: impl Fn(&E) -> bool,
    mut f: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let attempts = max_attempts.max(1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if attempt < attempts && is_bad_length(&e) => continue,
            Err(e) => return Err(e),
        }
    }
}

const TOOLHELP_BAD_LENGTH_TRIES: usize = 5;

pub const GAME_RUNTIME: &str = "game";
pub const GAME_VRAM_MIN_MB: u64 = 256;
pub const GAME_3D_MIN_PERCENT: f64 = 10.0;

pub const HELPER_3D_MIN_PERCENT: f64 = 40.0;
const VIDEO_MIN_PERCENT: f64 = 0.5;

fn plays_video(engtype: &str) -> bool {
    let e = engtype.to_ascii_lowercase();
    e.starts_with("video") && !e.contains("encode")
}

fn helper_draws_a_game(graphics_percent: f64, video: bool) -> bool {
    !video && graphics_percent >= HELPER_3D_MIN_PERCENT
}

fn helpers_of(front: u32, parents: &HashMap<u32, (u32, String)>) -> HashSet<u32> {
    let Some((_, name)) = parents.get(&front) else {
        return HashSet::new();
    };
    parents
        .iter()
        .filter(|(pid, (parent, n))| **pid != front && *parent == front && n.eq_ignore_ascii_case(name))
        .map(|(pid, _)| *pid)
        .collect()
}

pub fn fullscreen_uses_gpu(vram_mb: u64, graphics_percent: f64) -> bool {
    vram_mb >= GAME_VRAM_MIN_MB || graphics_percent >= GAME_3D_MIN_PERCENT
}

fn ai_runtime_of_process(pid: u32) -> Result<Option<&'static str>, ()> {
    let bad_len = windows::core::HRESULT::from_win32(ERROR_BAD_LENGTH.0);
    let snap = retry_on_bad_length(
        TOOLHELP_BAD_LENGTH_TRIES,
        |e: &windows::core::Error| e.code() == bad_len,
        // SAFETY: CreateToolhelp32Snapshot takes only flags and a PID and returns an owned snapshot handle closed below.
        || unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) },
    )
    .map_err(|_| ())?;
    let mut names = Vec::new();
    let mut entry = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: snap is an owned toolhelp snapshot handle and entry has dwSize initialized to size_of::<MODULEENTRY32W>().
    if unsafe { Module32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szModule
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szModule.len());
            names.push(
                OsString::from_wide(&entry.szModule[..len])
                    .to_string_lossy()
                    .into_owned(),
            );
            // SAFETY: snap is an owned toolhelp snapshot handle and entry is a valid writable MODULEENTRY32W.
            if unsafe { Module32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    // SAFETY: snap was returned by CreateToolhelp32Snapshot and is closed once here.
    unsafe {
        let _ = CloseHandle(snap);
    }
    Ok(ai_runtime_of(names.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_in_many_programs_does_not_fill_the_card() {
        let _why = br_testwhy::why!("hardware order, step G: on the card of the screen the sum over all programs was 5408 MB with 2175 MB in use, because Windows counts shared windows for each program, so text recognition was never moved there; the use of the whole card is the upper limit");
        let mb = 1_048_576.0;
        let of = |pid: u32, used: f64| (format!("pid_{pid}_luid_0x00000000_0x00018e44_phys_0"), used * mb);
        let mut memory = memory_per_card(&[of(1, 500.0), of(2, 2_400.0), of(3, 3_008.0)], &[1]);
        no_more_than_in_use(&mut memory, &[("luid_0x00000000_0x00018e44_phys_0".to_string(), 2_175.0 * mb)]);
        assert_eq!(memory.values().copied().collect::<Vec<_>>(), [(500.0, 1_675.0)]);
    }

    #[test]
    fn full_screen_program_counts_as_a_game_once_it_uses_the_gpu() {
        let _why = br_testwhy::why!("documented: fullscreen app using >= 256 MB VRAM or >= 10% 3D counts as a game for GPU yield (959103c, System Capabilities.md)");
        assert!(fullscreen_uses_gpu(4096, 0.0));
        assert!(fullscreen_uses_gpu(0, 45.0));
        assert!(!fullscreen_uses_gpu(120, 3.0));
    }

    #[test]
    fn a_full_screen_game_in_a_browser_is_seen_and_a_video_is_not() {
        let _why = br_testwhy::why!("0.8.0 hand check round 1c, 173: a full-screen game in a browser kept the models on the graphics, because the window and the drawing belong to two processes; the helper process counts now, a video does not");
        let p = |parent: u32, name: &str| (parent, name.to_string());
        let parents = HashMap::from([
            (10, p(1, "chrome.exe")),
            (11, p(10, "Chrome.exe")),
            (12, p(10, "other.exe")),
            (20, p(1, "chrome.exe")),
            (21, p(20, "chrome.exe")),
        ]);
        assert_eq!(HashSet::from([11]), helpers_of(10, &parents));
        assert!(helpers_of(99, &parents).is_empty());
        assert!(helper_draws_a_game(75.0, false));
        assert!(!helper_draws_a_game(75.0, true), "a video is decoded in the same process");
        assert!(!helper_draws_a_game(20.0, false), "a page or a video decoded on the processor");
        assert!(plays_video("VideoDecode") && plays_video("Video Codec 0") && !plays_video("VideoEncode") && !plays_video("3D"));
    }

    #[test]
    fn retry_on_bad_length_retries_transient_errors_and_stops_on_other_errors() {
        let _why = br_testwhy::why!("37076dd: Toolhelp module probe hit transient ERROR_BAD_LENGTH and failed; retry must retry ERROR_BAD_LENGTH up to cap and stop on other errors");
        let mut calls = 0usize;
        let ok = retry_on_bad_length(5, |&e: &u32| e == ERROR_BAD_LENGTH.0, || {
            calls += 1;
            if calls < 3 {
                Err(ERROR_BAD_LENGTH.0)
            } else {
                Ok("ok")
            }
        });
        assert_eq!(Ok("ok"), ok);
        assert_eq!(3, calls);

        let mut calls = 0usize;
        let denied: Result<(), u32> =
            retry_on_bad_length(5, |&e: &u32| e == ERROR_BAD_LENGTH.0, || {
                calls += 1;
                Err(5)
            });
        assert_eq!(Err(5), denied);
        assert_eq!(1, calls);

        let mut calls = 0usize;
        let exhausted: Result<(), u32> =
            retry_on_bad_length(4, |&e: &u32| e == ERROR_BAD_LENGTH.0, || {
                calls += 1;
                Err(ERROR_BAD_LENGTH.0)
            });
        assert_eq!(Err(ERROR_BAD_LENGTH.0), exhausted);
        assert_eq!(4, calls);
    }

    #[test]
    fn an_average_over_a_long_pause_is_not_used_k3() {
        let _why = br_testwhy::why!("0.8.0 K3 review: the GPU counter is an average since the last read, and reads are skipped on battery, in full screen and on a busy CPU; the first read after hours gave the average of those hours, it only starts a new measurement now");
        let Some(mut q) = CounterQuery::open() else {
            return;
        };
        let ago = |s: u64| Instant::now().checked_sub(Duration::from_secs(s));
        let (Some(gap), Some(own_wait)) = (ago(65), ago(31)) else {
            return;
        };
        q.read_at = gap;
        assert!(matches!(q.read(), GpuRead::Pending), "old average");
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(q.read(), GpuRead::Ready(_)), "the next read is current");
        q.read_at = own_wait;
        assert!(matches!(q.read(), GpuRead::Ready(_)), "the scheduler's own waits of up to 30 s are no gap");
    }

    #[test]
    fn a_failed_counter_open_is_tried_again_after_a_minute_ag2() {
        let _why = br_testwhy::why!("s22 AG2: one failed open of the GPU counters, for example at sign-in, ended GPU yield and GPU deferral until the agent restarted; it is tried again after 60 s, with one log line per change");
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let opens = std::cell::Cell::new(0);
        let fail = || {
            opens.set(opens.get() + 1);
            None
        };
        let mut shared = SharedQuery::Closed;
        let (read, line) = shared.read(at(0), fail);
        assert!(matches!(read, GpuRead::Unavailable), "without counters nothing waits");
        assert!(line.is_some());
        assert!(matches!(shared.read(at(59), fail), (GpuRead::Unavailable, None)));
        assert_eq!(1, opens.get(), "not before a minute");
        assert!(matches!(shared.read(at(60), fail), (GpuRead::Unavailable, None)), "no second line");
        assert!(matches!(shared.read(at(119), fail), (GpuRead::Unavailable, None)));
        assert_eq!(2, opens.get());
        let Some(q) = CounterQuery::open() else {
            return;
        };
        let (read, line) = shared.read(at(120), || Some(q));
        assert!(matches!(read, GpuRead::Pending), "the load is not known yet");
        assert!(line.is_some());
        assert!(matches!(shared, SharedQuery::Open(_)));
    }

    #[test]
    fn counters_that_stop_working_are_opened_again_s22_a1_a2() {
        let _why = br_testwhy::why!("s22 review A1 A2: a query without the memory counter, or one whose reads fail, was kept until the agent restarted and GPU yield stayed off; it is opened again after a minute");
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let (Some(good), Some(mut half), Some(mut dead)) = (CounterQuery::open(), CounterQuery::open(), CounterQuery::open()) else {
            return;
        };
        if good.memory.is_none() {
            return;
        }
        half.memory = None;
        half.broken_since = Some(start);
        let mut shared = SharedQuery::Open(half);
        assert!(shared.read(at(59), || panic!("too early")).1.is_none());
        assert!(shared.read(at(60), || None).1.is_none(), "the engine values stay in use");
        assert!(shared.read(at(120), || Some(good)).1.is_some());
        assert!(matches!(&shared, SharedQuery::Open(q) if q.memory.is_some()));

        // SAFETY: the query is open; closing it here makes every later read fail.
        unsafe { PdhCloseQuery(dead.query) };
        dead.query = PDH_HQUERY::default();
        std::thread::sleep(SHORTEST_AVERAGE * 2);
        let mut shared = SharedQuery::Open(dead);
        assert!(matches!(shared.read(Instant::now(), || panic!("too early")), (GpuRead::Unavailable, None)));
        let later = Instant::now() + REOPEN_AFTER;
        assert!(matches!(shared.read(later, || None), (GpuRead::Unavailable, Some(_))));
        assert!(matches!(shared, SharedQuery::Failed(_)));
    }

    #[test]
    fn two_readers_right_after_a_gap_both_wait_ag1() {
        let _why = br_testwhy::why!("s22 AG1: a second reader a few milliseconds after the measurement started would get an average over those milliseconds and share it for 2.5 s; it waits like the first one");
        let Some(mut q) = CounterQuery::open() else {
            return;
        };
        q.read_at = Instant::now();
        assert!(matches!(q.read(), GpuRead::Pending));
    }
}
