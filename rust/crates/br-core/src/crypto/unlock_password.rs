// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use br_contracts::DataPaths;
use chrono::{DateTime, Duration, Utc};
use zeroize::{Zeroize, Zeroizing};

use crate::atomic_file;
use crate::crypto::key_vault::{keep_count, with_kept_count};
use crate::crypto::{CryptoError, KeyVault};
use crate::log::Log;
use crate::settings_guard::ct_eq;
use crate::win32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordCheck {
    Ok,
    Wrong,
    Throttled,
    NotSet,
}

pub(crate) type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

// PRIVACY: the time of a wait comes from the running time of Windows, so a clock set forward does not end it.
pub fn steady_clock(
    wall: impl Fn() -> DateTime<Utc>,
    uptime_ms: impl Fn() -> i64 + Send + Sync + 'static,
) -> ClockFn {
    let (start, from) = (wall(), uptime_ms());
    Arc::new(move || start + Duration::milliseconds(uptime_ms() - from))
}

pub struct UnlockPassword {
    file: PathBuf,
    now: ClockFn,
    gate: Mutex<()>,
    unsaved: Mutex<Option<(i32, i64)>>,
    mem_kib: i32,
    passes: i32,
    lanes: i32,
}

#[derive(Clone)]
struct Record {
    mem_kib: i32,
    passes: i32,
    lanes: i32,
    salt: [u8; 16],
    hash: [u8; 32],
    failures: i32,
    locked_until_ms: i64,
}

impl UnlockPassword {
    pub const MIN_LENGTH: usize = 6;
    pub const MAX_LENGTH: usize = 256;
    pub const FREE_TRIES: i32 = 5;
    pub const MAX_WAIT_SECONDS: i32 = 900;

    const MAGIC: [u8; 4] = *b"BRU1";
    const FILE_LENGTH: usize = 4 + 12 + 16 + 32 + 4 + 8;

    pub fn new(home: &Path) -> Self {
        Self::with_options(home, steady_clock(Utc::now, win32::tick_count64), 65_536, 3, 4)
    }

    pub fn with_options(
        home: &Path,
        now: ClockFn,
        mem_kib: i32,
        passes: i32,
        lanes: i32,
    ) -> Self {
        let file = DataPaths::unlock_password_file(home);
        let kept = with_kept_count(&file, (0, 0));
        Self {
            file,
            now,
            gate: Mutex::new(()),
            unsaved: Mutex::new((kept != (0, 0)).then_some(kept)),
            mem_kib,
            passes,
            lanes,
        }
    }

    pub(crate) fn lockout_until(failures: i32, now: DateTime<Utc>) -> i64 {
        if failures < Self::FREE_TRIES {
            return 0;
        }
        let extra = (failures - Self::FREE_TRIES).min(5) as u32;
        let seconds = (30i64 * (1i64 << extra)).min(Self::MAX_WAIT_SECONDS as i64);
        (now + Duration::seconds(seconds)).timestamp_millis()
    }

    // PRIVACY: Caps stored lockout timestamps to MAX_WAIT_SECONDS ahead of now so clock skew cannot permanently lock the user out.
    pub(crate) fn cap_lockout(until_ms: &mut i64, now: DateTime<Utc>) -> bool {
        let cap = (now + Duration::seconds(Self::MAX_WAIT_SECONDS as i64)).timestamp_millis();
        let over = *until_ms > cap;
        *until_ms = cap.min(*until_ms);
        over
    }

    pub(crate) fn wait_seconds(until_ms: i64, now: DateTime<Utc>) -> i32 {
        (until_ms.saturating_sub(now.timestamp_millis()).max(0) as f64 / 1000.0).ceil() as i32
    }

    pub fn is_set(&self) -> bool {
        let _g = self.gate.lock().expect("unlock password gate");
        self.read().is_some()
    }

    pub fn retry_after_seconds(&self) -> i32 {
        let _g = self.gate.lock().expect("unlock password gate");
        let Some(r) = self.read() else {
            return 0;
        };
        let rec = self.capped(self.with_unsaved(r));
        Self::wait_seconds(rec.locked_until_ms, (self.now)())
    }

    pub fn valid_new(password: &str) -> bool {
        let len = password.encode_utf16().count();
        (Self::MIN_LENGTH..=Self::MAX_LENGTH).contains(&len) && !password.trim().is_empty()
    }

    // PRIVACY: Enforces persistent exponential backoff after failed password guesses and compares Argon2id digests in constant time.
    pub fn verify(&self, password: Option<&str>) -> PasswordCheck {
        let _g = self.gate.lock().expect("unlock password gate");
        let Some(r) = self.read() else {
            return PasswordCheck::NotSet;
        };
        let rec = self.capped(self.with_unsaved(r));
        if (self.now)().timestamp_millis() < rec.locked_until_ms {
            return PasswordCheck::Throttled;
        }
        let ok = password.is_some_and(|pw| {
            !pw.is_empty() && pw.encode_utf16().count() <= Self::MAX_LENGTH && matches(&rec, pw)
        });
        if ok {
            self.set_unsaved(None);
            if rec.failures != 0 || rec.locked_until_ms != 0 {
                let updated = Record {
                    failures: 0,
                    locked_until_ms: 0,
                    ..rec
                };
                let _ = self.write(&updated);
            }
            return PasswordCheck::Ok;
        }
        let failures = rec.failures + 1;
        let until = Self::lockout_until(failures, (self.now)());
        let updated = Record {
            failures,
            locked_until_ms: until,
            ..rec
        };
        self.set_unsaved(self.write(&updated).is_err().then_some((failures, until)));
        Log::info(&format!("unlock password wrong ({failures} in a row)"));
        PasswordCheck::Wrong
    }

    // PRIVACY: Stores only a salted Argon2id hash (never the plaintext password) and zeroizes intermediate digest buffers.
    // LOCK: Runs Argon2id hashing outside gate so expensive KDF work does not stall concurrent password status checks.
    pub fn set(&self, password: &str) -> Result<(), CryptoError> {
        if !Self::valid_new(password) {
            return Err(CryptoError::InvalidArgument(
                "Password too short or too long.".to_string(),
            ));
        }
        let mut salt = [0u8; 16];
        win32::fill_random(&mut salt);
        let mut hash = KeyVault::argon(password, &salt, self.mem_kib, self.passes, self.lanes)?;
        let mut hash_arr = Zeroizing::new([0u8; 32]);
        hash_arr.copy_from_slice(&hash);
        hash.zeroize();
        let res = {
            let _g = self.gate.lock().expect("unlock password gate");
            self.write(&Record {
                mem_kib: self.mem_kib,
                passes: self.passes,
                lanes: self.lanes,
                salt,
                hash: *hash_arr,
                failures: 0,
                locked_until_ms: 0,
            })
        };
        hash_arr.zeroize();
        res?;
        self.set_unsaved(None);
        Log::info("unlock password set");
        Ok(())
    }

    pub fn clear(&self) -> io::Result<()> {
        {
            let _g = self.gate.lock().expect("unlock password gate");
            if self.file.exists()
                && let Err(e) = fs::remove_file(&self.file)
            {
                Log::warn_err(
                    "unlock password file delete failed",
                    &format!("{:?}", e.kind()),
                );
                return Err(e);
            }
        }
        self.set_unsaved(None);
        Log::info("unlock password removed");
        Ok(())
    }

    // PRIVACY: while another program holds the file, wrong tries are counted here and in a second file, so the wait still applies.
    fn set_unsaved(&self, count: Option<(i32, i64)>) {
        *self.unsaved.lock().expect("unlock password count") = count;
        keep_count(&self.file, count);
    }

    fn with_unsaved(&self, mut r: Record) -> Record {
        if let Some((failures, until)) = *self.unsaved.lock().expect("unlock password count") {
            r.failures = r.failures.max(failures);
            r.locked_until_ms = r.locked_until_ms.max(until);
        }
        r
    }

    fn capped(&self, mut r: Record) -> Record {
        if Self::cap_lockout(&mut r.locked_until_ms, (self.now)())
            && let Err(e) = self.write(&r)
        {
            Log::warn_err(
                "unlock password file write failed",
                &format!("{:?}", e.kind()),
            );
        }
        r
    }

    fn read(&self) -> Option<Record> {
        if !self.file.exists() {
            return None;
        }
        let b = match fs::read(&self.file) {
            Ok(v) => v,
            Err(e) => {
                Log::warn_err("unlock password file unreadable", &format!("{:?}", e.kind()));
                return None;
            }
        };
        if b.len() != Self::FILE_LENGTH || b[..4] != Self::MAGIC {
            Log::warn("unlock password file damaged");
            return None;
        }
        let p = &b[4..];
        let mem = i32::from_le_bytes(p[0..4].try_into().ok()?);
        let passes = i32::from_le_bytes(p[4..8].try_into().ok()?);
        let lanes = i32::from_le_bytes(p[8..12].try_into().ok()?);
        if !(8..=4 * 1024 * 1024).contains(&mem)
            || !(1..=64).contains(&passes)
            || !(1..=64).contains(&lanes)
        {
            Log::warn("unlock password file damaged");
            return None;
        }
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&p[12..28]);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&p[28..60]);
        let failures = i32::from_le_bytes(p[60..64].try_into().ok()?);
        let locked_until_ms = i64::from_le_bytes(p[64..72].try_into().ok()?);
        Some(Record {
            mem_kib: mem,
            passes,
            lanes,
            salt,
            hash,
            failures,
            locked_until_ms,
        })
    }

    fn write(&self, r: &Record) -> io::Result<()> {
        let mut b = [0u8; Self::FILE_LENGTH];
        b[..4].copy_from_slice(&Self::MAGIC);
        b[4..8].copy_from_slice(&r.mem_kib.to_le_bytes());
        b[8..12].copy_from_slice(&r.passes.to_le_bytes());
        b[12..16].copy_from_slice(&r.lanes.to_le_bytes());
        b[16..32].copy_from_slice(&r.salt);
        b[32..64].copy_from_slice(&r.hash);
        b[64..68].copy_from_slice(&r.failures.to_le_bytes());
        b[68..76].copy_from_slice(&r.locked_until_ms.to_le_bytes());

        atomic_file::write_secret(&self.file, &b, true, win32::move_replace)
    }
}

fn matches(r: &Record, password: &str) -> bool {
    let Ok(mut h) = KeyVault::argon(password, &r.salt, r.mem_kib, r.passes, r.lanes) else {
        return false;
    };
    let eq = ct_eq(&h, &r.hash);
    h.zeroize();
    eq
}
