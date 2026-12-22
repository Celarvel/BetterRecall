// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Byte-bounded RAM-only LRU thumbnail cache and [`AgentThumbnailer`].

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use br_contracts::{Settings, ThumbData};
use br_core::{CancelToken, EncryptedStore, Thumbnailer};
use zeroize::Zeroize;

use crate::capture::ImageCodec;

const UI_JPEG_MAX_BYTES: usize = 10 * 1024 * 1024;

pub trait KeyframeBlobStore: Send + Sync {
    fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, String>;
}

impl KeyframeBlobStore for EncryptedStore {
    fn get_keyframe(&self, id: &str) -> Result<Option<ThumbData>, String> {
        self.get_keyframe(id).map_err(|e| e.to_string())
    }
}

struct LruInner<K> {
    max_bytes: usize,
    bytes: usize,
    order: VecDeque<K>,
    map: HashMap<K, ThumbData>,
    generation: u64,
    last_access: Option<Instant>,
}

pub const THUMB_IDLE_CLEAR: Duration = Duration::from_secs(600);

pub struct ByteLruCache<K> {
    inner: Mutex<LruInner<K>>,
}

impl<K: Eq + Hash + Clone> ByteLruCache<K> {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(LruInner {
                max_bytes,
                bytes: 0,
                order: VecDeque::new(),
                map: HashMap::new(),
                generation: 0,
                last_access: None,
            }),
        }
    }

    pub fn bytes(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).bytes
    }

    pub fn count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .len()
    }

    pub fn try_get(&self, key: &K) -> Option<ThumbData> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.last_access = Some(Instant::now());
        let val = g.map.get(key)?.clone();
        if let Some(pos) = g.order.iter().position(|k| k == key) {
            g.order.remove(pos);
        }
        g.order.push_front(key.clone());
        Some(val)
    }

    pub fn put(&self, key: K, value: ThumbData) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::put_locked(&mut g, key, value);
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    // LOCK: Generation bumped on every clear rejects stale in-flight decodes from before a purge or lock.
    pub fn put_if_generation(&self, key: K, mut value: ThumbData, generation: u64) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.generation != generation {
            // PRIVACY: Zeroize discarded thumbnail bytes so purged frame data cannot linger in RAM.
            value.bytes.zeroize();
            return false;
        }
        Self::put_locked(&mut g, key, value);
        true
    }

    fn put_locked(g: &mut LruInner<K>, key: K, mut value: ThumbData) {
        g.last_access = Some(Instant::now());
        let size = value.bytes.len();
        if let Some(mut old) = g.map.remove(&key) {
            if let Some(pos) = g.order.iter().position(|k| k == &key) {
                g.order.remove(pos);
            }
            g.bytes = g.bytes.saturating_sub(old.bytes.len());
            old.bytes.zeroize();
        }
        if size > g.max_bytes {
            value.bytes.zeroize();
            return;
        }
        g.order.push_front(key.clone());
        g.map.insert(key, value);
        g.bytes += size;
        Self::trim_locked(g);
    }

    pub fn resize(&self, max_bytes: usize) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.max_bytes = max_bytes;
        Self::trim_locked(&mut g);
    }

    pub fn clear(&self) {
        let _ = self.clear_for_test();
    }

    pub fn clear_if_idle(&self, now: Instant, idle: Duration) -> bool {
        let idle_now = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            !g.map.is_empty()
                && g
                    .last_access
                    .is_some_and(|t| now.saturating_duration_since(t) >= idle)
        };
        if idle_now {
            self.clear();
        }
        idle_now
    }

    // PRIVACY: Zeroizes every cached thumbnail buffer and advances generation so purged or locked frames leave RAM.
    pub fn clear_for_test(&self) -> Vec<(Vec<u8>, usize)> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(g.map.len());
        for (_, mut v) in g.map.drain() {
            let orig_len = v.bytes.len();
            v.bytes.zeroize();
            out.push((v.bytes, orig_len));
        }
        g.order.clear();
        g.bytes = 0;
        g.generation = g.generation.wrapping_add(1);
        out
    }

    fn trim_locked(g: &mut LruInner<K>) {
        while g.bytes > g.max_bytes {
            let Some(last_key) = g.order.pop_back() else {
                break;
            };
            if let Some(mut removed) = g.map.remove(&last_key) {
                g.bytes = g.bytes.saturating_sub(removed.bytes.len());
                removed.bytes.zeroize();
            }
        }
    }
}

struct Semaphore {
    count: Mutex<usize>,
    cv: Condvar,
}

impl Semaphore {
    fn new(max: usize) -> Self {
        Self {
            count: Mutex::new(max),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self, ct: &CancelToken) -> bool {
        let mut c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        while *c == 0 {
            if ct.is_cancelled() {
                return false;
            }
            let (next, _) = self
                .cv
                .wait_timeout(c, std::time::Duration::from_millis(25))
                .unwrap_or_else(|e| e.into_inner());
            c = next;
        }
        *c -= 1;
        true
    }

    fn release(&self) {
        let mut c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        *c += 1;
        self.cv.notify_one();
    }
}

struct SemGuard<'a>(&'a Semaphore);
impl Drop for SemGuard<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

type BlobStoreProvider = Arc<dyn Fn() -> Option<Arc<dyn KeyframeBlobStore>> + Send + Sync>;
type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;

pub struct AgentThumbnailer {
    store: BlobStoreProvider,
    settings: SettingsProvider,
    cache: Arc<ByteLruCache<(String, i32)>>,
    encode_slots: Semaphore,
}

impl AgentThumbnailer {
    pub fn new(store: BlobStoreProvider, settings: SettingsProvider) -> Self {
        let cap_mb = settings().keyframes.thumb_cache_mb.max(0) as usize;
        let cache = Arc::new(ByteLruCache::new(cap_mb * 1024 * 1024));
        spawn_idle_clear(Arc::downgrade(&cache));
        Self {
            store,
            settings,
            cache,
            encode_slots: Semaphore::new(2),
        }
    }

    pub fn cache(&self) -> &ByteLruCache<(String, i32)> {
        &self.cache
    }
}

fn spawn_idle_clear(cache: Weak<ByteLruCache<(String, i32)>>) {
    let _ = std::thread::Builder::new()
        .name("thumb-idle-clear".to_string())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(60));
                let Some(c) = cache.upgrade() else {
                    return;
                };
                c.clear_if_idle(Instant::now(), THUMB_IDLE_CLEAR);
            }
        });
}

impl Thumbnailer for AgentThumbnailer {
    fn get_thumb(&self, id: &str, width: i32, ct: &CancelToken) -> Option<ThumbData> {
        let width = width.clamp(64, 1280);
        let cap_mb = (self.settings)().keyframes.thumb_cache_mb.max(0) as usize;
        self.cache.resize(cap_mb * 1024 * 1024);

        // LOCK: Snapshot generation before releasing the cache lock; never hold the cache lock across store I/O or decode.
        let generation = self.cache.generation();
        let key = (id.to_string(), width);
        if let Some(hit) = self.cache.try_get(&key) {
            return Some(hit);
        }
        let store = (self.store)()?;
        if !self.encode_slots.acquire(ct) {
            return None;
        }
        let _guard = SemGuard(&self.encode_slots);
        let mut kf = store.get_keyframe(id).ok()??;
        let resized = ImageCodec::resize_to_webp(&kf.bytes, &kf.mime, width, 70);
        // PRIVACY: Zeroize decrypted full-size keyframe bytes immediately after thumbnail encoding.
        kf.bytes.zeroize();
        let (bytes, w, h) = resized.ok()?;
        let thumb = ThumbData {
            id: id.to_string(),
            mime: "image/webp".to_string(),
            width: w,
            height: h,
            bytes,
        };
        self.cache.put_if_generation(key, thumb.clone(), generation);
        Some(thumb)
    }

    fn clear_cache(&self) {
        self.cache.clear();
    }

    fn transcode(&self, mut keyframe: ThumbData, target: &str) -> ThumbData {
        let to = match target {
            "jpeg" if keyframe.mime != "image/jpeg" => Some("jpeg"),
            "ui" if !ImageCodec::commonly_decodable(&keyframe.mime) => {
                Some(ImageCodec::JPEG_FULL_CHROMA)
            }
            _ => None,
        };
        let Some(to_fmt) = to else {
            return keyframe;
        };
        let mut coded = ImageCodec::transcode(&keyframe.bytes, &keyframe.mime, to_fmt, 90);
        if to_fmt == ImageCodec::JPEG_FULL_CHROMA
            && let Ok((big, ..)) = &mut coded
            && big.len() > UI_JPEG_MAX_BYTES
        {
            // PRIVACY: Zeroize the oversized screen image before it is dropped.
            big.zeroize();
            coded = ImageCodec::transcode(&keyframe.bytes, &keyframe.mime, "webp", 90);
        }
        match coded {
            Ok((bytes, mime, width, height)) => {
                keyframe.bytes.zeroize();
                ThumbData {
                    id: keyframe.id,
                    mime: mime.to_string(),
                    width,
                    height,
                    bytes,
                }
            }
            Err(_) => keyframe,
        }
    }
}
