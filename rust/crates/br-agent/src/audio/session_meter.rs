// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.6 A7: which app made the sound.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionState, AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    IAudioSessionNotification, IAudioSessionNotification_Vtbl, IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IAgileObject,
};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

use crate::capture::output_capture::OutputCapture;
use crate::guardrails::WindowInspector;
use crate::native::{process_parents, qpc};
use crate::util::AgentLog;

pub const PEAK_FLOOR: f32 = 0.002;
const METER_EVERY: Duration = Duration::from_millis(100);
const SESSIONS_EVERY: Duration = Duration::from_secs(2);
const DEVICES_EVERY: Duration = Duration::from_secs(5);
const START_PAD_100NS: i64 = 10_000_000;

const UNKNOWN_SOURCE: &str = "unknown";

pub type OwnPids = Arc<dyn Fn(u32) -> bool + Send + Sync>;
pub type DeniedSound = Arc<dyn Fn(&str, &str, Option<&str>) -> bool + Send + Sync>;

#[derive(Debug, Default)]
pub struct SoundTimeline {
    entries: VecDeque<(i64, Option<Arc<str>>)>,
}

impl SoundTimeline {
    pub const KEEP_FOR_100NS: i64 = 10 * 60 * 10_000_000;
    pub const MAX_ENTRIES: usize = 4096;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn last_change(&self) -> Option<i64> {
        self.entries.back().map(|(at, _)| *at)
    }

    pub fn note(&mut self, qpc_100ns: i64, app: Option<Arc<str>>) {
        if self.entries.back().is_some_and(|(_, a)| *a == app) {
            return;
        }
        self.entries.push_back((qpc_100ns, app));
        while self.entries.len() > 1
            && (qpc_100ns - self.entries[1].0 > Self::KEEP_FOR_100NS
                || self.entries.len() > Self::MAX_ENTRIES)
        {
            self.entries.pop_front();
        }
    }

    pub fn loudest(&self, start: i64, end: i64) -> Option<String> {
        if end <= start {
            return None;
        }
        let mut time: HashMap<&str, i64> = HashMap::new();
        for (i, (at, app)) in self.entries.iter().enumerate() {
            let to = self.entries.get(i + 1).map_or(end, |(n, _)| (*n).min(end));
            let from = (*at).max(start);
            if to <= from {
                continue;
            }
            if let Some(a) = app {
                *time.entry(a).or_insert(0) += to - from;
            }
        }
        time.into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(a, _)| a.to_string())
    }

    pub fn spans(&self, start: i64, end: i64) -> Vec<(i64, i64, String)> {
        let mut out: Vec<(i64, i64, String)> = Vec::new();
        if end <= start {
            return out;
        }
        for (i, (at, app)) in self.entries.iter().enumerate() {
            let Some(a) = app else {
                continue;
            };
            let to = self.entries.get(i + 1).map_or(end, |(n, _)| (*n).min(end));
            let from = (*at).max(start);
            if to > from {
                out.push((from, to, a.to_string()));
            }
        }
        out
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn denied_start(listed_before: i64, last_change: Option<i64>, now: i64) -> i64 {
    last_change
        .map_or(listed_before, |at| at.max(listed_before))
        .min(now)
}

// PRIVACY: a paused session stays listed, so a denied app that resumes is heard at the next meter read, not at the next listing.
fn listed_state(state: Option<AudioSessionState>) -> bool {
    state.is_some_and(|s| s != AudioSessionStateExpired)
}

pub fn stem(exe: &str) -> String {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name)
        .to_string()
}

pub fn host_label(pid: u32, own_stem: &str, procs: &HashMap<u32, (u32, String)>) -> String {
    if !own_stem.eq_ignore_ascii_case("msedgewebview2") {
        return own_stem.to_string();
    }
    host_pid(pid, procs)
        .and_then(|h| procs.get(&h))
        .map(|(_, exe)| stem(exe))
        .unwrap_or_else(|| own_stem.to_string())
}

pub fn host_pid(pid: u32, procs: &HashMap<u32, (u32, String)>) -> Option<u32> {
    let mut cur = pid;
    for _ in 0..16 {
        let &(parent, _) = procs.get(&cur)?;
        if parent == 0 || parent == cur {
            return None;
        }
        let (_, exe) = procs.get(&parent)?;
        if !stem(exe).eq_ignore_ascii_case("msedgewebview2") {
            return Some(parent);
        }
        cur = parent;
    }
    None
}

#[derive(Default)]
struct NewSessions {
    opened: AtomicU64,
    looked_at: AtomicU64,
    meter_thread: Mutex<Option<Thread>>,
}

impl NewSessions {
    fn note(&self) {
        self.opened.fetch_add(1, Ordering::AcqRel);
        if let Some(t) = &*self.meter_thread.lock().unwrap_or_else(|e| e.into_inner()) {
            t.unpark();
        }
    }

    fn unknown(&self) -> bool {
        self.opened.load(Ordering::Acquire) != self.looked_at.load(Ordering::Acquire)
    }
}

#[repr(C)]
struct SessionListener {
    vtbl: *const IAudioSessionNotification_Vtbl,
    refs: AtomicU32,
    news: Arc<NewSessions>,
}

static LISTENER_VTBL: IAudioSessionNotification_Vtbl = IAudioSessionNotification_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: listener_query,
        AddRef: listener_add_ref,
        Release: listener_release,
    },
    OnSessionCreated: listener_session_created,
};

fn session_listener(news: Arc<NewSessions>) -> IAudioSessionNotification {
    let raw = Box::into_raw(Box::new(SessionListener { vtbl: &LISTENER_VTBL, refs: AtomicU32::new(1), news }));
    // SAFETY: raw starts with a pointer to a vtable of IAudioSessionNotification and holds the one reference that the interface takes over.
    unsafe { IAudioSessionNotification::from_raw(raw.cast()) }
}

// SAFETY: called through the vtable, so this is a live SessionListener; iid and out come from the COM caller and are checked for null.
unsafe extern "system" fn listener_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: iid and out are not null and valid for the call; this is a live SessionListener.
    unsafe {
        if ![IUnknown::IID, IAgileObject::IID, IAudioSessionNotification::IID].contains(&*iid) {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        }
        listener_add_ref(this);
        *out = this;
    }
    S_OK
}

// SAFETY: called through the vtable, so this is a live SessionListener.
unsafe extern "system" fn listener_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: the caller holds a reference, so the object is alive.
    unsafe { &*this.cast::<SessionListener>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

// SAFETY: called through the vtable, so this is a live SessionListener; the caller gives up one reference.
unsafe extern "system" fn listener_release(this: *mut c_void) -> u32 {
    // SAFETY: the caller still holds the reference that it gives up here.
    let left = unsafe { &*this.cast::<SessionListener>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone and the object was made by Box::into_raw.
        drop(unsafe { Box::from_raw(this.cast::<SessionListener>()) });
    }
    left
}

// SAFETY: called through the vtable, so this is a live SessionListener; the new session is not touched.
unsafe extern "system" fn listener_session_created(this: *mut c_void, _session: *mut c_void) -> HRESULT {
    // SAFETY: the caller holds a reference, so the object is alive.
    unsafe { &*this.cast::<SessionListener>() }.news.note();
    S_OK
}

struct WatchedDevice {
    manager: IAudioSessionManager2,
    listener: IAudioSessionNotification,
}

impl Drop for WatchedDevice {
    fn drop(&mut self) {
        // SAFETY: both are live COM interfaces of this MTA thread; an error means the listener was not registered.
        let _ = unsafe { self.manager.UnregisterSessionNotification(&self.listener) };
    }
}

pub struct SessionMeter {
    news: Arc<NewSessions>,
    timeline: Mutex<SoundTimeline>,
    denied: Mutex<SoundTimeline>,
    denied_now: AtomicBool,
    stop: AtomicBool,
    working: AtomicBool,
    idle: AtomicBool,
    unseen_since: AtomicI64,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl SessionMeter {
    pub fn start(own_pids: OwnPids, denied_sound: DeniedSound) -> Arc<Self> {
        let me = Arc::new(Self {
            news: Arc::default(),
            timeline: Mutex::new(SoundTimeline::new()),
            denied: Mutex::new(SoundTimeline::new()),
            denied_now: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            working: AtomicBool::new(true),
            idle: AtomicBool::new(false),
            unseen_since: AtomicI64::new(OutputCapture::qpc_100ns(qpc()) - START_PAD_100NS),
            thread: Mutex::new(None),
        });
        let weak = Arc::downgrade(&me);
        let h = thread::Builder::new()
            .name("BetterRecall.AudioSessions".to_string())
            .spawn(move || run(weak, own_pids, denied_sound))
            .ok();
        if h.is_none() {
            me.working.store(false, Ordering::Release);
        }
        *me.thread.lock().unwrap_or_else(|e| e.into_inner()) = h;
        me
    }

    pub fn for_test() -> Arc<Self> {
        Arc::new(Self {
            news: Arc::default(),
            timeline: Mutex::new(SoundTimeline::new()),
            denied: Mutex::new(SoundTimeline::new()),
            denied_now: AtomicBool::new(false),
            stop: AtomicBool::new(true),
            working: AtomicBool::new(true),
            idle: AtomicBool::new(false),
            unseen_since: AtomicI64::new(0),
            thread: Mutex::new(None),
        })
    }

    // PRIVACY: an idle meter reports a denied app until its first look after waking, so replay sound stays muted for that moment.
    pub fn set_idle(&self, on: bool) {
        if on {
            self.idle.store(true, Ordering::Release);
            self.denied_now.store(true, Ordering::Release);
        } else if self.idle.load(Ordering::Acquire) {
            self.unseen_since
                .store(OutputCapture::qpc_100ns(qpc()), Ordering::Release);
            self.idle.store(false, Ordering::Release);
        }
    }

    pub fn note(&self, qpc_100ns: i64, app: Option<&str>) {
        self.timeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note(qpc_100ns, app.map(Arc::from));
    }

    pub fn note_denied(&self, qpc_100ns: i64, app: Option<&str>) {
        self.denied_now.store(app.is_some(), Ordering::Release);
        self.denied
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note(qpc_100ns, app.map(Arc::from));
    }

    // PRIVACY: a denied app first heard right after a listing may have played since the listing before it, so its span starts there.
    fn note_denied_heard(&self, now: i64, listed_before: Option<i64>, app: Option<Arc<str>>) {
        self.denied_now.store(app.is_some(), Ordering::Release);
        let mut t = self.denied.lock().unwrap_or_else(|e| e.into_inner());
        let at = match listed_before {
            Some(from) if app.is_some() => denied_start(from, t.last_change(), now),
            _ => now,
        };
        t.note(at, app);
    }

    pub fn denied_spans(&self, start_qpc: i64, end_qpc: i64) -> Vec<(i64, i64, String)> {
        if !self.working.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.denied
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spans(start_qpc, end_qpc)
    }

    // PRIVACY: a sound session that just opened counts as denied until the meter has seen whose it is.
    pub fn denied_now(&self) -> bool {
        self.working.load(Ordering::Acquire)
            && (self.denied_now.load(Ordering::Acquire) || self.news.unknown())
    }

    pub fn loudest_app(&self, start_qpc: i64, end_qpc: i64) -> Option<String> {
        if !self.working.load(Ordering::Acquire) {
            return None;
        }
        self.timeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .loudest(start_qpc, end_qpc)
    }

    pub fn clear(&self) {
        self.denied_now.store(false, Ordering::Release);
        self.clear_history();
    }

    pub fn clear_history(&self) {
        self.timeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.denied
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    // LOCK: take the JoinHandle and release `self.thread` before joining so stop() cannot deadlock with thread cleanup.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let h = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = h
            && h.thread().id() != thread::current().id()
        {
            let _ = h.join();
        }
        self.clear();
    }
}

impl Drop for SessionMeter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

struct Session {
    meter: IAudioMeterInformation,
    label: Arc<str>,
    denied: bool,
}

fn run(weak: std::sync::Weak<SessionMeter>, own_pids: OwnPids, denied_sound: DeniedSound) {
    // SAFETY: COM is initialized as MTA on this dedicated polling thread.
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    // SAFETY: COM is initialized as MTA on this thread; MMDeviceEnumerator is a standard in-proc CLSID.
    let enumerator: windows::core::Result<IMMDeviceEnumerator> =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
    let Ok(enumerator) = enumerator else {
        AgentLog::info("audio sessions: not available on this PC; sound is labelled by the app in front");
        if let Some(me) = weak.upgrade() {
            me.working.store(false, Ordering::Release);
        }
        if com_ok {
            // SAFETY: paired with the successful CoInitializeEx on this thread; no COM objects are live.
            unsafe { CoUninitialize() };
        }
        return;
    };
    let mut managers: Vec<WatchedDevice> = Vec::new();
    if let Some(me) = weak.upgrade() {
        *me.news.meter_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread::current());
    }
    let mut sessions: Vec<Session> = Vec::new();
    let mut labels: Labels = HashMap::new();
    let mut last_devices: Option<Instant> = None;
    let mut last_sessions: Option<Instant> = None;
    let mut listed_at: Option<i64> = None;
    loop {
        let Some(me) = weak.upgrade() else {
            break;
        };
        if me.stop.load(Ordering::Acquire) {
            break;
        }
        if me.idle.load(Ordering::Acquire) {
            sessions.clear();
            managers.clear();
            last_devices = None;
            listed_at = None;
            me.denied_now.store(true, Ordering::Release);
            drop(me);
            thread::sleep(METER_EVERY);
            continue;
        }
        if last_devices.is_none_or(|t| t.elapsed() >= DEVICES_EVERY) {
            managers = device_managers(&enumerator, &me.news);
            last_devices = Some(Instant::now());
            last_sessions = None;
        }
        let mut listed_before = None;
        let opened = me.news.opened.load(Ordering::Acquire);
        if me.news.unknown() {
            last_sessions = None;
        }
        if last_sessions.is_none_or(|t| t.elapsed() >= SESSIONS_EVERY) {
            listed_before = listed_at.replace(OutputCapture::qpc_100ns(qpc()));
            sessions = active_sessions(&managers, &own_pids, &denied_sound, &mut labels);
            last_sessions = Some(Instant::now());
        }
        let mut loudest: Option<(f32, Arc<str>)> = None;
        let mut denied: Option<Arc<str>> = None;
        // SAFETY: `s.meter` is a live IAudioMeterInformation created on this MTA thread.
        sessions.retain(|s| match unsafe { s.meter.GetPeakValue() } {
            Ok(p) => {
                if p >= PEAK_FLOOR && loudest.as_ref().is_none_or(|(b, _)| p > *b) {
                    loudest = Some((p, s.label.clone()));
                }
                if p >= PEAK_FLOOR && s.denied && denied.is_none() {
                    denied = Some(s.label.clone());
                }
                true
            }
            Err(_) => false,
        });
        let now = OutputCapture::qpc_100ns(qpc());
        me.timeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note(now, loudest.map(|(_, l)| l));
        // PRIVACY: a denied app found by the first look counts from the moment the streams opened, not from the look.
        let heard_since = match me.unseen_since.swap(0, Ordering::AcqRel) {
            0 => listed_before,
            t => Some(t),
        };
        me.note_denied_heard(now, heard_since, denied);
        me.news.looked_at.store(opened, Ordering::Release);
        drop(me);
        thread::park_timeout(METER_EVERY);
    }
    drop(sessions);
    drop(managers);
    drop(enumerator);
    if com_ok {
        // SAFETY: paired with CoInitializeEx on this thread after sessions, managers, and enumerator are dropped.
        unsafe { CoUninitialize() };
    }
}

fn device_managers(en: &IMMDeviceEnumerator, news: &Arc<NewSessions>) -> Vec<WatchedDevice> {
    let mut out = Vec::new();
    // SAFETY: `en` is a live IMMDeviceEnumerator owned by this MTA thread.
    let Ok(devices) = (unsafe { en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }) else {
        return out;
    };
    // SAFETY: `devices` is a valid IMMDeviceCollection returned by EnumAudioEndpoints.
    let n = unsafe { devices.GetCount() }.unwrap_or(0);
    for i in 0..n {
        // SAFETY: `i < n` is within `devices`'s reported count.
        let Ok(dev) = (unsafe { devices.Item(i) }) else {
            continue;
        };
        // SAFETY: `dev` is a live IMMDevice and CLSCTX_ALL activates IAudioSessionManager2 on this MTA thread.
        if let Ok(m) = unsafe { dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) } {
            let watched = WatchedDevice { manager: m, listener: session_listener(news.clone()) };
            // SAFETY: both are live COM interfaces of this MTA thread; WatchedDevice takes the listener back before it goes.
            if let Err(e) = unsafe { watched.manager.RegisterSessionNotification(&watched.listener) } {
                AgentLog::debug(&format!("audio sessions: new sounds are found by the 2 s look only ({e})"));
            }
            out.push(watched);
        }
    }
    out
}

fn active_sessions(
    managers: &[WatchedDevice],
    own_pids: &OwnPids,
    denied_sound: &DeniedSound,
    labels: &mut Labels,
) -> Vec<Session> {
    let mut out = Vec::new();
    let mut procs: Option<HashMap<u32, (u32, String)>> = None;
    let mut seen: Vec<(u32, u64)> = Vec::new();
    for m in managers {
        // SAFETY: `m` is a live IAudioSessionManager2 on this MTA thread.
        let Ok(list) = (unsafe { m.manager.GetSessionEnumerator() }) else {
            continue;
        };
        // SAFETY: `list` is a valid IAudioSessionEnumerator returned by GetSessionEnumerator.
        let n = unsafe { list.GetCount() }.unwrap_or(0);
        for i in 0..n {
            // SAFETY: `i < n` is within `list`'s reported count.
            let Ok(ctl) = (unsafe { list.GetSession(i) }) else {
                continue;
            };
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            // SAFETY: `ctl2` is a live IAudioSessionControl2 obtained via QueryInterface on this MTA thread.
            if unsafe { ctl2.IsSystemSoundsSession() } == S_OK {
                continue;
            }
            // SAFETY: `ctl2` is a live IAudioSessionControl2 on this MTA thread.
            if !listed_state(unsafe { ctl2.GetState() }.ok()) {
                continue;
            }
            // SAFETY: `ctl2` is a live IAudioSessionControl2 on this MTA thread.
            let pid = unsafe { ctl2.GetProcessId() }.unwrap_or(0);
            if own_pids(pid) {
                continue;
            }
            let Ok(meter) = ctl.cast::<IAudioMeterInformation>() else {
                continue;
            };
            let creation = crate::native::get_process_creation_time(pid);
            if let Some(c) = creation {
                seen.push((pid, c));
            }
            let (label, path, host_path) = cached_label(labels, pid, creation, || {
                let path = WindowInspector::process_path(pid);
                let s = stem(&path);
                let procs = procs.get_or_insert_with(process_parents);
                let host_path = s.eq_ignore_ascii_case("msedgewebview2").then(|| {
                    host_pid(pid, procs)
                        .map(WindowInspector::process_path)
                        .unwrap_or_default()
                });
                (Arc::from(host_label(pid, &s, procs)), path, host_path)
            });
            // PRIVACY: flag denied audio sessions by exe path, resolved WebView2 host name and host path so background denied apps (incl. denyPathPrefixes) are excluded from transcripts and muted in replays; a program Windows hides counts as denied while an exclusion is set.
            let denied = denied_sound(&path, &label, host_path.as_deref());
            let label = match (label.is_empty(), denied) {
                (false, _) => label,
                (true, true) => Arc::from(UNKNOWN_SOURCE),
                (true, false) => continue,
            };
            out.push(Session {
                meter,
                label,
                denied,
            });
        }
    }
    labels.retain(|key, _| seen.contains(key));
    out
}

type Label = (Arc<str>, String, Option<String>);
type Labels = HashMap<(u32, u64), Label>;

fn cached_label(
    labels: &mut Labels,
    pid: u32,
    creation: Option<u64>,
    make: impl FnOnce() -> Label,
) -> Label {
    match creation {
        Some(c) => labels.entry((pid, c)).or_insert_with(make).clone(),
        None => make(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: i64 = 10_000_000;

    #[test]
    fn sound_timeline_picks_the_app_loudest_for_most_of_the_span() {
        let _why = br_testwhy::why!("documented: SessionMeter labels system audio by the loudest playing app across the span (agents.md 3.2); wrong attribution mislabels transcripts");
        let mut t = SoundTimeline::new();
        t.note(0, Some(Arc::from("brave")));
        t.note(2 * SEC, Some(Arc::from("teams")));
        t.note(7 * SEC, Some(Arc::from("brave")));
        assert_eq!(Some("teams".to_string()), t.loudest(SEC, 8 * SEC));
        assert_eq!(Some("brave".to_string()), t.loudest(0, 2 * SEC));
    }

    #[test]
    fn sound_timeline_ignores_silence_time() {
        let _why = br_testwhy::why!("documented: SessionMeter ignores quiet spans below -54 dBFS when choosing the playing app (agents.md 3.2); silence must not mask speech attribution");
        let mut t = SoundTimeline::new();
        t.note(0, None);
        t.note(5 * SEC, Some(Arc::from("spotify")));
        t.note(6 * SEC, None);
        assert_eq!(Some("spotify".to_string()), t.loudest(0, 10 * SEC));
        assert_eq!(None, t.loudest(0, 4 * SEC));
    }

    #[test]
    fn sound_timeline_forgets_after_10_minutes() {
        let _why = br_testwhy::why!("documented: SessionMeter keeps sound-source history for at most 10 minutes (agents.md 3.2); old audio labels must expire from RAM");
        let mut t = SoundTimeline::new();
        t.note(0, Some(Arc::from("old")));
        t.note(SEC, None);
        t.note(SoundTimeline::KEEP_FOR_100NS + 2 * SEC, Some(Arc::from("new")));
        assert_eq!(2, t.len());
        assert_eq!(None, t.loudest(0, SEC));
    }

    #[test]
    fn denied_spans_cover_only_time_a_denied_app_played() {
        let _why = br_testwhy::why!("B-7 (edaf4e3): denied background audio behind an allowed window was transcribed; denied_spans must match only active denied playback intervals");
        let mut t = SoundTimeline::new();
        t.note(0, None);
        t.note(2 * SEC, Some(Arc::from("vault")));
        t.note(4 * SEC, None);
        t.note(6 * SEC, Some(Arc::from("vault")));
        assert_eq!(
            vec![(2 * SEC, 4 * SEC, "vault".to_string()), (6 * SEC, 7 * SEC, "vault".to_string())],
            t.spans(SEC, 7 * SEC)
        );
        assert!(t.spans(0, 2 * SEC).is_empty());
    }

    #[test]
    fn webview2_session_is_labelled_by_its_host_app() {
        let _why = br_testwhy::why!("documented: SessionMeter walks past msedgewebview2.exe to label audio by its host app (agents.md 3.2)");
        let mut procs = HashMap::new();
        procs.insert(30, (20, "msedgewebview2.exe".to_string()));
        procs.insert(20, (10, "msedgewebview2.exe".to_string()));
        procs.insert(10, (4, "ms-teams.exe".to_string()));
        procs.insert(4, (0, "explorer.exe".to_string()));
        assert_eq!("ms-teams", host_label(30, "msedgewebview2", &procs));
        assert_eq!("chrome", host_label(30, "chrome", &procs));
        let mut lone = HashMap::new();
        lone.insert(5, (0, "msedgewebview2.exe".to_string()));
        assert_eq!("msedgewebview2", host_label(5, "msedgewebview2", &lone));
    }

    #[test]
    fn reused_pid_gets_a_fresh_label_not_the_dead_process_cached_one() {
        let _why = br_testwhy::why!("S17-1-03 (bcd1132): reused PIDs kept an old allowed process label; label cache must key by PID plus creation time and skip unknown creation time");
        let mut labels = Labels::new();
        let first = cached_label(&mut labels, 77, Some(1), || {
            (Arc::from("notepad"), r"C:\Windows\notepad.exe".to_string(), None)
        });
        assert_eq!("notepad", &*first.0);
        let again = cached_label(&mut labels, 77, Some(1), || unreachable!());
        assert_eq!("notepad", &*again.0);
        let reused = cached_label(&mut labels, 77, Some(2), || {
            (Arc::from("vault"), r"C:\Apps\vault.exe".to_string(), None)
        });
        assert_eq!("vault", &*reused.0);
        assert_eq!(r"C:\Apps\vault.exe", reused.1);
        let unknown = cached_label(&mut labels, 78, None, || (Arc::from("x"), String::new(), None));
        assert_eq!("x", &*unknown.0);
        assert!(!labels.keys().any(|(pid, _)| *pid == 78));
    }

    #[test]
    fn denied_now_follows_the_latest_denied_note_and_clear() {
        let _why = br_testwhy::why!("S17-1-01 (bcd1132): denied app playing behind an allowed window was audible in replay clips; denied_now must track latest denied state and clear on purge");
        let m = SessionMeter::for_test();
        assert!(!m.denied_now());
        m.note_denied(SEC, Some("vault"));
        assert!(m.denied_now());
        m.note_denied(2 * SEC, None);
        assert!(!m.denied_now());
        m.note_denied(3 * SEC, Some("vault"));
        m.clear();
        assert!(!m.denied_now());
    }

    #[test]
    fn webview2_session_resolves_the_host_pid_for_path_deny_rules() {
        let _why = br_testwhy::why!("S18-1-02: WebView2 audio of a denyPathPrefixes app was not muted or blocked; resolve the host pid so its full path is checked against deny rules");
        let mut procs = HashMap::new();
        procs.insert(30, (20, "msedgewebview2.exe".to_string()));
        procs.insert(20, (10, "msedgewebview2.exe".to_string()));
        procs.insert(10, (4, "vault.exe".to_string()));
        procs.insert(4, (0, "explorer.exe".to_string()));
        assert_eq!(Some(10), host_pid(30, &procs));
        let mut lone = HashMap::new();
        lone.insert(5, (0, "msedgewebview2.exe".to_string()));
        assert_eq!(None, host_pid(5, &lone));
    }

    #[test]
    fn a_new_denied_session_counts_from_the_listing_before() {
        let _why = br_testwhy::why!("S21-A5: a denied app that began to play between two session listings was transcribed for up to 2 s; its span starts at the listing before, never inside an earlier span");
        let vault = || Some(Arc::from("vault"));
        let m = SessionMeter::for_test();
        m.note_denied_heard(0, None, None);
        m.note_denied_heard(4 * SEC, Some(2 * SEC), vault());
        assert!(m.denied_now());
        assert_eq!(
            vec![(2 * SEC, 5 * SEC, "vault".to_string())],
            m.denied_spans(0, 5 * SEC)
        );
        m.note_denied_heard(6 * SEC, Some(4 * SEC), None);
        assert_eq!(
            vec![(2 * SEC, 6 * SEC, "vault".to_string())],
            m.denied_spans(0, 7 * SEC),
            "the end of the sound is not moved back"
        );
        m.note_denied_heard(7 * SEC, None, vault());
        assert_eq!(
            vec![(7 * SEC, 8 * SEC, "vault".to_string())],
            m.denied_spans(6 * SEC, 8 * SEC),
            "between listings the sound counts from the meter read"
        );
        assert_eq!(6 * SEC, denied_start(4 * SEC, Some(6 * SEC), 8 * SEC));
        assert_eq!(4 * SEC, denied_start(4 * SEC, None, 8 * SEC));
        assert_eq!(8 * SEC, denied_start(9 * SEC, None, 8 * SEC));
    }

    #[test]
    fn a_session_that_just_opened_mutes_until_it_was_looked_at() {
        let _why = br_testwhy::why!("A5 rest: sessions were listed every 2 s, so up to 2 s of a new sound of an excluded app reached the replay; Windows reports a new session at once and it counts as denied until the next look");
        let m = SessionMeter::for_test();
        let listener = session_listener(m.news.clone());
        let again: IAudioSessionNotification = listener.cast::<IUnknown>().unwrap().cast().unwrap();
        assert!(listener.cast::<IAudioSessionControl2>().is_err());
        assert!(!m.denied_now());
        // SAFETY: the listener is alive and does not use the session.
        unsafe { again.OnSessionCreated(None) }.unwrap();
        assert!(m.denied_now());
        m.news.looked_at.store(1, Ordering::Release);
        assert!(!m.denied_now());
        assert_eq!(2, Arc::strong_count(&m.news));
        drop((listener, again));
        assert_eq!(1, Arc::strong_count(&m.news), "the listener goes with its last reference");
    }

    #[test]
    fn a_paused_session_stays_listed() {
        use windows::Win32::Media::Audio::{AudioSessionStateActive, AudioSessionStateInactive};
        let _why = br_testwhy::why!("S21-A5: only playing sessions were listed, so each time a denied app resumed up to 2 s of it reached the replay sound; paused sessions stay listed");
        assert!(listed_state(Some(AudioSessionStateActive)));
        assert!(listed_state(Some(AudioSessionStateInactive)));
        assert!(!listed_state(Some(AudioSessionStateExpired)));
        assert!(!listed_state(None));
    }

    #[test]
    fn scoped_clear_keeps_the_denied_now_state() {
        let _why = br_testwhy::why!("S18-1-01: scoped purge cleared denied_now and let denied audio into the fresh replay ring for up to 100 ms; clear_history keeps denied_now");
        let m = SessionMeter::for_test();
        m.note_denied(SEC, Some("vault"));
        m.note(SEC, Some("vault"));
        m.clear_history();
        assert!(m.denied_now());
        assert!(m.denied_spans(0, 2 * SEC).is_empty());
        assert_eq!(None, m.loudest_app(0, 2 * SEC));
    }
}
