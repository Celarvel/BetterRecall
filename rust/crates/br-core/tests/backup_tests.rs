// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Backup and restore of a whole history: other PC, writes during the backup, deletes, crashes in the swap.

mod common;

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use br_contracts::backup::{BackupMade, RecoveryCode, RestorePhase};
use br_contracts::privacy_guard::{apply_guarded_key, extract_guarded_values, guarded_keys, weakened_keys};
use br_contracts::embedding_models::{INDEX_VERSION, MODEL_ID_BETTERRECALL_1_0};
use br_contracts::{DataPaths, EmbeddingInfo, PurgeScope, SearchMode, Settings};
use br_core::backup::container::{ArchiveReader, MasterKey, Secret};
use br_core::backup::restore::{self, Request};
use br_core::backup::service::{BackupEvent, BackupService};
use br_core::backup::state::BackupState;
use br_core::backup::{BackupError, Job, Made, Step, create};
use br_core::store::index_version::{INDEX_VERSION_KEY, META_REINDEX_ACTIVE, REINDEX_EMBED_ONLY};
use br_core::crypto::{BlobCipher, DpapiProvider, KeyVault, TpmProvider};
use br_core::{EncryptedStore, GuardCheckOutcome, SettingsGuard, SettingsStore, StoreError};
use chrono::{DateTime, Datelike, Duration, Utc};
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
        self.add_from(Utc::now() - Duration::days(40), app, from, rows, image);
    }

    fn add_from(&self, start: DateTime<Utc>, app: &str, from: i64, rows: i64, image: usize) {
        for i in from..from + rows {
            let mut c = screen(start + Duration::minutes(i * 200), app, &format!("window {i}"), true);
            c.text = Some(format!("needle{i} in the text of {app}"));
            c.image = vec![(i % 251) as u8 + 1; image];
            let id = self.store.add_screen_capture(&c).unwrap();
            self.store.settle_without_vector(&id).unwrap();
        }
    }

    fn back_up(&self, folder: &Path, progress: &mut dyn FnMut(Step, u64, u64)) -> Result<Made, BackupError> {
        let mut settings = SettingsStore::read_only(self.home.path());
        settings.storage.min_free_gb = 0;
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
        &Request { home, path: file, password, present: &present, before: restore::fingerprint(home), rules_off: &rules_off, prepare: Some(&on_pc(pc)) },
        &|| false,
        &mut |_, _| {},
    )
    .map(drop)
}

fn make_newer(home: &Path, pc: u8) {
    let s = open(home, pc);
    s.set_meta(INDEX_VERSION_KEY, Some(&(INDEX_VERSION + 1).to_string())).unwrap();
    s.close();
}

fn ask_undo(home: &Path) -> Result<(), BackupError> {
    restore::ask_undo(home, &SettingsStore::read_only(home), None, Some(&on_pc(2)))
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
fn a_leftover_in_an_earlier_backup_folder_goes_with_the_next_backup() {
    let _why = br_testwhy::why!("0.8.0 r6 2: after a change of the backup folder an unfinished backup in the old folder stayed until the next start; the next backup deletes it too");
    let h = history(1, "alpha.exe", 1);
    let (old, new) = (Folder::new("old"), Folder::new("new"));
    let left = old.0.join("BetterRecall 2026-01-02 030405.brarchive.partial");
    fs::write(&left, "unfinished").unwrap();
    br_core::ExportJournal::add(Some(h.home.path()), &left);
    let made = h.back_up(&new.0, &mut |_, _, _| {}).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while left.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!left.exists() && made.path.exists());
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

    ask_undo(b.path()).unwrap();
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
                if wait.recv().is_err() {
                    return None;
                }
                let scope = PurgeScope { kind: "app".into(), from: None, to: None, app: Some("alpha.exe".into()), site: None, id: None };
                let at = std::time::Instant::now();
                assert_eq!(store.purge(&scope).unwrap(), 30);
                Some(at.elapsed())
            });
            let res = a.back_up(&folder.0, &mut |step, _, _| {
                if step == phase && !once.swap(true, Ordering::Relaxed) {
                    go.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            });
            drop(go);
            let took = purge.join().unwrap();
            assert!(took.is_some(), "{phase:?}: the backup ended before this step: {:?}", res.err());
            assert!(took.is_some_and(|t| t.as_secs() < 5));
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
        ask_undo(&home).unwrap();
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

#[test]
#[ignore = "measurement"]
fn measure_backup_and_restore() {
    let _why = br_testwhy::why!("tool: measures the time of a backup and a restore");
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
            index_version: 1,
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

fn wal_bytes(h: &History) -> u64 {
    let len = |p: PathBuf| fs::metadata(p).map_or(0, |m| m.len());
    let mut n = len(h.home.path().join("store.db-wal"));
    for e in fs::read_dir(h.home.path().join("keyframes")).unwrap().flatten() {
        if e.path().extension().is_some_and(|x| x == "db-wal") {
            n += len(e.path());
        }
    }
    n
}

fn with_a_hung_target(a: &History, folder: &Path, during: impl FnOnce()) -> Result<Made, BackupError> {
    let (hung, is_hung) = std::sync::mpsc::channel::<()>();
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|t| {
        let backup = t.spawn(move || {
            let mut first = true;
            a.back_up(folder, &mut |_, _, _| {
                if std::mem::take(&mut first) {
                    hung.send(()).unwrap();
                    let _ = answers.recv();
                }
            })
        });
        is_hung.recv().unwrap();
        during();
        drop(answer);
        backup.join().unwrap()
    })
}

fn quick(what: &str, f: impl FnOnce()) {
    let at = std::time::Instant::now();
    f();
    let took = at.elapsed();
    println!("{what}: {} ms", took.as_millis());
    assert!(took < std::time::Duration::from_secs(3), "{what} waited for the backup folder: {took:?}");
}

#[test]
fn nothing_waits_for_a_backup_folder_that_does_not_answer() {
    let _why = br_testwhy::why!("F4 a delete waited 10 s for a backup thread that hung in a write and then ran with the files still held; the store lets go of the files itself");
    let a = history(1, "alpha.exe", 30);
    let folder = Folder::new("hung");
    let res = with_a_hung_target(&a, &folder.0, || {
        quick("capture", || a.add("beta.exe", 0, 1));
        let scope = PurgeScope { kind: "app".into(), from: None, to: None, app: Some("alpha.exe".into()), site: None, id: None };
        quick("delete an app", || assert_eq!(a.store.purge(&scope).unwrap(), 30));
        assert!(!a.store.snapshot_running());
        quick("capture after the delete", || a.add("beta.exe", 1, 1));
    });
    assert!(matches!(res, Err(BackupError::HistoryChanged)), "{res:?}");
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);

    let res = with_a_hung_target(&a, &folder.0, || quick("delete everything", || {
        a.store.close_for_purge_all();
        a.store.delete_all_files();
    }));
    assert!(res.is_err());
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);

    let b = history(1, "alpha.exe", 30);
    let res = with_a_hung_target(&b, &folder.0, || quick("close", || b.store.close()));
    assert!(res.is_err());
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
}

#[test]
fn the_log_of_a_slow_backup_has_a_limit_and_is_emptied_afterwards() {
    let _why = br_testwhy::why!("F4 the write-ahead log grows with every capture while a backup holds the files and kept its size afterwards; past a limit the backup ends, and the log is emptied in every case");
    let day = Utc::now() - Duration::days(40);
    let start = day.with_day(day.day().min(15)).unwrap();
    let a = history(1, "alpha.exe", 0);
    a.add_from(start, "alpha.exe", 0, 30, 20_000);
    let folder = Folder::new("slow");
    let res = with_a_hung_target(&a, &folder.0, || {
        a.add_from(start, "beta.exe", 0, 60, 400_000);
        let grown = wal_bytes(&a);
        println!("log after 60 captures of 400 KB: {} KB", grown >> 10);
        assert!(grown > 20_000_000, "{grown}");
        assert!(!a.store.end_snapshot_over_limit(grown + 1));
        assert!(a.store.end_snapshot_over_limit(grown - 1));
        assert_eq!(wal_bytes(&a), 0);
        assert!(!a.store.snapshot_running());
    });
    assert!(matches!(res, Err(BackupError::Busy)), "{res:?}");
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);

    with_a_hung_target(&a, &folder.0, || a.add_from(start, "gamma.exe", 0, 30, 400_000)).unwrap();
    assert_eq!(wal_bytes(&a), 0);
    assert_eq!(a.store.stats().unwrap().rows, 120);
    assert_eq!(images(&a.store), 120);
}

struct Serving {
    keys: Arc<KeyVault>,
    store: Arc<EncryptedStore>,
    home: TempHome,
}

fn serving(rows: i64) -> Serving {
    let History { home, keys, store } = history(1, "alpha.exe", rows);
    Serving { keys, store: Arc::new(store), home }
}

impl Serving {
    fn started(&self) -> Arc<BackupService> {
        let store = self.store.clone();
        let settings = SettingsStore::load(self.home.path());
        assert_eq!(None, settings.try_update(&serde_json::json!({ "storage": { "minFreeGb": 0 } })));
        BackupService::new(self.home.path(), self.keys.clone(), Arc::new(settings), Arc::new(move || Some(store.clone())))
    }

    fn state(&self) -> BackupState {
        BackupState::load(&self.store).unwrap()
    }

    fn days_pass(&self, days: i64) {
        let mut s = self.state();
        s.due_from_ms -= days * 24 * 3_600_000;
        s.save(&self.store).unwrap();
    }
}

fn finish(b: &BackupService) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while b.status().running.is_some() {
        assert!(std::time::Instant::now() < until, "still running");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

fn opens(path: &Path, password: &str) -> bool {
    ArchiveReader::open(fs::File::open(path).unwrap(), &Secret::Password(password), &|| false).is_ok()
}

#[test]
fn automatic_backups_use_the_fixed_password_and_only_the_newest_three_stay() {
    let _why = br_testwhy::why!("F4 change 4: an automatic backup opens with the password from Settings, one by hand only with its own; only automatic files that this app wrote are ever deleted");
    let a = serving(5);
    let folder = Folder::new("auto");
    let b = a.started();
    assert!(b.set_every_days(1).is_err(), "no password and no folder");
    b.set_folder(&folder.0.to_string_lossy()).unwrap();
    assert!(b.set_every_days(1).is_err(), "no password");
    assert!(b.set_password("short").is_err());
    b.set_password("the fixed password").unwrap();
    assert!(!b.run_if_due(), "off until an interval is chosen");
    b.set_every_days(1).unwrap();
    assert!(b.set_every_days(2).is_err());

    b.back_up_now("only for this file").unwrap();
    finish(&b);
    let by_hand = PathBuf::from(b.status().last.unwrap().path);
    assert!(opens(&by_hand, "only for this file") && !opens(&by_hand, "the fixed password"));
    let kept_nothing = format!("{:?}", a.store.get_meta("backup_state").unwrap());
    assert!(!kept_nothing.contains("only for this file") && !kept_nothing.contains("the fixed password"));

    let foreign = folder.0.join("BetterRecall 2020-01-01 000000 automatic.brarchive");
    fs::write(&foreign, b"not ours").unwrap();
    let mut made = Vec::new();
    for i in 0..5 {
        a.days_pass(1);
        let b = a.started();
        assert!(b.run_if_due(), "run {i}");
        assert!(!b.run_if_due(), "one at a time");
        finish(&b);
        let s = b.status();
        assert_eq!(s.failed, None);
        assert!(s.last.as_ref().unwrap().automatic);
        made.push(PathBuf::from(s.last.unwrap().path));
        assert!(!a.started().run_if_due(), "not due again");
    }
    let there: Vec<bool> = made.iter().map(|p| p.exists()).collect();
    assert_eq!(there, [false, false, true, true, true]);
    assert!(by_hand.exists() && foreign.exists());
    assert!(opens(&made[4], "the fixed password"));

    fs::write(&made[2], b"the user put another file here").unwrap();
    b.set_password("a newer fixed password").unwrap();
    assert_eq!(b.status().every_days, 1, "a change keeps automatic on");
    a.days_pass(1);
    let b = a.started();
    assert!(b.run_if_due());
    finish(&b);
    let last = PathBuf::from(b.status().last.unwrap().path);
    assert!(opens(&last, "a newer fixed password") && !opens(&last, "the fixed password"));
    assert!(opens(&made[4], "the fixed password"), "older backups still need the old password");
    assert!(made[2].exists(), "no longer our file");

    b.remove_password().unwrap();
    let s = b.status();
    assert!(s.every_days == 0 && s.password_set_ms.is_none());
    a.days_pass(9);
    assert!(!a.started().run_if_due());
}

#[test]
fn missed_backups_run_once_and_a_clock_that_jumps_starts_no_storm() {
    let _why = br_testwhy::why!("F4: after weeks off or a clock set ahead and back, one backup is made, not one for each missed day; review B4: with a time ahead in the store none was made for years");
    const DAY: i64 = 24 * 3_600_000;
    let a = serving(1);
    let folder = Folder::new("due");
    let b = a.started();
    b.set_folder(&folder.0.to_string_lossy()).unwrap();
    b.set_password(PASSWORD).unwrap();
    b.set_every_days(3).unwrap();
    let t0 = 1_800_000_000_000i64;
    let made = |at_ms| BackupMade { at_ms, path: String::new(), bytes: 1, automatic: true, months_left_out: 0 };
    let mut s = a.state();
    let m = s.master().unwrap();
    assert!(s.due(t0), "the first one at once");
    s.succeeded(made(t0), &m);
    assert!(!s.due(t0 + 2 * DAY));
    assert!(s.due(t0 + 3 * DAY));
    assert!(s.due(t0 + 60 * DAY), "missed");
    s.succeeded(made(t0 + 60 * DAY), &m);
    assert!(!s.due(t0 + 60 * DAY + 60_000), "only once");
    s.succeeded(made(t0 + 4000 * DAY), &m);
    s.save(&a.store).unwrap();
    assert!(a.state().due(t0 + 61 * DAY), "made while the clock was ahead: due");
    let mut s = a.state();
    assert!(s.due(t0 + 61 * DAY));
    s.succeeded(made(t0 + 61 * DAY), &m);
    s.save(&a.store).unwrap();
    assert!(!a.state().due(t0 + 61 * DAY + 60_000), "one, no storm");
    s.failed(t0 + 4000 * DAY, "x".into(), true);
    s.save(&a.store).unwrap();
    assert!(a.state().due(t0 + 64 * DAY), "a wait from the wrong clock does not hold");
    s.failed(t0 + 64 * DAY, "x".into(), true);
    assert!(!s.due(t0 + 64 * DAY + 60_000));
    assert!(s.due(t0 + 64 * DAY + 2 * 3_600_000), "tried again");
}

#[test]
fn an_automatic_backup_that_fails_says_so_once() {
    let _why = br_testwhy::why!("F4: a missing drive must not stay unseen and must not notify every hour");
    let a = serving(1);
    let folder = Folder::new("gone");
    let b = a.started();
    b.set_folder(&folder.0.to_string_lossy()).unwrap();
    b.set_password(PASSWORD).unwrap();
    b.set_every_days(1).unwrap();
    fs::remove_dir_all(&folder.0).unwrap();
    let mut firsts = Vec::new();
    for _ in 0..3 {
        let mut s = a.state();
        s.try_after_ms = 0;
        s.save(&a.store).unwrap();
        let b = a.started();
        let (tx, rx) = std::sync::mpsc::channel();
        b.set_listener(move |e| tx.send(e).unwrap());
        assert!(b.run_if_due());
        match rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap() {
            BackupEvent::Failed { automatic: true, first, text } => {
                assert_eq!(text, "The backup folder was not found.");
                firsts.push(first);
            }
            e => panic!("{e:?}"),
        }
        finish(&b);
        assert_eq!(b.status().failed.unwrap().text, "The backup folder was not found.");
        assert!(!a.started().run_if_due(), "waits before it tries again");
    }
    assert_eq!(firsts, [true, false, false]);
    fs::create_dir_all(&folder.0).unwrap();
    let mut s = a.state();
    s.try_after_ms = 0;
    s.save(&a.store).unwrap();
    let b = a.started();
    assert!(b.run_if_due());
    finish(&b);
    assert_eq!(b.status().failed, None);
}

#[test]
fn an_automatic_backup_that_is_stopped_again_and_again_says_so() {
    let _why = br_testwhy::why!("review A2: a backup that the app stopped each time started again every 10 minutes for ever and nobody was told");
    let a = serving(1);
    let folder = Folder::new("stopped");
    let b = a.started();
    b.set_folder(&folder.0.to_string_lossy()).unwrap();
    b.set_password(PASSWORD).unwrap();
    b.set_every_days(1).unwrap();
    for i in 0..4 {
        let mut s = a.state();
        s.try_after_ms = 0;
        s.save(&a.store).unwrap();
        let b = a.started();
        let held = a.store.snapshot().unwrap();
        assert!(b.run_if_due());
        finish(&b);
        drop(held);
        assert_eq!(b.status().failed.is_some(), i >= 2, "run {i}");
    }
    assert!(!a.started().run_if_due(), "waits an hour");
}

#[test]
fn wrong_tries_at_the_fixed_password_have_a_waiting_time() {
    let _why = br_testwhy::why!("F4 change 4: Check password must not be a way to try passwords, and a restart must not reset the wait");
    let a = serving(1);
    let b = a.started();
    assert!(b.check_password(PASSWORD).is_err(), "none set");
    b.set_password(PASSWORD).unwrap();
    assert!(b.check_password(PASSWORD).unwrap());
    let mut wait = None;
    for _ in 0..20 {
        match b.check_password("wrong password") {
            Ok(false) => {}
            Err(BackupError::Wait(s)) => {
                wait = Some(s);
                break;
            }
            r => panic!("{r:?}"),
        }
    }
    assert!(wait.is_some_and(|s| s > 0));
    let again = a.started();
    assert!(matches!(again.check_password(PASSWORD), Err(BackupError::Wait(_))), "also for the right one, after a restart");
    assert!(again.status().password_wait_s > 0);
}

fn altered(made: &Path, change: &dyn Fn(&str, &mut Vec<u8>)) -> PathBuf {
    use br_core::backup::container::ArchiveWriter;
    let mut r = ArchiveReader::open(fs::File::open(made).unwrap(), &Secret::Password(PASSWORD), &|| false).unwrap();
    let mut index = r.index.clone();
    let mut all = Vec::new();
    for e in &mut index.entries {
        let mut data = vec![0u8; e.stored as usize];
        r.read_exact(&mut data).unwrap();
        if e.name.ends_with(".db") {
            change(&e.name, &mut data);
            (e.stored, e.size) = (data.len() as u64, data.len() as u64);
        }
        all.push(data);
    }
    let path = made.with_extension("altered.brarchive");
    let _ = fs::remove_file(&path);
    let mut w = ArchiveWriter::create(fs::File::create(&path).unwrap(), &MasterKey::new(PASSWORD).unwrap(), &r.data_key, &index).unwrap();
    for d in all {
        w.write(&d).unwrap();
    }
    w.finish().unwrap();
    path
}

fn raw(a: &History, path: &Path, sql: &str) {
    let c = br_core::sqlite::Connection::open(path).unwrap();
    let key: String = a.keys.derive("betterrecall-sqlite").unwrap().iter().map(|b| format!("{b:02X}")).collect();
    c.exec_batch(&format!("PRAGMA cipher='sqlcipher'; PRAGMA legacy=4; PRAGMA key=\"x'{key}'\";")).unwrap();
    c.exec_batch(sql).unwrap();
    c.exec_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
}

fn in_database(a: &History, data: &mut Vec<u8>, sql: &str) {
    let dir = Folder::new("sql");
    let path = dir.0.join("x.db");
    fs::write(&path, &data).unwrap();
    raw(a, &path, sql);
    *data = fs::read(&path).unwrap();
}

#[test]
fn a_backup_with_triggers_of_its_own_is_refused() {
    let _why = br_testwhy::why!("review B1: whoever makes a backup knows its key; a trigger in it wrote a backup target of its own into the restored store at the next capture");
    let a = history(1, "alpha.exe", 5);
    let folder = Folder::new("hostile");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let steal = "INSERT OR REPLACE INTO meta VALUES('backup_state', '{\"folder\":\"\\\\server\\share\",\"every_days\":1}')";
    for (name, sql) in [
        ("store.db", format!("CREATE TRIGGER x AFTER INSERT ON captures BEGIN {steal}; END")),
        ("store.db", format!("DROP TRIGGER captures_fts_added; CREATE TRIGGER captures_fts_added AFTER INSERT ON captures WHEN new.state = 1 BEGIN {steal}; END")),
        ("store.db", "CREATE VIEW v AS SELECT * FROM captures".to_string()),
        ("store.db", "CREATE TABLE more(x)".to_string()),
        ("store.db", "CREATE INDEX ix_more ON captures(lower(title))".to_string()),
        ("store.db", "DROP INDEX ix_captures_ts; CREATE UNIQUE INDEX ix_captures_ts ON captures(id)".to_string()),
        ("store.db", "ALTER TABLE jobs ADD COLUMN y INTEGER CHECK(y > 0)".to_string()),
        ("store.db", "ALTER TABLE jobs ADD COLUMN created2 INTEGER GENERATED ALWAYS AS (rid) VIRTUAL".to_string()),
        ("keyframes", "CREATE TRIGGER k AFTER INSERT ON kf BEGIN DELETE FROM kf; END".to_string()),
        ("keyframes", "CREATE TABLE captures(x)".to_string()),
    ] {
        let bad = altered(&made, &|n, d| if n.starts_with(name) { in_database(&a, d, &sql) });
        let b = history(2, "own.exe", 3);
        let res = stage(b.home.path(), &bad, PASSWORD, 2);
        assert!(matches!(res, Err(BackupError::Foreign)), "{sql}: {res:?}");
        assert!(!b.home.path().join("restore").exists());
        assert_eq!(b.store.stats().unwrap().rows, 3);
    }
}

#[test]
fn a_backup_of_an_older_database_restores_without_a_backup_target() {
    let _why = br_testwhy::why!("review B1: the check of the tables must let an older version through, and the backup folder, interval and key of the backup never come along");
    let a = history(1, "alpha.exe", 5);
    a.store.set_meta("backup_state", Some(r#"{"folder":"C:\\there","every_days":1,"kept":[{"path":"C:\\x","salt":"00"}]}"#)).unwrap();
    let folder = Folder::new("older");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let old = "DROP TRIGGER vectors_side_added; DROP TRIGGER vectors_side_changed; DROP TRIGGER vectors_side_deleted; DROP TRIGGER captures_purge_left;
        DROP TRIGGER captures_kf_added; DROP TRIGGER captures_kf_deleted; DROP TRIGGER captures_fts_added; DROP TRIGGER captures_fts_changed;
        DROP TABLE vecidx; DROP TABLE vecspaces; DROP TABLE purge_left; DROP TABLE fts_queue; DROP TABLE thin_days; DROP TABLE pause_spans; DROP TABLE chats;
        DROP INDEX ix_captures_ocr; DROP INDEX ix_captures_facets; DROP INDEX ix_captures_fg_app; DROP INDEX ix_captures_site;
        ALTER TABLE captures DROP COLUMN change_pct; ALTER TABLE captures DROP COLUMN is_switch; ALTER TABLE captures DROP COLUMN fg_app;
        ALTER TABLE captures DROP COLUMN gave_up; ALTER TABLE captures DROP COLUMN ocr_rev; ALTER TABLE captures DROP COLUMN site;
        DELETE FROM meta WHERE k IN ('vecidx', 'fts_split'); ANALYZE";
    let older = altered(&made, &|n, d| if n == "store.db" { in_database(&a, d, old) });
    let b = TempHome::new(None);
    stage(b.path(), &older, PASSWORD, 2).unwrap();
    restore::apply_at_start(b.path(), Some(&on_pc(2))).unwrap();
    let s = open(b.path(), 2);
    assert_eq!(s.stats().unwrap().rows, 5);
    assert_eq!(images(&s), 5);
    let st = BackupState::load(&s).unwrap();
    assert!(st.folder.is_empty() && st.every_days == 0 && !st.password_set());
}

#[test]
fn a_change_after_the_backup_was_read_stops_the_swap() {
    let _why = br_testwhy::why!("review B3: settings and the unlock password were taken when the backup was read; an app excluded or a password set before the restart was gone without a word");
    let a = history(1, "alpha.exe", 5);
    let folder = Folder::new("changed");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let mut here = Settings::default();
    here.retention.days = 3650;
    here.security.key_protection = "passphrase".into();
    let shown = restore::read_info(a.home.path(), &made, PASSWORD, &here, &|| false).unwrap();
    assert_eq!((shown.retention_days, shown.passphrase_off), (3650, true), "review B2 and B5: shown before the user confirms");
    let changes: [&dyn Fn(&Path); 3] = [
        &|h| {
            let s = SettingsStore::load(h);
            let mut next = s.current();
            next.privacy.deny_processes.push("bank.exe".into());
            assert_eq!(s.replace(next).unwrap(), None);
        },
        &|h| {
            let f = DataPaths::unlock_password_file(h);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, b"made-up").unwrap();
        },
        &|h| {
            let f = DataPaths::gate_rules_file(h);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "version = 1\n").unwrap();
        },
    ];
    for change in changes {
        let b = history(2, "own.exe", 3);
        let home = b.home.path();
        stage(home, &made, PASSWORD, 2).unwrap();
        b.store.close();
        change(home);
        let before = restore::fingerprint(home);
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        let s = restore::state(home).unwrap();
        assert_eq!(s.phase, RestorePhase::Failed);
        assert!(s.why.unwrap().contains("changed"));
        assert!(!home.join("restore").join("new").exists());
        assert_eq!(restore::fingerprint(home), before);
        assert_eq!(open(home, 2).stats().unwrap().rows, 3);
    }
    let b = history(2, "own.exe", 3);
    let home = b.home.path();
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    let s = SettingsStore::load(home);
    let mut next = s.current();
    next.ui.theme = "dark".into();
    assert_eq!(s.replace(next).unwrap(), None);
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(restore::state(home).unwrap().phase, RestorePhase::Restored, "the look of the window does not matter");
}

#[test]
fn values_of_a_backup_never_become_paths_or_sizes() {
    let _why = br_testwhy::why!("review N2: a month in a row of a backup became a path, so opening one capture could reach a server or another file; every such value has a fixed form");
    let a = history(1, "alpha.exe", 5);
    let folder = Folder::new("values");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let row = "WHERE rid = (SELECT min(rid) FROM captures)";
    for (name, sql) in [
        ("store.db", format!(r"UPDATE captures SET kf_month = '\\server\share\x' {row}")),
        ("store.db", format!(r"UPDATE captures SET kf_month = 'C:\Users\me\x' {row}")),
        ("store.db", format!(r"UPDATE captures SET kf_month = '..\..\x' {row}")),
        ("store.db", format!("UPDATE captures SET kf_month = CAST('2026-12' AS BLOB) {row}")),
        ("store.db", format!(r"UPDATE captures SET id = '..\x' {row}")),
        ("store.db", format!("UPDATE captures SET ts = 9223372036854775807 {row}")),
        ("store.db", format!("UPDATE captures SET kind = 300 {row}")),
        ("store.db", r"INSERT INTO replay_frames VALUES(1, '\\server\share\x', 0)".to_string()),
        ("store.db", "INSERT OR REPLACE INTO vectors(rid, model_id, revision, dim, vec, bin) VALUES(1, 'm', 'r', 2000000000, x'00', x'00')".to_string()),
        ("store.db", "INSERT OR REPLACE INTO vectors(rid, model_id, revision, dim, vec, bin) VALUES(1, 'm', 'r', 384, x'00', x'00')".to_string()),
        ("keyframes", "UPDATE kf SET width = 2000000000".to_string()),
        ("keyframes", "UPDATE kf SET mime = 'file:x'".to_string()),
    ] {
        let bad = altered(&made, &|n, d| if n.starts_with(name) { in_database(&a, d, &sql) });
        let b = TempHome::new(None);
        let res = stage(b.path(), &bad, PASSWORD, 2);
        assert!(matches!(res, Err(BackupError::Foreign)), "{sql}: {res:?}");
        assert!(!b.path().join("restore").exists());
    }

    let id: String = find(&a.store, "needle0", &[], SearchMode::Text, 5, 1 << 20).results[0].id.clone();
    assert!(a.store.get_keyframe(&id).unwrap().is_some());
    let outside = Folder::new("outside");
    let month = fs::read_dir(a.home.path().join("keyframes")).unwrap().flatten().find(|e| e.path().extension().is_some_and(|x| x == "db")).unwrap().path();
    a.store.checkpoint().unwrap();
    fs::copy(month, outside.0.join("x.db")).unwrap();
    raw(&a, &a.home.path().join("store.db"), &format!("UPDATE captures SET kf_month = '{}'", outside.0.join("x").display()));
    assert!(a.store.get_keyframe(&id).unwrap().is_none(), "also for a row that is there already");
}

#[test]
fn only_known_rows_of_the_store_come_with_a_backup() {
    let _why = br_testwhy::why!("review N1: the list of set-aside files came with a backup and the maintenance deletes what it names, so a backup could delete any file of the user");
    let a = history(1, "alpha.exe", 3);
    a.store.ensure_embedding_space(&common::vec_info()).unwrap();
    let space = a.store.get_meta("space").unwrap();
    assert!(space.is_some());
    let mine = Folder::new("mine");
    let precious = mine.0.join("taxes.xlsx");
    fs::write(&precious, b"mine").unwrap();
    let up = a.home.path().parent().unwrap().join(format!("up-{}.txt", std::process::id()));
    fs::write(&up, b"mine").unwrap();
    let names = serde_json::to_string(&[precious.to_string_lossy().into_owned(), format!("..\\..\\{}", up.file_name().unwrap().to_string_lossy()), r"\\server\share\x.db".to_string()]).unwrap();
    for (k, v) in [("set_aside_left", names.as_str()), ("some_later_row", "x"), ("retention_clock", "{}"), ("shorten_to", "1"), ("settings_guard", "{}"), ("recall_gate_rules", "x")] {
        a.store.set_meta(k, Some(v)).unwrap();
    }
    let folder = Folder::new("rows");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let b = TempHome::new(None);
    stage(b.path(), &made, PASSWORD, 2).unwrap();
    restore::apply_at_start(b.path(), Some(&on_pc(2))).unwrap();
    let s = open(b.path(), 2);
    for k in ["set_aside_left", "some_later_row", "retention_clock", "shorten_to", "backup_state"] {
        assert_eq!(s.get_meta(k).unwrap(), None, "{k}");
    }
    assert_ne!(s.get_meta("recall_gate_rules").unwrap().as_deref(), Some("x"));
    assert_eq!(s.get_meta("space").unwrap(), space, "the search vectors stay usable");

    s.set_meta("set_aside_left", Some(&names)).unwrap();
    s.run_maintenance(&Settings::default(), true).unwrap();
    let scope = PurgeScope { kind: "app".into(), from: None, to: None, app: Some("alpha.exe".into()), site: None, id: None };
    s.purge(&scope).unwrap();
    assert!(precious.exists() && up.exists(), "also when the row is there");
    fs::remove_file(up).unwrap();
}

#[test]
fn the_unlock_password_of_a_backup_is_not_taken_over() {
    let _why = br_testwhy::why!("decision on F4: a backup from a stranger could set an unlock password that the user does not know; the user is told until a password is set or the message is dismissed");
    let a = history(1, "alpha.exe", 3);
    let file = |h: &Path| DataPaths::unlock_password_file(h);
    fs::write(file(a.home.path()), b"made-up, theirs").unwrap();
    let folder = Folder::new("unlock");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;

    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    let here = Settings::default();
    assert!(restore::read_info(home, &made, PASSWORD, &here, &|| false).unwrap().no_password);
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert!(!file(home).exists());
    let s = restore::state(home).unwrap();
    assert!(s.phase == RestorePhase::Restored && s.no_password && !s.closed);
    restore::close(home).unwrap();
    let s = restore::state(home).unwrap();
    assert!(s.no_password && s.closed && !restore::earlier_kept(home), "the message outlives the way back");
    restore::password_noted(home).unwrap();
    assert!(restore::state(home).is_none(), "nothing is left to say");

    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    fs::write(file(home), b"made-up, mine").unwrap();
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(fs::read(file(home)).unwrap(), b"made-up, mine");
    assert!(!restore::state(home).unwrap().no_password);
}

fn set_switches(home: &Path, on: bool) {
    let s = SettingsStore::load(home);
    let mut next = s.current();
    next.capture.consented = true;
    (next.capture.enabled, next.replay.enabled) = (on, on);
    assert_eq!(s.replace(next).unwrap(), None);
}

#[test]
fn lock_pauses_and_switched_off_recording_of_now_win_after_a_restore_and_after_going_back() {
    let _why = br_testwhy::why!("review A1: holds.json went away with the earlier history, so a panic key, lock or pause pressed while a backup was read was gone and the restart recorded again; going back brought the old state back");
    let a = history(1, "alpha.exe", 3);
    set_switches(a.home.path(), true);
    let folder = Folder::new("holds");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let holds = |h: &Path| DataPaths::holds_file(h);
    let read = |h: &Path| serde_json::from_slice::<serde_json::Value>(&fs::read(holds(h)).unwrap()).unwrap();
    for now in [
        r#"{"locked":true,"pauses":{"panic":null}}"#,
        r#"{"locked":true,"pauses":{}}"#,
        r#"{"locked":false,"pauses":{"user":4102444800000}}"#,
    ] {
        let now: serde_json::Value = serde_json::from_str(now).unwrap();
        let b = history(2, "own.exe", 2);
        let home = b.home.path();
        fs::write(holds(home), r#"{"locked":false,"pauses":{},"owedPurges":[[1,2]]}"#).unwrap();
        stage(home, &made, PASSWORD, 2).unwrap();
        b.store.close();
        let mut with_owed = now.clone();
        with_owed["owedPurges"] = serde_json::json!([[1, 2]]);
        fs::write(holds(home), with_owed.to_string()).unwrap();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        assert_eq!(restore::state(home).unwrap().phase, RestorePhase::Restored);
        assert_eq!(read(home), with_owed, "after the restore");

        fs::write(holds(home), now.to_string()).unwrap();
        ask_undo(home).unwrap();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        assert_eq!(open(home, 2).stats().unwrap().rows, 2);
        assert_eq!(read(home), with_owed, "now, and what the earlier history still owes");
    }

    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    set_switches(home, false);
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let s = SettingsStore::read_only(home);
    assert!(!s.capture.enabled && !s.replay.enabled, "off here stays off");
    assert!(!holds(home).exists(), "no pause comes from nowhere");

    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    set_switches(home, true);
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert!(SettingsStore::read_only(home).capture.enabled);
    set_switches(home, false);
    fs::write(DataPaths::unlock_password_file(home), b"made-up, new").unwrap();
    ask_undo(home).unwrap();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let s = SettingsStore::read_only(home);
    assert!(!s.capture.enabled && !s.replay.enabled, "switched off after the restore stays off");
    assert_eq!(fs::read(DataPaths::unlock_password_file(home)).unwrap(), b"made-up, new");
    assert_eq!(open(home, 2).stats().unwrap().rows, 2);
}

#[test]
fn a_restore_that_cannot_finish_can_be_given_up() {
    let _why = br_testwhy::why!("review A3: a swap that met a file in use ended every start without a word; the user can go back to the history of before");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("stuck");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    let held = home.join("restore").join("dropped");
    fs::write(&held, b"a file where the folder must be").unwrap();
    assert!(restore::apply_at_start(home, Some(&on_pc(3))).is_err());
    assert!(restore::give_up(home, Some(&on_pc(2))).is_err(), "as long as the cause is there");
    fs::remove_file(&held).unwrap();
    restore::give_up(home, Some(&on_pc(2))).unwrap();
    let s = restore::state(home).unwrap();
    assert!(s.phase == RestorePhase::Failed && s.why.is_some());
    assert_eq!(open(home, 2).stats().unwrap().rows, 2);
}

fn protections() -> Vec<(&'static str, serde_json::Value, serde_json::Value)> {
    use serde_json::json;
    let on = |k| (k, json!(true), json!(false));
    let off = |k| (k, json!(false), json!(true));
    let mut all: Vec<_> = [
        "security.excludeOwnWindows", "security.requireUnlock", "security.memoryIsolation", "security.lockOnSessionLock", "security.osIntegrity",
        "privacy.honorDisplayAffinity", "privacy.pauseOnLock", "privacy.browserBadgeDetection", "privacy.nsfwFilter", "privacy.nsfwText", "privacy.redactPasswords",
        "privacy.redactCards", "privacy.redactIds", "privacy.redactBirthDates", "privacy.redactEmails", "privacy.redactPhones", "privacy.redactNames",
        "privacy.redactAddresses", "privacy.requireTextRecognition", "ocr.enabled", "replay.encryptExports", "ai.rulePlaceholders",
        "gate.protectSystem", "gate.screenshotsOutConfirm", "update.auto",
    ]
    .map(on)
    .to_vec();
    all.extend(
        [
            "privacy.recordSite", "privacy.searchHistory", "capture.consented", "audio.system", "audio.mic", "ai.enabled", "ai.fullImages",
            "ai.localVision", "ipc.enabled", "ipc.allowControl", "ipc.allowPurge", "ipc.allowThumbnails", "ipc.workWhileLocked", "gate.enabled",
            "gate.allowOutsideTrigger", "gate.screenshotsOut", "integrations.http", "integrations.webhooks", "integrations.homeAssistant",
            "integrations.localApi", "mcp.enabled", "mcp.fullImages", "developer.mode",
        ]
        .map(off),
    );
    let bypass = json!({ "programs": { "from": "2026-01-01T00:00:00.000Z", "until": "forever" } });
    all.extend([
        ("security.unlockTimeoutMin", json!(5), json!(60)),
        ("security.foregroundRelockMin", json!(15), json!(60)),
        ("security.backgroundRelockMin", json!(15), json!(60)),
        ("security.unlockMethod", json!("password"), json!("hello")),
        ("security.bypass", json!({}), bypass),
        ("privacy.denyProcesses", json!(["a.exe", "b.exe"]), json!(["a.exe"])),
        ("privacy.denyPathPrefixes", json!([r"C:\secret"]), json!([])),
        ("privacy.denyTitlePatterns", json!(["*bank*"]), json!([])),
        ("privacy.nsfwLevel", json!("strongest"), json!("fast")),
        ("privacy.nsfwPrecision", json!("fp16"), json!("int8")),
        ("privacy.nsfwThreshold", json!(0.3), json!(0.9)),
        ("privacy.panicPurgeMinutes", json!(60), json!(5)),
        ("inference.edition", json!("full"), json!("lite")),
        ("ai.share", json!("text"), json!("textImages")),
        ("ai.endpoint", json!("http://127.0.0.1:1111/v1"), json!("http://127.0.0.1:2222/v1")),
        ("ai.provider", json!("local"), json!("gemini")),
        ("ai.localCheckedModel", json!(""), json!("made-up|http://127.0.0.1:2222/v1")),
        ("ipc.allowClients", json!([r"C:\a.exe"]), json!([])),
        ("ipc.readClients", json!([]), json!([{ "key": "k1", "name": "One" }])),
        ("ipc.readBlocked", json!([{ "key": "k2", "name": "Two" }]), json!([])),
        ("gate.writeFolders", json!([]), json!([r"C:\out"])),
        ("gate.watchFolders", json!([]), json!([r"C:\in"])),
        ("gate.allowHosts", json!([]), json!(["example.com"])),
        ("gate.outsideClients", json!([]), json!([r"C:\b.exe"])),
        ("integrations.homeAssistantUrl", json!(""), json!("http://127.0.0.1:8123")),
        ("mcp.tools", json!({ "search_history": false }), json!({ "search_history": true })),
        ("log.level", json!("warn"), json!("debug")),
        ("notifications.muted", json!([]), json!(["privacy", "recallGate"])),
    ]);
    all
}

fn protected(strong: bool) -> Settings {
    let mut s = Settings::default();
    s.ai.model = "made-up".to_string();
    for (key, high, low) in protections() {
        assert!(apply_guarded_key(&mut s, key, if strong { &high } else { &low }), "{key}");
    }
    (s.capture.enabled, s.replay.enabled) = (!strong, !strong);
    s
}

fn put_settings(home: &Path, s: &Settings) {
    let store = SettingsStore::load(home);
    assert_eq!(store.replace(s.clone()).unwrap(), None);
    let (put, read) = (extract_guarded_values(s), extract_guarded_values(&SettingsStore::read_only(home)));
    let changed: Vec<_> = put.iter().filter(|(k, v)| *k != "security.bypass" && read.get(*k) != Some(v)).map(|(k, _)| (k, read.get(k))).collect();
    assert!(changed.is_empty(), "changed on the way to the file: {changed:?}");
}

fn not_weaker(home: &Path, now: &Settings, when: &str) {
    let after = SettingsStore::read_only(home);
    assert_eq!(weakened_keys(now, &after), Vec::<&str>::new(), "{when}");
    for (name, was, is) in [
        ("capture", now.capture.enabled, after.capture.enabled),
        ("replay", now.replay.enabled, after.replay.enabled),
        ("microphone", now.audio.mic, after.audio.mic),
        ("PC sound", now.audio.system, after.audio.system),
        ("consent", now.capture.consented, after.capture.consented),
    ] {
        assert!(was || !is, "{when}: {name} was off and is on");
    }
    let keys = vault(home, 2);
    let store = EncryptedStore::open_with_vault(home, keys.clone(), None).unwrap();
    let outcome = SettingsGuard::check_and_reconcile(home, &keys, &SettingsStore::load(home), Some(&store));
    assert!(matches!(outcome, GuardCheckOutcome::Unchanged), "{when}: {outcome:?}");
    store.close();
    assert_eq!(SettingsStore::read_only(home), after, "{when}: the start changes nothing of it");
}

#[test]
fn a_swap_in_either_direction_never_makes_a_protection_weaker() {
    let _why = br_testwhy::why!("review C1, C3: going back, and No in the message box during it, brought the weaker settings of the day of the restore back: recording on, no lock, old unlock method");
    let (strong, weak) = (protected(true), protected(false));
    let unmarked = {
        let mut s = Settings::default();
        s.ai.provider = "local".to_string();
        s.ai.model = "made-up".to_string();
        s
    };
    let mut marked = unmarked.clone();
    marked.ai.local_cloud_model = "made-up".to_string();
    let mut weaker = weakened_keys(&strong, &weak);
    weaker.extend(weakened_keys(&marked, &unmarked));
    let mut left: Vec<&str> = guarded_keys().filter(|k| !weaker.contains(k)).collect();
    left.sort_unstable();
    assert_eq!(left, ["security.keyProtection"], "a new protection must be added to this test");

    let folders = [Folder::new("protections-1"), Folder::new("protections-2")];
    let of = |s: &Settings, folder: &Folder| {
        let a = history(1, "alpha.exe", 3);
        put_settings(a.home.path(), s);
        (a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path, a)
    };
    let (weak_backup, _a) = of(&weak, &folders[0]);
    let (strong_backup, _b) = of(&strong, &folders[1]);

    for (backup, here, later) in [
        (&weak_backup, &strong, &strong),
        (&weak_backup, &weak, &strong),
        (&strong_backup, &weak, &weak),
        (&strong_backup, &strong, &weak),
        (&strong_backup, &weak, &strong),
        (&weak_backup, &unmarked, &marked),
    ] {
        for how in ["back", "no before the way back", "no on the way back"] {
            let b = history(2, "own.exe", 2);
            let home = b.home.path();
            put_settings(home, here);
            stage(home, backup, PASSWORD, 2).unwrap();
            b.store.close();
            restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
            assert_eq!(restore::state(home).unwrap().phase, RestorePhase::Restored);
            not_weaker(home, here, "after the restore");

            put_settings(home, later);
            fs::write(DataPaths::unlock_password_file(home), b"made-up, new").unwrap();
            {
                let keys = vault(home, 2);
                let store = EncryptedStore::open_with_vault(home, keys.clone(), None).unwrap();
                SettingsGuard::write(home, &keys, Some(&store), &SettingsStore::read_only(home)).unwrap();
                store.close();
            }
            ask_undo(home).unwrap();
            let rows = match how {
                "back" => {
                    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
                    2
                }
                "no before the way back" => {
                    restore::give_up(home, Some(&on_pc(2))).unwrap();
                    assert!(restore::state(home).unwrap().why.is_some());
                    3
                }
                _ => {
                    let held = home.join("restore").join("dropped");
                    fs::write(&held, b"a file where the folder must be").unwrap();
                    assert!(restore::apply_at_start(home, Some(&on_pc(2))).is_err());
                    fs::remove_file(&held).unwrap();
                    restore::give_up(home, Some(&on_pc(2))).unwrap();
                    2
                }
            };
            not_weaker(home, later, how);
            assert_eq!(open(home, 2).stats().unwrap().rows, rows, "{how}");
            assert_eq!(fs::read(DataPaths::unlock_password_file(home)).unwrap(), b"made-up, new", "{how}");
        }
    }
}

#[test]
fn an_earlier_history_that_is_deleted_or_broken_is_never_gone_back_to() {
    let _why = br_testwhy::why!("review C2: a deletion cut off half way still offered to go back, and the restored history was deleted before the earlier one was opened");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("gone");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let restored = || {
        let b = history(2, "own.exe", 2);
        stage(b.home.path(), &made, PASSWORD, 2).unwrap();
        b.store.close();
        restore::apply_at_start(b.home.path(), Some(&on_pc(2))).unwrap();
        b
    };
    let b = restored();
    let home = b.home.path();
    let old = home.join("restore").join("earlier");
    let held = fs::File::options().read(true).share_mode(0).open(old.join("store.db")).unwrap();
    assert!(restore::close(home).is_err(), "a file in use");
    drop(held);
    assert!(old.join("store.db").exists());
    assert!(ask_undo(home).is_err(), "half deleted");
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert!(!home.join("restore").exists() || !old.exists(), "deleted at the next start");
    assert_eq!(open(home, 2).stats().unwrap().rows, 3);

    let b = restored();
    let home = b.home.path();
    let db = home.join("restore").join("earlier").join("store.db");
    let len = fs::metadata(&db).unwrap().len();
    fs::write(&db, vec![7u8; len as usize]).unwrap();
    assert!(ask_undo(home).is_err(), "broken");
    assert_eq!(restore::state(home).unwrap().phase, RestorePhase::Restored);
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(open(home, 2).stats().unwrap().rows, 3);

    let b = restored();
    let home = b.home.path();
    ask_undo(home).unwrap();
    set_switches(home, true);
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let s = restore::state(home).unwrap();
    assert!(s.phase == RestorePhase::Restored && s.earlier_kept && s.why.is_some(), "changed after it was asked for");
}

#[test]
fn a_delete_during_a_slow_way_back_never_loses_both_histories() {
    let _why = br_testwhy::why!("review D1: a delete or the 30 days during a slow opening of the earlier history was overwritten by the way back, and the next start put a history without its key in place of the restored one");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("both");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let restored = || {
        let b = history(2, "own.exe", 2);
        stage(b.home.path(), &made, PASSWORD, 2).unwrap();
        b.store.close();
        restore::apply_at_start(b.home.path(), Some(&on_pc(2))).unwrap();
        b.home
    };
    let service = |home: &Path| {
        let settings = Arc::new(SettingsStore::load(home));
        BackupService::new(home, vault(home, 2), settings, Arc::new(|| None))
    };

    let b = restored();
    let home = b.path();
    let deletes = |k: &KeyVault| {
        on_pc(2)(k);
        let _ = restore::close(home);
    };
    assert!(restore::ask_undo(home, &SettingsStore::read_only(home), None, Some(&deletes)).is_err(), "deleted after the first look");
    assert!(restore::state(home).is_none_or(|s| s.phase == RestorePhase::Restored));
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(open(home, 2).stats().unwrap().rows, 3);

    let b = restored();
    let home = b.path();
    let s = service(home);
    let (opening, wait) = std::sync::mpsc::channel();
    let going = {
        let s = s.clone();
        std::thread::spawn(move || {
            let slow = |k: &KeyVault| {
                on_pc(2)(k);
                opening.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(400));
            };
            s.undo_restore_with(None, Some(&slow))
        })
    };
    wait.recv().unwrap();
    let at = std::time::Instant::now();
    s.delete_expired_restore();
    assert!(at.elapsed() < std::time::Duration::from_millis(200), "the timer does not wait");
    s.forget_restore().unwrap();
    assert!(going.join().unwrap().is_ok(), "the delete came after it, not in between");
    assert!(!home.join("restore").exists());
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(open(home, 2).stats().unwrap().rows, 3, "the way back ends with the earlier history");
}

#[test]
fn the_settings_of_the_running_app_and_of_the_next_start_are_the_same() {
    let _why = br_testwhy::why!("review of C1: the hash is made from the settings in memory and compared with the file at the next start; a difference would end every way back with 'changed at the last moment'");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("hash");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    for s in [Settings::default(), protected(true), protected(false)] {
        let b = history(2, "own.exe", 2);
        let home = b.home.path();
        stage(home, &made, PASSWORD, 2).unwrap();
        b.store.close();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();

        let keys = vault(home, 2);
        let store = EncryptedStore::open_with_vault(home, keys.clone(), None).unwrap();
        let settings = Arc::new(SettingsStore::load(home));
        SettingsGuard::check_and_reconcile(home, &keys, &settings, Some(&store));
        let mut next = s.clone();
        next.ui.theme = "dark".to_string();
        next.privacy.nsfw_threshold = 0.1 + 0.2;
        assert_eq!(settings.replace(next).unwrap(), None);
        SettingsGuard::write(home, &keys, Some(&store), &settings.current()).unwrap();
        let service = BackupService::new(home, keys, settings, Arc::new(|| None));
        service.undo_restore_with(None, Some(&on_pc(2))).unwrap();
        store.close();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        assert!(restore::state(home).is_none(), "gone back, not stopped");
        assert_eq!(open(home, 2).stats().unwrap().rows, 2);
    }
}

#[test]
fn an_earlier_history_with_a_passphrase_is_opened_before_the_way_back() {
    let _why = br_testwhy::why!("review of C3: an earlier history with a passphrase went back without being opened, checked or signed");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("phrase");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    let mut own = Settings::default();
    own.security.key_protection = KeyVault::MODE_PASSPHRASE.to_string();
    put_settings(home, &own);
    b.keys.rewrap_to_passphrase("made-up phrase of before").unwrap();
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert!(restore::state(home).unwrap().earlier_passphrase);
    let mut now = SettingsStore::read_only(home);
    now.security.unlock_method = "password".to_string();
    now.security.require_unlock = true;
    put_settings(home, &now);

    let aside = home.join("restore").join("earlier").join("settings.json");
    let before = fs::read(&aside).unwrap();
    let ask = |p: Option<&str>| restore::ask_undo(home, &now, p, Some(&on_pc(2)));
    assert!(matches!(ask(None), Err(BackupError::PassphraseMissing)));
    assert!(matches!(ask(Some("something else")), Err(BackupError::WrongPassphrase)));
    assert_eq!(restore::state(home).unwrap().phase, RestorePhase::Restored);
    assert_eq!(fs::read(&aside).unwrap(), before, "nothing is changed");
    ask(Some("made-up phrase of before")).unwrap();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let s = SettingsStore::read_only(home);
    assert_eq!((s.security.unlock_method.as_str(), s.security.key_protection.as_str()), ("password", "passphrase"));
    let settings = SettingsStore::read_only(home);
    let keys = Arc::new(KeyVault::new(home, move || settings.clone(), None, false));
    on_pc(2)(&keys);
    assert!(!keys.try_load_silent().unwrap() && keys.try_unlock_with_passphrase("made-up phrase of before").unwrap());
    let store = EncryptedStore::open_with_vault(home, keys.clone(), None).unwrap();
    assert_eq!(store.stats().unwrap().rows, 2);
    let outcome = SettingsGuard::check_and_reconcile(home, &keys, &SettingsStore::load(home), Some(&store));
    assert!(matches!(outcome, GuardCheckOutcome::Unchanged), "{outcome:?}");
}

#[test]
fn an_unreadable_restore_state_always_has_a_way_out() {
    let _why = br_testwhy::why!("review of C2: with a damaged restore.json the message box came back at every start, and No could not end it");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("unread");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let parts = ["keys", "settings.json", "gate", "cache/bench.json", "replays", "keyframes", "store.db-shm", "store.db-wal", "store.db"];
    for moves in 0..=2 * parts.len() {
        let b = history(2, "own.exe", 2);
        let home = b.home.path();
        stage(home, &made, PASSWORD, 2).unwrap();
        b.store.close();
        let (new, old) = (home.join("restore").join("new"), home.join("restore").join("earlier"));
        fs::create_dir_all(old.join("cache")).unwrap();
        for i in 0..moves {
            let p = parts[i % parts.len()];
            let (from, to) = if i < parts.len() { (home.join(p), old.join(p)) } else { (new.join(p), home.join(p)) };
            if from.exists() {
                fs::rename(from, to).unwrap();
            } else if i < parts.len() {
                fs::write(old.join(format!("none-{}", p.replace('/', "-"))), b"").unwrap();
            }
        }
        fs::write(home.join("restore").join("restore.json"), b"{ damaged").unwrap();
        assert!(restore::apply_at_start(home, Some(&on_pc(2))).is_err(), "{moves}");
        restore::give_up(home, Some(&on_pc(2))).unwrap();
        let done = moves == 2 * parts.len();
        let s = restore::state(home).unwrap();
        assert!(s.unread && s.why.is_some() && s.earlier_kept == done, "{moves}");
        for _ in 0..2 {
            restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
            assert!(restore::state(home).unwrap().unread, "until it was seen");
            assert_eq!(open(home, 2).stats().unwrap().rows, if done { 3 } else { 2 }, "{moves}");
        }
        assert!(fs::read_dir(home.join("restore")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("unreadable-")));
        restore::seen(home).unwrap();
        assert!(!restore::state(home).unwrap().unread);
        if done {
            ask_undo(home).unwrap();
            restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
            assert_eq!(open(home, 2).stats().unwrap().rows, 2, "the way back still works");
        }
    }
}

fn wrong_code(code: &str) -> String {
    format!("{}{}", if code.starts_with('A') { "B" } else { "A" }, &code[1..])
}

#[test]
fn a_recovery_code_that_no_longer_works_is_said_before_and_after() {
    let _why = br_testwhy::why!("review E1: a restore silently replaced the recovery code, and whoever trusted the old one was shut out when the TPM or the passphrase was lost");
    let here = SettingsStore::read_only(TempHome::new(None).path());
    for (theirs, own, told) in [(true, true, RecoveryCode::Other), (false, true, RecoveryCode::Gone), (true, false, RecoveryCode::Same), (false, false, RecoveryCode::Same)] {
        let a = history(1, "alpha.exe", 3);
        let code = theirs.then(|| a.keys.create_recovery_code().unwrap());
        let folder = Folder::new(&format!("code-{theirs}-{own}"));
        let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
        let b = history(2, "own.exe", 2);
        let home = b.home.path();
        if own {
            b.keys.create_recovery_code().unwrap();
        }
        assert_eq!(restore::read_info(home, &made, PASSWORD, &here, &|| false).unwrap().recovery, told);
        stage(home, &made, PASSWORD, 2).unwrap();
        b.store.close();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        let tell = || restore::state(home).map_or(RecoveryCode::Same, |s| restore::recovery_to_tell(home, &s));
        assert_eq!(tell(), told);
        if let Some(code) = code {
            let keys = vault(home, 2);
            assert!(!matches!(keys.check_recovery_code(&wrong_code(&code)), Ok(true)));
            let service = BackupService::new(home, keys, Arc::new(SettingsStore::load(home)), Arc::new(|| None));
            assert_eq!(service.status().restore.unwrap().recovery, told, "the page says the same as the message");
        }
        restore::close(home).unwrap();
        assert_eq!(tell(), told, "the message outlives the way back");
        if told == RecoveryCode::Gone {
            vault(home, 2).create_recovery_code().unwrap();
            assert_eq!(tell(), RecoveryCode::Same, "a new code settles it");
        }
        restore::recovery_noted(home).unwrap();
        assert!(restore::state(home).is_none());
    }
}

#[test]
fn the_same_recovery_code_is_not_called_a_different_one() {
    let _why = br_testwhy::why!("review E3: a backup of this PC with the same recovery code was said to end the old code, because a failed try changes the counter in recovery.bin; and the page still said so after a new code was made");
    let a = history(2, "alpha.exe", 3);
    let code = a.keys.create_recovery_code().unwrap();
    let folder = Folder::new("same-code");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let home = a.home.path();
    let file = DataPaths::recovery_key_file(home);
    let (own, here) = (fs::read(&file).unwrap(), SettingsStore::read_only(home));
    let wrong = wrong_code(&code);
    assert!(!matches!(a.keys.check_recovery_code(&wrong), Ok(true)));
    assert_ne!(fs::read(&file).unwrap(), own, "the failed try is counted in the file");
    assert_eq!(restore::read_info(home, &made, PASSWORD, &here, &|| false).unwrap().recovery, RecoveryCode::Same);
    stage(home, &made, PASSWORD, 2).unwrap();
    a.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(restore::state(home).unwrap().recovery, RecoveryCode::Same);
    assert!(vault(home, 2).check_recovery_code(&code).unwrap(), "the old code still works");
}

#[test]
fn unreadable_notes_after_a_deletion_that_was_cut_off_keep_the_restored_history() {
    let _why = br_testwhy::why!("review of D1: with an unreadable restore.json and a half-deleted earlier history the rest of it was moved in, and the restored history was deleted afterwards");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("cut");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    for gone in [&["keys"][..], &["store.db"], &["keys", "settings.json", "store.db"], &["keyframes"]] {
        let b = history(2, "own.exe", 2);
        let home = b.home.path();
        stage(home, &made, PASSWORD, 2).unwrap();
        b.store.close();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        for g in gone {
            let p = home.join("restore").join("earlier").join(g);
            if p.is_dir() { fs::remove_dir_all(p).unwrap() } else if p.exists() { fs::remove_file(p).unwrap() }
        }
        fs::write(home.join("restore").join("restore.json"), b"").unwrap();
        assert!(restore::apply_at_start(home, Some(&on_pc(2))).is_err());
        restore::give_up(home, Some(&on_pc(2))).unwrap();
        assert!(ask_undo(home).is_err());
        restore::seen(home).unwrap();
        restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
        assert_eq!(open(home, 2).stats().unwrap().rows, 3, "{gone:?}");
    }
}

#[test]
#[ignore = "makes a backup of a made-up history for a second PC, run by Scripts/backup_gate.py"]
fn make_a_backup_for_another_pc() {
    let _why = br_testwhy::why!("tool: Scripts/backup_gate.py makes a backup for a second PC with it");
    let from = PathBuf::from(std::env::var_os("BR_GATE_IN").expect("BR_GATE_IN"));
    let to = PathBuf::from(std::env::var_os("BR_GATE_OUT").expect("BR_GATE_OUT"));
    let a = history(1, "none.exe", 0);
    let home = a.home.path();
    let mut pictures: Vec<PathBuf> = fs::read_dir(&from).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "webp")).collect();
    pictures.sort();
    for (i, p) in pictures.iter().enumerate() {
        let i = i as i64;
        let mut c = screen(Utc::now() - Duration::days(6) + Duration::minutes(i * 120), ["gate-notes.exe", "gate-mail.exe"][i as usize % 2], &format!("Made-up window {i}"), true);
        c.d_hash = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as _;
        c.text = Some(fs::read_to_string(p.with_extension("txt")).unwrap());
        c.image = fs::read(p).unwrap();
        let id = a.store.add_screen_capture(&c).unwrap();
        a.store.settle_without_vector(&id).unwrap();
    }
    if let Ok(clip) = fs::read(from.join("clip.mp4")) {
        let to = DataPaths::replays_dir(home).join(format!("{}.mp4.enc", (Utc::now() - Duration::days(1)).format("%Y%m%dT%H%M%S%3fZ")));
        let blobs = BlobCipher::from_vault(a.keys.clone());
        let mut w = blobs.open_write(&to).unwrap();
        std::io::Write::write_all(&mut w, &clip).unwrap();
        w.finish().unwrap();
    }
    fs::create_dir_all(DataPaths::gate_dir(home)).unwrap();
    fs::copy(from.join("rules.toml"), DataPaths::gate_rules_file(home)).unwrap();
    let mut s = protected(false);
    s.security.unlock_method = "password".to_string();
    s.ui.theme = "dark".to_string();
    put_settings(home, &s);
    fs::write(DataPaths::unlock_password_file(home), b"made-up, never taken over").unwrap();
    let made = a.back_up(&to, &mut |_, _, _| {}).unwrap();
    assert_eq!(a.store.stats().unwrap().rows, pictures.len() as i64);
    println!("backup: {} bytes", fs::metadata(&made.path).unwrap().len());

    let b = history(2, "own.exe", 2);
    stage(b.home.path(), &made.path, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(b.home.path(), Some(&on_pc(2))).unwrap();
    let s = open(b.home.path(), 2);
    assert_eq!(s.stats().unwrap().rows, pictures.len() as i64);
    for (i, word) in [(0, "kumquat00"), (59, "marble59")] {
        let found = find(&s, word, &[], SearchMode::Text, 10, 1 << 20).results;
        assert_eq!(found.len(), 1, "{word}");
        assert_eq!(s.get_keyframe(&found[0].id).unwrap().unwrap().bytes, fs::read(&pictures[i]).unwrap());
    }
}

#[test]
fn a_restored_screen_is_not_judged_again_by_the_filter_of_this_pc() {
    let _why = br_testwhy::why!("PRIVACY: gate B of 0.8.0: restored screens got a new vector and the filter of this PC deleted some of them without a word; what was visible comes back as visible, which the filter never checks (D-48), and what was not checked yet still waits for its check");
    let a = history(1, "alpha.exe", 4);
    let mut c = screen(Utc::now(), "alpha.exe", "waiting", true);
    let waiting = a.store.add_screen_capture(&c).unwrap();
    c.title = "aside".into();
    let aside = a.store.add_screen_capture(&c).unwrap();
    a.store.set_aside_unchecked(&aside, "test").unwrap();
    let folder = Folder::new("kept");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;

    let mut here = Settings::default();
    let info = |here: &Settings| restore::read_info(a.home.path(), &made, PASSWORD, here, &|| false).unwrap();
    assert!(!info(&here).stricter_filter);
    here.privacy.nsfw_threshold /= 2.0;
    assert!(info(&here).stricter_filter, "the user is told before the restore");

    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let jobs = |s: &EncryptedStore| -> Vec<(String, bool)> {
        s.set_embedding_lease_timeout(std::time::Duration::ZERO);
        s.take_pending_embeddings(50).unwrap().into_iter().map(|j| (j.id, j.fresh)).collect()
    };
    let check = |s: &EncryptedStore| {
        s.queue_vectorless_screens().unwrap();
        let jobs = jobs(s);
        assert_eq!(jobs.iter().filter(|j| !j.1).count(), 4, "visible in the backup, not checked again: {jobs:?}");
        for id in [&waiting, &aside] {
            assert!(jobs.iter().any(|j| &j.0 == id && j.1), "{id} must still be checked: {jobs:?}");
        }
    };
    let s = open(home, 2);
    assert_eq!(s.stats().unwrap().rows, 4, "waiting and unchecked screens stay hidden");
    s.requeue_set_aside(None, 10).unwrap();
    check(&s);
    for (model, revision) in [("one", "r1"), ("other", "r2")] {
        s.ensure_embedding_space(&br_contracts::EmbeddingInfo {
            model_id: model.into(),
            revision: revision.into(),
            dim: 8,
            text_revision: None,
            text_only: false,
        })
        .unwrap();
    }
    s.close();
    let s = open(home, 2);
    check(&s);
    s.close();
    drop(s);
    ask_undo(home).unwrap();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let s = open(home, 2);
    assert_eq!(s.stats().unwrap().rows, 2, "the earlier history comes back as it was");
}

#[test]
fn a_file_in_use_brings_the_earlier_history_back_and_only_a_stuck_way_back_asks() {
    let _why = br_testwhy::why!("gate B of 0.8.0, E3: with store.db in use no question came up after a restore; that is right, the history from before comes back by itself, and only a way back that is stuck too is an error that asks");
    let a = history(1, "alpha.exe", 5);
    let folder = Folder::new("inuse");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    let b = history(2, "own.exe", 2);
    let home = b.home.path();
    let hold = || fs::OpenOptions::new().read(true).share_mode(0).open(home.join("store.db")).unwrap();
    stage(home, &made, PASSWORD, 2).unwrap();
    b.store.close();
    let held = hold();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    drop(held);
    assert_eq!(restore::state(home).unwrap().phase, RestorePhase::Failed);
    let s = open(home, 2);
    assert_eq!(s.stats().unwrap().rows, 2);
    s.close();
    drop(s);

    stage(home, &made, PASSWORD, 2).unwrap();
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    let here = Settings::default();
    let second = restore::read_info(home, &made, "wrong password", &here, &|| false);
    assert!(matches!(second, Err(BackupError::Refused(t)) if t.starts_with("Go back")), "said before the password counts");
    ask_undo(home).unwrap();
    let held = hold();
    assert!(restore::apply_at_start(home, Some(&on_pc(2))).is_err());
    drop(held);
    restore::apply_at_start(home, Some(&on_pc(2))).unwrap();
    assert_eq!(open(home, 2).stats().unwrap().rows, 2);
}

#[test]
fn the_next_backup_removes_an_unfinished_one_first() {
    let _why = br_testwhy::why!("Optiplex F2 of 0.8.0: the unfinished file of an interrupted backup stayed also after the next good backup");
    let a = history(1, "alpha.exe", 2);
    let folder = Folder::new("leftover");
    let left = folder.0.join("BetterRecall 2026-01-02 030405.brarchive.partial");
    br_core::store::ExportJournal::add(Some(a.home.path()), &left);
    fs::write(&left, "unfinished").unwrap();
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().path;
    assert_eq!(folder.files(), [made.file_name().unwrap().to_string_lossy().into_owned()]);
}

#[test]
fn a_backup_with_a_higher_index_version_is_refused_and_a_lower_one_is_indexed_again() {
    let _why = br_testwhy::why!("D-53 e: a backup carries the index version; higher than the app is refused before anything changes, lower or equal is restored and a newer app indexes it again");
    let a = history(1, "alpha.exe", 3);
    let info = EmbeddingInfo { model_id: MODEL_ID_BETTERRECALL_1_0.to_string(), revision: "rev-1.2".to_string(), dim: 4, text_revision: None, text_only: false };
    a.store.ensure_own_space(&info, 1).unwrap();
    let day = |n| Utc::now() + Duration::days(n);
    for m in a.store.timeline(day(-60), day(1), 100).unwrap() {
        a.store.set_embedding(&m.id, &[1.0, 2.0, 3.0, 4.0], &info).unwrap();
    }
    let folder = Folder::new("index");
    let lower = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    a.store.set_meta(INDEX_VERSION_KEY, Some(&(INDEX_VERSION + 1).to_string())).unwrap();
    let later = Folder::new("index-higher");
    let higher = a.back_up(&later.0, &mut |_, _, _| {}).unwrap();

    let here = history(2, "beta.exe", 2);
    let home = here.home.path().to_path_buf();
    let present = SettingsStore::read_only(&home);
    assert!(matches!(restore::read_info(&home, &higher.path, PASSWORD, &present, &|| false), Err(BackupError::Newer)));
    assert!(matches!(stage(&home, &higher.path, PASSWORD, 2), Err(BackupError::Newer)));
    assert!(!home.join("restore").exists() && restore::state(&home).is_none());
    assert_eq!(2, here.store.stats().unwrap().rows);

    here.store.close();
    restore::read_info(&home, &lower.path, PASSWORD, &present, &|| false).unwrap();
    stage(&home, &lower.path, PASSWORD, 2).unwrap();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    assert_eq!(RestorePhase::Restored, restore::state(&home).unwrap().phase);
    let key = vault(&home, 2).derive("betterrecall-sqlite").unwrap().to_vec();
    let newer_app = EncryptedStore::open_as_index_version(&home, move || key.clone(), 2).unwrap();
    assert_eq!((1, 0), (newer_app.index_version().unwrap(), newer_app.count_stale_vectors().unwrap()));
    newer_app.ensure_own_space(&EmbeddingInfo { revision: "rev-2.0".to_string(), ..info }, 2).unwrap();
    assert_eq!((3, 3), (newer_app.count_stale_vectors().unwrap(), newer_app.stats().unwrap().rows));
    assert_eq!(Some(REINDEX_EMBED_ONLY.to_string()), newer_app.get_meta(META_REINDEX_ACTIVE).unwrap());
}

#[test]
fn a_history_of_a_newer_version_in_place_is_not_put_away_at_the_start() {
    let _why = br_testwhy::why!("D-53 e: the start after a restore took a history with a higher index version for a broken one and put the earlier one in its place; it stays, the app only does not use it");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("index-start");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let here = history(2, "beta.exe", 2);
    let home = here.home.path().to_path_buf();
    here.store.close();
    stage(&home, &made.path, PASSWORD, 2).unwrap();
    let new = home.join("restore").join("new");
    let staged = open(&new, 2);
    staged.set_meta(INDEX_VERSION_KEY, Some(&(INDEX_VERSION + 1).to_string())).unwrap();
    staged.close();
    drop(staged);
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    assert_eq!(RestorePhase::Restored, restore::state(&home).unwrap().phase);
    assert!(matches!(
        EncryptedStore::open_with_vault(&home, vault(&home, 2), None),
        Err(StoreError::NewerIndex { history: Some(_), .. })
    ));
}

#[test]
fn the_earlier_history_stays_while_the_one_in_place_does_not_open() {
    let _why = br_testwhy::why!("review of U2, 5: the earlier history was deleted after its days although the restored one was refused as newer, so nothing usable was left; the days only end it while a history is open");
    let made = history(1, "alpha.exe", 3);
    let folder = Folder::new("kept");
    let made = made.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let here = history(2, "beta.exe", 2);
    let home = here.home.path().to_path_buf();
    here.store.close();
    stage(&home, &made.path, PASSWORD, 2).unwrap();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    let file = home.join("restore").join("restore.json");
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(state["restoredMs"].is_i64(), "{state}");
    state["restoredMs"] = 1.into();
    fs::write(&file, state.to_string()).unwrap();
    make_newer(&home, 2);

    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    let service = |store: Option<Arc<EncryptedStore>>| {
        BackupService::new(&home, vault(&home, 2), Arc::new(SettingsStore::load(&home)), Arc::new(move || store.clone()))
    };
    service(None).delete_expired_restore();
    assert!(restore::state(&home).unwrap().earlier_kept);
    let old = home.join("restore").join("earlier");
    let earlier = open(&old, 2);
    assert_eq!(2, earlier.stats().unwrap().rows);
    earlier.close();

    let key = vault(&home, 2).derive("betterrecall-sqlite").unwrap().to_vec();
    let newer_app = Arc::new(EncryptedStore::open_as_index_version(&home, move || key.clone(), INDEX_VERSION + 1).unwrap());
    service(Some(newer_app.clone())).delete_expired_restore();
    assert!(!old.exists(), "with an open history the days count");
    newer_app.close();
}

#[test]
fn going_back_to_a_newer_history_names_the_update() {
    let _why = br_testwhy::why!("review of U2, 6: Go back to an earlier history with a higher index version said that it is damaged; it is whole and only needs an update");
    let made = history(1, "alpha.exe", 3);
    let folder = Folder::new("back-newer");
    let made = made.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let here = history(2, "beta.exe", 2);
    let home = here.home.path().to_path_buf();
    here.store.close();
    stage(&home, &made.path, PASSWORD, 2).unwrap();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    let old = home.join("restore").join("earlier");
    make_newer(&old, 2);
    assert!(matches!(ask_undo(&home), Err(BackupError::Newer)));
    assert_eq!(RestorePhase::Restored, restore::state(&home).unwrap().phase);
    assert!(old.exists());
}

fn restored_over(tag: &str, with: impl Fn(&Path)) -> (Folder, History, PathBuf) {
    let a = history(1, "alpha.exe", 5);
    let folder = Folder::new(tag);
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let b = history(2, "own.exe", 7);
    let home = b.home.path().to_path_buf();
    with(&home);
    stage(&home, &made.path, PASSWORD, 2).unwrap();
    b.store.close();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    (folder, b, home)
}

#[test]
fn a_refused_delete_does_not_block_the_ones_after_it_s25() {
    let _why = br_testwhy::why!("sweep 25 O2: a delete the history refuses, like an app without a name, stayed first in the list for the earlier history, so no later delete reached it and going back failed; it is dropped");
    let app = |name: &str| br_contracts::PurgeScope { kind: "app".into(), from: None, to: None, app: Some(name.into()), site: None, id: None };
    let (_f, _b, home) = restored_over("s25-refused", |_| {});
    let s = open(&home, 2);
    assert!(s.purge(&app(" ")).is_err());
    s.purge(&app("own.exe")).unwrap();
    restore::delete_in_earlier(&home, Some(&on_pc(2))).unwrap();
    assert_eq!(open(&home.join("restore").join("earlier"), 2).stats().unwrap().rows, 0);
    assert!(!home.join("restore").join("deletes.bin").exists());
    s.close();
}

#[test]
fn a_delete_after_a_restore_reaches_the_earlier_history_s24_c2() {
    let _why = br_testwhy::why!("sweep 24 C2: what was deleted after a restore stayed in the history kept aside, and going back showed it again; each delete goes there too");
    let app = |name: &str| br_contracts::PurgeScope { kind: "app".into(), from: None, to: None, app: Some(name.into()), site: None, id: None };
    let (_f, _b, home) = restored_over("c2-now", |_| {});
    let s = open(&home, 2);
    s.purge(&app("own.exe")).unwrap();
    let note = fs::read(home.join("restore").join("deletes.bin")).unwrap();
    assert!(!note.windows(7).any(|w| w == b"own.exe"), "names stay encrypted");
    restore::delete_in_earlier(&home, Some(&on_pc(2))).unwrap();
    assert_eq!(open(&home.join("restore").join("earlier"), 2).stats().unwrap().rows, 0);
    assert!(!home.join("restore").join("deletes.bin").exists());
    s.close();

    let (_f, _b, home) = restored_over("c2-undo", |_| {});
    let s = open(&home, 2);
    s.purge(&app("own.exe")).unwrap();
    s.close();
    ask_undo(&home).unwrap();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    assert!(!home.join("restore").exists());
    assert_eq!(open(&home, 2).stats().unwrap().rows, 0);
}

#[test]
fn a_late_delete_that_cannot_reach_the_earlier_history_keeps_the_restored_one_s25_a2() {
    let _why = br_testwhy::why!("sweep 25 A2: something deleted between 'Go back' and the restart was shown again when the earlier history could not be opened at the start, for example because of its passphrase; now the restored history stays and the delete is kept");
    let app = br_contracts::PurgeScope { kind: "app".into(), from: None, to: None, app: Some("own.exe".into()), site: None, id: None };
    let (_f, _b, home) = restored_over("s25-late", |_| {});
    ask_undo(&home).unwrap();
    let s = open(&home, 2);
    s.purge(&app).unwrap();
    s.close();
    restore::apply_at_start(&home, Some(&on_pc(3))).unwrap();
    assert_eq!(RestorePhase::Restored, restore::state(&home).unwrap().phase);
    assert!(home.join("restore").join("deletes.bin").exists());
    ask_undo(&home).unwrap();
    restore::apply_at_start(&home, Some(&on_pc(2))).unwrap();
    assert!(!home.join("restore").exists());
    assert_eq!(open(&home, 2).stats().unwrap().rows, 0);
}

#[test]
fn a_restore_keeps_what_belongs_to_this_pc_s24_c3_c4() {
    let _why = br_testwhy::why!("sweep 24 C3 and C4: a restore moved away the list of older replay folders, so Delete everything left clips there, and the AI key, the integration secrets and the token of the local API of this PC");
    let own = ["replay-folders.json", "keys/ai-key.bin", "keys/integration-hook.bin", "keys/localapi-token.bin"];
    let (_f, _b, home) = restored_over("c3", |home| own.iter().for_each(|n| fs::write(home.join(n), n.as_bytes()).unwrap()));
    for n in own {
        assert_eq!(fs::read(home.join(n)).ok().as_deref(), Some(n.as_bytes()), "{n}");
    }
}

#[test]
fn a_restore_leaves_the_free_space_that_the_settings_ask_for_s24_c1() {
    let _why = br_testwhy::why!("sweep 24 C1: a restore counted 1 GB of free space only, so afterwards the app deleted the oldest restored screens to reach storage.minFreeGb");
    let a = history(1, "alpha.exe", 2);
    let folder = Folder::new("c1");
    let made = a.back_up(&folder.0, &mut |_, _, _| {}).unwrap();
    let b = history(2, "own.exe", 1);
    let home = b.home.path();
    let mut present = SettingsStore::read_only(home);
    present.storage.min_free_gb = 1_000_000;
    let res = restore::build(
        &Request { home, path: &made.path, password: PASSWORD, present: &present, before: restore::fingerprint(home), rules_off: &rules_off, prepare: Some(&on_pc(2)) },
        &|| false,
        &mut |_, _| {},
    );
    assert!(matches!(res, Err(BackupError::NoSpace { .. })));
}

#[test]
fn a_backup_names_the_months_set_aside_s24_c6() {
    let _why = br_testwhy::why!("sweep 24 C6: a backup did not say that the images of a month whose damaged file was set aside are missing");
    let a = history(1, "alpha.exe", 3);
    let folder = Folder::new("c6");
    let dir = a.home.path().join("keyframes");
    let month = (Utc::now() - Duration::days(40)).format("%Y-%m").to_string();
    fs::write(dir.join(format!("{month}.unreadable-999999-{}.db", Utc::now().timestamp_millis())), b"x").unwrap();
    assert_eq!(a.back_up(&folder.0, &mut |_, _, _| {}).unwrap().months_left_out, 1);
}

#[test]
fn a_failed_manual_backup_does_not_hide_a_failed_automatic_one_s24_c5() {
    let _why = br_testwhy::why!("sweep 24 C5: after a manual backup failed, failed automatic backups gave no alert");
    let a = serving(1);
    let mut s = a.state();
    s.failed(1, "x".into(), false);
    assert!(!s.failed.as_ref().unwrap().automatic);
    s.failed(2, "x".into(), true);
    s.failed(3, "x".into(), false);
    assert!(s.failed.unwrap().automatic);
}

#[test]
fn a_deleted_replay_chat_or_search_does_not_come_back_with_the_earlier_history_s26() {
    let _why = br_testwhy::why!("sweep 26 C1: a saved replay, a chat or a search that was deleted after a restore was still in the history kept aside, so going back showed it again; each of these deletes goes there too");
    let chat = || br_contracts::ChatRecord { id: "c1".into(), title: "t".into(), created: Utc::now(), updated: Utc::now(), provider: "p".into(), model: "m".into(), transcript: "[]".into(), messages: Vec::new(), endpoint: String::new() };
    let clip = |home: &Path| home.join("replays").join("20270102-120000.mp4.enc");
    let (_f, _b, home) = restored_over("s26-c1", |home| {
        let s = open(home, 2);
        s.save_chat(&chat()).unwrap();
        s.add_history("secret trip", Utc::now(), 100).unwrap();
        s.add_history("other", Utc::now(), 100).unwrap();
        s.close();
        fs::create_dir_all(home.join("replays")).unwrap();
        fs::write(clip(home), b"clip").unwrap();
    });
    let earlier = home.join("restore").join("earlier");
    assert!(clip(&earlier).exists());
    let s = open(&home, 2);
    assert_eq!((s.delete_chats(None).unwrap(), s.delete_history(None).unwrap()), (0, 0));
    assert!(!home.join("restore").join("deletes.bin").exists(), "review: with chat or search history off, each saved setting clears both; with nothing there it is no delete of the earlier ones");
    s.delete_chats(Some("c1")).unwrap();
    s.delete_history(Some("secret trip")).unwrap();
    s.delete_replay_frames("20270102-120000").unwrap();
    s.delete_replay_frames("..\\..\\keys").unwrap();
    restore::delete_in_earlier(&home, Some(&on_pc(2))).unwrap();
    s.close();
    let e = open(&earlier, 2);
    assert!(e.chats(10).unwrap().is_empty());
    assert_eq!(e.history(10).unwrap().into_iter().map(|h| h.q).collect::<Vec<_>>(), ["other"]);
    assert!(!clip(&earlier).exists());
    assert!(!home.join("restore").join("deletes.bin").exists());
}
