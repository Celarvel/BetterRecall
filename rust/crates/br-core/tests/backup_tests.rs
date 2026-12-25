// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Backup and restore of a whole history: other PC, writes during the backup, deletes, crashes in the swap.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use br_contracts::backup::RestorePhase;
use br_contracts::{DataPaths, PurgeScope, SearchMode, Settings};
use br_core::backup::container::{ArchiveReader, MasterKey, Secret};
use br_core::backup::restore::{self, Request};
use br_core::backup::{BackupError, Job, Made, Step, create};
use br_core::crypto::{BlobCipher, DpapiProvider, KeyVault, TpmProvider};
use br_core::{EncryptedStore, SettingsStore};
use chrono::{Duration, Utc};
use common::{TempHome, find, screen, test_tmp_root};

const PASSWORD: &str = "a long backup password";

struct NoTpm;

impl TpmProvider for NoTpm {
    fn provider_available(&self) -> bool {
        false
    }
    fn ensure_key(&self, _: &str) -> Result<(), i32> {
        Err(-1)
    }
    fn encrypt(&self, _: &str, _: &[u8]) -> Result<Vec<u8>, i32> {
        Err(-1)
    }
    fn decrypt(&self, _: &str, _: &[u8]) -> Result<Vec<u8>, i32> {
        Err(-1)
    }
    fn delete_key(&self, _: &str) -> Result<(), i32> {
        Err(-1)
    }
}

struct Pc(u8);

impl DpapiProvider for Pc {
    fn protect(&self, data: &[u8], _: &str) -> Result<Vec<u8>, u32> {
        Ok([self.0].into_iter().chain(data.iter().map(|b| b ^ self.0)).collect())
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, u32> {
        if blob.first() != Some(&self.0) {
            return Err(13);
        }
        Ok(blob[1..].iter().map(|b| b ^ self.0).collect())
    }
}

fn on_pc(n: u8) -> impl Fn(&KeyVault) {
    move |k| {
        k.set_tpm_provider_for_test(Arc::new(NoTpm));
        k.set_dpapi_provider_for_test(Arc::new(Pc(n)));
        k.set_argon_params_for_test(8192, 1, 1);
    }
}

fn vault(home: &Path, pc: u8) -> Arc<KeyVault> {
    let s = SettingsStore::read_only(home);
    let k = Arc::new(KeyVault::new(home, move || s.clone(), None, false));
    on_pc(pc)(&k);
    k.set_keylost_retry_delay_for_test(std::time::Duration::ZERO);
    assert!(k.try_load_silent().unwrap());
    k
}

struct History {
    home: TempHome,
    keys: Arc<KeyVault>,
    store: EncryptedStore,
}

fn history(pc: u8, app: &str, rows: i64) -> History {
    let home = TempHome::new(None);
    let keys = vault(home.path(), pc);
    let store = EncryptedStore::open_with_vault(home.path(), keys.clone(), None).unwrap();
    let h = History { home, keys, store };
    h.add(app, 0, rows);
    h
}

impl History {
    fn add(&self, app: &str, from: i64, rows: i64) {
        self.add_sized(app, from, rows, 20_000);
    }

    fn add_sized(&self, app: &str, from: i64, rows: i64, image: usize) {
        for i in from..from + rows {
            let mut c = screen(Utc::now() - Duration::days(40) + Duration::minutes(i * 200), app, &format!("window {i}"), true);
            c.text = Some(format!("needle{i} in the text of {app}"));
            c.image = vec![(i % 251) as u8 + 1; image];
            let id = self.store.add_screen_capture(&c).unwrap();
            self.store.settle_without_vector(&id).unwrap();
        }
    }

    fn back_up(&self, folder: &Path, progress: &mut dyn FnMut(Step, u64, u64)) -> Result<Made, BackupError> {
        let settings = SettingsStore::read_only(self.home.path());
        create(
            &Job {
                home: self.home.path(),
                store: &self.store,
                keys: &self.keys,
                settings: &settings,
                master: &MasterKey::new(PASSWORD).unwrap(),
                folder,
                automatic: false,
                app_version: "0.8.0",
                now: Utc::now(),
            },
            &|| false,
            progress,
        )
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = test_tmp_root().join(format!("backups-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn files(&self) -> Vec<String> {
        fs::read_dir(&self.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rules_off(t: &str) -> Option<String> {
    Some(t.replace("enabled = true", "enabled = false"))
}

fn stage(home: &Path, file: &Path, password: &str, pc: u8) -> Result<(), BackupError> {
    let present = SettingsStore::read_only(home);
    restore::build(
        &Request { home, path: file, password, present: &present, rules_off: &rules_off, prepare: Some(&on_pc(pc)) },
        &|| false,
        &mut |_, _| {},
    )
    .map(drop)
}

fn open(home: &Path, pc: u8) -> EncryptedStore {
    EncryptedStore::open_with_vault(home, vault(home, pc), None).unwrap()
}

fn images(s: &EncryptedStore) -> usize {
    s.timeline(Utc::now() - Duration::days(60), Utc::now() + Duration::days(60), 5000)
        .unwrap()
        .iter()
        .filter(|m| s.get_keyframe(&m.id).unwrap().is_some_and(|k| k.bytes.len() >= 20_000))
        .count()
}

#[test]
fn a_backup_opens_on_another_pc_with_a_new_key_wrap() {
    let _why = br_testwhy::why!("F4 a copy of the data folder opens only on the PC that made it; a backup brings history, images, replays and the recovery code to another one");
    let a = history(1, "alpha.exe", 60);
    let code = a.keys.create_recovery_code().unwrap();
    let clip = DataPaths::replays_dir(a.home.path()).join("20260102T030405678Z.mp4.enc");
    let blobs = BlobCipher::from_vault(a.keys.clone());
    let mut w = blobs.open_write(&clip).unwrap();
    std::io::Write::write_all(&mut w, &[9u8; 200_000]).unwrap();
    w.finish().unwrap();
    fs::create_dir_all(DataPaths::gate_dir(a.home.path())).unwrap();
    fs::write(DataPaths::gate_rules_file(a.home.path()), "[[rule]]\nname = \"x\"\nenabled = true\n").unwrap();
    let folder = Folder::new("move");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    assert_eq!(folder.files().len(), 1);

    let b = TempHome::new(None);
    {
        let s = open(b.path(), 2);
        s.close();
    }
    assert!(matches!(stage(b.path(), &made.path, "another password", 2), Err(BackupError::WrongPassword)));
    assert!(!b.path().join("restore").exists());
    stage(b.path(), &made.path, PASSWORD, 2).unwrap();
    assert_eq!(open(b.path(), 2).stats().unwrap().rows, 0, "the present history is untouched before the restart");
    restore::apply_at_start(b.path(), Some(&on_pc(2))).unwrap();
    assert_eq!(restore::state(b.path()).unwrap().phase, RestorePhase::Restored);

    let first_pc = KeyVault::new(b.path(), Settings::default, None, false);
    on_pc(1)(&first_pc);
    first_pc.set_keylost_retry_delay_for_test(std::time::Duration::ZERO);
    assert!(first_pc.try_load_silent().is_err(), "the key has a wrap of the second PC");
    let s = open(b.path(), 2);
    assert_eq!(s.stats().unwrap().rows, 60);
    assert_eq!(images(&s), 60);
    assert_eq!(find(&s, "needle17", &[], SearchMode::Text, 10, 1 << 20).results.len(), 1);
    let keys = vault(b.path(), 2);
    assert!(keys.check_recovery_code(&code).unwrap());
    let mut back = Vec::new();
    let copy = DataPaths::replays_dir(b.path()).join("20260102T030405678Z.mp4.enc");
    std::io::Read::read_to_end(&mut BlobCipher::from_vault(keys).open_read(&copy).unwrap(), &mut back).unwrap();
    assert_eq!(back, vec![9u8; 200_000]);
    assert!(fs::read_to_string(DataPaths::gate_rules_file(b.path())).unwrap().contains("enabled = false"));
    s.close();

    restore::ask_undo(b.path()).unwrap();
    restore::apply_at_start(b.path(), Some(&on_pc(2))).unwrap();
    assert_eq!(open(b.path(), 2).stats().unwrap().rows, 0, "the earlier history is back");
    assert!(!b.path().join("restore").exists());
}

#[test]
fn a_backup_taken_during_capture_is_whole() {
    let _why = br_testwhy::why!("F4 the database files are read while new captures are written; the pinned files must not change under the reader");
    let a = history(1, "alpha.exe", 200);
    let folder = Folder::new("busy");
    let stop = AtomicBool::new(false);
    let made = std::thread::scope(|t| {
        t.spawn(|| {
            let mut i = 200;
            while !stop.load(Ordering::Relaxed) {
                a.add_sized("beta.exe", i % 200, 1, 400_000);
                i += 1;
                if i % 40 == 0 {
                    a.store.run_maintenance(&Settings::default(), true).unwrap();
                }
            }
        });
        let made = a.back_up(&folder.0, &mut |step, _, _| {
            if step == Step::Writing {
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        });
        stop.store(true, Ordering::Relaxed);
        made.unwrap()
    });
    let index = ArchiveReader::open(fs::File::open(&made.path).unwrap(), &Secret::Password(PASSWORD), &|| false).unwrap().index;
    assert!(a.store.stats().unwrap().rows > index.captures, "captures went on");
    let b = TempHome::new(None);
    stage(b.path(), &made.path, PASSWORD, 2).unwrap();
    restore::apply_at_start(b.path(), Some(&on_pc(2))).unwrap();
    let s = open(b.path(), 2);
    assert_eq!(s.stats().unwrap().rows, index.captures);
    assert_eq!(images(&s) as i64, index.captures);
}

#[test]
fn a_delete_ends_a_running_backup() {
    let _why = br_testwhy::why!("F4 a backup that runs on after a delete would keep what was just deleted; it ends and its file goes, in the writing and in the checking phase");
    for phase in [Step::Writing, Step::Checking] {
        let a = history(1, "alpha.exe", 30);
        let folder = Folder::new("delete");
        let once = AtomicBool::new(false);
        let res = std::thread::scope(|t| {
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let store = &a.store;
            let purge = t.spawn(move || {
                wait.recv().unwrap();
                let scope = PurgeScope { kind: "app".into(), from: None, to: None, app: Some("alpha.exe".into()), site: None, id: None };
                let at = std::time::Instant::now();
                assert_eq!(store.purge(&scope).unwrap(), 30);
                at.elapsed()
            });
            let res = a.back_up(&folder.0, &mut |step, _, _| {
                if step == phase && !once.swap(true, Ordering::Relaxed) {
                    go.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            });
            assert!(purge.join().unwrap().as_secs() < 5);
            res
        });
        assert!(matches!(res, Err(BackupError::HistoryChanged)), "{phase:?}");
        assert!(folder.files().is_empty(), "{:?}", folder.files());
        assert_eq!(a.store.stats().unwrap().rows, 0);
    }
}

#[test]
fn a_damaged_backup_leaves_the_present_history_alone() {
    let _why = br_testwhy::why!("F4 a restore must check the whole file before it touches anything");
    let a = history(1, "alpha.exe", 60);
    let folder = Folder::new("damaged");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let mut bytes = fs::read(&made.path).unwrap();
    let last = bytes.len() - 40;
    bytes[last] ^= 4;
    fs::write(&made.path, bytes).unwrap();
    let b = history(2, "own.exe", 7);
    assert!(matches!(stage(b.home.path(), &made.path, PASSWORD, 2), Err(BackupError::Damaged)));
    assert!(!b.home.path().join("restore").exists());
    restore::apply_at_start(b.home.path(), Some(&on_pc(2))).unwrap();
    assert_eq!(b.store.stats().unwrap().rows, 7);
}

#[test]
fn a_swap_cut_off_at_any_step_ends_with_one_whole_history() {
    let _why = br_testwhy::why!("F4 a power loss in the middle of the swap must not leave a mix of two histories or a new empty one");
    let a = history(1, "alpha.exe", 20);
    let folder = Folder::new("crash");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    for cut in 0..12 {
        let b = history(2, "own.exe", 7);
        let home = b.home.path().to_path_buf();
        stage(&home, &made.path, PASSWORD, 2).unwrap();
        b.store.close();
        let state = home.join("restore").join("restore.json");
        let swapping = fs::read_to_string(&state).unwrap().replace("\"ready\"", "\"swapping\"");
        fs::write(&state, swapping).unwrap();
        let (new, old) = (home.join("restore").join("new"), home.join("restore").join("earlier"));
        fs::create_dir_all(&old).unwrap();
        let parts = ["keys", "settings.json", "keyframes", "store.db"];
        for (i, p) in parts.iter().chain(&parts).enumerate().take(cut) {
            let (from, to) = if i < parts.len() { (home.join(p), old.join(p)) } else { (new.join(p), home.join(p)) };
            if from.exists() {
                fs::rename(from, to).unwrap();
            } else {
                fs::write(old.join(format!("none-{p}")), b"").unwrap();
            }
        }
        restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
        assert_eq!(open(&home, 2).stats().unwrap().rows, 20, "cut at {cut}");
        restore::ask_undo(&home).unwrap();
        restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
        assert_eq!(open(&home, 2).stats().unwrap().rows, 7, "back after cut at {cut}");
    }
}

#[test]
fn a_restored_history_that_does_not_open_gives_the_earlier_one_back() {
    let _why = br_testwhy::why!("F4 a restored history whose key does not open here must never replace a working one");
    let a = history(1, "alpha.exe", 20);
    let folder = Folder::new("back");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let b = history(2, "own.exe", 7);
    let home = b.home.path().to_path_buf();
    stage(&home, &made.path, PASSWORD, 2).unwrap();
    b.store.close();
    fs::write(home.join("restore").join("new").join("keys").join("datakey.bin"), b"broken").unwrap();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    assert_eq!(restore::state(&home).unwrap().phase, RestorePhase::Failed);
    assert_eq!(open(&home, 2).stats().unwrap().rows, 7);
}

// Numbers for the plan, not a check: BR_BACKUP_MB (default 2048) of made-up history, with and without capture beside it.
#[test]
#[ignore = "measurement"]
fn measure_backup_and_restore() {
    let mb: i64 = std::env::var("BR_BACKUP_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(2048);
    let t = std::time::Instant::now();
    let _ = MasterKey::new(PASSWORD).unwrap();
    eprintln!("argon2id: {} ms", t.elapsed().as_millis());
    let a = history(1, "alpha.exe", 0);
    let mut noise = vec![0u8; 220_000];
    for i in 0..mb * 1024 / 220 {
        noise.iter_mut().enumerate().for_each(|(k, b)| *b = (k as i64 * 31 + i * 17) as u8);
        let mut c = screen(Utc::now() - Duration::days(20) + Duration::minutes(i * 2), "alpha.exe", &format!("window {i}"), true);
        c.text = Some(format!("needle{i} {}", "some words on the screen ".repeat(40)));
        c.image = noise.clone();
        let id = a.store.add_screen_capture(&c).unwrap();
        a.store.settle_without_vector(&id).unwrap();
    }
    let folder = Folder::new("measure");
    let stop = AtomicBool::new(false);
    let slowest = AtomicUsize::new(0);
    let (made, slow_before) = std::thread::scope(|s| {
        s.spawn(|| {
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) {
                let t = std::time::Instant::now();
                a.add_sized("beta.exe", i % 100, 1, 220_000);
                slowest.fetch_max(t.elapsed().as_millis() as usize, Ordering::Relaxed);
                i += 1;
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
        std::thread::sleep(std::time::Duration::from_secs(8));
        let before = slowest.swap(0, Ordering::Relaxed);
        let (t, mut write_ms) = (std::time::Instant::now(), 0);
        let cpu = cpu_ms();
        let made = a
            .back_up(&folder.0, &mut |step, _, _| {
                if step == Step::Writing {
                    write_ms = t.elapsed().as_millis();
                }
            })
            .unwrap();
        eprintln!(
            "backup: {} MB, write {write_ms} ms, all {} ms, cpu {} ms",
            made.bytes >> 20,
            t.elapsed().as_millis(),
            cpu_ms() - cpu
        );
        stop.store(true, Ordering::Relaxed);
        (made, before)
    });
    eprintln!("slowest capture write: before {slow_before} ms, during {} ms", slowest.load(Ordering::Relaxed));
    let b = TempHome::new(None);
    let (t, cpu) = (std::time::Instant::now(), cpu_ms());
    stage(b.path(), &made.path, PASSWORD, 2).unwrap();
    eprintln!("restore built: {} ms, cpu {} ms", t.elapsed().as_millis(), cpu_ms() - cpu);
    let t = std::time::Instant::now();
    restore::apply_at_start(b.path(), Some(&on_pc(2))).unwrap();
    eprintln!("swap at start: {} ms", t.elapsed().as_millis());
}

fn cpu_ms() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let [mut a, mut b, mut k, mut u] = [FILETIME::default(); 4];
    // SAFETY: the pseudo handle is always valid and the four FILETIME values are writable for the call.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) }.unwrap();
    let ms = |t: FILETIME| ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) / 10_000;
    ms(k) + ms(u)
}

#[test]
fn deleting_everything_takes_the_earlier_history_too() {
    let _why = br_testwhy::why!("F4 a prepared restore and the history kept aside after one lie beside the store; Delete everything must take them");
    let a = history(1, "alpha.exe", 5);
    let folder = Folder::new("all");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let b = history(2, "own.exe", 7);
    let home = b.home.path().to_path_buf();
    stage(&home, &made.path, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    assert!(restore::earlier_kept(&home));
    EncryptedStore::delete_files(&home);
    assert!(!home.join("restore").exists());
    assert_eq!(folder.files().len(), 1, "backups stay, as the window says");
}

#[test]
fn a_foreign_name_in_an_archive_is_refused() {
    let _why = br_testwhy::why!("F4 names from an archive must never become paths outside the restore folder");
    use br_core::backup::container::{ArchiveWriter, Entry, Index, Packing};
    let folder = Folder::new("names");
    for (n, bad) in [r"..\evil.exe", "C:/evil.exe", "keyframes/../../x.db", "replays/x.exe", "store.db:stream", "KEYS/datakey.bin", "Store.db"]
        .iter()
        .enumerate()
    {
        let entry = |name: &str| Entry { name: name.to_string(), packing: Packing::None, stored: 4, size: 4 };
        let index = Index {
            app_version: "0.8.0".into(),
            created_ms: 1,
            automatic: false,
            schema: 2,
            captures: 0,
            oldest_ms: None,
            newest_ms: None,
            months_left_out: Vec::new(),
            entries: vec![entry("store.db"), entry(bad)],
        };
        let path = folder.0.join(format!("{n}.brarchive"));
        let mut w = ArchiveWriter::create(fs::File::create(&path).unwrap(), &MasterKey::new(PASSWORD).unwrap(), &[1; 32], &index).unwrap();
        w.write(b"12345678").unwrap();
        w.finish().unwrap();
        let b = TempHome::new(None);
        assert!(matches!(stage(b.path(), &path, PASSWORD, 2), Err(BackupError::Damaged)), "{bad}");
        assert!(!b.path().join("restore").exists());
    }
}
