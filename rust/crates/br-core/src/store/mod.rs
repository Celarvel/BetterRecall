// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Encrypted store, binary vector index, ULID ids, export journal, and zip capture exporter.

pub mod capture_exporter;
pub mod chats;
pub mod encrypted_store;
pub mod export_journal;
pub mod ids;
pub mod index_version;
pub mod pause_spans;
pub(crate) mod set_aside;
pub(crate) mod schema_guard;
mod side_index;
pub mod snapshot;
pub mod storage;
pub mod vector_index;

use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use br_contracts::PurgedWindowError;
use thiserror::Error;

use crate::crypto::CryptoError;
use crate::sqlite::SqliteError;

pub use capture_exporter::CaptureExporter;
pub use encrypted_store::{EncryptedStore, GATE_VARS_META_KEY, RedactedPicture, StaleOcrRow};
pub use export_journal::ExportJournal;
pub use ids::Ids;
pub use vector_index::{BinaryVectorIndex, VectorCandidate, VectorFilter, VectorIndex};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] SqliteError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    PurgedWindow(#[from] PurgedWindowError),
    #[error("{rows} captures deleted, {images} of their images not yet: {reason}")]
    ImagesLeft {
        rows: usize,
        images: usize,
        unreadable: bool,
        reason: String,
    },
    #[error("the images are in a file that this key does not open")]
    ImagesUnreadable,
    #[error("the database has a part that this app did not make: {0}")]
    ForeignPart(String),
    #[error("Store is disposed.")]
    Disposed,
    #[error("Store is not open.")]
    NotOpen,
    #[error("Not enough free disk space to update the store. Free up at least {0} MB.")]
    NoSpace(i64),
    #[error("Not everything is deleted yet. BetterRecall deletes the rest as soon as it can.")]
    PurgePending,
    #[error("The history was made by a newer version of BetterRecall (its index version is {}, this app knows {app}).", .history.map_or("unreadable".to_string(), |v| v.to_string()))]
    NewerIndex { history: Option<i32>, app: i32 },
    #[error("the search model has index version {model}, the history {history}, this app {app}")]
    IndexModel { model: i32, history: i32, app: i32 },
    #[error("{0}")]
    KeyLost(String),
    #[error("{0}")]
    InvalidArgument(String),
    #[error("Operation cancelled.")]
    Cancelled,
    #[error("A purge ran during the export; nothing was written.")]
    ExportPurged,
    #[error("Store is locked.")]
    ExportLocked,
    #[error("The store is busy; the backup is tried again later.")]
    BackupBusy,
    #[error("Export folder not found.")]
    DirectoryNotFound,
    #[error("ZIP error: {0}")]
    Zip(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl StoreError {
    pub fn is_not_a_db(&self) -> bool {
        matches!(self, Self::Sqlite(e) if e.is_not_a_db())
    }

    pub(crate) fn is_corrupt(&self) -> bool {
        matches!(self, Self::Sqlite(e) if e.is_corrupt())
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Sqlite(e) if e.is_busy())
    }

    pub fn is_temporary(&self) -> bool {
        match self {
            Self::Sqlite(e) => e.is_temporary(),
            Self::ImagesLeft { .. } | Self::ImagesUnreadable | Self::Io(_) | Self::Disposed | Self::NotOpen | Self::Cancelled => true,
            _ => false,
        }
    }
}

pub(crate) struct TimedMutex<T> {
    locked: Mutex<bool>,
    cv: Condvar,
    data: UnsafeCell<T>,
}

// SAFETY: TimedMutex exclusively owns T and exposes it only through the internal Mutex<bool> lock protocol.
unsafe impl<T: Send> Send for TimedMutex<T> {}
// SAFETY: concurrent access to data is serialized by locked/cv so only one TimedMutexGuard exists at a time.
unsafe impl<T: Send> Sync for TimedMutex<T> {}

pub(crate) struct TimedMutexGuard<'a, T> {
    mutex: &'a TimedMutex<T>,
}

impl<T> TimedMutex<T> {
    pub fn new(value: T) -> Self {
        Self {
            locked: Mutex::new(false),
            cv: Condvar::new(),
            data: UnsafeCell::new(value),
        }
    }

    pub fn lock(&self) -> TimedMutexGuard<'_, T> {
        let mut guard = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        while *guard {
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        *guard = true;
        TimedMutexGuard { mutex: self }
    }

    pub fn try_lock_for(&self, timeout: Duration) -> Option<TimedMutexGuard<'_, T>> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        while *guard {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (g, res) = self
                .cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            if res.timed_out() && *guard {
                return None;
            }
        }
        *guard = true;
        Some(TimedMutexGuard { mutex: self })
    }
}

impl<T> Deref for TimedMutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        // SAFETY: holding TimedMutexGuard guarantees exclusive access to self.mutex.data.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for TimedMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: holding TimedMutexGuard guarantees exclusive mutable access to self.mutex.data.
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for TimedMutexGuard<'_, T> {
    fn drop(&mut self) {
        let mut guard = self.mutex.locked.lock().unwrap_or_else(|e| e.into_inner());
        *guard = false;
        self.mutex.cv.notify_one();
    }
}
