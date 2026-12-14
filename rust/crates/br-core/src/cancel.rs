// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Cooperative thread-safe cancellation tokens with instant callbacks and Win32 event wakeup.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

pub struct CancelReg {
    inner: Option<Arc<CancelInner>>,
    id: u64,
}

impl Drop for CancelReg {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.callbacks.retain(|(cid, _)| *cid != self.id);
        }
    }
}

pub struct ListenerGuard {
    on_drop: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl ListenerGuard {
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_drop: Mutex::new(Some(Box::new(on_drop))),
        }
    }

    pub fn noop() -> Self {
        Self {
            on_drop: Mutex::new(None),
        }
    }
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.lock().unwrap_or_else(|e| e.into_inner()).take() {
            f();
        }
    }
}

struct CancelState {
    callbacks: Vec<(u64, Box<dyn FnOnce() + Send>)>,
}

struct CancelInner {
    cancelled: AtomicBool,
    state: Mutex<CancelState>,
    cv: Condvar,
}

static NEXT_CB_ID: AtomicU64 = AtomicU64::new(1);

pub struct CancelSource {
    inner: Arc<CancelInner>,
    _links: Vec<CancelReg>,
    timer_armed: Option<Arc<AtomicBool>>,
}

#[cfg(test)]
static ACTIVE_TIMER_THREADS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub fn active_timer_threads() -> u64 {
    ACTIVE_TIMER_THREADS.load(Ordering::Relaxed)
}

#[cfg(test)]
struct ThreadCounterGuard;

#[cfg(test)]
impl ThreadCounterGuard {
    fn new() -> Self {
        ACTIVE_TIMER_THREADS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

#[cfg(test)]
impl Drop for ThreadCounterGuard {
    fn drop(&mut self) {
        ACTIVE_TIMER_THREADS.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for CancelSource {
    fn drop(&mut self) {
        if let Some(armed) = self.timer_armed.take() {
            armed.store(false, Ordering::Release);
        }
    }
}

impl Default for CancelSource {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelSource {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(CancelInner {
                cancelled: AtomicBool::new(false),
                state: Mutex::new(CancelState {
                    callbacks: Vec::new(),
                }),
                cv: Condvar::new(),
            }),
            _links: Vec::new(),
            timer_armed: None,
        }
    }

    pub fn cancelled() -> Self {
        let s = Self::new();
        s.cancel();
        s
    }

    pub fn linked(parent: &CancelToken) -> Self {
        let mut source = Self::new();
        let inner = source.inner.clone();
        let reg = parent.on_cancel(move || cancel_inner(&inner));
        source._links.push(reg);
        source
    }

    pub fn linked2(a: &CancelToken, b: &CancelToken) -> Self {
        let mut source = Self::new();
        let inner_a = source.inner.clone();
        let inner_b = source.inner.clone();
        let reg_a = a.on_cancel(move || cancel_inner(&inner_a));
        let reg_b = b.on_cancel(move || cancel_inner(&inner_b));
        source._links.push(reg_a);
        source._links.push(reg_b);
        source
    }

    pub fn with_timeout(parent: &CancelToken, timeout: Duration) -> Self {
        let mut child = Self::linked(parent);
        let armed = Arc::new(AtomicBool::new(true));
        child.timer_armed = Some(armed.clone());
        schedule_timeout(Instant::now() + timeout, Arc::downgrade(&child.inner), armed);
        child
    }

    pub fn token(&self) -> CancelToken {
        CancelToken {
            inner: self.inner.clone(),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        cancel_inner(&self.inner);
    }
}

struct TimerEntry {
    deadline: Instant,
    target: Weak<CancelInner>,
    armed: Arc<AtomicBool>,
}

type TimerQueue = (Mutex<Vec<TimerEntry>>, Condvar);

fn timer_queue() -> &'static TimerQueue {
    static QUEUE: OnceLock<&'static TimerQueue> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let q: &'static TimerQueue = Box::leak(Box::new((Mutex::new(Vec::new()), Condvar::new())));
        let _ = std::thread::Builder::new()
            .name("BetterRecall.CancelTimer".to_string())
            .spawn(move || {
                #[cfg(test)]
                let _guard = ThreadCounterGuard::new();
                run_timer_queue(q);
            });
        q
    })
}

fn schedule_timeout(deadline: Instant, target: Weak<CancelInner>, armed: Arc<AtomicBool>) {
    let q = timer_queue();
    q.0.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(TimerEntry { deadline, target, armed });
    q.1.notify_one();
}

fn run_timer_queue(q: &'static TimerQueue) {
    let mut entries = q.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let now = Instant::now();
        let mut due: Vec<Arc<CancelInner>> = Vec::new();
        entries.retain(|e| {
            if !e.armed.load(Ordering::Acquire) {
                return false;
            }
            let Some(inner) = e.target.upgrade() else {
                return false;
            };
            if inner.cancelled.load(Ordering::Acquire) {
                return false;
            }
            if e.deadline <= now {
                due.push(inner);
                return false;
            }
            true
        });
        if !due.is_empty() {
            drop(entries);
            for inner in &due {
                cancel_inner(inner);
            }
            entries = q.0.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }
        entries = match entries.iter().map(|e| e.deadline).min() {
            Some(next) => {
                q.1.wait_timeout(entries, next.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            }
            None => q.1.wait(entries).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

fn cancel_inner(inner: &CancelInner) {
    if inner.cancelled.swap(true, Ordering::AcqRel) {
        return;
    }
    let cbs = {
        let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut st.callbacks)
    };
    inner.cv.notify_all();
    for (_, cb) in cbs {
        cb();
    }
}

#[derive(Clone)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::none()
    }
}

impl CancelToken {
    pub fn none() -> Self {
        CancelSource::new().token()
    }

    pub fn cancelled() -> Self {
        CancelSource::cancelled().token()
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    pub fn on_cancel(&self, f: impl FnOnce() + Send + 'static) -> CancelReg {
        if self.is_cancelled() {
            f();
            return CancelReg { inner: None, id: 0 };
        }
        let id = NEXT_CB_ID.fetch_add(1, Ordering::Relaxed);
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.inner.cancelled.load(Ordering::Acquire) {
            drop(st);
            f();
            return CancelReg { inner: None, id: 0 };
        }
        st.callbacks.push((id, Box::new(f)));
        CancelReg {
            inner: Some(self.inner.clone()),
            id,
        }
    }

    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        if self.is_cancelled() {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        while !self.inner.cancelled.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, res) = self
                .inner
                .cv
                .wait_timeout(st, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if res.timed_out() {
                return self.inner.cancelled.load(Ordering::Acquire);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_share_one_timer_thread_a9() {
        let _why = br_testwhy::why!("A-9 (312d4ff): CancelSource::with_timeout spawned one BetterRecall.CancelTimer thread per call; must share one timer thread (agents.md 5)");
        let parent = CancelToken::none();
        let sources: Vec<CancelSource> = (0..50)
            .map(|_| CancelSource::with_timeout(&parent, Duration::from_secs(15)))
            .collect();
        assert!(active_timer_threads() <= 1);
        drop(sources);
        assert!(active_timer_threads() <= 1);
    }

    #[test]
    fn timeout_cancels_the_token_a9() {
        let _why = br_testwhy::why!("A-9 (312d4ff): shared CancelTimer thread must cancel the token when its deadline fires (agents.md 5)");
        let parent = CancelToken::none();
        let source = CancelSource::with_timeout(&parent, Duration::from_millis(50));
        let token = source.token();
        assert!(token.wait_timeout(Duration::from_secs(2)));
        assert!(source.is_cancelled());
    }

    #[test]
    fn dropped_source_never_times_out_its_tokens_a9() {
        let _why = br_testwhy::why!("A-9 (312d4ff): dropping CancelSource must disarm its deadline on the shared timer so cloned tokens are not cancelled later (agents.md 5)");
        let parent = CancelToken::none();
        let source = CancelSource::with_timeout(&parent, Duration::from_millis(30));
        let token = source.token();
        drop(source);
        assert!(!token.wait_timeout(Duration::from_millis(200)));
    }

    #[test]
    fn cancel_source_drop_does_not_cancel_cloned_token_e3() {
        let _why = br_testwhy::why!("E3 (eae89fb): cancel timers outlived dropped CancelSource; dropping source must wake timer without cancelling cloned tokens (agents.md 5)");
        let parent = CancelToken::none();
        let source = CancelSource::with_timeout(&parent, Duration::from_secs(15));
        let token = source.token();
        let token_clone = token.clone();
        drop(source);
        assert!(!token.is_cancelled());
        assert!(!token_clone.is_cancelled());
    }
}
