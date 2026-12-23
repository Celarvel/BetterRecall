// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tests that an edit of settings.json alone never weakens the protection of the data key.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use br_contracts::{CoreHostOptions, DataPaths};
use br_core::crypto::TpmProvider;
use br_core::{
    CancelToken, CommandProcessor, CoreHost, GUARD_KEY_LABEL, GUARD_META_KEY, GuardCheckOutcome,
    KeyVault, SettingsGuard, SettingsStore, win32,
};
use common::TempHome;
use common::ports::{PortFixture, PortFixtureOpts};
use serde_json::{Value, json};

const KEY: &str = "security.keyProtection";
const PASS: &str = "correct horse battery";

#[derive(Default)]
struct FakeTpm {
    dead: AtomicBool,
}

impl FakeTpm {
    fn run(&self, data: &[u8]) -> Result<Vec<u8>, i32> {
        if self.dead.load(Ordering::SeqCst) {
            return Err(win32::NTE_BAD_KEYSET);
        }
        Ok(data.iter().map(|b| b ^ 0x5A).collect())
    }
}

impl TpmProvider for FakeTpm {
    fn provider_available(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }
    fn ensure_key(&self, _name: &str) -> Result<(), i32> {
        self.run(&[]).map(|_| ())
    }
    fn encrypt(&self, _name: &str, plain: &[u8]) -> Result<Vec<u8>, i32> {
        self.run(plain)
    }
    fn decrypt(&self, _name: &str, wrapped: &[u8]) -> Result<Vec<u8>, i32> {
        self.run(wrapped)
    }
    fn delete_key(&self, _name: &str) -> Result<(), i32> {
        Ok(())
    }
}

fn start(h: &TempHome, tpm: &Arc<FakeTpm>) -> Arc<CoreHost> {
    let host = CoreHost::create_with_hello_probe(
        CoreHostOptions {
            home: h.path().to_path_buf(),
            install_dir: h.path().to_path_buf(),
        },
        false,
    );
    host.keys().set_tpm_provider_for_test(tpm.clone());
    host.keys().set_keylost_retry_delay_for_test(Duration::ZERO);
    host.keys().set_argon_params_for_test(8192, 1, 1);
    host
}

fn open(host: &Arc<CoreHost>) {
    if host.keys().needs_passphrase() {
        assert!(host.keys().unlock_with_passphrase(PASS), "the passphrase must still open the key");
    }
    host.open_store(&CancelToken::none()).expect("open store");
}

fn reconcile(host: &CoreHost) -> GuardCheckOutcome {
    SettingsGuard::check_and_reconcile(
        host.home(),
        host.keys(),
        host.settings(),
        host.store().as_deref(),
    )
}

fn started(h: &TempHome, tpm: &Arc<FakeTpm>) -> (Arc<CoreHost>, GuardCheckOutcome) {
    let host = start(h, tpm);
    open(&host);
    let outcome = reconcile(&host);
    (host, outcome)
}

fn first_start(h: &TempHome, tpm: &Arc<FakeTpm>) -> Arc<CoreHost> {
    let (host, outcome) = started(h, tpm);
    assert_eq!(GuardCheckOutcome::FirstUseWritten, outcome);
    host
}

fn edit(h: &TempHome, mode: &str) {
    let path = DataPaths::settings_file(h.path());
    if mode == "deleted" {
        return fs::remove_file(path).unwrap();
    }
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    v["security"]["keyProtection"] = json!(mode);
    fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

fn on_disk(h: &TempHome) -> String {
    let raw = fs::read_to_string(DataPaths::settings_file(h.path())).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    v["security"]["keyProtection"].as_str().unwrap().to_string()
}

fn wrap(h: &TempHome) -> &'static str {
    match fs::read(DataPaths::key_file(h.path())).unwrap()[4] {
        1 | 4 => "tpm",
        2 => "passphrase",
        3 => "dpapi",
        other => panic!("unknown wrap {other}"),
    }
}

fn restored_key(outcome: &GuardCheckOutcome) -> bool {
    matches!(outcome, GuardCheckOutcome::Restored { keys, .. } if keys.contains(&KEY))
}

fn stop(host: Arc<CoreHost>) {
    host.shutdown();
    drop(host);
}

fn sign_baseline(host: &CoreHost, change: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    let path = DataPaths::settings_guard_file(host.home());
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    change(v["values"].as_object_mut().unwrap());
    let sorted: BTreeMap<String, Value> = serde_json::from_value(v["values"].clone()).unwrap();
    let payload = format!("{}:{}", v["seq"], serde_json::to_string(&sorted).unwrap());
    let sub = host.keys().derive(GUARD_KEY_LABEL).unwrap();
    let mac: String = win32::hmac_sha256(&sub, payload.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    v["mac"] = json!(mac);
    let body = serde_json::to_string_pretty(&v).unwrap();
    fs::write(&path, &body).unwrap();
    host.store().unwrap().set_meta(GUARD_META_KEY, Some(&body)).unwrap();
}

fn wait_wrap(h: &TempHome, want: &str) {
    let t = Instant::now();
    while wrap(h) != want {
        assert!(t.elapsed() < Duration::from_secs(10), "key is still wrapped with {}", wrap(h));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_settings_edit_never_removes_the_passphrase() {
    let _why = br_testwhy::why!("keyprot-070: settings.json edited from passphrase to dpapi re-wrapped the data key at the next passphrase unlock, with no restore and no notice; the vault refuses a weaker wrap at load and the guard puts the setting back");
    for lite in [false, true] {
        for mode in ["dpapi", "tpm", "auto", "deleted"] {
            let h = TempHome::new(Some("passphrase"));
            if lite {
                fs::write(
                    DataPaths::settings_file(h.path()),
                    r#"{"security":{"keyProtection":"passphrase"},"inference":{"edition":"lite"}}"#,
                )
                .unwrap();
            }
            let tpm = Arc::new(FakeTpm::default());
            stop(first_start(&h, &tpm));
            edit(&h, mode);

            let host = start(&h, &tpm);
            assert!(host.keys().needs_passphrase());
            assert!(host.keys().unlock_with_passphrase(PASS));
            assert_eq!("passphrase", wrap(&h), "{mode}: re-wrapped at unlock");
            open(&host);
            let outcome = reconcile(&host);
            assert!(restored_key(&outcome), "{mode}: {outcome:?}");
            assert_eq!("passphrase", on_disk(&h), "{mode}");
            stop(host);
            assert_eq!("passphrase", wrap(&h), "{mode}");

            let host = start(&h, &tpm);
            assert!(!host.keys().try_load_silent().unwrap(), "{mode}: key loads without passphrase");
            open(&host);
            assert_eq!(GuardCheckOutcome::Unchanged, reconcile(&host), "{mode}");
            stop(host);
        }
    }
}

#[test]
fn a_settings_edit_never_moves_the_key_from_tpm_to_dpapi() {
    let _why = br_testwhy::why!("keyprot-070: settings.json edited from tpm or auto to dpapi re-wrapped the data key silently at load; the vault refuses a weaker wrap at load and the guard puts the setting back");
    for before in ["tpm", "auto"] {
        let h = TempHome::new(Some(before));
        let tpm = Arc::new(FakeTpm::default());
        stop(first_start(&h, &tpm));
        assert_eq!("tpm", wrap(&h));
        edit(&h, "dpapi");
        let (host, outcome) = started(&h, &tpm);
        assert!(restored_key(&outcome), "{before}: {outcome:?}");
        assert_eq!("tpm", wrap(&h), "{before}");
        assert_eq!(before, on_disk(&h));
        stop(host);
        assert_eq!("tpm", wrap(&h), "{before}");
    }
}

#[test]
fn a_baseline_without_the_key_takes_the_wrap_as_the_truth() {
    let _why = br_testwhy::why!("keyprot-070: baselines signed by 0.7.0 and older do not hold security.keyProtection; the wrap of the key file decides then, an edit is put back and an unchanged setting gives no notice");
    for (first, edited, restored, want_wrap, want_setting) in [
        ("passphrase", Some("dpapi"), true, "passphrase", "passphrase"),
        ("passphrase", Some("tpm"), true, "passphrase", "passphrase"),
        ("passphrase", Some("auto"), false, "passphrase", "passphrase"),
        ("passphrase", Some("deleted"), false, "passphrase", "passphrase"),
        ("tpm", Some("dpapi"), true, "tpm", "auto"),
        ("passphrase", None, false, "passphrase", "passphrase"),
        ("dpapi", None, false, "dpapi", "dpapi"),
        ("tpm", None, false, "tpm", "tpm"),
        ("auto", None, false, "tpm", "auto"),
    ] {
        let h = TempHome::new(Some(first));
        let tpm = Arc::new(FakeTpm::default());
        let host = first_start(&h, &tpm);
        sign_baseline(&host, |v| {
            v.remove(KEY);
        });
        stop(host);
        if let Some(mode) = edited {
            edit(&h, mode);
        }
        let (host, outcome) = started(&h, &tpm);
        assert_eq!(restored, restored_key(&outcome), "{first} {edited:?}: {outcome:?}");
        assert_eq!(want_setting, on_disk(&h), "{first} {edited:?}");
        assert_eq!(want_wrap, wrap(&h), "{first} {edited:?}");
        assert_eq!(GuardCheckOutcome::Unchanged, reconcile(&host), "{first} {edited:?}");
        stop(host);
    }
}

#[test]
fn automatic_chosen_on_an_older_version_gives_no_notice_and_keeps_the_passphrase() {
    let _why = br_testwhy::why!("keyprot-070 K2: auto picked in the app on 0.7.0 or older left a passphrase wrap, and the first start of the new build called that an edit from outside; auto is taken over without a notice, never re-wraps at a start, and a later edit is still put back");
    for no_baseline in [false, true] {
        for later in ["dpapi", "tpm"] {
            let h = TempHome::new(Some("passphrase"));
            let tpm = Arc::new(FakeTpm::default());
            let host = first_start(&h, &tpm);
            if no_baseline {
                host.store().unwrap().set_meta(GUARD_META_KEY, None).unwrap();
                fs::remove_file(DataPaths::settings_guard_file(h.path())).unwrap();
            } else {
                sign_baseline(&host, |v| {
                    v.remove(KEY);
                });
            }
            stop(host);
            edit(&h, "auto");
            let (host, outcome) = started(&h, &tpm);
            let want = if no_baseline {
                GuardCheckOutcome::FirstUseWritten
            } else {
                GuardCheckOutcome::UpdatedStronger
            };
            assert_eq!(want, outcome);
            stop(host);
            for _ in 0..2 {
                let (host, outcome) = started(&h, &tpm);
                assert_eq!(GuardCheckOutcome::Unchanged, outcome);
                stop(host);
                assert_eq!("passphrase", wrap(&h));
                assert_eq!("passphrase", on_disk(&h), "K-R1: the settings name the protection in use");
            }
            edit(&h, later);
            let (host, outcome) = started(&h, &tpm);
            assert!(restored_key(&outcome), "{later}: {outcome:?}");
            stop(host);
            assert_eq!("passphrase", wrap(&h), "{later}");
        }
    }
}

#[test]
fn automatic_chosen_in_the_app_replaces_the_passphrase() {
    let _why = br_testwhy::why!("keyprot-070 K1: Automatic chosen in the app left the passphrase wrap, so after a forgotten passphrase the recovery code was asked at every start; an approved auto re-wraps to the TPM, or to dpapi without one");
    for dead in [false, true] {
        for by_code in [false, true] {
            let f = PortFixture::with_opts(PortFixtureOpts {
                key_protection: "passphrase",
                load_silent: false,
                ..Default::default()
            });
            let tpm = Arc::new(FakeTpm::default());
            tpm.dead.store(dead, Ordering::SeqCst);
            f.vault.set_tpm_provider_for_test(tpm.clone());
            f.vault.set_argon_params_for_test(8192, 1, 1);
            let mut ui = PortFixture::ui();
            f.agent.unlocked.store(true, Ordering::Release);
            assert!(f.vault.unlock_with_passphrase(PASS));
            let before = f.vault.derive("x").unwrap().to_vec();
            let line = if by_code {
                let code = f.vault.create_recovery_code().unwrap();
                format!("recovery unlock {}", json!({ "code": code }))
            } else {
                format!("passphrase verify {}", json!({ "passphrase": PASS, "keyProtection": "auto" }))
            };
            let (ok, _, err) = f.call(&mut ui, &line);
            assert!(ok, "{err:?}");
            assert_eq!("passphrase", wrap(&f.home));
            let (ok, _, err) = f.call(&mut ui, "confirm-presence");
            assert!(ok, "{err:?}");
            let (ok, _, err) =
                f.call(&mut ui, r#"settings set {"security":{"keyProtection":"auto"}}"#);
            assert!(ok, "{err:?}");
            wait_wrap(&f.home, if dead { "dpapi" } else { "tpm" });
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while f.vault.protection() == "passphrase" && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(dead, f.vault.dpapi_fallback_notice(), "K-R3: without a TPM the change ended in Windows protection with no word about it");

            for _ in 0..3 {
                let settings = SettingsStore::load(f.home.path());
                let v = KeyVault::new(f.home.path(), move || settings.current(), None, false);
                v.set_tpm_provider_for_test(tpm.clone());
                assert!(!v.needs_passphrase());
                assert!(v.try_load_silent().unwrap());
                assert_eq!(before, v.derive("x").unwrap().to_vec());
            }
        }
    }
}

#[test]
fn a_damaged_key_file_and_an_edit_do_not_choose_dpapi_at_recovery() {
    let _why = br_testwhy::why!("keyprot-070 K3: with datakey.bin gone or damaged the recovery code wrapped the key with an edited dpapi; the TPM is tried first, and a signed dpapi is applied by the guard check");
    for damaged in [false, true] {
        for (first, want) in [("passphrase", "tpm"), ("dpapi", "dpapi")] {
            let h = TempHome::new(Some(first));
            let tpm = Arc::new(FakeTpm::default());
            let host = first_start(&h, &tpm);
            let code = host.keys().create_recovery_code().unwrap();
            stop(host);
            let file = DataPaths::key_file(h.path());
            if damaged {
                fs::write(&file, [1u8, 2, 3]).unwrap();
            } else {
                fs::remove_file(&file).unwrap();
            }
            edit(&h, "dpapi");
            let host = start(&h, &tpm);
            assert!(host.keys().unlock_with_recovery_code(&code).unwrap());
            assert_eq!("tpm", wrap(&h), "{first}");
            open(&host);
            let outcome = reconcile(&host);
            assert_eq!(first == "passphrase", restored_key(&outcome), "{first}: {outcome:?}");
            assert_eq!(first, on_disk(&h));
            assert_eq!(want, wrap(&h), "{first}");
            stop(host);
        }
    }
}

#[test]
fn a_guard_file_without_a_valid_database_copy_approves_nothing() {
    let _why = br_testwhy::why!("keyprot-070 K4: an old guard file that says dpapi counted as approval when the database copy was broken; only a valid database copy lets the guard check finish a re-wrap");
    let h = TempHome::new(Some("passphrase"));
    let tpm = Arc::new(FakeTpm::default());
    let host = first_start(&h, &tpm);
    sign_baseline(&host, |v| {
        v.insert(KEY.to_string(), json!("dpapi"));
    });
    host.store().unwrap().set_meta(GUARD_META_KEY, Some("junk")).unwrap();
    stop(host);
    edit(&h, "dpapi");
    let (host, outcome) = started(&h, &tpm);
    assert!(restored_key(&outcome), "{outcome:?}");
    stop(host);
    let (host, outcome) = started(&h, &tpm);
    assert_eq!(GuardCheckOutcome::Unchanged, outcome);
    stop(host);
    assert_eq!("passphrase", wrap(&h));
    assert_eq!("passphrase", on_disk(&h));
}

#[test]
fn without_a_valid_baseline_the_setting_still_follows_the_wrap() {
    let _why = br_testwhy::why!("keyprot-070: with no baseline or only broken ones a weaker keyProtection from an edit would be signed later and then count as approved; it is put back to the wrap first");
    for broken in [false, true] {
        let h = TempHome::new(Some("passphrase"));
        let tpm = Arc::new(FakeTpm::default());
        let host = first_start(&h, &tpm);
        let junk = broken.then_some("junk");
        host.store().unwrap().set_meta(GUARD_META_KEY, junk).unwrap();
        stop(host);
        let guard = DataPaths::settings_guard_file(h.path());
        match junk {
            Some(j) => fs::write(&guard, j).unwrap(),
            None => fs::remove_file(&guard).unwrap(),
        }
        edit(&h, "dpapi");
        let (host, outcome) = started(&h, &tpm);
        assert!(
            matches!(&outcome, GuardCheckOutcome::Restored { keys, guard_tampered, .. }
                if keys == &[KEY] && *guard_tampered == broken),
            "{outcome:?}"
        );
        assert_eq!("passphrase", on_disk(&h));
        assert_eq!("passphrase", wrap(&h));
        let next = if broken { GuardCheckOutcome::BadMac } else { GuardCheckOutcome::Unchanged };
        assert_eq!(next, reconcile(&host));
        stop(host);
    }
}

#[test]
fn an_older_guard_file_does_not_approve_a_weaker_wrap() {
    let _why = br_testwhy::why!("keyprot-070: an old settings-guard.json that still holds dpapi must not approve a re-wrap after the user moved to a passphrase; the newer database copy decides");
    let h = TempHome::new(Some("dpapi"));
    let tpm = Arc::new(FakeTpm::default());
    let host = first_start(&h, &tpm);
    let guard = DataPaths::settings_guard_file(h.path());
    let old = fs::read(&guard).unwrap();
    assert_eq!(
        None,
        host.settings().try_update(&json!({"security": {"keyProtection": "passphrase"}}))
    );
    assert!(host.keys().unlock_with_passphrase(PASS));
    stop(host);
    fs::write(&guard, old).unwrap();
    edit(&h, "dpapi");
    let (host, outcome) = started(&h, &tpm);
    assert!(restored_key(&outcome), "{outcome:?}");
    assert_eq!("passphrase", wrap(&h));
    assert_eq!("passphrase", on_disk(&h));
    stop(host);
}

#[test]
fn an_edit_that_strengthens_the_key_still_works() {
    let _why = br_testwhy::why!("keyprot-070: refusing weaker wraps must not stop an edit from dpapi to tpm or passphrase");
    let h = TempHome::new(Some("dpapi"));
    let tpm = Arc::new(FakeTpm::default());
    stop(first_start(&h, &tpm));
    edit(&h, "tpm");
    let (host, outcome) = started(&h, &tpm);
    assert_eq!(GuardCheckOutcome::UpdatedStronger, outcome);
    assert_eq!("tpm", wrap(&h));
    stop(host);
    edit(&h, "passphrase");
    let (host, outcome) = started(&h, &tpm);
    assert_eq!(GuardCheckOutcome::UpdatedStronger, outcome);
    assert_eq!("tpm", wrap(&h));
    assert!(host.keys().unlock_with_passphrase(PASS));
    assert_eq!("passphrase", wrap(&h));
    stop(host);
}

#[test]
fn an_approved_change_is_finished_after_a_crash() {
    let _why = br_testwhy::why!("keyprot-070: a crash after the app saved and signed a weaker keyProtection but before the re-wrap must not leave the change half done; the guard check finishes it when the signed baseline agrees");
    for (first, next) in [("passphrase", "dpapi"), ("passphrase", "tpm"), ("tpm", "dpapi")] {
        let h = TempHome::new(Some(first));
        let tpm = Arc::new(FakeTpm::default());
        let host = first_start(&h, &tpm);
        sign_baseline(&host, |v| {
            v.insert(KEY.to_string(), json!(next));
        });
        stop(host);
        edit(&h, next);
        let host = start(&h, &tpm);
        open(&host);
        assert_eq!(first, wrap(&h), "{first} {next}: re-wrapped before the check");
        assert_eq!(GuardCheckOutcome::Unchanged, reconcile(&host), "{first} {next}");
        assert_eq!(next, wrap(&h), "{first} {next}");
        stop(host);
        let host = start(&h, &tpm);
        assert!(host.keys().try_load_silent().unwrap());
        stop(host);
    }
}

#[test]
fn an_approved_auto_over_a_passphrase_does_not_open_the_way_to_tpm() {
    let _why = br_testwhy::why!("keyprot-070: auto and tpm rank the same, so an edit from an approved auto to tpm would have re-wrapped a passphrase key; the wrap is compared too");
    let h = TempHome::new(Some("passphrase"));
    let tpm = Arc::new(FakeTpm::default());
    let host = first_start(&h, &tpm);
    assert_eq!(None, host.settings().try_update(&json!({"security": {"keyProtection": "auto"}})));
    stop(host);
    let (host, outcome) = started(&h, &tpm);
    assert_eq!(GuardCheckOutcome::Unchanged, outcome);
    assert_eq!("passphrase", wrap(&h));
    assert_eq!("passphrase", on_disk(&h), "K-R1: a change to Automatic that was cut off showed Automatic for good");
    stop(host);
    edit(&h, "tpm");
    let (host, outcome) = started(&h, &tpm);
    assert!(restored_key(&outcome), "{outcome:?}");
    assert_eq!("passphrase", wrap(&h));
    assert_eq!("passphrase", on_disk(&h));
    stop(host);
}

#[test]
fn the_recovery_code_keeps_the_wrap_and_still_falls_back_without_a_tpm() {
    let _why = br_testwhy::why!("keyprot-070: unlocking with the recovery code re-wrapped the key to whatever settings.json said; it keeps a passphrase or TPM wrap, and still falls back to dpapi when the TPM key is gone");
    for (first, edited, dead, want) in [
        ("passphrase", "dpapi", false, "passphrase"),
        ("passphrase", "auto", false, "passphrase"),
        ("tpm", "dpapi", false, "tpm"),
        ("auto", "auto", true, "dpapi"),
        ("auto", "dpapi", true, "dpapi"),
    ] {
        let h = TempHome::new(Some(first));
        let tpm = Arc::new(FakeTpm::default());
        let host = first_start(&h, &tpm);
        let code = host.keys().create_recovery_code().unwrap();
        stop(host);
        if edited != first {
            edit(&h, edited);
        }
        tpm.dead.store(dead, Ordering::SeqCst);
        let host = start(&h, &tpm);
        if dead {
            assert!(host.keys().try_load_silent().is_err(), "the TPM key is gone");
        }
        assert!(host.keys().unlock_with_recovery_code(&code).unwrap());
        assert_eq!(want, wrap(&h), "{first} {edited} dead={dead}");
        open(&host);
        let outcome = reconcile(&host);
        assert_eq!(edited != first, restored_key(&outcome), "{first} {edited}: {outcome:?}");
        assert_eq!(first, on_disk(&h), "{first} {edited} dead={dead}");
        assert_eq!(want, wrap(&h), "{first} {edited} dead={dead}");
        stop(host);
    }
}

#[test]
fn the_app_still_changes_the_protection_in_both_directions() {
    let _why = br_testwhy::why!("keyprot-070: only a change made in the app may weaken the wrap; D-9: the passphrase typed for it is the one confirmation, no second prompt");
    let f = PortFixture::with_opts(PortFixtureOpts {
        key_protection: "passphrase",
        load_silent: false,
        ..Default::default()
    });
    f.vault.set_argon_params_for_test(8192, 1, 1);
    let mut ui = PortFixture::ui();
    f.agent.unlocked.store(true, Ordering::Release);
    assert!(f.vault.unlock_with_passphrase(PASS));
    let to_dpapi = r#"settings set {"security":{"keyProtection":"dpapi"}}"#;

    let (ok, _, err) = f.call(&mut ui, to_dpapi);
    assert!(!ok);
    assert_eq!(CommandProcessor::ERR_PASSPHRASE_NEEDED, err.unwrap());
    let verify = format!("passphrase verify {}", json!({ "passphrase": PASS, "keyProtection": "dpapi" }));
    let (ok, _, err) = f.call(&mut ui, &verify);
    assert!(ok, "{err:?}");
    let (ok, _, err) = f.call(&mut ui, to_dpapi);
    assert!(ok, "{err:?}");
    wait_wrap(&f.home, "dpapi");

    let (ok, _, err) =
        f.call(&mut ui, r#"settings set {"security":{"keyProtection":"passphrase"}}"#);
    assert!(ok, "{err:?}");
    f.agent.unlocked.store(false, Ordering::Release);
    f.agent.unlock_result.store(true, Ordering::Release);
    let (ok, _, err) = f.call(&mut ui, &format!("unlock {PASS}"));
    assert!(ok, "{err:?}");
    assert_eq!(KeyVault::MODE_PASSPHRASE, wrap(&f.home));
}

#[test]
fn the_typed_passphrase_confirms_one_change_only_d9() {
    let _why = br_testwhy::why!("D-9: leaving the passphrase asked twice; one prompt is left, the passphrase, and it is good for one change to the value it was typed for, within 60 seconds and until a lock; Hello or an earlier passphrase unlock alone does not do it");
    let open = || {
        let f = PortFixture::with_opts(PortFixtureOpts {
            key_protection: "passphrase",
            load_silent: false,
            ..Default::default()
        });
        f.vault.set_argon_params_for_test(8192, 1, 1);
        f.agent.unlocked.store(true, Ordering::Release);
        f.agent.unlock_result.store(true, Ordering::Release);
        assert!(f.vault.unlock_with_passphrase(PASS));
        f
    };
    let set = |f: &PortFixture, patch: Value| f.call(&mut PortFixture::ui(), &format!("settings set {patch}"));
    let to = |mode: &str| json!({ "security": { "keyProtection": mode } });
    let verify = |f: &PortFixture, body: Value| {
        let (ok, _, err) = f.call(&mut PortFixture::ui(), &format!("passphrase verify {body}"));
        assert!(ok, "{err:?}");
    };
    let refused = |f: &PortFixture, mode: &str, what: &str| {
        let (ok, _, err) = set(f, to(mode));
        assert!(!ok, "{what}");
        assert_eq!(CommandProcessor::ERR_PASSPHRASE_NEEDED, err.unwrap(), "{what}");
        assert_eq!("passphrase", wrap(&f.home), "{what}");
    };

    let f = open();
    let (ok, _, err) = f.call(&mut PortFixture::ui(), &format!("unlock {PASS}"));
    assert!(ok, "{err:?}");
    let (ok, _, err) = f.call(&mut PortFixture::ui(), "confirm-presence");
    assert!(ok, "{err:?}");
    refused(&f, "auto", "passphrase unlock and Hello");
    verify(&f, json!({ "passphrase": PASS }));
    refused(&f, "auto", "typed without a change");
    verify(&f, json!({ "passphrase": PASS, "keyProtection": "auto" }));
    refused(&f, "dpapi", "typed for another value");
    f.advance(chrono::Duration::seconds(61));
    refused(&f, "auto", "61 seconds later");
    verify(&f, json!({ "passphrase": PASS, "keyProtection": "auto" }));
    let (ok, _, _) = f.call(&mut PortFixture::ui(), "lock");
    assert!(ok);
    f.agent.unlocked.store(true, Ordering::Release);
    refused(&f, "auto", "after a lock");

    let f = open();
    verify(&f, json!({ "passphrase": PASS, "keyProtection": "dpapi" }));
    let both = json!({ "security": { "keyProtection": "dpapi", "requireUnlock": false } });
    let (ok, _, err) = set(&f, both.clone());
    assert!(!ok);
    let msg = err.unwrap();
    assert!(msg.contains("security.requireUnlock") && !msg.contains(KEY), "other settings still ask: {msg}");
    let (ok, _, err) = set(&f, to("dpapi"));
    assert!(ok, "one prompt is enough: {err:?}");
    wait_wrap(&f.home, "dpapi");
}
