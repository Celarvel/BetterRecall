// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Integration tests for `br-installer` (stage I1).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use br_contracts::{DataPaths, InstallLayout, PipeNames};
use br_fetch::{Catalog, CatalogFile, Component};
use br_installer::install::DataLeft;
use br_installer::{
    APP_SUBKEY, Action, CLEANUP_VALUE_NAME, Ctx, DISPLAY_NAME, InstallError, InstallOpts, LICENSE_ENTRY, ModelMode,
    ModelsResult, ModifyOpts, OLD_PREFIX, Outcome, PUBLISHER, ProcInfo, Progress, RUNONCE_SUBKEY, RUN_SUBKEY,
    SETUP_EXE, SETUP_JSON, STAGING_PREFIX, SetupManifest, Step, TRAILER_LEN, UNINSTALL_SUBKEY,
    URL_INFO_ABOUT, HELP_LINK, UninstallOpts, append_payload, available_disk_space,
    compare_versions, create_shortcut, delete_key_tree, exit_code, extract_to_staging,
    extract_to_staging_with_space, install, install_with_progress, install_with_space,
    is_uninstall_temp_file_name, modify_with_progress, parse_args, pick_processes_to_end, read_install_marker,
    read_model_mode, read_reg_dword, read_reg_sz, read_shortcut_target,
    read_trailer, register, remove_shortcut, resolve_models_dir, schedule_old_folder_cleanup, shortcut_path, stub_len,
    swap_into_place, sweep_stale_uninstall_temp, uninstall, uninstall_with_progress, unregister, validate_delete_data_home, verify, write_reg_sz,
};
use br_integrity::{KeyStatus, TrustRoot};
use br_trust::testkit::{KeyPair, TestChain, set_status};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyW};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateMutexW};
use windows::core::PCWSTR;
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TestEnv {
    root: PathBuf,
    reg_prefix: String,
    ctx: Ctx,
}

impl TestEnv {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, AtomicOrdering::Relaxed);
        let pid = std::process::id();
        let unique = format!("i1-{label}-{pid}-{id}");
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let root = base.join(&unique);
        fs::create_dir_all(&root).expect("create test root");
        let reg_prefix = format!(r"Software\BetterRecallTests\{unique}");
        let ctx = Ctx::for_test(&root, &reg_prefix);
        Self {
            root,
            reg_prefix,
            ctx,
        }
    }

    fn build_installer(
        &self,
        name: &str,
        stub_bytes: &[u8],
        version: &str,
        files: &[(&str, &[u8])],
    ) -> PathBuf {
        let stub_path = self.root.join(format!("{name}.stub.exe"));
        let zip_path = self.root.join(format!("{name}.payload.zip"));
        let out_path = self.root.join(format!("{name}.exe"));

        fs::write(&stub_path, stub_bytes).expect("write stub");
        build_zip(&zip_path, version, files);
        append_payload(&stub_path, &zip_path, &out_path).expect("append_payload");
        out_path
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = delete_key_tree(&self.reg_prefix);
        let parent: Vec<u16> = "Software\\BetterRecallTests\0".encode_utf16().collect();
        // SAFETY: parent is a NUL-terminated UTF-16 subkey path alive across the call.
        unsafe {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(parent.as_ptr()));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn build_zip(path: &Path, version: &str, files: &[(&str, &[u8])]) {
    let file = File::create(path).expect("create zip");
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let total_bytes: u64 = files.iter().map(|(_, data)| data.len() as u64).sum();
    let manifest = SetupManifest {
        version: version.to_string(),
        files: files.len() as u64,
        bytes: total_bytes,
    };
    writer.start_file(SETUP_JSON, opts).expect("start setup.json");
    writer
        .write_all(serde_json::to_string(&manifest).unwrap().as_bytes())
        .expect("write setup.json");

    for (rel, data) in files {
        writer.start_file(*rel, opts).expect("start entry");
        writer.write_all(data).expect("write entry");
    }
    writer.finish().expect("finish zip");
}

fn build_raw_zip(path: &Path, version: &str, raw_entries: &[(&str, &[u8])]) {
    let file = File::create(path).expect("create raw zip");
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let total_bytes: u64 = raw_entries.iter().map(|(_, data)| data.len() as u64).sum();
    let manifest = SetupManifest {
        version: version.to_string(),
        files: raw_entries.len() as u64,
        bytes: total_bytes,
    };
    writer.start_file(SETUP_JSON, opts).expect("start setup.json");
    writer
        .write_all(serde_json::to_string(&manifest).unwrap().as_bytes())
        .expect("write setup.json");

    for (name, data) in raw_entries {
        writer.start_file(*name, opts).expect("start raw entry");
        writer.write_all(data).expect("write raw entry");
    }
    writer.finish().expect("finish raw zip");
}

fn has_prefix_dir(parent: &Path, prefix: &str) -> bool {
    fs::read_dir(parent).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(prefix))
    })
}

#[test]
fn trailer_round_trip_and_corruption_checks() {
    let _why = br_testwhy::why!("documented: 64-byte BRSETUP1 trailer and SHA-256 verify reject flipped bytes, truncation, bad magic, and non-zero padding (PRIVACY payload.rs:261, agents.md 3.9)");
    let env = TestEnv::new("trailer");
    let stub = b"MZ-FAKE-PE-STUB-BYTES-1234567890";
    let exe = env.build_installer(
        "setup",
        stub,
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent-binary")],
    );

    let trailer = read_trailer(&exe).expect("read_trailer");
    assert_eq!(stub_len(&trailer), stub.len() as u64);
    verify(&exe, &trailer).expect("verify ok");

    let flipped = env.root.join("flipped.exe");
    let mut bytes = fs::read(&exe).expect("read exe");
    bytes[trailer.offset as usize] ^= 0x01;
    fs::write(&flipped, &bytes).expect("write flipped");
    let err = verify(&flipped, &trailer).expect_err("flipped byte must fail verify");
    assert!(matches!(err, InstallError::Payload(_)));

    let truncated = env.root.join("truncated.exe");
    fs::write(&truncated, &bytes[..32]).expect("write truncated");
    let err = read_trailer(&truncated).expect_err("truncated file must fail");
    assert!(matches!(err, InstallError::Payload(_)));

    let bad_magic = env.root.join("bad-magic.exe");
    let mut magic_bytes = fs::read(&exe).expect("read exe");
    let magic_pos = magic_bytes.len() - TRAILER_LEN as usize;
    magic_bytes[magic_pos] = b'X';
    fs::write(&bad_magic, &magic_bytes).expect("write bad magic");
    let err = read_trailer(&bad_magic).expect_err("wrong magic must fail");
    assert!(matches!(err, InstallError::Payload(_)));

    let bad_pad = env.root.join("bad-pad.exe");
    let mut pad_bytes = fs::read(&exe).expect("read exe");
    *pad_bytes.last_mut().unwrap() = 1;
    fs::write(&bad_pad, &pad_bytes).expect("write bad pad");
    let err = read_trailer(&bad_pad).expect_err("non-zero padding must fail");
    assert!(matches!(err, InstallError::Payload(_)));
}

#[test]
fn unsafe_zip_entries_fail_and_clean_staging() {
    let _why = br_testwhy::why!("documented: staging extraction rejects path traversal and absolute ZIP paths and removes the staging dir on failure (agents.md 3.9)");
    let env = TestEnv::new("traversal");
    let stub_path = env.root.join("stub.exe");
    fs::write(&stub_path, b"MZ-STUB").expect("write stub");

    for (idx, bad_name) in [r"..\evil.txt", r"C:\evil.txt", "/etc/evil.txt"]
        .iter()
        .enumerate()
    {
        let zip_path = env.root.join(format!("bad-{idx}.zip"));
        let exe_path = env.root.join(format!("bad-{idx}.exe"));
        build_raw_zip(&zip_path, "0.3.0-dev", &[(bad_name, b"nope")]);
        let trailer = append_payload(&stub_path, &zip_path, &exe_path).expect("append");

        let err = extract_to_staging(&env.ctx, &exe_path, &trailer)
            .expect_err("unsafe path must fail extraction");
        assert!(matches!(err, InstallError::Payload(_)));
        assert!(
            !has_prefix_dir(&env.root, STAGING_PREFIX),
            "staging folder leaked after failed extract for {bad_name}"
        );
    }
}

#[test]
fn m1_zstd_payload_extracts() {
    let _why = br_testwhy::why!("M1: br-sign packs the payload with zstd (25 % smaller download); a Setup built without the zip zstd feature could not read its own payload");
    let env = TestEnv::new("m1-zstd");
    let stub = env.root.join("stub.exe");
    let zip = env.root.join("p.zip");
    let exe = env.root.join("setup.exe");
    fs::write(&stub, b"MZ-STUB").expect("write stub");
    let agent: Vec<u8> = (0..300_000u32).flat_map(|i| (i / 7).to_le_bytes()).collect();
    let mut writer = ZipWriter::new(File::create(&zip).expect("create zip"));
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Zstd)
        .compression_level(Some(19));
    let manifest = SetupManifest { version: "0.8.0-beta".to_string(), files: 1, bytes: agent.len() as u64 };
    writer.start_file(SETUP_JSON, opts).expect("start setup.json");
    writer.write_all(serde_json::to_string(&manifest).unwrap().as_bytes()).expect("write setup.json");
    writer.start_file(InstallLayout::AGENT_EXE, opts).expect("start agent");
    writer.write_all(&agent).expect("write agent");
    writer.finish().expect("finish zip");
    let trailer = append_payload(&stub, &zip, &exe).expect("append");

    let staged = extract_to_staging(&env.ctx, &exe, &trailer).expect("extract zstd payload");
    assert_eq!(fs::read(staged.dir.join(InstallLayout::AGENT_EXE)).expect("read agent"), agent);
}

#[test]
fn fresh_install_places_files_marker_and_stub() {
    let _why = br_testwhy::why!("documented: install writes payload files, .install marker (version, SHA-256, count), and exact stub exe (agents.md 3.9)");
    let env = TestEnv::new("fresh");
    let stub = b"MZ-STUB-EXACT-BYTES-0123456789ABCDEF";
    let exe = env.build_installer(
        "setup",
        stub,
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, b"agent-payload"),
            (InstallLayout::WORKER_EXE, b"worker-payload"),
        ],
    );
    let trailer = read_trailer(&exe).expect("trailer");

    let outcome = install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    assert_eq!(
        outcome,
        Outcome::Installed {
            version: "0.3.0-dev".to_string(),
            models: ModelsResult::Skipped,
        }
    );

    assert_eq!(
        fs::read(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).expect("agent"),
        b"agent-payload"
    );
    assert_eq!(
        fs::read(env.ctx.install_dir.join(InstallLayout::WORKER_EXE)).expect("worker"),
        b"worker-payload"
    );

    let marker = read_install_marker(&env.ctx.install_dir).expect(".install marker");
    assert_eq!(marker.version, "0.3.0-dev");
    assert_eq!(marker.sha256_hex, trailer.sha256_hex());
    assert_eq!(marker.file_count, 2);

    let installed_setup = fs::read(env.ctx.install_dir.join(SETUP_EXE)).expect("setup exe");
    assert_eq!(installed_setup, stub);
}

#[test]
fn upgrade_replaces_old_install_and_cleans_up() {
    let _why = br_testwhy::why!("documented: upgrade swaps staged install into place, drops obsolete files, and leaves no .old or .staging dirs (agents.md 3.9)");
    let env = TestEnv::new("upgrade");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, b"agent-v1"),
            ("obsolete.dll", b"old-extra-file"),
        ],
    );
    install(&env.ctx, &v1, &InstallOpts::default()).expect("install v1");
    assert!(env.ctx.install_dir.join("obsolete.dll").exists());

    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v2")],
    );
    let outcome = install(&env.ctx, &v2, &InstallOpts::default()).expect("upgrade v2");
    assert_eq!(
        outcome,
        Outcome::Installed {
            version: "0.3.0".to_string(),
            models: ModelsResult::Skipped,
        }
    );

    assert!(!env.ctx.install_dir.join("obsolete.dll").exists());
    assert_eq!(
        fs::read(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).expect("agent v2"),
        b"agent-v2"
    );
    assert!(!has_prefix_dir(&env.root, OLD_PREFIX));
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));
}

#[test]
fn locked_file_in_old_install_fails_swap_with_in_use() {
    let _why = br_testwhy::why!("documented: swap fails with InUse and rolls back leaving the existing install intact when a file is locked (LOCK swap.rs:25, agents.md 3.9)");
    let env = TestEnv::new("rollback");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent-v1-original")],
    );
    install(&env.ctx, &v1, &InstallOpts::default()).expect("install v1");

    let locked_path = env.ctx.install_dir.join(InstallLayout::AGENT_EXE);
    let _lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked_path)
        .expect("lock agent exe");

    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v2-new")],
    );
    let trailer = read_trailer(&v2).expect("trailer");
    let staged = extract_to_staging(&env.ctx, &v2, &trailer).expect("extract");
    let err = swap_into_place(&env.ctx, staged).expect_err("swap must fail while file locked");
    assert!(matches!(err, InstallError::InUse { .. }));

    drop(_lock);
    assert_eq!(
        fs::read(&locked_path).expect("old file untouched"),
        b"agent-v1-original"
    );
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));
    assert!(!has_prefix_dir(&env.root, OLD_PREFIX));
}

#[test]
fn n2_refused_upgrade_restarts_the_running_agent() {
    let _why = br_testwhy::why!("3f00a47 (N2): refused upgrade (old folder in use, exit 3) left the closed agent stopped; RestartAgentGuard restarts it");
    use windows::Win32::System::Threading::CreateEventW;
    let env = TestEnv::new("n2-restart");
    let ping_bytes = fs::read(r"C:\Windows\System32\PING.EXE").expect("read PING.EXE");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, ping_bytes.as_slice()),
            ("lock.bin", b"hold"),
        ],
    );
    install(&env.ctx, &v1, &InstallOpts::default()).expect("install v1");

    let name: Vec<u16> = br_contracts::PipeNames::agent_quit_event_for(&env.ctx.home)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: name is a NUL-terminated UTF-16 event name alive across the call.
    let ev = unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }.expect("quit event");

    let agent_path = env.ctx.install_dir.join(InstallLayout::AGENT_EXE);
    let lock_path = env.ctx.install_dir.join("lock.bin");
    let lock = OpenOptions::new().read(true).share_mode(0).open(&lock_path).expect("lock");
    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v2-new")],
    );
    let err = install(&env.ctx, &v2, &InstallOpts::default()).expect_err("in use");
    drop(lock);
    // SAFETY: ev is an owned event handle from CreateEventW above and is not used after closing.
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(ev);
    }
    assert!(matches!(err, InstallError::InUse { .. }), "{err:?}");
    let log = fs::read_to_string(env.ctx.home.join("logs").join("setup.log")).expect("setup.log");
    assert!(
        log.contains("restarting the agent that was running"),
        "setup.log must show the restart attempt:\n{log}"
    );
    assert!(
        log.contains(&format!("starting {}", agent_path.display())),
        "setup.log must show start_agent spawning the staged agent:\n{log}"
    );
    assert!(
        !log.contains("agent restart failed"),
        "start_agent must succeed on the staged executable:\n{log}"
    );
    assert_eq!(fs::read(&agent_path).expect("old agent"), ping_bytes);
}

#[test]
fn a_release_puts_back_the_plain_name_of_a_hand_check_build_in_settings_apps() {
    let _why = br_testwhy::why!("D-21: Windows Settings > Apps names a hand-check build as one; a release installed over it uses the same entry and puts back plain BetterRecall");
    let env = TestEnv::new("eval-name");
    fs::create_dir_all(&env.ctx.install_dir).expect("create install_dir");
    let key = env.ctx.reg_key(UNINSTALL_SUBKEY);
    let hand_check = br_installer::registry::display_name(true);
    assert_eq!(hand_check, "BetterRecall (Claude - Evaluation Build Only)");
    br_installer::registry::write_reg_sz(&key, "DisplayName", &hand_check).unwrap();

    register(&env.ctx, "0.3.0-dev").expect("register");
    assert_eq!(read_reg_sz(&key, "DisplayName").unwrap().as_deref(), Some(DISPLAY_NAME));
}

#[test]
fn registry_register_and_unregister_preserves_other_run_value() {
    let _why = br_testwhy::why!("documented: HKCU Uninstall/Run/InstallPath values including Celarvel Publisher and HelpLink (33f4990); unregister keeps foreign Run entries (agents.md 2.4)");
    let env = TestEnv::new("registry");
    fs::create_dir_all(&env.ctx.install_dir).expect("create install_dir");
    fs::write(env.ctx.install_dir.join("data.bin"), vec![0u8; 2048]).expect("write file");

    register(&env.ctx, "0.3.0-dev").expect("register");

    let uninstall_key = env.ctx.reg_key(UNINSTALL_SUBKEY);
    let run_key = env.ctx.reg_key(RUN_SUBKEY);
    let app_key = env.ctx.reg_key(APP_SUBKEY);

    let install_str = env.ctx.install_dir.to_string_lossy().into_owned();
    let agent_exe = env.ctx.install_dir.join(InstallLayout::AGENT_EXE);
    let setup_exe = env.ctx.install_dir.join(SETUP_EXE);

    assert_eq!(
        read_reg_sz(&uninstall_key, "DisplayName").unwrap().as_deref(),
        Some(DISPLAY_NAME)
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "DisplayVersion")
            .unwrap()
            .as_deref(),
        Some("0.3.0-dev")
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "Publisher").unwrap().as_deref(),
        Some(PUBLISHER)
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "InstallLocation")
            .unwrap()
            .as_deref(),
        Some(install_str.as_str())
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "DisplayIcon").unwrap().as_deref(),
        Some(format!("\"{}\",0", agent_exe.display()).as_str())
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "UninstallString")
            .unwrap()
            .as_deref(),
        Some(format!("\"{}\" /uninstall", setup_exe.display()).as_str())
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "QuietUninstallString")
            .unwrap()
            .as_deref(),
        Some(format!("\"{}\" /uninstall /S", setup_exe.display()).as_str())
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "ModifyPath").unwrap().as_deref(),
        Some(format!("\"{}\" /modify", setup_exe.display()).as_str())
    );
    assert_eq!(read_reg_dword(&uninstall_key, "NoRepair").unwrap(), Some(1));
    assert_eq!(
        read_reg_dword(&uninstall_key, "EstimatedSize").unwrap(),
        Some(2)
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "URLInfoAbout")
            .unwrap()
            .as_deref(),
        Some(URL_INFO_ABOUT)
    );
    assert_eq!(
        read_reg_sz(&uninstall_key, "HelpLink").unwrap().as_deref(),
        Some(HELP_LINK)
    );
    assert_eq!(
        read_reg_sz(&run_key, "BetterRecall").unwrap().as_deref(),
        Some(format!("\"{}\"", agent_exe.display()).as_str())
    );
    assert_eq!(
        read_reg_sz(&app_key, "InstallPath").unwrap().as_deref(),
        Some(install_str.as_str())
    );

    unregister(&env.ctx).expect("unregister");
    assert_eq!(read_reg_sz(&uninstall_key, "DisplayName").unwrap(), None);
    assert_eq!(read_reg_sz(&app_key, "InstallPath").unwrap(), None);
    assert_eq!(read_reg_sz(&run_key, "BetterRecall").unwrap(), None);

    let other_run = r#""C:\OtherFolder\BetterRecall.exe""#;
    write_reg_sz(&run_key, "BetterRecall", other_run).expect("write other run");
    unregister(&env.ctx).expect("unregister with foreign Run");
    assert_eq!(
        read_reg_sz(&run_key, "BetterRecall").unwrap().as_deref(),
        Some(other_run)
    );
}

#[test]
fn downgrade_refused_unless_allowed_and_version_ordering() {
    let _why = br_testwhy::why!("documented: installer refuses downgrades (exit 4) unless /allowdowngrade is set and orders prereleases below release (agents.md 2.4, 3.9)");
    assert_eq!(compare_versions("0.3.0-dev", "0.3.0"), Ordering::Less);
    assert_eq!(compare_versions("0.3.0", "0.3.1"), Ordering::Less);
    assert_eq!(compare_versions("0.3.0-dev", "0.3.1"), Ordering::Less);
    assert_eq!(compare_versions("0.3.1", "0.3.0"), Ordering::Greater);
    assert_eq!(compare_versions("0.3.0", "0.3.0"), Ordering::Equal);

    let env = TestEnv::new("downgrade");
    let newer = env.build_installer(
        "v031",
        b"MZ-STUB",
        "0.3.1",
        &[(InstallLayout::AGENT_EXE, b"v031")],
    );
    install(&env.ctx, &newer, &InstallOpts::default()).expect("install 0.3.1");

    let older = env.build_installer(
        "v030",
        b"MZ-STUB",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"v030")],
    );
    let err = install(&env.ctx, &older, &InstallOpts::default())
        .expect_err("downgrade must be refused");
    assert!(matches!(err, InstallError::Downgrade { .. }));

    let outcome = install(
        &env.ctx,
        &older,
        &InstallOpts {
            allow_downgrade: true,
            ..Default::default()
        },
    )
    .expect("allow_downgrade permits downgrade");
    assert_eq!(
        outcome,
        Outcome::Installed {
            version: "0.3.0".to_string(),
            models: ModelsResult::Skipped,
        }
    );
    assert_eq!(
        fs::read(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).expect("agent"),
        b"v030"
    );
}

#[test]
fn not_enough_space_rejected_before_extract() {
    let _why = br_testwhy::why!("documented: free-space check requires payload bytes + 10% margin and rejects before creating staging (agents.md 3.9)");
    let env = TestEnv::new("space");
    let payload_data = vec![b'A'; 4096];
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, &payload_data)],
    );
    let trailer = read_trailer(&exe).expect("trailer");

    let err = extract_to_staging_with_space(&env.ctx, &exe, &trailer, |_| Ok(100))
        .expect_err("low space must fail");
    assert!(matches!(err, InstallError::NotEnoughSpace { .. }));
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));

    let err = install_with_space(&env.ctx, &exe, &InstallOpts::default(), |_| Ok(4096))
        .expect_err("exact byte count without 10% margin must fail");
    assert!(matches!(err, InstallError::NotEnoughSpace { .. }));
}

#[test]
fn shortcut_create_read_and_remove() {
    let _why = br_testwhy::why!("documented: Start menu BetterRecall.lnk points to installed agent exe and is removed idempotently on uninstall (agents.md 2.4, 3.9)");
    let env = TestEnv::new("shortcut");
    fs::create_dir_all(&env.ctx.install_dir).expect("create install_dir");
    let agent = env.ctx.install_dir.join(InstallLayout::AGENT_EXE);
    fs::write(&agent, b"dummy").expect("write dummy agent");

    let lnk = create_shortcut(&env.ctx).expect("create_shortcut");
    assert_eq!(lnk, shortcut_path(&env.ctx));
    assert!(lnk.exists());

    let target = read_shortcut_target(&lnk).expect("read_shortcut_target");
    assert!(
        target
            .to_string_lossy()
            .eq_ignore_ascii_case(&agent.to_string_lossy()),
        "expected shortcut target {}, got {}",
        agent.display(),
        target.display()
    );

    remove_shortcut(&env.ctx).expect("remove_shortcut");
    assert!(!lnk.exists());
    remove_shortcut(&env.ctx).expect("remove_shortcut idempotent");
}

#[test]
fn pick_processes_to_end_filters_correctly() {
    let _why = br_testwhy::why!("documented: installer closes only same-session processes inside install_dir, ignoring other sessions and prefix-colliding folders (agents.md 3.9)");
    let install_dir = Path::new(r"C:\Users\alice\AppData\Local\Programs\BetterRecall");
    let procs = vec![
        ProcInfo {
            pid: 100,
            parent_pid: 1,
            session: 1,
            image: Some(install_dir.join("BetterRecall.Agent.exe")),
        },
        ProcInfo {
            pid: 101,
            parent_pid: 100,
            session: 1,
            image: Some(install_dir.join(r"worker\BetterRecall.Worker.exe")),
        },
        ProcInfo {
            pid: 102,
            parent_pid: 101,
            session: 1,
            image: Some(PathBuf::from(
                r"c:\users\alice\appdata\local\programs\betterrecall\ui\BetterRecall.UI.exe",
            )),
        },
        ProcInfo {
            pid: 103,
            parent_pid: 100,
            session: 1,
            image: Some(PathBuf::from(r"C:\Windows\System32\cmd.exe")),
        },
        ProcInfo {
            pid: 104,
            parent_pid: 100,
            session: 1,
            image: None,
        },
        ProcInfo {
            pid: 105,
            parent_pid: 100,
            session: 2,
            image: Some(install_dir.join("BetterRecall.Agent.exe")),
        },
        ProcInfo {
            pid: 106,
            parent_pid: 100,
            session: 1,
            image: Some(PathBuf::from(
                r"C:\Users\alice\AppData\Local\Programs\BetterRecall2\BetterRecall.Agent.exe",
            )),
        },
        ProcInfo {
            pid: 200,
            parent_pid: 1,
            session: 1,
            image: Some(install_dir.join("betterrecall.exe")),
        },
    ];

    let with_agent = pick_processes_to_end(&procs, Some(100), install_dir, 1);
    assert_eq!(with_agent, vec![100, 101, 102]);

    let without_agent = pick_processes_to_end(&procs, None, install_dir, 1);
    assert_eq!(without_agent, vec![100, 101, 102, 200]);
}

#[test]
#[should_panic(expected = "invalid Ctx::for_test parameters")]
fn ctx_for_test_panics_on_bad_reg_prefix() {
    let _why = br_testwhy::why!("documented: test registry overrides must stay under Software\\BetterRecallTests\\ so tests never modify user HKCU keys (agents.md 2.4)");
    let env = TestEnv::new("bad-prefix");
    let _ = Ctx::for_test(&env.root, r"Software\BetterRecall");
}

#[test]
#[should_panic(expected = "default BetterRecall data folder")]
fn ctx_for_test_panics_on_default_home() {
    let _why = br_testwhy::why!("c22f453: test runs must refuse the default BetterRecall data folder so tests cannot touch user data (agents.md 2.4)");
    let default_home = Ctx::production().home;
    let local_app = std::env::var_os("LOCALAPPDATA")
        .map(|v| PathBuf::from(v).join("BetterRecall"))
        .unwrap_or(default_home);
    let _ = Ctx::for_test(&local_app, r"Software\BetterRecallTests\should-panic");
}

#[test]
fn uninstall_cleans_install_reg_and_shortcut_but_keeps_home() {
    let _why = br_testwhy::why!("documented: default uninstall removes install dir, registry, and shortcut while keeping user home data (PRIVACY install.rs:876, agents.md 3.9)");
    let env = TestEnv::new("uninstall");
    fs::create_dir_all(&env.ctx.home).expect("create test home");
    let user_note = env.ctx.home.join("keep-me.txt");
    fs::write(&user_note, b"user data").expect("write home file");

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    assert!(env.ctx.install_dir.exists());
    assert!(shortcut_path(&env.ctx).exists());

    let outcome = uninstall(&env.ctx, &UninstallOpts::default()).expect("uninstall");
    assert_eq!(
        outcome,
        Outcome::Uninstalled {
            reboot_required: false,
            data_folder_kept: None,
            models_kept: None,
            data_kept: Some(env.ctx.home.clone()),
            data_left: Default::default(),
        }
    );

    assert!(!env.ctx.install_dir.exists());
    assert!(!shortcut_path(&env.ctx).exists());
    assert_eq!(
        read_reg_sz(&env.ctx.reg_key(UNINSTALL_SUBKEY), "DisplayName").unwrap(),
        None
    );
    assert_eq!(
        read_reg_sz(&env.ctx.reg_key(RUN_SUBKEY), "BetterRecall").unwrap(),
        None
    );
    assert_eq!(
        read_reg_sz(&env.ctx.reg_key(APP_SUBKEY), "InstallPath").unwrap(),
        None
    );

    assert!(env.ctx.home.exists());
    assert_eq!(fs::read(&user_note).expect("home file preserved"), b"user data");
    assert!(env.ctx.home.join(r"logs\setup.log").exists());
}

#[test]
fn installed_setup_copy_without_payload_opens_modify() {
    let _why = br_testwhy::why!("efb6756: running the installed Setup copy opened an empty Install wizard with Licence text not found; no payload defaults to Modify");
    use br_installer::cli::{Action, installed_copy_modifies};
    let dir = std::env::temp_dir().join(format!("br-inst-copy-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("BetterRecall-Setup.exe");
    fs::write(&exe, b"MZ no payload here").unwrap();
    let dirs = [dir.clone()];
    let a = installed_copy_modifies(parse_args(Vec::<String>::new()).unwrap(), Some(&exe), &dirs);
    assert_eq!(a.action, Action::Modify);
    let u = installed_copy_modifies(parse_args(["/uninstall"]).unwrap(), Some(&exe), &dirs);
    assert_eq!(u.action, Action::Uninstall);
    let unknown = installed_copy_modifies(parse_args(Vec::<String>::new()).unwrap(), None, &dirs);
    assert_eq!(unknown.action, Action::Install);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_parse_args_handles_flags_and_errors() {
    let _why = br_testwhy::why!("documented: installer CLI flags (/S, /modify, /uninstall, /models=, /deletedata, /keepmodels) and exit 2 on invalid combinations (agents.md 2.4)");
    let a = parse_args(["/S", "/norun", "/AllowDowngrade"]).expect("parse slash");
    assert!(a.silent);
    assert_eq!(a.action, Action::Install);
    assert!(a.no_run);
    assert!(a.allow_downgrade);
    assert!(!a.relaunched);

    let b = parse_args(["--uninstall", "-s", "--relaunched"]).expect("parse dash");
    assert!(b.silent);
    assert_eq!(b.action, Action::Uninstall);
    assert!(b.relaunched);

    let c = parse_args([
        "/modify",
        "--dev-root",
        r"K:\scratch\test",
        "--dev-reg-prefix",
        r"Software\BetterRecallTests\cli",
    ])
    .expect("parse dev");
    assert_eq!(c.action, Action::Modify);
    assert_eq!(c.dev_root, Some(PathBuf::from(r"K:\scratch\test")));
    assert_eq!(
        c.dev_reg_prefix.as_deref(),
        Some(r"Software\BetterRecallTests\cli")
    );

    let err = parse_args(["/unknown"]).expect_err("unknown flag");
    assert_eq!(err.exit_code(), 2);

    let err = parse_args(["/uninstall", "/modify"]).expect_err("conflicting actions");
    assert_eq!(err.exit_code(), 2);

    let err = parse_args(["--dev-root", r"K:\scratch\test"]).expect_err("missing dev-reg-prefix");
    assert_eq!(err.exit_code(), 2);

    let m = parse_args(["/S", "/models=Full"]).expect("parse /models=Full");
    assert_eq!(m.model_mode, Some(ModelMode::Full));
    assert!(!m.delete_data);
    let l = parse_args(["/S", "/models=later"]).expect("parse /models=later");
    assert_eq!(l.model_mode, Some(ModelMode::Later));

    let d = parse_args(["/uninstall", "/S", "/deletedata"]).expect("parse /deletedata");
    assert_eq!(d.action, Action::Uninstall);
    assert!(d.delete_data);

    let err = parse_args(["/deletedata"]).expect_err("/deletedata without /uninstall");
    assert_eq!(err.exit_code(), exit_code::USAGE);

    let k = parse_args(["/uninstall", "/S", "/deletedata", "/keepmodels"]).expect("/keepmodels");
    assert!(k.delete_data && k.keep_models);
    let err = parse_args(["/uninstall", "/S", "/keepmodels"]).expect_err("/keepmodels alone");
    assert_eq!(err.exit_code(), exit_code::USAGE);

    let err = parse_args(["/models=bogus"]).expect_err("invalid /models value");
    assert_eq!(err.exit_code(), exit_code::USAGE);
}

#[test]
fn cancel_during_extraction_cleans_staging_and_leaves_existing_install_untouched() {
    let _why = br_testwhy::why!("documented: cancelling before swap exits 8, cleans staging, and leaves the existing install untouched (agents.md 2.4, 3.9)");
    struct CancelOnBytes {
        cancelled: AtomicBool,
    }
    impl Progress for CancelOnBytes {
        fn step(&self, _step: Step) {}
        fn bytes(&self, done: u64, _total: u64) {
            if done > 0 {
                self.cancelled.store(true, AtomicOrdering::SeqCst);
            }
        }
        fn cancelled(&self) -> bool {
            self.cancelled.load(AtomicOrdering::SeqCst)
        }
    }

    let env = TestEnv::new("cancel-extract");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent-v1-keep")],
    );
    install(&env.ctx, &v1, &InstallOpts::default()).expect("install v1");

    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.3.0",
        &[
            ("a.bin", b"first-entry-bytes"),
            ("b.bin", b"second-entry-bytes"),
            (InstallLayout::AGENT_EXE, b"agent-v2-new"),
        ],
    );
    let progress = CancelOnBytes {
        cancelled: AtomicBool::new(false),
    };
    let err = install_with_progress(
        &env.ctx,
        &v2,
        &InstallOpts::default(),
        available_disk_space,
        &progress,
    )
    .expect_err("install must cancel during extraction");
    assert!(matches!(err, InstallError::Cancelled));
    assert_eq!(err.exit_code(), exit_code::CANCELLED);
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));
    assert_eq!(
        fs::read(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).expect("v1 intact"),
        b"agent-v1-keep"
    );
}

#[test]
fn uninstall_delete_data_removes_only_allowlisted_entries() {
    let _why = br_testwhy::why!("documented: delete-data uninstall removes only allowlisted BetterRecall entries, keeps unknown user files, and deletes empty home (PRIVACY install.rs:876)");
    let populate_listed = |home: &Path| {
        for dir in ["keys", "keyframes", "replays", "models", "cache", "logs"] {
            fs::create_dir_all(home.join(dir)).expect("create listed dir");
            fs::write(home.join(dir).join("placeholder.txt"), b"x").expect("write placeholder");
        }
        fs::write(home.join("store.db"), b"fake").expect("write fake store.db");
        fs::write(home.join("store.db-wal"), b"fake").expect("write fake wal");
        fs::write(home.join("store.db-shm"), b"fake").expect("write fake shm");
        fs::write(home.join("settings.json"), b"{}").expect("write settings.json");
        fs::write(home.join("agent.pid"), b"12345").expect("write agent.pid");
    };

    let env_keep = TestEnv::new("deldata-keep");
    fs::create_dir_all(&env_keep.ctx.home).expect("create home");
    populate_listed(&env_keep.ctx.home);
    fs::create_dir_all(env_keep.ctx.home.join("app")).expect("create app");
    fs::write(env_keep.ctx.home.join(r"app\x.exe"), b"old-launcher").expect("write app\\x.exe");
    fs::write(env_keep.ctx.home.join("notes.txt"), b"user-notes").expect("write notes.txt");

    let exe_a = env_keep.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env_keep.ctx, &exe_a, &InstallOpts::default()).expect("install");
    uninstall(
        &env_keep.ctx,
        &UninstallOpts {
            delete_data: true,
            ..Default::default()
        },
    )
    .expect("uninstall delete_data");

    for gone in [
        "keys",
        "store.db",
        "store.db-wal",
        "store.db-shm",
        "keyframes",
        "replays",
        "models",
        "cache",
        "logs",
        "settings.json",
        "agent.pid",
    ] {
        assert!(
            !env_keep.ctx.home.join(gone).exists(),
            "expected {gone} to be deleted"
        );
    }
    assert!(env_keep.ctx.home.exists(), "home must remain when unknown files exist");
    assert_eq!(
        fs::read(env_keep.ctx.home.join(r"app\x.exe")).expect("app\\x.exe preserved"),
        b"old-launcher"
    );
    assert_eq!(
        fs::read(env_keep.ctx.home.join("notes.txt")).expect("notes.txt preserved"),
        b"user-notes"
    );

    let env_empty = TestEnv::new("deldata-empty");
    fs::create_dir_all(&env_empty.ctx.home).expect("create home");
    populate_listed(&env_empty.ctx.home);
    let exe_b = env_empty.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env_empty.ctx, &exe_b, &InstallOpts::default()).expect("install");
    uninstall(
        &env_empty.ctx,
        &UninstallOpts {
            delete_data: true,
            ..Default::default()
        },
    )
    .expect("uninstall delete_data");
    assert!(
        !env_empty.ctx.home.exists(),
        "empty home folder should be removed after deleting all listed entries"
    );
}

#[test]
fn uninstall_delete_data_removes_replays_in_the_chosen_folder_and_gate_rules() {
    let _why = br_testwhy::why!("s20 G13, F10: uninstall with data removal left plain saved replays in a custom replay folder, and gate rules and holds.json in a non-default data folder");
    let env = TestEnv::new("deldata-replays");
    let home = &env.ctx.home;
    let clips = env.root.join("clips");
    fs::create_dir_all(&clips).expect("create clips");
    fs::create_dir_all(home.join("gate").join("rejected")).expect("create gate");
    fs::write(home.join("gate").join("rules.toml"), b"[[rule]]").expect("write rules");
    fs::write(home.join("holds.json"), b"{}").expect("write holds");
    fs::write(
        home.join("settings.json"),
        serde_json::json!({"replay": {"exportDir": clips.to_string_lossy()}}).to_string(),
    )
    .expect("write settings.json");
    fs::write(clips.join("20261212T101112345Z.mp4"), b"clip").expect("write clip");
    fs::write(clips.join("holiday.mp4"), b"mine").expect("write other video");
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            ..Default::default()
        },
    )
    .expect("uninstall delete_data");
    assert!(!clips.join("20261212T101112345Z.mp4").exists());
    assert!(clips.join("holiday.mp4").exists());
    assert!(!home.exists(), "nothing of BetterRecall is left in the data folder");
}

#[test]
fn validate_delete_data_home_refuses_protected_roots() {
    let _why = br_testwhy::why!("documented: delete-data refuses drive roots, USERPROFILE, and LOCALAPPDATA to prevent catastrophic deletion (PRIVACY install.rs:876, agents.md 3.9)");
    let err = validate_delete_data_home(Path::new(r"C:\")).expect_err("drive root must fail");
    assert!(matches!(err, InstallError::Usage(_)));

    let err = validate_delete_data_home(Path::new(r"K:\")).expect_err("K:\\ must fail");
    assert!(matches!(err, InstallError::Usage(_)));

    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let err = validate_delete_data_home(Path::new(&profile))
            .expect_err("USERPROFILE must fail");
        assert!(matches!(err, InstallError::Usage(_)));
    }

    if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
        let err = validate_delete_data_home(Path::new(&local_app))
            .expect_err("LOCALAPPDATA must fail");
        assert!(matches!(err, InstallError::Usage(_)));
    }
}

#[test]
fn e2e_built_exe_silent_install_modify_and_uninstall() {
    let _why = br_testwhy::why!("ece6823: uninstalling from inside the install folder could not remove itself; real exe silent install, modify, and temp-copy relaunched uninstall");
    let env = TestEnv::new("e2e");
    let bin_exe = Path::new(env!("CARGO_BIN_EXE_br-installer"));
    let zip_path = env.root.join("payload.zip");
    let built_setup = env.root.join("BetterRecall-Setup-e2e.exe");

    build_zip(
        &zip_path,
        "0.3.0-dev",
        &[
            (LICENSE_ENTRY, b"GNU AGPL v3"),
            (InstallLayout::AGENT_EXE, b"fake-agent"),
        ],
    );
    append_payload(bin_exe, &zip_path, &built_setup).expect("append_payload to built exe");

    let closed_port = closed_loopback_port();
    let test_cat_path = env.root.join("tiny-catalog.json");
    fs::write(&test_cat_path, tiny_catalog_json()).expect("write tiny catalog");
    let status = Command::new(&built_setup)
        .args([
            "/S",
            "/norun",
            "/models=minimal",
            "--dev-root",
            env.root.to_str().unwrap(),
            "--dev-reg-prefix",
            &env.reg_prefix,
            "--dev-models-catalog",
            test_cat_path.to_str().unwrap(),
            "--dev-models-url",
            &format!("http://127.0.0.1:{closed_port}/"),
        ])
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .expect("run built installer");
    assert_eq!(status.code(), Some(exit_code::OK));
    assert!(env.ctx.install_dir.join(InstallLayout::AGENT_EXE).exists());
    assert!(env.ctx.install_dir.join(SETUP_EXE).exists());
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));

    fs::write(env.ctx.home.join("settings.json"), b"{}").expect("write settings.json");

    let installed_setup = env.ctx.install_dir.join(SETUP_EXE);
    let status = Command::new(&installed_setup)
        .args([
            "/modify",
            "/S",
            "/models=full",
            "--dev-root",
            env.root.to_str().unwrap(),
            "--dev-reg-prefix",
            &env.reg_prefix,
            "--dev-models-catalog",
            test_cat_path.to_str().unwrap(),
            "--dev-models-url",
            &format!("http://127.0.0.1:{closed_port}/"),
        ])
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .expect("run installed setup /modify");
    assert_eq!(status.code(), Some(exit_code::OK));
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Full));

    let status = Command::new(&installed_setup)
        .args([
            "/uninstall",
            "/S",
            "/deletedata",
            "--dev-root",
            env.root.to_str().unwrap(),
            "--dev-reg-prefix",
            &env.reg_prefix,
        ])
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .expect("run installed setup /uninstall");
    assert_eq!(status.code(), Some(exit_code::OK));

    let deadline = Instant::now() + Duration::from_secs(30);
    let uninstall_key = env.ctx.reg_key(UNINSTALL_SUBKEY);
    let app_key = env.ctx.reg_key(APP_SUBKEY);
    let run_key = env.ctx.reg_key(RUN_SUBKEY);
    loop {
        let install_gone = !env.ctx.install_dir.exists();
        let reg_gone = read_reg_sz(&uninstall_key, "DisplayName").unwrap().is_none()
            && read_reg_sz(&app_key, "InstallPath").unwrap().is_none()
            && read_reg_sz(&app_key, "ModelMode").unwrap().is_none()
            && read_reg_sz(&run_key, "BetterRecall").unwrap().is_none();
        let home_gone = !env.ctx.home.exists();
        if install_gone && reg_gone && home_gone {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for relaunched uninstall: install_gone={install_gone}, reg_gone={reg_gone}, home_gone={home_gone}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    assert!(
        env.ctx.temp_dir.exists(),
        "relaunch should have used ctx.temp_dir (<root>\\temp)"
    );
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn closed_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().unwrap().port()
}

struct TinyHttpServer {
    addr: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TinyHttpServer {
    fn start(files: HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{port}");
        let files = Arc::new(files);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let files_c = Arc::clone(&files);
        let requests_c = Arc::clone(&requests);
        let stop_c = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_c.load(AtomicOrdering::SeqCst) {
                    break;
                }
                if let Ok(mut stream) = incoming {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut reader = BufReader::new(match stream.try_clone() {
                        Ok(s) => s,
                        Err(_) => continue,
                    });
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let path = req_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    requests_c.lock().unwrap().push(path.clone());
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                    }
                    if let Some(data) = files_c.get(&path) {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = stream.write_all(data);
                    } else {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                }
            }
        });

        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for TinyHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, AtomicOrdering::SeqCst);
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn tiny_catalog_data() -> (Catalog, HashMap<String, Vec<u8>>) {
    let min_weights = b"minimal-weights-data".to_vec();
    let min_manifest = br#"{"id":"comp-min"}"#.to_vec();
    let full_weights = b"full-only-weights-data".to_vec();
    let full_manifest = br#"{"id":"comp-full"}"#.to_vec();

    let rev = "0123456789abcdef0123456789abcdef01234567";
    let cat = Catalog {
        repo: "test/models".to_string(),
        revision: rev.to_string(),
        base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
        components: vec![
            Component {
                id: "comp-min".to_string(),
                sets: vec!["full".to_string(), "minimal".to_string()],
                bytes: (min_weights.len() + min_manifest.len()) as u64,
                files: vec![
                    CatalogFile {
                        path: "weights.bin".to_string(),
                        size: min_weights.len() as u64,
                        sha256: sha256_hex(&min_weights),
                        backend: None,
                    },
                    CatalogFile {
                        path: "manifest.json".to_string(),
                        size: min_manifest.len() as u64,
                        sha256: sha256_hex(&min_manifest),
                        backend: None,
                    },
                ],
            },
            Component {
                id: "comp-full".to_string(),
                sets: vec!["full".to_string()],
                bytes: (full_weights.len() + full_manifest.len()) as u64,
                files: vec![
                    CatalogFile {
                        path: "weights.bin".to_string(),
                        size: full_weights.len() as u64,
                        sha256: sha256_hex(&full_weights),
                        backend: None,
                    },
                    CatalogFile {
                        path: "manifest.json".to_string(),
                        size: full_manifest.len() as u64,
                        sha256: sha256_hex(&full_manifest),
                        backend: None,
                    },
                ],
            },
        ],
    };
    cat.validate().expect("tiny catalog validates");

    let mut files = HashMap::new();
    files.insert("/comp-min/weights.bin".to_string(), min_weights);
    files.insert("/comp-min/manifest.json".to_string(), min_manifest);
    files.insert("/comp-full/weights.bin".to_string(), full_weights);
    files.insert("/comp-full/manifest.json".to_string(), full_manifest);
    (cat, files)
}

fn tiny_catalog_json() -> String {
    let (cat, _) = tiny_catalog_data();
    serde_json::to_string(&cat).expect("serialize tiny catalog")
}

fn start_tiny_model_server() -> (TinyHttpServer, Catalog) {
    let (cat, files) = tiny_catalog_data();
    let server = TinyHttpServer::start(files);
    let cat = cat.with_base_url_for_test(server.base_url());
    (server, cat)
}

#[test]
fn i3_install_minimal_and_modify_full_to_minimal_removes_full_only() {
    let _why = br_testwhy::why!("documented: Install Minimal, Modify to Full, Modify to Minimal removes Full-only components, Modify Later keeps installed models (agents.md 3.9)");
    let env = TestEnv::new("i3-models");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();

    let out = install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.3.0-dev".to_string(),
            models: ModelsResult::Complete,
        }
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));

    let models_dir = resolve_models_dir(&env.ctx.home);
    assert!(models_dir.join("comp-min").join("manifest.json").exists());
    assert!(models_dir.join("comp-min").join("weights.bin").exists());
    assert!(!models_dir.join("comp-full").exists());

    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Full,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify full");
    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Full,
            models: ModelsResult::Complete,
        }
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Full));
    assert!(models_dir.join("comp-full").join("manifest.json").exists());

    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify full -> minimal");
    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Minimal,
            models: ModelsResult::Complete,
        }
    );
    assert!(!models_dir.join("comp-full").exists());
    assert!(models_dir.join("comp-min").join("manifest.json").exists());

    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Later,
            catalog: Some(catalog),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify later");
    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Later,
            models: ModelsResult::Skipped,
        }
    );
    assert!(models_dir.join("comp-min").join("manifest.json").exists());
}

#[test]
fn i3_offline_returns_offline() {
    let _why = br_testwhy::why!("documented: offline model download succeeds install with ModelsResult::Offline and preserves chosen ModelMode (agents.md 2.4, 3.9)");
    let env = TestEnv::new("i3-offline");
    let closed_port = closed_loopback_port();
    let (raw_cat, _) = tiny_catalog_data();
    let offline_cat = raw_cat.with_base_url_for_test(format!("http://127.0.0.1:{closed_port}/"));

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let out = install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(offline_cat),
            trust_root: None,
        },
    )
    .expect("offline install must succeed");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.3.0-dev".to_string(),
            models: ModelsResult::Offline,
        }
    );
    assert!(env.ctx.install_dir.join(InstallLayout::AGENT_EXE).exists());
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));
}

#[test]
fn i3_silent_e2e_verify_failure_exits_9_with_app_installed() {
    let _why = br_testwhy::why!("documented: silent install exits 9 on corrupted model hash while leaving the installed app intact (agents.md 2.4); pins /edition=full and the Windows build, since a weak PC (GitHub runner, no GPU) preselects Lite and never fetches the corrupted Full model");
    let env = TestEnv::new("i3-verify-fail");
    let (raw_cat, mut files) = tiny_catalog_data();
    files.insert("/comp-min/weights.bin".to_string(), b"CORRUPTED-WEIGHTS!!!".to_vec());
    let server = TinyHttpServer::start(files);

    let bin_exe = Path::new(env!("CARGO_BIN_EXE_br-installer"));
    let zip_path = env.root.join("payload.zip");
    let built_setup = env.root.join("BetterRecall-Setup-badhash.exe");
    let cat_path = env.root.join("tiny-catalog.json");
    fs::write(&cat_path, serde_json::to_string(&raw_cat).unwrap()).expect("write catalog");
    build_zip(
        &zip_path,
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"fake-agent")],
    );
    append_payload(bin_exe, &zip_path, &built_setup).expect("append_payload");

    let status = Command::new(&built_setup)
        .args([
            "/S",
            "/norun",
            "/models=minimal",
            "/edition=full",
            "/dev-windows-build=26100",
            "--dev-root",
            env.root.to_str().unwrap(),
            "--dev-reg-prefix",
            &env.reg_prefix,
            "--dev-models-catalog",
            cat_path.to_str().unwrap(),
            "--dev-models-url",
            &server.base_url(),
        ])
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .expect("run built installer with bad hash");
    assert_eq!(status.code(), Some(exit_code::MODELS));
    assert!(env.ctx.install_dir.join(InstallLayout::AGENT_EXE).exists());
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));
}

#[test]
fn i3_install_space_check_includes_model_bytes() {
    let _why = br_testwhy::why!("documented: install free-space check includes chosen model component bytes before extraction (agents.md 3.9)");
    let env = TestEnv::new("i3-space");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (mut cat, _) = tiny_catalog_data();
    cat.components[0].bytes = 100_000;
    for f in &mut cat.components[0].files {
        f.size = 100_000;
    }

    let err = install_with_space(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(cat),
            trust_root: None,
        },
        |_| Ok(50_000),
    )
    .expect_err("space check must include model bytes");
    assert!(matches!(err, InstallError::NotEnoughSpace { .. }));
}

const FAR: &str = "2099-01-01T00:00:00Z";

fn root_of(chain: &TestChain) -> TrustRoot {
    let (t, sig) = chain.files(1);
    TrustRoot::new(t.to_vec(), sig.to_vec())
}

#[allow(clippy::too_many_arguments)]
fn build_signed_installer(
    env: &TestEnv,
    name: &str,
    stub_bytes: &[u8],
    version: &str,
    files: &[(&str, &[u8])],
    tamper_agent_after_sign: bool,
    key: &KeyPair,
    ship: Option<(&TestChain, u64, u64)>,
) -> PathBuf {
    let layout_dir = env.root.join(format!("{name}-layout"));
    fs::create_dir_all(&layout_dir).expect("create layout");

    for (rel, data) in files {
        let full = layout_dir.join(rel);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p).expect("create parent");
        }
        fs::write(&full, data).expect("write layout file");
    }
    fs::write(layout_dir.join(SETUP_EXE), stub_bytes).expect("write stub in layout");

    let manifest = br_integrity::build_manifest(&layout_dir, version).expect("build_manifest");
    let manifest_bytes = manifest.to_bytes().expect("manifest to_bytes");
    let sig_bytes = br_integrity::sign_manifest(&manifest_bytes, &key.priv_pem).expect("sign");

    let mut payload_entries: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(rel, data)| ((*rel).to_string(), data.to_vec()))
        .collect();
    if tamper_agent_after_sign
        && let Some((_, data)) = payload_entries
            .iter_mut()
            .find(|(p, _)| p == InstallLayout::AGENT_EXE)
    {
        data[0] ^= 0xFF;
    }
    payload_entries.push((br_integrity::INTEGRITY_JSON.to_string(), manifest_bytes));
    payload_entries.push((br_integrity::INTEGRITY_SIG_JSON.to_string(), sig_bytes));
    if let Some((chain, from, to)) = ship {
        for v in from..=to {
            let (t, sig) = chain.files(v);
            payload_entries.push((format!("trust-{v}.json"), t.to_vec()));
            payload_entries.push((format!("trust-{v}.sig.json"), sig.to_vec()));
        }
    }

    let borrowed: Vec<(&str, &[u8])> = payload_entries
        .iter()
        .map(|(p, d)| (p.as_str(), d.as_slice()))
        .collect();

    env.build_installer(name, stub_bytes, version, &borrowed)
}

fn install_with_trust(env: &TestEnv, exe: &Path, v1: &TrustRoot) -> Result<Outcome, InstallError> {
    install(
        &env.ctx,
        exe,
        &InstallOpts {
            trust_root: Some(v1.clone()),
            ..Default::default()
        },
    )
}

const AGENT_FILES: &[(&str, &[u8])] = &[
    (InstallLayout::AGENT_EXE, b"agent-signed"),
    (InstallLayout::WORKER_EXE, b"worker-signed"),
];

#[test]
fn k2_payload_signed_by_revoked_key_refused() {
    let _why = br_testwhy::why!("documented: Installer refuses payloads signed by a revoked release key with exit 10 and creates no install dir (agents.md 3.14)");
    let env = TestEnv::new("k2-revoked");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    let exe = build_signed_installer(
        &env, "revoked", b"MZ-STUB", "0.4.2", AGENT_FILES, false, &a, Some((&chain, 1, 2)),
    );
    let err = install_with_trust(&env, &exe, &v1).expect_err("revoked signer must be refused");
    assert!(matches!(err, InstallError::Integrity(ref m) if m.contains("revoked")), "{err}");
    assert_eq!(err.exit_code(), exit_code::INTEGRITY);
    assert!(!env.ctx.install_dir.exists());
}

#[test]
fn k2_stored_revocation_beats_older_payload_trust() {
    let _why = br_testwhy::why!("documented: newer stored trust file revoking a key overrides an older trust file shipped inside an installer payload (agents.md 3.14)");
    let env = TestEnv::new("k2-stored-revoked");
    let a = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |tf| set_status(tf, &a.id, KeyStatus::Revoked));
    chain.write(&br_contracts::DataPaths::trust_dir(&env.ctx.home), 2, 2);
    let exe = build_signed_installer(
        &env, "old-trust", b"MZ-STUB", "0.4.2", AGENT_FILES, false, &a, Some((&chain, 1, 1)),
    );
    let err = install_with_trust(&env, &exe, &v1).expect_err("stored revocation applies");
    assert!(matches!(err, InstallError::Integrity(_)));
}

#[test]
fn k2_payload_signed_by_retired_key_accepted() {
    let _why = br_testwhy::why!("documented: Installer accepts payloads signed by a retired (not revoked) release key (agents.md 3.14)");
    let env = TestEnv::new("k2-retired");
    let a = KeyPair::generate();
    let b = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);
    chain.next(FAR, |tf| {
        set_status(tf, &a.id, KeyStatus::Retired);
        tf.keys.insert(b.id.clone(), b.release_entry("Bob (@bob)", 2, None));
    });
    let exe = build_signed_installer(
        &env, "retired", b"MZ-STUB", "0.4.2", AGENT_FILES, false, &a, Some((&chain, 1, 2)),
    );
    install_with_trust(&env, &exe, &v1).expect("retired signer installs");
}

#[test]
fn k2_payload_trust_newer_than_embedded_is_used_and_stored() {
    let _why = br_testwhy::why!("documented: newer verified trust files shipped in payload verify a rotated signer and are persisted to home trust cache (agents.md 3.14)");
    let env = TestEnv::new("k2-newer");
    let a = KeyPair::generate();
    let b = KeyPair::generate();
    let mut chain = TestChain::new(&[(&a, "Alice (@alice)")], FAR);
    let v1 = root_of(&chain);

    let exe = build_signed_installer(
        &env, "no-trust", b"MZ-STUB", "0.4.2", AGENT_FILES, false, &b, None,
    );
    assert!(install_with_trust(&env, &exe, &v1).is_err());

    chain.next(FAR, |tf| {
        tf.keys.insert(b.id.clone(), b.release_entry("Bob (@bob)", 2, None));
    });
    let exe = build_signed_installer(
        &env, "with-trust", b"MZ-STUB", "0.4.2", AGENT_FILES, false, &b, Some((&chain, 1, 2)),
    );
    install_with_trust(&env, &exe, &v1).expect("v2 from the payload lists B");
    let stored = br_contracts::DataPaths::trust_dir(&env.ctx.home);
    assert!(stored.join("trust-2.json").is_file());
    assert!(stored.join("trust-2.sig.json").is_file());
    match br_integrity::check_install_in(
        &env.ctx.install_dir,
        &env.ctx.home,
        Some(&v1),
        std::time::SystemTime::now(),
    ) {
        br_integrity::CheckOutcome::Ok(by) => assert_eq!(by.owner, "Bob (@bob)"),
        o => panic!("installed folder must verify: {o:?}"),
    }
}

#[test]
fn i7_integrity_staging_modify_and_uninstall_behaviour() {
    let _why = br_testwhy::why!("documented: staged tamper fails exit 10 pre-swap, Modify refuses damaged install exit 10 (PRIVACY cli.rs:279), Uninstall still proceeds (agents.md 3.9)");
    let env = TestEnv::new("i7-integrity");
    let stub = b"MZ-STUB-SIGNED-BYTES";

    let key = KeyPair::generate();
    let chain = TestChain::new(&[(&key, "Jane Doe (@jdoe)")], FAR);
    let v1 = root_of(&chain);

    let bad_exe = build_signed_installer(
        &env,
        "tampered",
        stub,
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, b"agent-signed"),
            (InstallLayout::WORKER_EXE, b"worker-signed"),
        ],
        true,
        &key,
        None,
    );
    let err = install(
        &env.ctx,
        &bad_exe,
        &InstallOpts {
            trust_root: Some(v1.clone()),
            ..Default::default()
        },
    )
    .expect_err("tampered staged payload must fail integrity check");
    assert!(matches!(err, InstallError::Integrity(_)));
    assert_eq!(err.exit_code(), exit_code::INTEGRITY);
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));
    assert!(!env.ctx.install_dir.exists());

    let good_exe = build_signed_installer(
        &env,
        "good",
        stub,
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, b"agent-signed"),
            (InstallLayout::WORKER_EXE, b"worker-signed"),
        ],
        false,
        &key,
        None,
    );
    install(
        &env.ctx,
        &good_exe,
        &InstallOpts {
            trust_root: Some(v1.clone()),
            ..Default::default()
        },
    )
    .expect("clean signed install must pass");
    assert!(env.ctx.install_dir.join(SETUP_EXE).exists());

    fs::write(
        env.ctx.install_dir.join(InstallLayout::AGENT_EXE),
        b"agent-tampered",
    )
    .expect("tamper installed agent");

    let mod_err = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Later,
            catalog: None,
            trust_root: Some(v1.clone()),
        },
        &br_installer::NoProgress,
    )
    .expect_err("modify must refuse damaged install");
    assert!(matches!(mod_err, InstallError::Integrity(_)));
    assert_eq!(mod_err.exit_code(), exit_code::INTEGRITY);

    let uninst = uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: false,
            keep_models: false,
            trust_root: Some(v1),
        },
    )
    .expect("uninstall must proceed on damaged install");
    assert_eq!(
        uninst,
        Outcome::Uninstalled {
            reboot_required: false,
            data_folder_kept: None,
            models_kept: None,
            data_kept: Some(env.ctx.home.clone()),
            data_left: Default::default(),
        }
    );
    assert!(!env.ctx.install_dir.exists());
}

#[test]
fn i5_silent_upgrade_without_models_keeps_full_and_fetches_nothing() {
    let _why = br_testwhy::why!("documented: silent /S upgrade without /models= preserves stored ModelMode and fetches no models (agents.md 2.4)");
    let env = TestEnv::new("i5-silent-upgrade");
    let (raw_cat, files) = tiny_catalog_data();
    let server = TinyHttpServer::start(files);
    let cat_path = env.root.join("tiny-catalog.json");
    fs::write(&cat_path, serde_json::to_string(&raw_cat).unwrap()).expect("write catalog");

    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent-v1")],
    );
    install(
        &env.ctx,
        &v1,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Full,
            skip_model_download: true,
            edition: None,
            catalog: None,
            trust_root: None,
        },
    )
    .expect("seed v1");
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Full));

    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v2")],
    );
    let args = br_installer::cli::parse_args([
        "/S",
        "/norun",
        "--dev-root",
        env.root.to_str().unwrap(),
        "--dev-reg-prefix",
        &env.reg_prefix,
        "--dev-models-catalog",
        cat_path.to_str().unwrap(),
        "--dev-models-url",
        &server.base_url(),
    ])
    .expect("parse args");
    let out = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v2)
        .expect("silent upgrade ok");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.3.0".to_string(),
            models: ModelsResult::Skipped,
        }
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Full));
    assert_eq!(
        fs::read(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).unwrap(),
        b"agent-v2"
    );
    assert!(
        server.requests().is_empty(),
        "silent upgrade must not fetch any models, got {:?}",
        server.requests()
    );
}

#[test]
fn i5_fresh_silent_install_without_models_records_later() {
    let _why = br_testwhy::why!("documented: fresh silent /S install without /models= records ModelMode::Later and skips downloads (agents.md 2.4)");
    let env = TestEnv::new("i5-silent-fresh");
    assert_eq!(read_model_mode(&env.ctx), None);

    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v1")],
    );
    let args = br_installer::cli::parse_args([
        "/S",
        "/norun",
        "--dev-root",
        env.root.to_str().unwrap(),
        "--dev-reg-prefix",
        &env.reg_prefix,
    ])
    .expect("parse args");
    let out = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v1)
        .expect("fresh silent install ok");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.3.0".to_string(),
            models: ModelsResult::Skipped,
        }
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Later));
}

#[test]
fn i6b_relay_and_cli_shim_install_in_use_sweep_and_uninstall() {
    let _why = br_testwhy::why!("documented: relay and %~dp0 CLI shim rename aside locked relay to .old-1, sweep stale files on upgrade, and remove on uninstall (agents.md 3.9)");
    use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};

    let env = TestEnv::new("i6b-shims");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.3.0-dev.1",
        &[
            (InstallLayout::AGENT_EXE, b"agent-v1"),
            (InstallLayout::CLI_EXE, b"cli-v1"),
            (InstallLayout::MCP_EXE, b"mcp-v1"),
        ],
    );
    install(&env.ctx, &v1, &InstallOpts::default()).expect("install v1");

    let relay = br_installer::relay_path(&env.ctx.home);
    let shim = br_installer::cli_shim_path(&env.ctx.home);
    assert_eq!(fs::read(&relay).expect("relay v1"), b"mcp-v1");
    let expected_shim = "@\"%~dp0..\\..\\..\\install\\betterrecall.exe\" %*\r\n";
    assert_eq!(fs::read(&shim).expect("shim v1"), expected_shim.as_bytes());

    let share = (FILE_SHARE_READ | FILE_SHARE_DELETE).0;
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(&relay)
        .expect("lock relay");

    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.3.0-dev.2",
        &[
            (InstallLayout::AGENT_EXE, b"agent-v2"),
            (InstallLayout::CLI_EXE, b"cli-v2"),
            (InstallLayout::MCP_EXE, b"mcp-v2"),
        ],
    );
    install(&env.ctx, &v2, &InstallOpts::default()).expect("upgrade v2 with locked relay");
    assert_eq!(fs::read(&relay).expect("relay v2"), b"mcp-v2");
    let old1 = br_installer::bin_dir(&env.ctx.home).join("betterrecall-mcp.exe.old-1");
    assert!(old1.is_file(), "in-use relay must be renamed to .old-1");

    drop(lock);
    let v3 = env.build_installer(
        "v3",
        b"MZ-STUB-V3",
        "0.3.0-dev.3",
        &[
            (InstallLayout::AGENT_EXE, b"agent-v3"),
            (InstallLayout::CLI_EXE, b"cli-v3"),
            (InstallLayout::MCP_EXE, b"mcp-v3"),
        ],
    );
    install(&env.ctx, &v3, &InstallOpts::default()).expect("upgrade v3 sweeps .old-1");
    assert!(!old1.exists(), "stale .old-1 must be swept on next install");
    assert_eq!(fs::read(&relay).expect("relay v3"), b"mcp-v3");

    uninstall(&env.ctx, &UninstallOpts::default()).expect("uninstall");
    assert!(!relay.exists());
    assert!(!shim.exists());
    assert!(!br_installer::bin_dir(&env.ctx.home).exists());
    assert!(!br_installer::app_dir(&env.ctx.home).exists());
}

#[test]
fn i6b_launcher_era_cleanup_removes_old_binaries_and_keeps_data() {
    let _why = br_testwhy::why!("documented: launcher-era cleanup removes old version dirs and legacy stubs while skipping locked files and preserving user data (agents.md 3.9)");
    let env = TestEnv::new("i6b-cleanup");
    let app = br_installer::app_dir(&env.ctx.home);
    let bin = br_installer::bin_dir(&env.ctx.home);
    let old_ver = app.join("0.1.0-0123456789ab");
    let locked_ver = app.join("0.2.0-fedcba987654");
    let tmp_dir = app.join(".tmp-leftover");
    let non_matching = app.join("custom-notes");

    fs::create_dir_all(&old_ver).unwrap();
    fs::create_dir_all(&locked_ver).unwrap();
    fs::create_dir_all(&tmp_dir).unwrap();
    fs::create_dir_all(&non_matching).unwrap();
    fs::create_dir_all(&bin).unwrap();

    fs::write(old_ver.join("BetterRecall.Agent.exe"), b"old").unwrap();
    let locked_file = locked_ver.join("locked.bin");
    fs::write(&locked_file, b"busy").unwrap();
    fs::write(tmp_dir.join("part.tmp"), b"tmp").unwrap();
    fs::write(non_matching.join("keep.txt"), b"keep").unwrap();
    fs::write(bin.join("current"), old_ver.to_string_lossy().as_bytes()).unwrap();
    fs::write(bin.join("BetterRecall.exe"), b"old-stub").unwrap();
    fs::write(bin.join(".tmp-staging"), b"tmp").unwrap();

    let settings_file = env.ctx.home.join("settings.json");
    fs::write(&settings_file, b"{}").unwrap();

    let _lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked_file)
        .expect("lock file");

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, b"agent"),
            (InstallLayout::CLI_EXE, b"cli"),
            (InstallLayout::MCP_EXE, b"mcp"),
        ],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install with launcher cleanup");

    drop(_lock);
    assert!(!old_ver.exists(), "old version folder must be removed");
    assert!(!tmp_dir.exists(), ".tmp-* folder must be removed");
    assert!(!bin.join("current").exists(), "bin\\current must be removed");
    assert!(
        !bin.join("BetterRecall.exe").exists(),
        "bin\\BetterRecall.exe must be removed"
    );
    assert!(
        !bin.join(".tmp-staging").exists(),
        "bin\\.tmp-* must be removed"
    );
    assert!(
        locked_file.exists(),
        "in-use file must be skipped without failing install"
    );
    assert!(
        non_matching.join("keep.txt").is_file(),
        "non-matching folder must be untouched"
    );
    assert_eq!(
        fs::read(&settings_file).expect("settings.json untouched"),
        b"{}"
    );
}

#[test]
fn c1_launcher_cleanup_skips_a_folder_a_running_program_uses() {
    let _why = br_testwhy::why!("7ca50f3 (C1): launcher-era cleanup half-deleted version folders with a running program; skip folders in use by any running image");
    let env = TestEnv::new("c1-cleanup-running");
    let app = br_installer::app_dir(&env.ctx.home);
    let busy_ver = app.join("0.2.3-0123456789ab");
    fs::create_dir_all(&busy_ver).unwrap();
    fs::write(busy_ver.join("readme.txt"), b"old").unwrap();
    let exe = busy_ver.join("ping.exe");
    fs::copy(r"C:\Windows\System32\PING.EXE", &exe).expect("copy ping.exe");

    let images = vec![exe.clone()];
    assert!(br_installer::running::any_image_under(&images, &busy_ver));
    assert!(!br_installer::running::any_image_under(&images, &app.join("0.2.2-0123456789ab")));
    assert!(!br_installer::running::any_image_under(&[app.join("0.2.3-0123456789abX").join("a.exe")], &busy_ver));

    let mut child = Command::new(&exe)
        .args(["-n", "30", "127.0.0.1"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .expect("start copied ping.exe");
    br_installer::cleanup_launcher_installs(&env.ctx.home);
    let still_there = busy_ver.join("readme.txt").exists();
    let _ = child.kill();
    let _ = child.wait();
    assert!(still_there, "folder in use by a running program must be kept whole");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        br_installer::cleanup_launcher_installs(&env.ctx.home);
        if !busy_ver.exists() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "folder should be removed within 2 s once nothing runs from it: {}",
            busy_ver.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn b1_modify_does_not_hold_setup_mutex_during_download() {
    let _why = br_testwhy::why!("a96296d (B1): modify download ended relayed MCP sessions; split SetupLock (LOCK install.rs:1953) so SetupMutex is free during downloads");
    let env = TestEnv::new("b1-mutex");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();

    install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");

    struct Probe<'a> {
        home: &'a Path,
        step_seen: Arc<AtomicBool>,
        setup_mutex_free: Arc<AtomicBool>,
        setup_lock_held: Arc<AtomicBool>,
    }
    impl Progress for Probe<'_> {
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
        fn step(&self, s: Step) {
            if s == Step::DownloadingModels {
                self.step_seen.store(true, AtomicOrdering::SeqCst);

                let mutex_name = PipeNames::setup_mutex_for(self.home);
                let wide_m: Vec<u16> = mutex_name.encode_utf16().chain(Some(0)).collect();
                // SAFETY: wide_m is a NUL-terminated UTF-16 mutex name alive across the call.
                let handle_m = unsafe { CreateMutexW(None, false, PCWSTR(wide_m.as_ptr())) };
                // SAFETY: GetLastError reads thread-local Win32 error state set by CreateMutexW above.
                let last_m = unsafe { GetLastError() };
                if last_m != ERROR_ALREADY_EXISTS {
                    self.setup_mutex_free.store(true, AtomicOrdering::SeqCst);
                }
                if let Ok(h) = handle_m {
                    // SAFETY: h is an owned mutex handle from CreateMutexW above and is not used again.
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }

                let lock_name = PipeNames::setup_lock_for(self.home);
                let wide_l: Vec<u16> = lock_name.encode_utf16().chain(Some(0)).collect();
                // SAFETY: wide_l is a NUL-terminated UTF-16 mutex name alive across the call.
                let handle_l = unsafe { CreateMutexW(None, false, PCWSTR(wide_l.as_ptr())) };
                // SAFETY: GetLastError reads thread-local Win32 error state set by CreateMutexW above.
                let last_l = unsafe { GetLastError() };
                if last_l == ERROR_ALREADY_EXISTS {
                    self.setup_lock_held.store(true, AtomicOrdering::SeqCst);
                }
                if let Ok(h) = handle_l {
                    // SAFETY: h is an owned mutex handle from CreateMutexW above and is not used again.
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }
            }
        }
    }

    let step_seen = Arc::new(AtomicBool::new(false));
    let setup_mutex_free = Arc::new(AtomicBool::new(false));
    let setup_lock_held = Arc::new(AtomicBool::new(false));
    let probe = Probe {
        home: &env.ctx.home,
        step_seen: Arc::clone(&step_seen),
        setup_mutex_free: Arc::clone(&setup_mutex_free),
        setup_lock_held: Arc::clone(&setup_lock_held),
    };

    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Full,
            catalog: Some(catalog),
            trust_root: None,
        },
        &probe,
    )
    .expect("modify to full");

    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Full,
            models: ModelsResult::Complete,
        }
    );
    assert!(step_seen.load(AtomicOrdering::SeqCst), "DownloadingModels step must be reached");
    assert!(
        setup_mutex_free.load(AtomicOrdering::SeqCst),
        "SETUP_MUTEX must NOT be held during model download"
    );
    assert!(
        setup_lock_held.load(AtomicOrdering::SeqCst),
        "SETUP_LOCK must be held during model download"
    );
}

#[test]
fn c3_uninstall_in_use_leaves_registry_and_shortcut_and_attempts_restart() {
    let _why = br_testwhy::why!("a96296d (C3): failed-move uninstall already unregistered and left agent stopped; unregister after move and restart agent on failure");
    let env = TestEnv::new("c3-inuse");
    let ping_bytes = fs::read(r"C:\Windows\System32\PING.EXE").expect("read PING.EXE");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[
            (InstallLayout::AGENT_EXE, ping_bytes.as_slice()),
            ("sibling.dll", b"locked-sibling"),
        ],
    );

    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    assert!(env.ctx.install_dir.exists());
    assert!(shortcut_path(&env.ctx).exists());
    assert!(read_reg_sz(&env.ctx.reg_key(UNINSTALL_SUBKEY), "DisplayName").unwrap().is_some());
    assert!(read_reg_sz(&env.ctx.reg_key(RUN_SUBKEY), "BetterRecall").unwrap().is_some());

    let name: Vec<u16> = br_contracts::PipeNames::agent_quit_event_for(&env.ctx.home)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: name is a NUL-terminated UTF-16 event name alive across the call.
    let ev = unsafe { windows::Win32::System::Threading::CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }
        .expect("quit event");

    let lock_target = env.ctx.install_dir.join("sibling.dll");
    let _lock_file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&lock_target)
        .expect("lock sibling file");

    let res = uninstall_with_progress(&env.ctx, &UninstallOpts::default(), &br_installer::NoProgress);
    // SAFETY: ev is an owned event handle from CreateEventW above and is not used after closing.
    unsafe {
        let _ = CloseHandle(ev);
    }
    let err = match res {
        Err(e) => e,
        Ok(o) => panic!("uninstall must fail on locked folder, got {o:?}"),
    };
    assert!(matches!(err, InstallError::InUse { .. }), "expected InUse error, got {err:?}");

    assert!(
        read_reg_sz(&env.ctx.reg_key(UNINSTALL_SUBKEY), "DisplayName").unwrap().is_some(),
        "Uninstall key must remain present"
    );
    assert!(
        read_reg_sz(&env.ctx.reg_key(RUN_SUBKEY), "BetterRecall").unwrap().is_some(),
        "Run value must remain present"
    );
    assert!(shortcut_path(&env.ctx).exists(), "shortcut must remain present");

    let log_path = env.ctx.home.join(r"logs\setup.log");
    assert!(log_path.is_file(), "setup.log must exist");
    let log_content = fs::read_to_string(&log_path).expect("read setup.log");
    assert!(
        log_content.contains("uninstall did not finish; restarting the agent that was running"),
        "log must contain restart attempt"
    );
}

#[test]
fn c5_stale_uninstall_temp_copy_sweep() {
    let _why = br_testwhy::why!("a96296d (C5): temp uninstaller copies piled up in %TEMP%; sweep stale BetterRecall-uninstall-<pid>.exe keeping own and unrelated files");
    let env = TestEnv::new("c5-sweep");
    let temp = env.root.join("temp");
    fs::create_dir_all(&temp).unwrap();

    let own_file = temp.join("BetterRecall-uninstall-456.exe");
    let stale_1 = temp.join("BetterRecall-uninstall-123.exe");
    let stale_2 = temp.join("BetterRecall-uninstall-789.exe");
    let other_file = temp.join("other-file.exe");
    let non_digit = temp.join("BetterRecall-uninstall-abc.exe");

    fs::write(&own_file, b"own").unwrap();
    fs::write(&stale_1, b"stale1").unwrap();
    fs::write(&stale_2, b"stale2").unwrap();
    fs::write(&other_file, b"other").unwrap();
    fs::write(&non_digit, b"nondigit").unwrap();

    assert!(is_uninstall_temp_file_name("BetterRecall-uninstall-123.exe"));
    assert!(is_uninstall_temp_file_name("BetterRecall-uninstall-456.exe"));
    assert!(!is_uninstall_temp_file_name("other-file.exe"));
    assert!(!is_uninstall_temp_file_name("BetterRecall-uninstall-abc.exe"));
    assert!(!is_uninstall_temp_file_name("BetterRecall-uninstall-.exe"));

    sweep_stale_uninstall_temp(&temp, &own_file);

    assert!(!stale_1.exists(), "stale temp copy 1 must be deleted");
    assert!(!stale_2.exists(), "stale temp copy 2 must be deleted");
    assert!(own_file.exists(), "own temp file must be kept");
    assert!(other_file.exists(), "unrelated file must be kept");
    assert!(non_digit.exists(), "non-matching file must be kept");
}

#[test]
fn c6_modify_to_minimal_frees_full_models_when_prev_mode_not_full() {
    let _why = br_testwhy::why!("8d46ade (E2): Modify to Minimal deleted Full-only models the user added via Models page under Minimal; keep user-added Full-only models");
    let env = TestEnv::new("c6-models");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();

    install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");

    let models_dir = resolve_models_dir(&env.ctx.home);
    assert!(models_dir.join("comp-min").join("manifest.json").exists());

    let comp_full_dir = models_dir.join("comp-full");
    fs::create_dir_all(&comp_full_dir).unwrap();
    fs::write(comp_full_dir.join("manifest.json"), b"{\"files\":[]}").unwrap();
    fs::write(comp_full_dir.join("weights.bin"), b"full-weights").unwrap();
    assert!(comp_full_dir.exists());

    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));

    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify minimal");

    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Minimal,
            models: ModelsResult::Complete,
        }
    );
    assert!(comp_full_dir.exists(), "E2: user-added full-only component must be kept");
    assert!(models_dir.join("comp-min").join("manifest.json").exists());
}

#[test]
fn c6_wizard_upgrade_defaults_to_stored_model_mode() {
    let _why = br_testwhy::why!("a96296d (C6): upgrade wizard ignored stored ModelMode; preselect stored mode on upgrade while allowing CLI override");
    use br_installer::wizard::model::{WizardInit, WizardModel};

    let init_full = WizardInit {
        action: Action::Install,
        existing_model_mode: Some(ModelMode::Full),
        cli_model_mode: None,
        cli_delete_data: false,
        cli_no_run: false,
        licence_found: true,
        ..Default::default()
    };
    let model_full = WizardModel::new(init_full);
    assert_eq!(model_full.model_mode, ModelMode::Full, "stored Full mode must be default on upgrade");

    let init_none = WizardInit {
        action: Action::Install,
        existing_model_mode: None,
        cli_model_mode: None,
        cli_delete_data: false,
        cli_no_run: false,
        licence_found: true,
        ..Default::default()
    };
    let model_none = WizardModel::new(init_none);
    assert_eq!(model_none.model_mode, ModelMode::Minimal, "fresh install must default to Minimal");

    let init_cli = WizardInit {
        action: Action::Install,
        existing_model_mode: Some(ModelMode::Full),
        cli_model_mode: Some(ModelMode::Later),
        cli_delete_data: false,
        cli_no_run: false,
        licence_found: true,
        ..Default::default()
    };
    let model_cli = WizardModel::new(init_cli);
    assert_eq!(model_cli.model_mode, ModelMode::Later, "CLI flag overrides stored mode");
}

#[test]
fn c8_delete_home_data_removes_bad_pending_updates_and_old_relay_files() {
    let _why = br_testwhy::why!("a96296d (C8): delete-data left settings.json.bad, exports.pending, cache\\updates, and *.old-* relays; remove all leftovers");
    let env = TestEnv::new("c8-deldata");
    fs::create_dir_all(&env.ctx.home).unwrap();

    let bad_settings = env.ctx.home.join("settings.json.bad");
    let exports_pending = env.ctx.home.join("exports.pending");
    fs::write(&bad_settings, b"bad-json").unwrap();
    fs::write(&exports_pending, b"pending-exports").unwrap();

    let updates_dir = DataPaths::updates_dir(&env.ctx.home);
    fs::create_dir_all(&updates_dir).unwrap();
    fs::write(updates_dir.join("update-temp.bin"), b"update-bytes").unwrap();

    let bin_dir = env.ctx.home.join("app").join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let old_relay = bin_dir.join("betterrecall-mcp.exe.old-1");
    fs::write(&old_relay, b"old-relay").unwrap();

    fs::write(env.ctx.home.join("settings.json"), b"{}").unwrap();
    fs::write(env.ctx.home.join("store.db"), b"store").unwrap();

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");

    uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            keep_models: false,
            trust_root: None,
        },
    )
    .expect("uninstall delete_data");

    assert!(!bad_settings.exists(), "settings.json.bad must be removed");
    assert!(!exports_pending.exists(), "exports.pending must be removed");
    assert!(!updates_dir.exists(), "cache\\updates must be removed");
    assert!(!old_relay.exists(), "app\\bin\\*.old-* must be removed");
    assert!(!env.ctx.home.join("settings.json").exists());
    assert!(!env.ctx.home.join("store.db").exists());
}

#[test]
fn c8_unregister_deletes_empty_app_key() {
    let _why = br_testwhy::why!("a96296d (C8): uninstall left Software\\BetterRecall key behind; unregister removes the whole app key including unknown values (094986a)");
    let env = TestEnv::new("c8-reg");
    let app_key = env.ctx.reg_key(APP_SUBKEY);

    write_reg_sz(&app_key, "InstallPath", "C:\\fake").unwrap();
    write_reg_sz(&app_key, "ModelMode", "minimal").unwrap();
    assert!(read_reg_sz(&app_key, "InstallPath").unwrap().is_some());

    unregister(&env.ctx).expect("unregister");
    assert_eq!(
        read_reg_sz(&app_key, "InstallPath").unwrap(),
        None,
        "empty app key must be removed"
    );

    write_reg_sz(&app_key, "InstallPath", "C:\\fake").unwrap();
    write_reg_sz(&app_key, "UserSetting", "custom").unwrap();

    unregister(&env.ctx).expect("unregister");
    assert_eq!(read_reg_sz(&app_key, "InstallPath").unwrap(), None);
    assert_eq!(
        read_reg_sz(&app_key, "UserSetting").unwrap(),
        None,
        "the whole app key goes"
    );
}

#[test]
fn f2_free_space_check_counts_only_uninstalled_model_components() {
    let _why = br_testwhy::why!("a96296d (F2): free-space check summed already-installed models; count only missing model components");
    let env = TestEnv::new("f2-space");
    let (cat_data, files) = tiny_catalog_data();
    let server = TinyHttpServer::start(files.clone());
    let catalog = cat_data.with_base_url_for_test(server.base_url());

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );

    let models_dir = resolve_models_dir(&env.ctx.home);
    let comp_min_dir = models_dir.join("comp-min");
    fs::create_dir_all(&comp_min_dir).unwrap();

    fs::write(comp_min_dir.join("manifest.json"), &files["/comp-min/manifest.json"]).unwrap();
    fs::write(comp_min_dir.join("weights.bin"), &files["/comp-min/weights.bin"]).unwrap();

    let states = br_fetch::installed_state(&models_dir, &catalog);
    assert_eq!(
        states.iter().find(|(id, _)| id == "comp-min").map(|(_, st)| *st),
        Some(br_fetch::ComponentState::Complete)
    );

    let opts = InstallOpts {
        allow_downgrade: false,
        model_mode: ModelMode::Full,
        skip_model_download: false,
        edition: None,
        catalog: Some(catalog.clone()),
        trust_root: None,
    };

    let res = install_with_space(&env.ctx, &exe, &opts, |_| {
        Ok(10)
    });
    let err = match res {
        Err(e) => e,
        Ok(o) => panic!("must fail space check, got {o:?}"),
    };

    if let InstallError::NotEnoughSpace { needed, .. } = err {
        let full_comp = catalog.component("comp-full").unwrap();
        let app_manifest = br_installer::read_setup_manifest(&exe, &br_installer::read_trailer(&exe).unwrap()).unwrap();
        let expected_needed = app_manifest.bytes
            .saturating_add(app_manifest.bytes.div_ceil(10))
            .saturating_add(full_comp.bytes);
        assert_eq!(needed, expected_needed, "needed bytes must drop by installed comp-min size");
    } else {
        panic!("expected NotEnoughSpace, got {err:?}");
    }
}

#[test]
fn f4_uninstall_falls_back_to_runonce_cleanup_for_old_folder() {
    let _why = br_testwhy::why!("a96296d (F4): per-user uninstall lacked admin for MoveFileEx reboot delete; schedule HKCU RunOnce BetterRecallCleanup for .BetterRecall.old-*");
    let env = TestEnv::new("f4-runonce");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");

    let parent = env.ctx.install_dir.parent().unwrap();
    let old_dir = parent.join(".BetterRecall.old-1234567890abcdef");
    fs::create_dir_all(&old_dir).unwrap();

    let locked_path = old_dir.join("locked.txt");
    fs::write(&locked_path, b"lock-me").unwrap();
    let _lock = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&locked_path)
        .expect("open locked file");

    let reboot_required = schedule_old_folder_cleanup(&env.ctx, &old_dir);
    assert!(reboot_required, "reboot_required must be true when RunOnce is scheduled");

    let runonce_key = env.ctx.reg_key(RUNONCE_SUBKEY);
    let val = read_reg_sz(&runonce_key, &format!("{CLEANUP_VALUE_NAME}.1234567890abcdef")).unwrap();
    assert!(val.is_some(), "RunOnce BetterRecallCleanup value must be written");
    let val_str = val.unwrap();
    assert!(
        val_str.contains("cmd.exe /d /c rmdir /s /q"),
        "command must be cmd.exe rmdir, got: {val_str}"
    );
    assert!(val_str.contains(".BetterRecall.old-1234567890abcdef"));
}

#[test]
fn n3_not_enough_space_logs_drive_needed_and_available() {
    let _why = br_testwhy::why!("a96296d (N3): exit 6 space failures left nothing in setup.log; log drive, needed, and available bytes");
    let env = TestEnv::new("n3-space");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );

    let res = install_with_space(&env.ctx, &exe, &InstallOpts::default(), |_| Ok(0));
    let err = match res {
        Err(e) => e,
        Ok(o) => panic!("must fail with space check, got {o:?}"),
    };
    assert!(matches!(err, InstallError::NotEnoughSpace { .. }));

    let log_path = env.ctx.home.join(r"logs\setup.log");
    assert!(log_path.is_file(), "setup.log must exist");
    let log = fs::read_to_string(&log_path).expect("read setup.log");
    assert!(log.contains("needed"), "log must mention needed bytes: {log}");
    assert!(log.contains("available"), "log must mention available bytes: {log}");
    assert!(log.contains("drive"), "log must mention drive: {log}");
}

#[test]
fn n4_already_running_logs_setup_already_running() {
    let _why = br_testwhy::why!("a96296d (N4): exit 7 lock conflicts left nothing in setup.log; log setup already running (LOCK install.rs:1953)");
    let env = TestEnv::new("n4-mutex");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );

    let lock_name = PipeNames::setup_lock_for(&env.ctx.home);
    let wide: Vec<u16> = lock_name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide is a NUL-terminated UTF-16 mutex name alive across the call.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }.expect("create lock mutex");

    let res = install(&env.ctx, &exe, &InstallOpts::default());
    let err = match res {
        Err(e) => e,
        Ok(o) => panic!("must fail AlreadyRunning, got {o:?}"),
    };
    assert!(matches!(err, InstallError::AlreadyRunning));

    // SAFETY: handle is an owned mutex handle from CreateMutexW above and is not used again.
    unsafe {
        let _ = CloseHandle(handle);
    }

    let log_path = env.ctx.home.join(r"logs\setup.log");
    assert!(log_path.is_file(), "setup.log must exist");
    let log = fs::read_to_string(&log_path).expect("read setup.log");
    assert!(
        log.contains("setup already running (mutex held)"),
        "setup.log must contain expected message: {log}"
    );
}

#[test]
fn c1_installer_writes_last_install_report() {
    let _why = br_testwhy::why!("a96296d (C1): silent update failures left UI stuck Installing; write last-install.json with version, exitCode, and utc on every run");
    let env = TestEnv::new("c1-report");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );

    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");

    let report_path = DataPaths::updates_dir(&env.ctx.home).join("last-install.json");
    assert!(report_path.is_file(), "last-install.json must exist after install");
    let content = fs::read_to_string(&report_path).expect("read last-install.json");
    let parsed: serde_json::Value = serde_json::from_str(&content).expect("parse json");
    assert_eq!(parsed["version"], "0.3.0-dev");
    assert_eq!(parsed["exitCode"], 0);
    assert!(parsed["utc"].as_str().is_some_and(|s| s.contains('T') && s.ends_with('Z')));

    let err = install_with_space(&env.ctx, &exe, &InstallOpts::default(), |_| Ok(0))
        .expect_err("zero free space must fail");
    assert!(matches!(err, InstallError::NotEnoughSpace { .. }));

    let content_fail = fs::read_to_string(&report_path).expect("read last-install.json on fail");
    let parsed_fail: serde_json::Value = serde_json::from_str(&content_fail).expect("parse fail json");
    assert_eq!(parsed_fail["version"], "0.3.0-dev");
    assert_eq!(parsed_fail["exitCode"], 6);
}

#[test]
fn c1_refused_install_never_acquires_setup_mutex() {
    let _why = br_testwhy::why!("a120a1a (C1): refused installs acquired SetupMutex and ended relayed MCP sessions; acquire SetupMutex only at app close (LOCK install.rs:578)");
    use br_installer::{TestHookEvent, TestHookGuard};

    let env = TestEnv::new("c1-refused");
    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB",
        "0.4.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v2")],
    );
    install(&env.ctx, &v2, &InstallOpts::default()).expect("install v2");

    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB",
        "0.3.0",
        &[(InstallLayout::AGENT_EXE, b"agent-v1")],
    );
    let guard = TestHookGuard::install(true);
    let err = install(&env.ctx, &v1, &InstallOpts::default()).expect_err("downgrade refused");
    assert_eq!(err.exit_code(), exit_code::DOWNGRADE);
    assert!(
        !guard.events().contains(&TestHookEvent::AcquireSetupMutex),
        "downgrade refusal must not acquire SETUP_MUTEX: {:?}",
        guard.events()
    );
    drop(guard);

    let damaged = env.root.join("damaged.exe");
    let mut bytes = fs::read(&v2).expect("read v2");
    let trailer = read_trailer(&v2).expect("trailer");
    bytes[trailer.offset as usize] ^= 0xFF;
    fs::write(&damaged, &bytes).expect("write damaged");

    let guard = TestHookGuard::install(true);
    let err = install(&env.ctx, &damaged, &InstallOpts::default()).expect_err("damaged payload");
    assert_eq!(err.exit_code(), exit_code::PAYLOAD);
    assert!(
        !guard.events().contains(&TestHookEvent::AcquireSetupMutex),
        "damaged payload must not acquire SETUP_MUTEX: {:?}",
        guard.events()
    );
}

#[test]
fn c1_install_downloads_models_after_start_with_mutex_released() {
    let _why = br_testwhy::why!("a120a1a (C1): model downloads ran under SetupMutex blocking MCP; release mutex before DownloadingModels (LOCK install.rs:578). 2026-12-20 user decision: start the agent once, after the download");
    use br_installer::{TestHookEvent, TestHookGuard};

    let env = TestEnv::new("c1-order");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();

    struct MutexProbe<'a> {
        home: &'a Path,
        mutex_free_during_download: Arc<AtomicBool>,
    }
    impl Progress for MutexProbe<'_> {
        fn step(&self, step: Step) {
            if step == Step::DownloadingModels {
                let name = PipeNames::setup_mutex_for(self.home);
                let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
                // SAFETY: wide is a NUL-terminated UTF-16 mutex name alive across the call.
                let h = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) };
                // SAFETY: GetLastError reads thread-local Win32 error state set by CreateMutexW above.
                let last = unsafe { GetLastError() };
                if last != ERROR_ALREADY_EXISTS {
                    self.mutex_free_during_download
                        .store(true, AtomicOrdering::SeqCst);
                }
                if let Ok(handle) = h {
                    // SAFETY: handle is an owned mutex handle from CreateMutexW above and is not used again.
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                }
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
    }

    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    let mutex_free = Arc::new(AtomicBool::new(false));
    let probe = MutexProbe {
        home: &ctx.home,
        mutex_free_during_download: Arc::clone(&mutex_free),
    };
    let guard = TestHookGuard::install(true);
    let out = install_with_progress(
        &ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
        available_disk_space,
        &probe,
    )
    .expect("install with models");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.3.0-dev".to_string(),
            models: ModelsResult::Complete,
        }
    );
    assert!(
        mutex_free.load(AtomicOrdering::SeqCst),
        "SETUP_MUTEX must be released before DownloadingModels"
    );
    let events = guard.events();
    let first_start = events
        .iter()
        .position(|e| *e == TestHookEvent::StartAgent)
        .expect("first StartAgent");
    let first_release = events
        .iter()
        .position(|e| *e == TestHookEvent::ReleaseSetupMutex)
        .expect("first ReleaseSetupMutex");
    let dl_pos = events
        .iter()
        .position(|e| *e == TestHookEvent::DownloadModels)
        .expect("DownloadModels");
    assert!(
        first_release < dl_pos && dl_pos < first_start,
        "expected ReleaseSetupMutex < DownloadModels < StartAgent, got: {events:?}"
    );
    let start_count = events
        .iter()
        .filter(|e| **e == TestHookEvent::StartAgent)
        .count();
    assert_eq!(
        start_count, 1,
        "expected one start after the download, got: {events:?}"
    );
    drop(guard);

    let env2 = TestEnv::new("c1-norun");
    let exe2 = env2.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let guard2 = TestHookGuard::install(true);
    install(
        &env2.ctx,
        &exe2,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog),
            trust_root: None,
        },
    )
    .expect("install dev root");
    let events2 = guard2.events();
    assert!(
        !events2.contains(&TestHookEvent::StartAgent),
        "start_after=false must not start or restart agent: {events2:?}"
    );
}

#[test]
fn c2_effective_mode_from_disk_and_silent_modify_keeps_full_models() {
    let _why = br_testwhy::why!("a120a1a (C2): silent Modify deleted Models-page downloads; stored ModelMode wins (8d46ade E2) and silent Modify keeps user-added Full models");
    use br_installer::cli::dispatch_silent_for_exe;
    use br_installer::effective_model_mode;

    let env = TestEnv::new("c2-effective");
    let (raw_cat, files) = tiny_catalog_data();
    let server = TinyHttpServer::start(files.clone());
    let catalog = raw_cat.clone().with_base_url_for_test(server.base_url());
    let cat_path = env.root.join("tiny-cat.json");
    fs::write(&cat_path, serde_json::to_string(&raw_cat).unwrap()).expect("write cat");

    assert_eq!(effective_model_mode(&env.ctx, Some(&catalog)), ModelMode::Later);

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));
    assert_eq!(
        effective_model_mode(&env.ctx, Some(&catalog)),
        ModelMode::Minimal
    );

    let models_dir = resolve_models_dir(&env.ctx.home);
    let comp_full_dir = models_dir.join("comp-full");
    fs::create_dir_all(&comp_full_dir).unwrap();
    for (url_path, bytes) in &files {
        if let Some(rel) = url_path.strip_prefix("/comp-full/") {
            fs::write(comp_full_dir.join(rel), bytes).unwrap();
        }
    }

    assert_eq!(
        effective_model_mode(&env.ctx, Some(&catalog)),
        ModelMode::Minimal,
        "E2: the stored ModelMode wins over a user-added Full-only component"
    );

    let args = parse_args([
        "/S",
        "/modify",
        "--dev-root",
        env.root.to_str().unwrap(),
        "--dev-reg-prefix",
        &env.reg_prefix,
        "--dev-models-catalog",
        cat_path.to_str().unwrap(),
        "--dev-models-url",
        &server.base_url(),
    ])
    .expect("parse silent modify");
    let out = dispatch_silent_for_exe(&env.ctx, &args, &exe).expect("silent modify");
    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Minimal,
            models: ModelsResult::Complete,
        }
    );
    assert!(
        comp_full_dir.join("manifest.json").is_file(),
        "silent /modify without /models= must not delete Full-only component"
    );
    assert_eq!(
        read_model_mode(&env.ctx),
        Some(ModelMode::Minimal),
        "ModelMode registry value keeps the user's choice"
    );

    let args = parse_args([
        "/S",
        "/modify",
        "/models=minimal",
        "--dev-root",
        env.root.to_str().unwrap(),
        "--dev-reg-prefix",
        &env.reg_prefix,
        "--dev-models-catalog",
        cat_path.to_str().unwrap(),
        "--dev-models-url",
        &server.base_url(),
    ])
    .expect("parse silent modify minimal");
    dispatch_silent_for_exe(&env.ctx, &args, &exe).expect("silent modify minimal");
    assert!(
        comp_full_dir.join("manifest.json").is_file(),
        "E2: Modify must not delete a Full-only model the user added under Minimal"
    );
}

#[test]
fn e2_mode_from_disk_only_without_stored_mode() {
    let _why = br_testwhy::why!("8d46ade (E2): disk detection overrode stored ModelMode; infer Full from disk only when no stored mode exists and all Full-only models are complete");
    use br_installer::{detect_existing_model_mode, full_only_to_remove_on_modify};

    let env = TestEnv::new("e2-disk");
    let (raw_cat, files) = tiny_catalog_data();
    let models_dir = resolve_models_dir(&env.ctx.home);
    assert_eq!(detect_existing_model_mode(&env.ctx, Some(&raw_cat)), None);
    for (url_path, bytes) in &files {
        let rel = url_path.trim_start_matches('/');
        let dest = models_dir.join(rel.replace('/', "\\"));
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, bytes).unwrap();
    }
    assert_eq!(
        detect_existing_model_mode(&env.ctx, Some(&raw_cat)),
        Some(ModelMode::Full),
        "every Full-only component complete and no stored mode: Full"
    );
    assert!(!full_only_to_remove_on_modify(Some(ModelMode::Full), &models_dir, &raw_cat).is_empty());
    assert!(full_only_to_remove_on_modify(Some(ModelMode::Minimal), &models_dir, &raw_cat).is_empty());
    assert!(full_only_to_remove_on_modify(Some(ModelMode::Later), &models_dir, &raw_cat).is_empty());
}

#[test]
fn setup_preselects_full_once_every_full_model_is_installed() {
    let _why = br_testwhy::why!("5910a2f: Setup preselects Full once Full models are installed on disk while stored ModelMode still governs Modify removals");
    use br_installer::{detect_existing_model_mode, preselected_model_mode};

    let env = TestEnv::new("e2-stored-min");
    let (raw_cat, files) = tiny_catalog_data();
    let models_dir = resolve_models_dir(&env.ctx.home);
    br_installer::registry::write_model_mode(&env.ctx, ModelMode::Minimal).unwrap();
    assert_eq!(preselected_model_mode(&env.ctx, Some(&raw_cat)), Some(ModelMode::Minimal));
    for (url_path, bytes) in &files {
        let rel = url_path.trim_start_matches('/');
        let dest = models_dir.join(rel.replace('/', "\\"));
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, bytes).unwrap();
    }
    assert_eq!(
        preselected_model_mode(&env.ctx, Some(&raw_cat)),
        Some(ModelMode::Full),
        "the app switched to Full after a Minimal install: Setup preselects Full"
    );
    assert_eq!(
        detect_existing_model_mode(&env.ctx, Some(&raw_cat)),
        Some(ModelMode::Minimal),
        "the stored mode still decides what Modify removes"
    );
}

#[test]
fn setup_preselects_full_when_the_audio_models_were_never_fetched() {
    let _why = br_testwhy::why!("659e08b: Setup missed Full preselection when audio models were absent; any installed Full-only model preselects Full");
    use br_installer::preselected_model_mode;

    let env = TestEnv::new("e2-full-no-audio");
    let (raw_cat, files) = tiny_catalog_data();
    let mut cat = raw_cat.clone();
    cat.components.push(Component {
        id: "whisper-small".to_string(),
        sets: vec!["full".to_string()],
        bytes: 0,
        files: Vec::new(),
    });
    let models_dir = resolve_models_dir(&env.ctx.home);
    br_installer::registry::write_model_mode(&env.ctx, ModelMode::Minimal).unwrap();
    assert_eq!(preselected_model_mode(&env.ctx, Some(&cat)), Some(ModelMode::Minimal));
    for (url_path, bytes) in &files {
        let rel = url_path.trim_start_matches('/');
        let dest = models_dir.join(rel.replace('/', "\\"));
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, bytes).unwrap();
    }
    assert_eq!(
        preselected_model_mode(&env.ctx, Some(&cat)),
        Some(ModelMode::Full),
        "one Full-only model installed by the app is enough: audio models come only when audio is on"
    );
}

#[test]
fn speech_models_on_disk_do_not_turn_minimal_into_full() {
    let _why = br_testwhy::why!("B9: an upgrade of a Minimal install downloaded 1.1 GB of speech models with audio off, because one speech model added in the app preselected Full; a stored Later wins too");
    use br_installer::preselected_model_mode;

    let env = TestEnv::new("b9-speech");
    let (mut cat, _) = tiny_catalog_data();
    for id in ["silero-vad", "whisper-base", "whisper-small", "whisper-large-v3-turbo"] {
        cat.components.push(Component {
            id: id.to_string(),
            sets: vec!["full".to_string()],
            bytes: 0,
            files: Vec::new(),
        });
    }
    let models_dir = resolve_models_dir(&env.ctx.home);
    let add = |id: &str| {
        fs::create_dir_all(models_dir.join(id)).unwrap();
        fs::write(models_dir.join(id).join("manifest.json"), b"{}").unwrap();
    };
    let mode = || preselected_model_mode(&env.ctx, Some(&cat));
    let store = |m| br_installer::registry::write_model_mode(&env.ctx, m).unwrap();
    add("silero-vad");
    add("whisper-base");
    assert_eq!(mode(), None, "no stored choice");
    store(ModelMode::Minimal);
    assert_eq!(mode(), Some(ModelMode::Minimal));
    add("comp-full");
    assert_eq!(mode(), Some(ModelMode::Full), "every Full model but the speech ones is there");
    store(ModelMode::Later);
    assert_eq!(mode(), Some(ModelMode::Later));
}

#[test]
fn f4_uninstall_cancel_stops_before_removal() {
    let _why = br_testwhy::why!("a120a1a (F4): uninstall Cancel still removed app and user data; check cancellation up to point of no return and restart closed agent");
    use br_installer::{TestHookEvent, TestHookGuard};
    use windows::Win32::System::Threading::CreateEventW;

    let env = TestEnv::new("f4-cancel");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let marker = env.ctx.home.join("store.db");
    fs::write(&marker, b"user-history").unwrap();

    struct CancelImmediately;
    impl Progress for CancelImmediately {
        fn step(&self, _step: Step) {}
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            true
        }
    }

    let err = uninstall_with_progress(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            keep_models: false,
            trust_root: None,
        },
        &CancelImmediately,
    )
    .expect_err("must cancel");
    assert_eq!(err.exit_code(), exit_code::CANCELLED);
    assert!(env.ctx.install_dir.exists(), "install_dir must stay");
    assert!(marker.exists(), "user data must stay");

    struct CancelOnClosing {
        flag: AtomicBool,
    }
    impl Progress for CancelOnClosing {
        fn step(&self, step: Step) {
            if step == Step::Closing {
                self.flag.store(true, AtomicOrdering::SeqCst);
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            self.flag.load(AtomicOrdering::SeqCst)
        }
    }

    let ev_name: Vec<u16> = PipeNames::agent_quit_event_for(&env.ctx.home)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: ev_name is a NUL-terminated UTF-16 event name alive across the call.
    let ev =
        unsafe { CreateEventW(None, true, false, PCWSTR(ev_name.as_ptr())) }.expect("quit event");
    let guard = TestHookGuard::install(true);
    let err = uninstall_with_progress(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            keep_models: false,
            trust_root: None,
        },
        &CancelOnClosing {
            flag: AtomicBool::new(false),
        },
    )
    .expect_err("must cancel after close");
    // SAFETY: ev is an owned event handle from CreateEventW above and is not used after closing.
    unsafe {
        let _ = CloseHandle(ev);
    }
    assert_eq!(err.exit_code(), exit_code::CANCELLED);
    assert!(env.ctx.install_dir.exists(), "install_dir must stay");
    assert!(marker.exists(), "user data must stay");
    assert!(
        guard.events().contains(&TestHookEvent::StartAgent),
        "agent closed by cancelled uninstall must be restarted: {:?}",
        guard.events()
    );
}

#[test]
fn cp5b_modify_stop_still_removes_full_only_models() {
    let _why = br_testwhy::why!("06b1e02 (C2): Stop download during Modify to Minimal skipped removing Full-only models; still remove Full-only components");
    let env = TestEnv::new("f4-mod-cancel");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();
    install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");

    let models_dir = resolve_models_dir(&env.ctx.home);
    let comp_full_dir = models_dir.join("comp-full");
    fs::create_dir_all(&comp_full_dir).unwrap();
    fs::write(comp_full_dir.join("manifest.json"), b"{\"files\":[]}").unwrap();
    br_installer::write_model_mode(&env.ctx, ModelMode::Full).expect("stored mode full");

    struct CancelOnDownload {
        flag: AtomicBool,
    }
    impl Progress for CancelOnDownload {
        fn step(&self, step: Step) {
            if step == Step::DownloadingModels {
                self.flag.store(true, AtomicOrdering::SeqCst);
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            self.flag.load(AtomicOrdering::SeqCst)
        }
    }

    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog),
            trust_root: None,
        },
        &CancelOnDownload {
            flag: AtomicBool::new(false),
        },
    )
    .expect("modify with stopped download");
    assert!(
        matches!(
            out,
            Outcome::Modified {
                mode: ModelMode::Minimal,
                ..
            }
        ),
        "{out:?}"
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));
    assert!(
        !comp_full_dir.exists(),
        "Full-only models must be removed after Stop download during Modify to Minimal"
    );
}

#[test]
fn f1_modify_zero_downloads_no_close_and_removal_plus_download_restarts_once() {
    let _why = br_testwhy::why!("a120a1a (F1): Modify closed/restarted the app twice or on no-op; no close on zero changes and at most one close/start cycle");
    use br_installer::{TestHookEvent, TestHookGuard};
    use windows::Win32::System::Threading::CreateEventW;

    let env = TestEnv::new("f1-modify");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();
    install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");

    let agent_mutex_name: Vec<u16> = PipeNames::agent_mutex_for(&env.ctx.home)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: agent_mutex_name is a NUL-terminated UTF-16 mutex name alive across the call.
    let agent_mutex = unsafe { CreateMutexW(None, false, PCWSTR(agent_mutex_name.as_ptr())) }
        .expect("agent mutex");

    let guard = TestHookGuard::install(true);
    let out = modify_with_progress(
        &env.ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify minimal noop");
    // SAFETY: agent_mutex is an owned mutex handle from CreateMutexW above and is not used again.
    unsafe {
        let _ = CloseHandle(agent_mutex);
    }
    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Minimal,
            models: ModelsResult::Complete,
        }
    );
    assert!(
        !guard.events().contains(&TestHookEvent::CloseRunning),
        "0-download Modify must not close the app: {:?}",
        guard.events()
    );
    drop(guard);

    let models_dir = resolve_models_dir(&env.ctx.home);
    fs::remove_dir_all(models_dir.join("comp-min")).expect("remove comp-min");
    let comp_full_dir = models_dir.join("comp-full");
    fs::create_dir_all(&comp_full_dir).unwrap();
    fs::write(comp_full_dir.join("manifest.json"), b"{\"files\":[]}").unwrap();
    br_installer::write_model_mode(&env.ctx, ModelMode::Full).expect("stored mode full");

    let ev_name: Vec<u16> = PipeNames::agent_quit_event_for(&env.ctx.home)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: ev_name is a NUL-terminated UTF-16 event name alive across the call.
    let ev =
        unsafe { CreateEventW(None, true, false, PCWSTR(ev_name.as_ptr())) }.expect("quit event");

    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    let guard = TestHookGuard::install(true);
    let out = modify_with_progress(
        &ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify minimal with removal and download");
    // SAFETY: ev is an owned event handle from CreateEventW above and is not used after closing.
    unsafe {
        let _ = CloseHandle(ev);
    }
    assert_eq!(
        out,
        Outcome::Modified {
            mode: ModelMode::Minimal,
            models: ModelsResult::Complete,
        }
    );
    assert!(!comp_full_dir.exists(), "comp-full must be removed");
    assert!(
        models_dir.join("comp-min").join("manifest.json").is_file(),
        "comp-min must be downloaded"
    );
    let events = guard.events();
    let close_count = events
        .iter()
        .filter(|e| **e == TestHookEvent::CloseRunning)
        .count();
    let start_count = events
        .iter()
        .filter(|e| **e == TestHookEvent::StartAgent)
        .count();
    assert_eq!(
        (close_count, start_count),
        (1, 1),
        "expected exactly one close/start pair, got: {events:?}"
    );
}

#[test]
fn n1_damaged_payload_logs_exit_code_in_setup_log() {
    let _why = br_testwhy::why!("a120a1a (N1): failed installer runs omitted failure reason from setup.log; log exit code and error message");
    let env = TestEnv::new("n1-log");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let damaged = env.root.join("damaged.exe");
    let mut bytes = fs::read(&exe).expect("read exe");
    let trailer = read_trailer(&exe).expect("trailer");
    bytes[trailer.offset as usize] ^= 0x55;
    fs::write(&damaged, &bytes).expect("write damaged");

    let err = install(&env.ctx, &damaged, &InstallOpts::default()).expect_err("damaged payload");
    assert_eq!(err.exit_code(), exit_code::PAYLOAD);

    let log_path = env.ctx.home.join(r"logs\setup.log");
    let log = fs::read_to_string(&log_path).expect("read setup.log");
    assert!(
        log.contains("exit 5"),
        "setup.log must contain exit code 5:\n{log}"
    );
    assert!(
        log.contains(&err.to_string()),
        "setup.log must contain error Display text:\n{log}"
    );
}

#[test]
fn n2_delete_data_with_unknown_file_reports_folder_kept() {
    let _why = br_testwhy::why!("a120a1a (N2): delete-data claimed all data gone when unknown files kept the folder; report data_folder_kept on Finish");
    use br_installer::wizard::model::format_finish_outcome;

    let env = TestEnv::new("n2-kept");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");

    let extra = env.ctx.home.join("user-extra-file.txt");
    fs::write(&extra, b"keep").unwrap();

    let out = uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            keep_models: false,
            trust_root: None,
        },
    )
    .expect("uninstall delete_data");
    assert_eq!(
        out,
        Outcome::Uninstalled {
            reboot_required: false,
            data_folder_kept: Some(env.ctx.home.clone()),
            models_kept: None,
            data_kept: None,
            data_left: Default::default(),
        }
    );
    assert!(extra.exists(), "unknown file must remain");
    assert!(
        !env.ctx.home.join("logs").exists(),
        "logs\\ must still be deleted"
    );

    let msg = format_finish_outcome(Action::Uninstall, &out);
    assert!(
        msg.detail.contains(&env.ctx.home.display().to_string()),
        "Finish page detail must name the kept folder: {:?}",
        msg.detail
    );
}

#[test]
fn cp5_stop_download_keeps_install_and_chosen_mode() {
    let _why = br_testwhy::why!("c6eec8e (C1): Stop download during install must keep the installed app and chosen ModelMode and return ModelsResult::Cancelled");
    let env = TestEnv::new("cp5-stop");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.4.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();

    struct StopOnDownload {
        downloading: AtomicBool,
    }
    impl Progress for StopOnDownload {
        fn step(&self, step: Step) {
            if step == Step::DownloadingModels {
                self.downloading.store(true, AtomicOrdering::SeqCst);
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
        fn stop_models_requested(&self) -> bool {
            self.downloading.load(AtomicOrdering::SeqCst)
        }
    }

    let out = install_with_progress(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog),
            trust_root: None,
        },
        available_disk_space,
        &StopOnDownload {
            downloading: AtomicBool::new(false),
        },
    )
    .expect("install with stopped download");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.4.0-dev".to_string(),
            models: ModelsResult::Cancelled,
        }
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Minimal));
    assert!(env.ctx.install_dir.join(InstallLayout::AGENT_EXE).exists());
}

#[test]
fn cp5_cancel_after_commit_is_ignored() {
    let _why = br_testwhy::why!("c6eec8e (C1, X1): Cancel after swap commit silently stopped models; ignore post-commit Cancel (LOCK install.rs:589)");
    use br_installer::progress::{CancelGate, Press};
    let env = TestEnv::new("cp5-commit");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.4.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();

    struct PressAfterSwap {
        gate: CancelGate,
        press: Mutex<Option<Press>>,
    }
    impl Progress for PressAfterSwap {
        fn step(&self, step: Step) {
            self.gate.on_step(step);
            if step == Step::Swapping {
                *self.press.lock().unwrap() = Some(self.gate.press());
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            self.gate.cancelled()
        }
        fn commit(&self) -> bool {
            self.gate.commit()
        }
        fn stop_models_requested(&self) -> bool {
            self.gate.stop_models_requested()
        }
    }

    let p = PressAfterSwap {
        gate: CancelGate::new(),
        press: Mutex::new(None),
    };
    let out = install_with_progress(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog),
            trust_root: None,
        },
        available_disk_space,
        &p,
    )
    .expect("install completes");
    assert_eq!(*p.press.lock().unwrap(), Some(Press::Ignored));
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.4.0-dev".to_string(),
            models: ModelsResult::Complete,
        }
    );
}

#[test]
fn cp5b_stop_after_a_component_finished_restarts_agent() {
    let _why = br_testwhy::why!("06b1e02 (C4): components downloaded before Stop were not loaded by the running agent; the agent must start after the download stops (one start since 2026-12-20)");
    use br_installer::{TestHookEvent, TestHookGuard};
    let env = TestEnv::new("cp5b-c4");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.4.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();
    let models_dir = resolve_models_dir(&env.ctx.home);

    struct StopAfterFirst {
        models_dir: PathBuf,
    }
    impl Progress for StopAfterFirst {
        fn step(&self, _step: Step) {}
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
        fn stop_models_requested(&self) -> bool {
            ["comp-min", "comp-full"]
                .iter()
                .any(|c| self.models_dir.join(c).join("manifest.json").is_file())
        }
    }

    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    let guard = TestHookGuard::install(true);
    let out = install_with_progress(
        &ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Full,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog),
            trust_root: None,
        },
        available_disk_space,
        &StopAfterFirst { models_dir },
    )
    .expect("install with stop after first component");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.4.0-dev".to_string(),
            models: ModelsResult::Cancelled,
        }
    );
    let starts = guard
        .events()
        .iter()
        .filter(|e| **e == TestHookEvent::StartAgent)
        .count();
    assert_eq!(starts, 1, "one start after the stopped download: {:?}", guard.events());
}

#[test]
fn s7_11_modify_norun_download_only_does_not_close_agent() {
    let _why = br_testwhy::why!("ef30b8e (S7-11): download-only Modify with /norun closed the running agent; skip close/reload when start_after is false");
    use br_installer::{TestHookEvent, TestHookGuard};

    let env = TestEnv::new("s7-11-norun");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (_server, catalog) = start_tiny_model_server();
    install(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog.clone()),
            trust_root: None,
        },
    )
    .expect("install minimal");
    let models_dir = resolve_models_dir(&env.ctx.home);
    fs::remove_dir_all(models_dir.join("comp-min")).expect("remove comp-min");

    let agent_mutex_name: Vec<u16> = PipeNames::agent_mutex_for(&env.ctx.home)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: agent_mutex_name is a NUL-terminated UTF-16 mutex name alive across the call.
    let agent_mutex = unsafe { CreateMutexW(None, false, PCWSTR(agent_mutex_name.as_ptr())) }
        .expect("agent mutex");

    let mut ctx = env.ctx.clone();
    ctx.start_after = false;
    let guard = TestHookGuard::install(true);
    let out = modify_with_progress(
        &ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify norun");
    // SAFETY: agent_mutex is an owned mutex handle from CreateMutexW above and is not used again.
    unsafe {
        let _ = CloseHandle(agent_mutex);
    }
    assert!(matches!(out, Outcome::Modified { .. }));
    assert!(models_dir.join("comp-min").join("manifest.json").exists(), "downloaded");
    assert!(
        !guard.events().contains(&TestHookEvent::CloseRunning),
        "norun download-only Modify must not close the agent: {:?}",
        guard.events()
    );
}

#[test]
fn partial_component_space_check_subtracts_existing_and_part_s7_8() {
    let _why = br_testwhy::why!("bddd1bf (S7-8): partial components were counted at full size in free-space checks; subtract existing and .part bytes");
    let env = TestEnv::new("s7-8-partial");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );

    let weights = vec![0x42u8; 4000];
    let manifest = br#"{"id":"comp-big"}"#.to_vec();
    let rev = "0123456789abcdef0123456789abcdef01234567";
    let cat = Catalog {
        repo: "test/models".to_string(),
        revision: rev.to_string(),
        base_url: format!("https://huggingface.co/test/models/resolve/{rev}/"),
        components: vec![Component {
            id: "comp-big".to_string(),
            sets: vec!["minimal".to_string(), "full".to_string()],
            bytes: (weights.len() + manifest.len()) as u64,
            files: vec![
                CatalogFile {
                    path: "weights.bin".to_string(),
                    size: weights.len() as u64,
                    sha256: sha256_hex(&weights),
                    backend: None,
                },
                CatalogFile {
                    path: "manifest.json".to_string(),
                    size: manifest.len() as u64,
                    sha256: sha256_hex(&manifest),
                    backend: None,
                },
            ],
        }],
    };

    let models_dir = resolve_models_dir(&env.ctx.home);
    let comp_dir = models_dir.join("comp-big");
    fs::create_dir_all(&comp_dir).unwrap();
    fs::write(comp_dir.join("weights.bin.part"), &weights[..3500]).unwrap();
    assert_eq!(
        br_fetch::installed_state(&models_dir, &cat),
        vec![("comp-big".to_string(), br_fetch::ComponentState::Partial)]
    );

    let err = install_with_space(
        &env.ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Minimal,
            skip_model_download: false,
            edition: None,
            catalog: Some(cat),
            trust_root: None,
        },
        |_| Ok(10),
    )
    .expect_err("must fail low space");
    if let InstallError::NotEnoughSpace { needed, .. } = err {
        let app_manifest =
            br_installer::read_setup_manifest(&exe, &br_installer::read_trailer(&exe).unwrap())
                .unwrap();
        let expected = app_manifest
            .bytes
            .saturating_add(app_manifest.bytes.div_ceil(10))
            .saturating_add(500 + manifest.len() as u64);
        assert_eq!(needed, expected);
    } else {
        panic!("expected NotEnoughSpace, got {err:?}");
    }
}

#[test]
fn delete_home_data_removes_leftover_temp_files_f13() {
    let _why = br_testwhy::why!("F13: temp files have unique names (<file>.<pid>-<n>.tmp), so the fixed delete list missed leftovers; delete-data removes every .tmp that starts with a listed file name");
    let env = TestEnv::new("f13-temps");
    fs::create_dir_all(&env.ctx.home).unwrap();
    let ours = ["settings.json.41-0.tmp", "mcp-approvals.json.41-7.tmp", "capture-monitors.txt.tmp"]
        .map(|n| env.ctx.home.join(n));
    let foreign = env.ctx.home.join("notes.tmp");
    for f in ours.iter().chain([&foreign]) {
        fs::write(f, b"x").unwrap();
    }
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let opts = UninstallOpts { delete_data: true, keep_models: false, trust_root: None };
    uninstall(&env.ctx, &opts).expect("uninstall delete_data");
    assert!(ours.iter().all(|f| !f.exists()));
    assert!(foreign.exists());
}

#[test]
fn deleting_the_data_leaves_no_file_of_the_agent() {
    let _why = br_testwhy::why!("hand check 48: amd-faults.json of BetterRecall stayed after the data was deleted, and Setup said that some files are not from BetterRecall");
    let env = TestEnv::new("hc48-amd-faults");
    fs::create_dir_all(&env.ctx.home).unwrap();
    let faults = br_contracts::DataPaths::amd_faults(&env.ctx.home);
    fs::write(&faults, b"{}").unwrap();
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    uninstall(&env.ctx, &UninstallOpts { delete_data: true, ..Default::default() }).expect("uninstall");
    assert!(!faults.exists());
}

#[test]
fn delete_home_data_removes_capture_monitors_txt_s7_9() {
    let _why = br_testwhy::why!("bddd1bf (S7-9): delete-data left capture-monitors.txt behind; include capture-monitors.txt and .tmp in delete allowlist");
    let env = TestEnv::new("s7-9-monitors");
    fs::create_dir_all(&env.ctx.home).unwrap();
    let monitors = env.ctx.home.join("capture-monitors.txt");
    let monitors_tmp = env.ctx.home.join("capture-monitors.txt.tmp");
    fs::write(&monitors, b"0\n\\\\?\\DISPLAY1\n").unwrap();
    fs::write(&monitors_tmp, b"0\n").unwrap();

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");

    let out = uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            keep_models: false,
            trust_root: None,
        },
    )
    .expect("uninstall delete_data");
    assert_eq!(
        out,
        Outcome::Uninstalled {
            reboot_required: false,
            data_folder_kept: None,
            models_kept: None,
            data_kept: None,
            data_left: Default::default(),
        }
    );
    assert!(!monitors.exists());
    assert!(!monitors_tmp.exists());
    assert!(!env.ctx.home.exists(), "empty home must be removed");
}

#[test]
fn offline_after_completed_component_restarts_agent_s7_10() {
    let _why = br_testwhy::why!("bddd1bf (S7-10): going offline mid-download skipped agent restart even though earlier components finished; the agent must still start (one start after the download since 2026-12-20)");
    use br_installer::{TestHookEvent, TestHookGuard};

    let env = TestEnv::new("s7-10-offline");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.4.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    let (cat_data, files) = tiny_catalog_data();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}/");
    let catalog = cat_data.with_base_url_for_test(base_url);

    let handle = thread::spawn(move || {
        let mut listener_opt = Some(listener);
        while let Some(ref l) = listener_opt {
            let Ok((mut stream, _)) = l.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => continue,
            });
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                continue;
            }
            let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_string();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            if path == "/comp-min/manifest.json" {
                listener_opt.take();
            }
            if let Some(data) = files.get(&path) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                let _ = stream.write_all(data);
                let _ = stream.flush();
            } else {
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        }
    });

    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    let guard = TestHookGuard::install(true);
    let out = install_with_progress(
        &ctx,
        &exe,
        &InstallOpts {
            allow_downgrade: false,
            model_mode: ModelMode::Full,
            skip_model_download: false,
            edition: None,
            catalog: Some(catalog),
            trust_root: None,
        },
        available_disk_space,
        &br_installer::NoProgress,
    )
    .expect("install with offline mid-set");
    let _ = handle.join();

    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.4.0-dev".to_string(),
            models: ModelsResult::Offline,
        }
    );
    let starts = guard
        .events()
        .iter()
        .filter(|e| **e == TestHookEvent::StartAgent)
        .count();
    assert_eq!(
        starts,
        1,
        "one start after the offline download for completed comp-min: {:?}",
        guard.events()
    );
}

#[test]
fn already_running_does_not_overwrite_last_install_s7_14() {
    let _why = br_testwhy::why!("bddd1bf (S7-14): a refused second Setup overwrote last-install.json; write report only after acquiring SetupLock");
    let env = TestEnv::new("s7-14-lock");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.3.0-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );

    install(&env.ctx, &exe, &InstallOpts::default()).expect("initial install");
    let report_path = DataPaths::updates_dir(&env.ctx.home).join("last-install.json");
    let before = fs::read_to_string(&report_path).expect("read initial report");
    let parsed_before: serde_json::Value = serde_json::from_str(&before).unwrap();
    assert_eq!(parsed_before["exitCode"], 0);

    let lock_name = PipeNames::setup_lock_for(&env.ctx.home);
    let wide: Vec<u16> = lock_name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide is a NUL-terminated UTF-16 mutex name alive across the call.
    let handle =
        unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }.expect("create lock mutex");

    let err = install(&env.ctx, &exe, &InstallOpts::default()).expect_err("must fail AlreadyRunning");
    // SAFETY: handle is an owned mutex handle from CreateMutexW above and is not used again.
    unsafe {
        let _ = CloseHandle(handle);
    }
    assert!(matches!(err, InstallError::AlreadyRunning));

    let after = fs::read_to_string(&report_path).expect("read report after AlreadyRunning");
    assert_eq!(after, before, "AlreadyRunning must not clobber last-install.json");
}

#[test]
fn lite_cli_parses_edition_and_dev_windows_build() {
    let _why = br_testwhy::why!("da5549b (L16): /dev-windows-build= worked outside tests; gate it behind --dev-root and validate /edition= combinations (agents.md 2.4)");
    use br_contracts::Edition;

    let a = parse_args(["/S", "/edition=lite"]).expect("parse /edition=lite");
    assert_eq!(a.edition, Some(Edition::Lite));
    assert_eq!(a.dev_windows_build, None);
    let b = parse_args([
        "/S", "--edition=FULL", "/dev-windows-build=19045", "--dev-root", r"C:\x", "--dev-reg-prefix",
        "T",
    ])
    .expect("parse");
    assert_eq!(b.edition, Some(Edition::Full));
    assert_eq!(b.dev_windows_build, Some(19045));
    let err = parse_args(["/S", "/dev-windows-build=19045"]).expect_err("dev flag alone");
    assert!(err.to_string().contains("--dev-root"), "{err}");
    let c = parse_args(["/S"]).expect("parse no edition");
    assert_eq!(c.edition, None);

    let err = parse_args(["/edition=pro"]).expect_err("bad edition");
    assert!(matches!(err, InstallError::Usage(_)), "{err:?}");
    let err = parse_args(["/uninstall", "/edition=lite"]).expect_err("edition with uninstall");
    assert!(err.to_string().contains("/edition"), "{err}");
    let err = parse_args(["/modify", "/edition=lite"]).expect_err("edition with modify");
    assert!(err.to_string().contains("/edition"), "{err}");
    let err = parse_args(["/dev-windows-build=abc"]).expect_err("bad build");
    assert!(err.to_string().contains("dev-windows-build"), "{err}");
    let err = parse_args(["/dev-windows-build="]).expect_err("empty build");
    assert_eq!(err.exit_code(), exit_code::USAGE);
}

#[test]
fn lite_setup_edition_registry_round_trip_and_unregister() {
    let _why = br_testwhy::why!("documented: Software\\BetterRecall\\SetupEdition stores lite/full, ignores unknown values, and clears on unregister (agents.md 2.4, 3.9)");
    use br_contracts::Edition;
    use br_installer::{read_setup_edition, write_setup_edition};

    let env = TestEnv::new("lite-reg");
    assert_eq!(read_setup_edition(&env.ctx), None);
    write_setup_edition(&env.ctx, Edition::Lite).expect("write lite");
    assert_eq!(read_setup_edition(&env.ctx), Some(Edition::Lite));
    assert_eq!(
        read_reg_sz(&env.ctx.reg_key(APP_SUBKEY), "SetupEdition").unwrap(),
        Some("lite".to_string())
    );
    write_setup_edition(&env.ctx, Edition::Full).expect("write full");
    assert_eq!(read_setup_edition(&env.ctx), Some(Edition::Full));
    write_reg_sz(&env.ctx.reg_key(APP_SUBKEY), "SetupEdition", "pro").unwrap();
    assert_eq!(read_setup_edition(&env.ctx), None);
    write_setup_edition(&env.ctx, Edition::Lite).unwrap();
    unregister(&env.ctx).expect("unregister");
    assert_eq!(read_setup_edition(&env.ctx), None);
}

#[test]
fn models_later_is_handed_over_with_an_edition_change_only() {
    let _why = br_testwhy::why!("F2 0.8.0 Lite sandbox: the app did not know that Setup promised to download nothing after an edition change; it is told, an update or a repeated Setup with the same edition leaves the app's own download alone, and a model choice takes it back");
    use br_contracts::Edition;
    let env = TestEnv::new("models-later");
    let v1 = env.build_installer("v1", b"MZ-STUB-V1", "0.8.0", &[(InstallLayout::AGENT_EXE, b"agent-v1")]);
    let value = || read_reg_sz(&env.ctx.reg_key(APP_SUBKEY), "SetupModelsLater").unwrap();
    let clear = || delete_reg_value(&env.ctx.reg_key(APP_SUBKEY), "SetupModelsLater");
    let run = |mode, edition, skip| {
        install(&env.ctx, &v1, &InstallOpts {
            allow_downgrade: false,
            model_mode: mode,
            skip_model_download: skip,
            edition,
            catalog: None,
            trust_root: None,
        })
        .unwrap();
    };
    run(ModelMode::Later, Some(Edition::Full), false);
    assert_eq!(None, value());
    run(ModelMode::Later, Some(Edition::Lite), false);
    assert_eq!(Some("1".to_string()), value());
    clear();
    run(ModelMode::Later, Some(Edition::Full), true);
    assert_eq!(Some("1".to_string()), value(), "a silent Setup with /edition and the kept 'later'");
    run(ModelMode::Later, Some(Edition::Lite), false);
    clear();
    run(ModelMode::Later, Some(Edition::Lite), false);
    run(ModelMode::Later, None, true);
    run(ModelMode::Minimal, None, true);
    assert_eq!(None, value());
    let empty = br_fetch::Catalog { components: Vec::new(), ..br_fetch::Catalog::embedded().unwrap() };
    install(&env.ctx, &v1, &InstallOpts {
        allow_downgrade: false,
        model_mode: ModelMode::Minimal,
        skip_model_download: false,
        edition: None,
        catalog: Some(empty),
        trust_root: None,
    })
    .unwrap();
    assert_eq!(Some("0".to_string()), value());
}

#[test]
fn setup_theme_is_handed_over_on_a_new_install_only() {
    let _why = br_testwhy::why!("D-8: the theme picked in Setup never reached the app; it is handed over until the app has a settings file, never over an existing one; T1: Setup run again before the first app start lost the pick");
    use br_installer::hand_over_setup_theme;

    let env = TestEnv::new("setup-theme");
    let value = || read_reg_sz(&env.ctx.reg_key(APP_SUBKEY), "SetupTheme").unwrap();
    hand_over_setup_theme(&env.ctx, None).unwrap();
    assert_eq!(value(), None, "nothing picked: the app follows Windows");
    hand_over_setup_theme(&env.ctx, Some(true)).unwrap();
    assert_eq!(value().as_deref(), Some("dark"));
    hand_over_setup_theme(&env.ctx, Some(false)).unwrap();
    assert_eq!(value().as_deref(), Some("light"));

    fs::create_dir_all(&env.ctx.install_dir).unwrap();
    fs::write(env.ctx.install_dir.join(InstallLayout::INSTALL_MARKER), "0.7.0\nab\n3\n").unwrap();
    hand_over_setup_theme(&env.ctx, None).unwrap();
    assert_eq!(value().as_deref(), Some("light"), "Setup again before the app ever started");

    let settings = br_contracts::DataPaths::settings_file(&env.ctx.home);
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "{}").unwrap();
    hand_over_setup_theme(&env.ctx, Some(true)).unwrap();
    assert_eq!(value(), None, "the app has its own theme");
}

struct MappedDll(isize);

impl MappedDll {
    fn new(dll: &Path) -> Self {
        use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW};
        // SAFETY: the path is a NUL-terminated string that lives for the call; the DLL is mapped without running code.
        let module = unsafe {
            LoadLibraryExW(&windows::core::HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_AS_IMAGE_RESOURCE)
        };
        Self(module.expect("map the DLL").0 as isize)
    }
}

impl Drop for MappedDll {
    fn drop(&mut self) {
        // SAFETY: the module was mapped by LoadLibraryExW in new and is freed once.
        unsafe {
            let _ = windows::Win32::Foundation::FreeLibrary(windows::Win32::Foundation::HMODULE(self.0 as *mut _));
        }
    }
}

fn upgrade_with_a_mapped_worker_dll(env: &TestEnv, hold: Option<Duration>) -> Option<MappedDll> {
    let files: &[(&str, &[u8])] = &[(InstallLayout::AGENT_EXE, b"agent")];
    let v1 = env.build_installer("v1", b"MZ-STUB", "0.7.0", files);
    install(&env.ctx, &v1, &InstallOpts::default()).expect("install");
    let dll = env.ctx.install_dir.join(r"worker\worker.dll");
    fs::create_dir_all(dll.parent().unwrap()).unwrap();
    fs::copy(r"C:\Windows\System32\version.dll", &dll).unwrap();
    let mut mapped = Some(MappedDll::new(&dll));
    let v2 = env.build_installer("v2", b"MZ-STUB", "0.7.1", files);
    let done = Arc::new(AtomicBool::new(false));
    let release = hold.map(|time| {
        let (root, mapped, done) = (env.root.clone(), mapped.take(), Arc::clone(&done));
        thread::spawn(move || {
            let limit = Instant::now() + Duration::from_secs(10);
            while !has_prefix_dir(&root, OLD_PREFIX) && !done.load(AtomicOrdering::Acquire) && Instant::now() < limit {
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(time);
            drop(mapped);
        })
    });
    let result = install(&env.ctx, &v2, &InstallOpts::default());
    done.store(true, AtomicOrdering::Release);
    if let Some(release) = release {
        release.join().unwrap();
    }
    result.expect("upgrade");
    mapped
}

#[test]
fn an_upgrade_waits_for_the_files_of_the_ended_worker() {
    let _why = br_testwhy::why!("B10: an upgrade over the running app left .BetterRecall.old-<id>\\worker behind, because the files of the ended worker were still in use for a moment");
    let env = TestEnv::new("b10-wait");
    upgrade_with_a_mapped_worker_dll(&env, Some(Duration::from_millis(1200)));
    assert!(!has_prefix_dir(&env.root, OLD_PREFIX), "the old folder must be gone after the upgrade");
}

#[test]
fn a_leftover_old_folder_is_planned_for_removal_and_foreign_folders_stay() {
    let _why = br_testwhy::why!("B10: a leftover .BetterRecall.old-<id> stayed until the user ran Setup again; Windows removes it at the next sign-in, the next Setup sooner, and only folders with a name that Setup gives");
    let env = TestEnv::new("b10-left");
    let foreign = [format!("{OLD_PREFIX}notes"), format!("{OLD_PREFIX}0011223344556677-copy")];
    for name in &foreign {
        fs::create_dir_all(env.root.join(name)).unwrap();
        fs::write(env.root.join(name).join("mine.txt"), b"x").unwrap();
    }
    let ours = || -> Vec<PathBuf> {
        fs::read_dir(&env.root)
            .unwrap()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(OLD_PREFIX) && !foreign.contains(&name)
            })
            .map(|e| e.path())
            .collect()
    };
    let held = upgrade_with_a_mapped_worker_dll(&env, None);
    let left = ours();
    let [left] = left.as_slice() else { panic!("one leftover expected: {left:?}") };
    let name = left.file_name().unwrap().to_str().unwrap();
    let command = read_reg_sz(&env.ctx.reg_key(RUNONCE_SUBKEY), &br_installer::registry::cleanup_value_name(name)).unwrap();
    assert!(command.is_some_and(|c| c.contains(name)), "removal at the next sign-in");
    drop(held);

    let v3 = env.build_installer("v3", b"MZ-STUB", "0.7.2", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &v3, &InstallOpts::default()).expect("next Setup");
    assert_eq!(ours(), Vec::<PathBuf>::new(), "the next Setup removes the leftover");
    for name in &foreign {
        assert!(env.root.join(name).join("mine.txt").is_file(), "{name} is not ours");
    }
}

fn lite_silent_args(env: &TestEnv, extra: &[&str]) -> br_installer::CliArgs {
    let mut args: Vec<String> = vec![
        "/S".into(),
        "/norun".into(),
        "--dev-root".into(),
        env.root.to_str().unwrap().into(),
        "--dev-reg-prefix".into(),
        env.reg_prefix.clone(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    parse_args(&args).expect("parse args")
}

#[test]
fn lite_silent_install_refuses_old_windows_and_full_on_windows_10() {
    let _why = br_testwhy::why!("documented: silent install refuses Windows <19041 and /edition=full on Windows 10 with UNSUPPORTED_WINDOWS (agents.md 2.4, 3.9)");
    use br_installer::read_setup_edition;

    let env = TestEnv::new("lite-refuse");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.4.2",
        &[(InstallLayout::AGENT_EXE, b"agent-v1")],
    );
    let args = lite_silent_args(&env, &["/dev-windows-build=18363"]);
    let err = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v1)
        .expect_err("refused below 19041");
    assert_eq!(err.exit_code(), exit_code::UNSUPPORTED_WINDOWS);
    assert!(err.to_string().contains("18363"), "{err}");
    assert!(read_install_marker(&env.ctx.install_dir).is_none());
    let log_path = env.ctx.home.join("logs").join("setup.log");
    let log = fs::read_to_string(log_path).unwrap_or_default();
    assert!(log.contains("install refused"), "{log}");

    let args = lite_silent_args(&env, &["/dev-windows-build=19045", "/edition=full"]);
    let err = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v1)
        .expect_err("full refused on 19045");
    assert_eq!(err.exit_code(), exit_code::UNSUPPORTED_WINDOWS);
    assert!(err.to_string().contains("Windows 11"), "{err}");
    assert!(read_install_marker(&env.ctx.install_dir).is_none());

    let args = lite_silent_args(&env, &["/dev-windows-build=19045"]);
    br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v1).expect("lite install");
    assert_eq!(read_setup_edition(&env.ctx), Some(br_contracts::Edition::Lite));
}

#[test]
fn lite_silent_fresh_install_writes_edition_and_upgrade_keeps_it() {
    let _why = br_testwhy::why!("2dd8e86 (M17): reinstall over kept data re-picked edition; fresh install writes SetupEdition and upgrades preserve kept edition");
    use br_contracts::Edition;
    use br_installer::read_setup_edition;

    let env = TestEnv::new("lite-upgrade");
    let v1 = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.4.2",
        &[(InstallLayout::AGENT_EXE, b"agent-v1")],
    );
    let args = lite_silent_args(&env, &["/dev-windows-build=26100", "/edition=lite"]);
    br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v1).expect("fresh lite");
    assert_eq!(read_setup_edition(&env.ctx), Some(Edition::Lite));

    delete_reg_value(&env.ctx.reg_key(APP_SUBKEY), "SetupEdition");
    fs::create_dir_all(&env.ctx.home).unwrap();
    fs::write(
        DataPaths::settings_file(&env.ctx.home),
        r#"{ "inference": { "edition": "lite" } }"#,
    )
    .unwrap();
    assert_eq!(br_installer::edition::installed_edition(&env.ctx), Edition::Lite);

    let v2 = env.build_installer(
        "v2",
        b"MZ-STUB-V2",
        "0.4.3",
        &[(InstallLayout::AGENT_EXE, b"agent-v2")],
    );
    let args = lite_silent_args(&env, &["/dev-windows-build=26100"]);
    br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v2).expect("upgrade");
    assert_eq!(read_setup_edition(&env.ctx), None);
    assert_eq!(br_installer::edition::installed_edition(&env.ctx), Edition::Lite);
    let log_path = env.ctx.home.join("logs").join("setup.log");
    let log = fs::read_to_string(log_path).unwrap_or_default();
    assert!(log.contains("edition=lite kept"), "{log}");

    let args = lite_silent_args(&env, &["/dev-windows-build=26100", "/edition=full"]);
    br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v2).expect("upgrade to full");
    assert_eq!(read_setup_edition(&env.ctx), Some(Edition::Full));
}

fn delete_reg_value(subkey: &str, name: &str) {
    use windows::Win32::System::Registry::{
        HKEY, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };
    let key: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let val: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut hkey = HKEY::default();
    // SAFETY: key and val are NUL-terminated UTF-16 buffers alive across the calls, and hkey is closed before returning.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(val.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

#[test]
fn lite_install_downloads_only_the_lite_set() {
    let _why = br_testwhy::why!("documented: Lite install downloads only Lite model set and skips stage 2 bench by default (7c81578, agents.md 3.9)");
    use br_contracts::Edition;

    let env = TestEnv::new("lite-models");
    let (server, mut cat) = start_tiny_model_server();
    cat.components[0].sets.push("lite".to_string());
    let models_dir = resolve_models_dir(&env.ctx.home);
    let exe = env.build_installer(
        "v1",
        b"MZ-STUB-V1",
        "0.4.2",
        &[(InstallLayout::AGENT_EXE, b"agent-v1")],
    );
    let out = install(
        &env.ctx,
        &exe,
        &InstallOpts {
            model_mode: ModelMode::Full,
            edition: Some(Edition::Lite),
            catalog: Some(cat.clone()),
            ..Default::default()
        },
    )
    .expect("lite install");
    assert_eq!(
        out,
        Outcome::Installed {
            version: "0.4.2".to_string(),
            models: ModelsResult::Complete,
        }
    );
    assert!(models_dir.join("comp-min").join("manifest.json").is_file());
    assert!(
        !models_dir.join("comp-full").exists(),
        "a Full-only model was downloaded in Lite"
    );
    assert!(
        server.requests().iter().all(|r| !r.contains("comp-full")),
        "{:?}",
        server.requests()
    );
    assert_eq!(read_model_mode(&env.ctx), Some(ModelMode::Full));
    assert_eq!(br_installer::read_setup_edition(&env.ctx), Some(Edition::Lite));
    let log_path = env.ctx.home.join("logs").join("setup.log");
    let log = fs::read_to_string(log_path).unwrap_or_default();
    assert!(
        !log.contains("hwcheck stage 2"),
        "Setup runs no model bench by default: {log}"
    );
}

#[test]
fn uninstall_delete_data_keep_models_keeps_only_models() {
    let _why = br_testwhy::why!("094986a: /deletedata /keepmodels removes history, keyframes, and settings while preserving downloaded models (agents.md 3.9)");
    let env = TestEnv::new("keep-models");
    let home = env.ctx.home.clone();
    let models = DataPaths::models_dir(&home, &br_contracts::Settings::default());
    fs::create_dir_all(models.join("ocr")).unwrap();
    fs::write(models.join("ocr").join("model.onnx"), b"weights").unwrap();
    fs::create_dir_all(home.join("keyframes")).unwrap();
    fs::write(home.join("keyframes").join("2026-12.db"), b"x").unwrap();
    fs::write(DataPaths::store_db(&home), b"db").unwrap();
    fs::write(DataPaths::settings_file(&home), b"{}").unwrap();

    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.4.3-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let out = uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            keep_models: true,
            trust_root: None,
        },
    )
    .expect("uninstall keep models");
    assert_eq!(
        out,
        Outcome::Uninstalled {
            reboot_required: false,
            data_folder_kept: None,
            models_kept: Some(models.clone()),
            data_kept: None,
            data_left: Default::default(),
        }
    );
    assert!(models.join("ocr").join("model.onnx").is_file(), "models stay");
    assert!(!home.join("keyframes").exists());
    assert!(!DataPaths::store_db(&home).exists());
    assert!(!DataPaths::settings_file(&home).exists());
}

#[test]
fn keeping_models_elsewhere_leaves_no_state_files_of_the_app_in_the_data_folder() {
    let _why = br_testwhy::why!("r5 uninstaller 2: with the models in another folder, home\\models with selection.json and selection.lock stayed and Setup called them files that BetterRecall did not create; the app's own state files go, a file of the user stays and is named");
    for foreign in [false, true] {
        let env = TestEnv::new("keep-models-elsewhere");
        let home = env.ctx.home.clone();
        let models = env.root.join("mnew");
        fs::create_dir_all(models.join("ocr")).unwrap();
        fs::write(models.join("ocr").join("model.onnx"), b"weights").unwrap();
        let exe = env.build_installer("setup", b"MZ-STUB", "0.4.3-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
        install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
        let settings = serde_json::json!({ "inference": { "modelDir": models } });
        fs::write(DataPaths::settings_file(&home), settings.to_string()).unwrap();
        let old = home.join("models");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("selection.json"), br#"{"excludeComponents":[],"excludeFiles":{}}"#).unwrap();
        fs::write(old.join("selection.lock"), b"").unwrap();
        if foreign {
            fs::write(old.join("notes.txt"), b"mine").unwrap();
        }
        let out = uninstall(&env.ctx, &UninstallOpts { delete_data: true, keep_models: true, trust_root: None }).expect("uninstall");
        let Outcome::Uninstalled { data_folder_kept, models_kept, .. } = out else { panic!("{out:?}") };
        assert_eq!(Some(models.clone()), models_kept);
        assert!(models.join("ocr").join("model.onnx").is_file());
        assert_eq!(foreign.then(|| home.clone()), data_folder_kept);
        assert_eq!(foreign, old.join("notes.txt").is_file());
        assert!(!old.join("selection.json").exists() && !old.join("selection.lock").exists());
        assert_eq!(foreign, home.exists());
    }
}

#[test]
fn sweep_home_removes_all_but_the_kept_models() {
    let _why = br_testwhy::why!("094986a: default-home sweep removes all BetterRecall files and folders except the kept models directory (agents.md 3.9)");
    use br_installer::install::{home_has_other_than, sweep_home};
    let env = TestEnv::new("sweep-home");
    let home = env.ctx.home.clone();
    let keep = home.join("data").join("models");
    fs::create_dir_all(keep.join("asr")).unwrap();
    fs::write(keep.join("asr").join("w.bin"), b"w").unwrap();
    fs::create_dir_all(home.join("data").join("other")).unwrap();
    fs::write(home.join("data").join("stray.txt"), b"s").unwrap();
    fs::create_dir_all(home.join("logs")).unwrap();
    fs::write(home.join("unknown.bin"), b"u").unwrap();
    assert!(home_has_other_than(&home, Some(&keep)));

    sweep_home(&home, Some(&keep)).expect("sweep with keep");
    assert!(keep.join("asr").join("w.bin").is_file());
    assert!(!home.join("logs").exists());
    assert!(!home.join("unknown.bin").exists());
    assert!(!home.join("data").join("other").exists());
    assert!(!home.join("data").join("stray.txt").exists());
    assert!(!home_has_other_than(&home, Some(&keep)), "only the models are left");

    sweep_home(&home, None).expect("sweep all");
    assert!(!home.exists());
    assert!(!home_has_other_than(&home, None));
}

#[test]
fn uninstall_removes_shell_traces_and_the_whole_app_key() {
    let _why = br_testwhy::why!("094986a: uninstall left MuiCache, NotifyIcon, StartupApproved, and extra app values; remove all BetterRecall traces (PRIVACY registry.rs:184)");
    use br_installer::registry::{NOTIFY_ICON_SUBKEY, STARTUP_APPROVED_RUN_SUBKEY, TRACE_VALUE_SUBKEYS};
    let env = TestEnv::new("traces");
    let exe = env.build_installer(
        "setup",
        b"MZ-STUB",
        "0.4.3-dev",
        &[(InstallLayout::AGENT_EXE, b"agent")],
    );
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");

    let ours = format!(
        "{}\\app-0.4.3\\br-ui.exe.FriendlyAppName",
        env.ctx.install_dir.display()
    );
    let setup = r"C:\Users\x\Downloads\BetterRecall-Setup-0.4.3-Prerelease.exe";
    let other = r"C:\Program Files\Other\other.exe";
    let mui = env.ctx.reg_key(TRACE_VALUE_SUBKEYS[0]);
    for name in [ours.as_str(), setup, other] {
        write_reg_sz(&mui, name, "x").unwrap();
    }
    let icon_ours = env.ctx.reg_key(&format!("{NOTIFY_ICON_SUBKEY}\\1"));
    let icon_other = env.ctx.reg_key(&format!("{NOTIFY_ICON_SUBKEY}\\2"));
    let agent_path = format!("{}\\app-0.4.3\\br-agent.exe", env.ctx.install_dir.display());
    write_reg_sz(&icon_ours, "ExecutablePath", &agent_path).unwrap();
    write_reg_sz(&icon_other, "ExecutablePath", other).unwrap();
    let app_key = env.ctx.reg_key(APP_SUBKEY);
    write_reg_sz(&app_key, "SomethingLater", "x").unwrap();
    let approved = env.ctx.reg_key(STARTUP_APPROVED_RUN_SUBKEY);
    write_reg_sz(&approved, "BetterRecall", "x").unwrap();
    write_reg_sz(&approved, "Other", "x").unwrap();

    uninstall(&env.ctx, &UninstallOpts::default()).expect("uninstall");

    assert_eq!(read_reg_sz(&mui, &ours).unwrap(), None);
    assert_eq!(read_reg_sz(&mui, setup).unwrap(), None);
    assert_eq!(read_reg_sz(&mui, other).unwrap().as_deref(), Some("x"));
    assert_eq!(read_reg_sz(&icon_ours, "ExecutablePath").unwrap(), None);
    assert_eq!(read_reg_sz(&icon_other, "ExecutablePath").unwrap().as_deref(), Some(other));
    assert_eq!(read_reg_sz(&app_key, "SomethingLater").unwrap(), None);
    assert_eq!(read_reg_sz(&approved, "BetterRecall").unwrap(), None);
    assert_eq!(read_reg_sz(&approved, "Other").unwrap().as_deref(), Some("x"));
}

#[test]
fn shell_trace_matching() {
    let _why = br_testwhy::why!("094986a: shell trace matching must remove only BetterRecall install/Setup/uninstall entries without touching unrelated or prefix-colliding paths (PRIVACY registry.rs:184)");
    use br_installer::registry::is_trace_of;
    let dir = Path::new(r"C:\Users\x\AppData\Local\Programs\BetterRecall");
    let lad = Path::new(r"C:\Users\x\AppData\Local");
    assert!(is_trace_of(r"c:\users\X\appdata\local\programs\betterrecall\app-1\br-ui.exe", dir, lad));
    assert!(is_trace_of(
        r"{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}\Programs\BetterRecall\app-1\br-agent.exe",
        dir,
        lad
    ));
    assert!(is_trace_of(r"D:\dl\BetterRecall-Setup-0.4.3.exe.ApplicationCompany", dir, lad));
    assert!(is_trace_of(r"C:\Temp\BetterRecall-uninstall-42.exe", dir, lad));
    assert!(!is_trace_of(r"C:\Users\x\AppData\Local\Programs\BetterRecallOther\a.exe", dir, lad));
    assert!(!is_trace_of(r"C:\Users\x\AppData\Local\Programs\BetterRecall", dir, lad));
    assert!(!is_trace_of(r"C:\Tools\BetterRecall-notes.txt", dir, lad));
}

#[test]
fn install_in_another_folder_is_upgraded_and_removed_there() {
    let _why = br_testwhy::why!("0.7.0 hand test round 1: Setup only looked in the default folder, so an install in another folder got a second copy; the registered folder is used when it holds only BetterRecall");
    let mut env = TestEnv::new("other-dir");
    let default_dir = env.ctx.install_dir.clone();
    let other = env.root.join("Apps").join("My BetterRecall");
    env.ctx.install_dir = other.clone();
    let v1 = env.build_installer("v1", b"MZ-STUB-V1", "0.6.1", &[(InstallLayout::AGENT_EXE, b"agent-v1")]);
    let args = lite_silent_args(&env, &["/dev-windows-build=26100"]);
    br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &v1).expect("install");

    let args = lite_silent_args(&env, &["/dev-windows-build=26100"]);
    let ctx = br_installer::cli::build_ctx(&args).expect("ctx");
    assert_eq!(ctx.install_dir, other);
    let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.7.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
    br_installer::cli::dispatch_silent_for_exe(&ctx, &args, &v2).expect("upgrade");
    assert_eq!(read_install_marker(&other).map(|m| m.version), Some("0.7.0".to_string()));
    assert!(!default_dir.exists());

    for i in 0..30 {
        fs::write(other.join(format!("mine-{i}.txt")), b"x").unwrap();
    }
    let mixed = br_installer::cli::build_ctx(&args).expect("ctx");
    assert_eq!(mixed.install_dir, default_dir, "a folder with other files must not be replaced");
    for i in 0..30 {
        fs::remove_file(other.join(format!("mine-{i}.txt"))).unwrap();
    }

    uninstall(&ctx, &UninstallOpts::default()).expect("uninstall");
    assert!(!other.exists());
}

#[test]
fn a_damaged_download_outside_the_install_folder_stays_an_install() {
    let _why = br_testwhy::why!("C9 a truncated Setup download opened the Modify wizard or silently succeeded; only the copy in the install folder defaults to Modify");
    use br_installer::cli::installed_copy_modifies;
    let env = TestEnv::new("c9-truncated");
    let exe = env.root.join("Downloads").join("BetterRecall-Setup.exe");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, b"MZ cut off").unwrap();
    let args = installed_copy_modifies(
        parse_args(["/S"]).unwrap(),
        Some(&exe),
        std::slice::from_ref(&env.ctx.install_dir),
    );
    assert_eq!(Action::Install, args.action);
    let err = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, &exe).expect_err("damaged file");
    assert!(matches!(err, InstallError::Payload(_)), "{err:?}");
}

#[test]
fn an_open_window_comes_back_after_install_and_modify() {
    let _why = br_testwhy::why!("E16 the window closed for an update or Modify stayed closed when only the pre-release part of the version changed; Setup reopens it after the agent restart");
    use br_installer::{TestHookEvent, TestHookGuard};
    use windows::Win32::System::Threading::CreateEventW;
    let env = TestEnv::new("e16-window");
    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    let exe = env.build_installer("setup", b"MZ-STUB", "0.7.1-beta", &[(InstallLayout::AGENT_EXE, b"agent")]);
    let (_server, catalog) = start_tiny_model_server();
    let with_models = InstallOpts {
        model_mode: ModelMode::Minimal,
        catalog: Some(catalog.clone()),
        ..Default::default()
    };
    let starts = |g: &TestHookGuard| {
        let mut e = g.events();
        e.retain(|e| matches!(e, TestHookEvent::StartAgent | TestHookEvent::StartUi));
        e
    };
    let agent_then_window = vec![TestHookEvent::StartAgent, TestHookEvent::StartUi];

    for opts in [InstallOpts::default(), with_models] {
        let guard = TestHookGuard::install(true);
        install(&ctx, &exe, &opts).expect("install, window closed");
        assert_eq!(vec![TestHookEvent::StartAgent], starts(&guard));
        drop(guard);
        let guard = TestHookGuard::install(true);
        guard.pretend_ui_was_open();
        install(&ctx, &exe, &opts).expect("install, window open");
        assert_eq!(agent_then_window, starts(&guard));
    }

    let models_dir = resolve_models_dir(&ctx.home);
    fs::remove_dir_all(models_dir.join("comp-min")).unwrap();
    fs::create_dir_all(models_dir.join("comp-full")).unwrap();
    br_installer::write_model_mode(&ctx, ModelMode::Full).unwrap();
    let ev_name: Vec<u16> = PipeNames::agent_quit_event_for(&ctx.home).encode_utf16().chain(Some(0)).collect();
    // SAFETY: ev_name is a NUL-terminated UTF-16 event name alive across the call.
    let ev = unsafe { CreateEventW(None, true, false, PCWSTR(ev_name.as_ptr())) }.expect("quit event");
    let guard = TestHookGuard::install(true);
    guard.pretend_ui_was_open();
    modify_with_progress(
        &ctx,
        &ModifyOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog),
            trust_root: None,
        },
        &br_installer::NoProgress,
    )
    .expect("modify");
    // SAFETY: ev is an owned event handle from CreateEventW above and is not used after closing.
    unsafe {
        let _ = CloseHandle(ev);
    }
    assert_eq!(agent_then_window, starts(&guard));
}

fn uninstall_everything(env: &TestEnv, settings: serde_json::Value) -> Outcome {
    fs::create_dir_all(&env.ctx.home).unwrap();
    fs::write(DataPaths::settings_file(&env.ctx.home), settings.to_string()).unwrap();
    let exe = env.build_installer("setup", b"MZ-STUB", "0.7.1-beta", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            ..Default::default()
        },
    )
    .expect("uninstall")
}

#[test]
fn data_kept_by_an_uninstall_is_deleted_without_the_app_w2() {
    let _why = br_testwhy::why!("PRIVACY / W2: data kept by an uninstall could not be deleted with Setup; Setup sees it and the same delete works while no app is installed");
    let env = TestEnv::new("data-only");
    assert!(!br_installer::edition::only_data_left(&env.ctx));
    fs::create_dir_all(&env.ctx.home).unwrap();
    fs::write(DataPaths::settings_file(&env.ctx.home), "{}").unwrap();
    fs::write(DataPaths::store_db(&env.ctx.home), b"rows").unwrap();
    assert!(br_installer::edition::only_data_left(&env.ctx));
    let opts = UninstallOpts { delete_data: true, ..Default::default() };
    let Outcome::Uninstalled { data_left, .. } = uninstall(&env.ctx, &opts).expect("delete") else {
        panic!("not an uninstall")
    };
    assert!(data_left.is_empty(), "{data_left:?}");
    assert!(!DataPaths::store_db(&env.ctx.home).exists());
    assert!(!br_installer::edition::only_data_left(&env.ctx));
}

#[test]
fn an_installed_app_is_never_taken_for_data_only_w2() {
    let _why = br_testwhy::why!("PRIVACY / W2 review M2: the offer to delete only data looked at the marker of the default folder, so an app in another folder with other files, or one with a damaged marker, was called not installed and lost its data and registration");
    let env = TestEnv::new("not-data-only");
    fs::create_dir_all(&env.ctx.home).unwrap();
    fs::write(DataPaths::settings_file(&env.ctx.home), "{}").unwrap();
    assert!(br_installer::edition::only_data_left(&env.ctx));
    fs::create_dir_all(&env.ctx.install_dir).unwrap();
    assert!(!br_installer::edition::only_data_left(&env.ctx), "a folder without a readable marker");
    fs::remove_dir(&env.ctx.install_dir).unwrap();

    let other = env.root.join("tools");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("other.txt"), "x").unwrap();
    let mut at_other = env.ctx.clone();
    at_other.install_dir = other.clone();
    br_installer::registry::register(&at_other, "0.8.0").unwrap();
    assert!(br_installer::edition::only_data_left(&env.ctx), "a registration without the app");
    fs::write(other.join(InstallLayout::AGENT_EXE), b"agent").unwrap();
    assert!(!br_installer::edition::only_data_left(&env.ctx), "an app in another folder");
}

#[test]
fn delete_everything_clears_replays_in_a_folder_used_earlier() {
    let _why = br_testwhy::why!("R3 uninstall with data removal missed clips in a replay folder used before the setting changed; it reads the remembered folders");
    let env = TestEnv::new("r3-old-replays");
    let (old, new) = (env.root.join("old"), env.root.join("new"));
    for d in [&old, &new, &env.ctx.home] {
        fs::create_dir_all(d).unwrap();
    }
    br_contracts::replay_folders::remember(&env.ctx.home, &old.to_string_lossy()).unwrap();
    fs::write(old.join("20261212T101112345Z.mp4"), b"clip").unwrap();
    fs::write(old.join("holiday.mp4"), b"mine").unwrap();
    uninstall_everything(&env, serde_json::json!({"replay": {"exportDir": new.to_string_lossy()}}));
    assert!(!old.join("20261212T101112345Z.mp4").exists());
    assert!(old.join("holiday.mp4").exists());
    assert!(!env.ctx.home.exists());
}

fn put_sized(path: &Path, size: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    File::create(path).unwrap().set_len(size).unwrap();
}

fn kept_models(out: &Outcome) -> Option<PathBuf> {
    match out {
        Outcome::Uninstalled { models_kept, .. } => models_kept.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn delete_everything_clears_only_our_models_in_a_custom_folder() {
    let _why = br_testwhy::why!("C10 Delete everything silently left the models in a folder outside the data folder; listed model files go, anything else stays and the folder is named");
    let cat = Catalog::embedded().unwrap();
    let fill = |dir: &Path, id: &str| {
        for f in &cat.component(id).unwrap().files {
            put_sized(&dir.join(id).join(&f.path), if f.size > 1 << 20 { 0 } else { f.size });
        }
    };
    let setup = |label: &str| {
        let env = TestEnv::new(label);
        let dir = env.root.join("my models");
        let listed: Vec<_> = cat
            .component("ocr")
            .unwrap()
            .files
            .iter()
            .filter(|f| f.path != "manifest.json" && f.size > 1 << 20)
            .map(|f| serde_json::json!({"file": f.path, "size": 0}))
            .chain(Some(serde_json::json!({"file": "../../outside.txt", "size": 4})))
            .collect();
        fill(&dir, "ocr");
        fs::write(dir.join("ocr").join("manifest.json"), serde_json::json!({"files": listed}).to_string()).unwrap();
        fs::write(env.root.join("outside.txt"), b"mine").unwrap();
        fs::write(dir.join(br_fetch::SELECTION_FILE), br#"{"excludeComponents":[],"excludeFiles":{},"includeFiles":{}}"#).unwrap();
        fs::write(dir.join(br_fetch::DOWNLOAD_LOCK_FILE), b"").unwrap();
        (env, dir)
    };
    let settings = |dir: &Path| serde_json::json!({"inference": {"modelDir": dir.to_string_lossy()}});

    let (env, dir) = setup("c10-clean");
    let out = uninstall_everything(&env, settings(&dir));
    assert_eq!(None, kept_models(&out));
    assert!(!dir.exists(), "only BetterRecall files were in it");
    assert!(env.root.join("outside.txt").exists());

    let (env, dir) = setup("c10-other-files");
    fs::write(dir.join("notes.txt"), b"mine").unwrap();
    let out = uninstall_everything(&env, settings(&dir));
    assert_eq!(None, kept_models(&out));
    assert!(dir.join("notes.txt").exists() && !dir.join("ocr").exists());
    assert!(!dir.join(br_fetch::SELECTION_FILE).exists());

    let (env, dir) = setup("c10-mixed");
    fs::write(dir.join("ocr").join("mine.txt"), b"mine").unwrap();
    let out = uninstall_everything(&env, settings(&dir));
    assert_eq!(Some(dir.clone()), kept_models(&out));
    assert_eq!(1, fs::read_dir(dir.join("ocr")).unwrap().count());

    let (env, dir) = setup("c10-link");
    let target = env.root.join("target");
    fill(&target, "ner");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(dir.join("ner"))
        .arg(target.join("ner"))
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .unwrap();
    assert!(made.status.success());
    let before = fs::read_dir(target.join("ner")).unwrap().count();
    let out = uninstall_everything(&env, settings(&dir));
    assert_eq!(Some(dir.clone()), kept_models(&out));
    assert_eq!(before, fs::read_dir(target.join("ner")).unwrap().count());

    let env = TestEnv::new("c10-not-ours");
    let dir = env.root.join("my models");
    for f in ["LICENSE", "manifest.json", "det.onnx.part.txt"] {
        put_sized(&dir.join("ocr").join(f), 3);
    }
    let out = uninstall_everything(&env, settings(&dir));
    assert_eq!(Some(dir.clone()), kept_models(&out));
    assert_eq!(3, fs::read_dir(dir.join("ocr")).unwrap().count(), "same names, other files");
}

#[test]
fn setup_loads_its_dlls_from_system32_only() {
    let _why = br_testwhy::why!("0.8.0 M1 build: the linker ignored /DEPENDENTLOAD (LNK4044), so a planted dwmapi.dll next to Setup in Downloads was loaded; /DEPENDENTLOADFLAG:0x800 limits imports to System32");
    let pe = std::fs::read(env!("CARGO_BIN_EXE_br-installer")).unwrap();
    let u16_at = |o: usize| u16::from_le_bytes(pe[o..o + 2].try_into().unwrap());
    let u32_at = |o: usize| u32::from_le_bytes(pe[o..o + 4].try_into().unwrap()) as usize;
    let coff = u32_at(0x3c) + 4;
    let optional = coff + 20;
    assert_eq!(0x20b, u16_at(optional));
    let load_config = u32_at(optional + 112 + 10 * 8);
    let sections = optional + u16_at(coff + 16) as usize;
    let at = (0..u16_at(coff + 2) as usize)
        .map(|i| sections + i * 40)
        .find(|&s| (u32_at(s + 12)..u32_at(s + 12) + u32_at(s + 16)).contains(&load_config))
        .map(|s| load_config - u32_at(s + 12) + u32_at(s + 20))
        .expect("load config section");
    assert_eq!(0x800, u16_at(at + 78));
}

#[test]
fn uninstall_removes_old_and_staging_folders_of_earlier_setups() {
    let _why = br_testwhy::why!("s21 I6: an old install folder kept because betterrecall.exe ran in a terminal during an update, or staging of a stopped Setup, was still there after a later uninstall");
    let env = TestEnv::new("i6-leftovers");
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let old = env.root.join(format!("{OLD_PREFIX}0011223344556677"));
    let staging = env.root.join(format!("{STAGING_PREFIX}4294967294"));
    let other = env.root.join("other app");
    for dir in [&old, &staging, &other] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("a.exe"), b"x").unwrap();
    }
    uninstall(&env.ctx, &UninstallOpts::default()).expect("uninstall");
    assert!(!old.exists() && !staging.exists());
    assert!(other.join("a.exe").is_file());
}

#[test]
fn uninstall_waits_for_a_file_that_is_freed_soon_instead_of_asking_for_a_restart() {
    let _why = br_testwhy::why!("r5 uninstaller 1: a file in the old install folder that another process held for a moment made Uninstall Complete ask for a restart, the folder was gone seconds later; the removal is tried again before a restart is planned");
    let env = TestEnv::new("r5-uninst-wait");
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let old = env.root.join(format!("{OLD_PREFIX}0011223344556677"));
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("a.exe"), b"x").unwrap();
    let held = OpenOptions::new().read(true).share_mode(1).open(old.join("a.exe")).expect("hold a.exe");
    let holder = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        drop(held);
    });
    let out = uninstall(&env.ctx, &UninstallOpts::default()).expect("uninstall");
    holder.join().unwrap();
    assert!(matches!(out, Outcome::Uninstalled { reboot_required: false, .. }), "{out:?}");
    assert!(!old.exists());
    let planned = read_reg_sz(&env.ctx.reg_key(RUNONCE_SUBKEY), &format!("{CLEANUP_VALUE_NAME}.0011223344556677"));
    assert!(!matches!(planned, Ok(Some(_))), "nothing is planned for the next sign-in");
}

#[test]
fn install_that_cannot_take_the_setup_mutex_leaves_no_staging_folder() {
    let _why = br_testwhy::why!("s21 I10: an error between extraction and the swap returned without removing the staging folder, up to a full install in size");
    let env = TestEnv::new("i10-staging");
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    let name: Vec<u16> = PipeNames::setup_mutex_for(&env.ctx.home).encode_utf16().chain(Some(0)).collect();
    // SAFETY: name is a NUL-terminated UTF-16 mutex name alive across the call.
    let held = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.expect("setup mutex");
    let err = install(&env.ctx, &exe, &InstallOpts::default()).expect_err("mutex is held");
    assert_eq!(err.exit_code(), exit_code::ALREADY_RUNNING);
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));
    // SAFETY: held is the handle from CreateMutexW above and is closed once.
    unsafe {
        let _ = CloseHandle(held);
    }
}

#[test]
fn setup_puts_the_old_install_back_after_a_stop_between_the_two_renames() {
    let _why = br_testwhy::why!("s21 I7: power loss between the two renames of an upgrade left no install folder, the next Setup deleted the only copy and accepted an older version");
    use br_installer::install::restore_interrupted_install;
    let env = TestEnv::new("i7-restore");
    let files: &[(&str, &[u8])] = &[(InstallLayout::AGENT_EXE, b"agent"), ("ui/a.dll", b"dll")];
    let exe = env.build_installer("s1", b"MZ-STUB", "0.9.0", files);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let dir = &env.ctx.install_dir;
    assert!(!restore_interrupted_install(&env.ctx), "an install that is there stays");
    let old = env.root.join(format!("{OLD_PREFIX}0011223344556677"));
    fs::rename(dir, &old).unwrap();

    let dll = old.join("ui").join("a.dll");
    fs::remove_file(&dll).unwrap();
    assert!(!restore_interrupted_install(&env.ctx), "a partly deleted folder is not put back");
    fs::write(&dll, b"dll").unwrap();

    assert!(restore_interrupted_install(&env.ctx));
    assert!(dir.join(InstallLayout::AGENT_EXE).is_file() && !old.exists());
    let older = env.build_installer("s2", b"MZ-STUB", "0.8.0", files);
    let err = install(&env.ctx, &older, &InstallOpts::default()).expect_err("older Setup");
    assert_eq!(err.exit_code(), exit_code::DOWNGRADE);

    fs::rename(dir, &old).unwrap();
    unregister(&env.ctx).expect("unregister");
    assert!(!restore_interrupted_install(&env.ctx), "an uninstalled copy is not put back");
    assert!(old.is_dir() && !dir.exists());
}

#[test]
fn every_stuck_old_folder_gets_its_own_cleanup_after_a_restart() {
    let _why = br_testwhy::why!("s21 R6: RunOnce had one value name, so with two stuck old folders only the last was removed after the promised restart");
    let env = TestEnv::new("r6-runonce");
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
    let ids = ["0011223344556677", "8899aabbccddeeff"];
    let _held: Vec<fs::File> = ids
        .iter()
        .map(|id| {
            let dir = env.root.join(format!("{OLD_PREFIX}{id}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("open.exe"), b"x").unwrap();
            OpenOptions::new().read(true).share_mode(1).open(dir.join("open.exe")).unwrap()
        })
        .collect();
    let out = uninstall(&env.ctx, &UninstallOpts::default()).expect("uninstall");
    assert!(matches!(out, Outcome::Uninstalled { reboot_required: true, .. }), "{out:?}");
    for id in ids {
        let command = read_reg_sz(&env.ctx.reg_key(RUNONCE_SUBKEY), &format!("{CLEANUP_VALUE_NAME}.{id}")).unwrap();
        assert!(command.is_some_and(|c| c.contains(id)), "{id}");
    }
}

#[test]
fn an_interrupted_upgrade_outside_the_default_folder_is_put_back() {
    let _why = br_testwhy::why!("s21 R7: the restore after a stop between the two renames looked only at the default folder, so an install registered elsewhere stayed lost");
    use br_installer::install::restore_interrupted_install;
    let env = TestEnv::new("r7-restore");
    let mut ctx = env.ctx.clone();
    ctx.install_dir = env.root.join("apps").join("BetterRecall");
    let exe = env.build_installer("s1", b"MZ-STUB", "0.9.0", &[(InstallLayout::AGENT_EXE, b"agent"), ("a.dll", b"dll")]);
    install(&ctx, &exe, &InstallOpts::default()).expect("install");
    let old = env.root.join("apps").join(format!("{OLD_PREFIX}0011223344556677"));
    fs::rename(&ctx.install_dir, &old).unwrap();
    let mut fresh = env.ctx.clone();
    fresh.use_registered_dir();
    assert_eq!(fresh.install_dir, env.ctx.install_dir);

    fs::remove_file(old.join("a.dll")).unwrap();
    assert!(!restore_interrupted_install(&fresh), "a partly deleted folder is not put back");
    fs::write(old.join("a.dll"), b"dll").unwrap();
    assert!(restore_interrupted_install(&fresh));
    fresh.use_registered_dir();
    assert_eq!(fresh.install_dir, ctx.install_dir);
}

#[test]
fn an_install_folder_behind_a_link_keeps_the_link_i9() {
    let _why = br_testwhy::why!("I9: when the install folder was a link to another drive, an upgrade put a real folder in its place and left the old files behind; the folder behind the link is upgraded and removed, unless it holds other files");
    let env = TestEnv::new("i9-link");
    let link = env.ctx.install_dir.clone();
    let far = env.root.join("far").join("BetterRecall");
    fs::create_dir_all(&far).unwrap();
    make_junction(&link, &far);
    fs::remove_dir(&far).unwrap();
    let args = lite_silent_args(&env, &["/dev-windows-build=26100"]);
    let ctx = || br_installer::cli::build_ctx(&args).expect("ctx");
    for version in ["0.7.0", "0.8.0"] {
        let exe = env.build_installer(version, b"MZ-STUB", version, &[(InstallLayout::AGENT_EXE, version.as_bytes())]);
        br_installer::cli::dispatch_silent_for_exe(&ctx(), &args, &exe).expect("install");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(read_install_marker(&far).map(|m| m.version), Some(version.to_string()));
    }
    for i in 0..30 {
        fs::write(far.join(format!("mine-{i}.txt")), b"x").unwrap();
    }
    assert_eq!(ctx().install_dir, link, "other files stay");
    for i in 0..30 {
        fs::remove_file(far.join(format!("mine-{i}.txt"))).unwrap();
    }
    uninstall(&ctx(), &UninstallOpts::default()).expect("uninstall");
    assert!(!far.exists());
}

#[test]
fn an_install_folder_link_to_an_empty_folder_is_followed_i9() {
    let _why = br_testwhy::why!("I9 review L3: a link to a folder that exists and is empty was replaced by a real folder; an empty target is used, one with a foreign file is not");
    let env = TestEnv::new("i9-empty");
    let link = env.ctx.install_dir.clone();
    let far = env.root.join("far").join("BetterRecall");
    fs::create_dir_all(&far).unwrap();
    make_junction(&link, &far);
    let args = lite_silent_args(&env, &["/dev-windows-build=26100"]);
    let ctx = || br_installer::cli::build_ctx(&args).expect("ctx");
    fs::write(far.join("mine.txt"), b"x").unwrap();
    assert_eq!(link, ctx().install_dir);
    fs::remove_file(far.join("mine.txt")).unwrap();
    let exe = env.build_installer("setup", b"MZ-STUB", "0.8.0", &[(InstallLayout::AGENT_EXE, b"agent")]);
    br_installer::cli::dispatch_silent_for_exe(&ctx(), &args, &exe).expect("install");
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(read_install_marker(&far).is_some());
}

fn hold_open(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new().read(true).share_mode(1).open(path).expect("hold file open")
}

fn make_junction(link: &Path, target: &Path) {
    let out = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("mklink");
    assert!(out.status.success(), "{out:?}");
}

fn write_file(path: &Path) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create folder");
    fs::write(path, b"x").expect("write file");
}

fn install_plain(env: &TestEnv) {
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    install(&env.ctx, &exe, &InstallOpts::default()).expect("install");
}

fn delete_everything(env: &TestEnv) -> Result<Outcome, InstallError> {
    uninstall(
        &env.ctx,
        &UninstallOpts {
            delete_data: true,
            ..Default::default()
        },
    )
}

fn deleted_except(data_left: Vec<PathBuf>) -> Outcome {
    Outcome::Uninstalled {
        reboot_required: false,
        data_folder_kept: None,
        models_kept: None,
        data_kept: None,
        data_left: DataLeft {
            files: data_left,
            ..Default::default()
        },
    }
}

fn deleted_except_folders(folders: Vec<PathBuf>) -> Outcome {
    Outcome::Uninstalled {
        reboot_required: false,
        data_folder_kept: None,
        models_kept: None,
        data_kept: None,
        data_left: DataLeft {
            folders,
            ..Default::default()
        },
    }
}

fn dead_junction(link: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target");
    make_junction(link, target);
    fs::remove_dir_all(target).expect("remove target");
}

const CLIP: &str = "20261212T101112345Z.mp4";

#[test]
fn delete_everything_names_the_folder_with_exported_videos() {
    let _why = br_testwhy::why!("r2-p25-01: after a replay was played or exported as a video, the last page of Uninstall did not say that the readable video is still in the chosen folder; the folder is noted at the export and named, and Setup still counts as successful");
    use br_installer::wizard::model::format_finish_outcome;
    let env = TestEnv::new("p25-01-exports");
    let home = env.ctx.home.clone();
    let videos = env.root.join("Videos of a user with a long folder name");
    let emptied = env.root.join("Emptied");
    write_file(&home.join("store.db"));
    write_file(&videos.join("My clip.mp4"));
    fs::create_dir_all(&emptied).unwrap();
    for dir in [&videos, &videos, &emptied] {
        br_contracts::export_folders::remember(&home, dir).unwrap();
    }
    install_plain(&env);
    let out = delete_everything(&env).expect("uninstall");
    let Outcome::Uninstalled { data_left, .. } = &out else { panic!("{out:?}") };
    assert!(data_left.is_empty(), "an exported video is not data that could not be deleted");
    let detail = format_finish_outcome(Action::Uninstall, &out).detail;
    assert!(detail.contains(&videos.display().to_string()), "{detail}");
    assert!(!detail.contains(&emptied.display().to_string()), "{detail}");
    assert!(videos.join("My clip.mp4").exists());
    assert!(!home.join("export-folders.json").exists());
}

#[test]
fn delete_everything_goes_on_after_an_open_clip_and_names_it() {
    let _why = br_testwhy::why!("s21 I1: one open clip stopped Delete everything, so all other clips, gate rules, models and the TPM key stayed after the program was gone; every item is tried and the rest is named");
    use br_installer::wizard::model::format_finish_outcome;
    use br_installer::{TestHookEvent, TestHookGuard};
    let env = TestEnv::new("i1-open-clip");
    let home = env.ctx.home.clone();
    for file in ["store.db", "keys/k.bin", "keyframes/2026-12.db", "models/m/w.bin", "gate/rules.toml", "os-integrity/a.json", "replays/20261211T101112345Z.mp4", "replays/20261213T101112345Z.mp4"] {
        write_file(&home.join(file));
    }
    let clip = home.join("replays").join(CLIP);
    write_file(&clip);
    install_plain(&env);
    let held = hold_open(&clip);
    let hooks = TestHookGuard::install(true);
    let out = delete_everything(&env).expect("uninstall goes on");
    assert_eq!(out, deleted_except(vec![clip.clone()]));
    assert!(hooks.events().contains(&TestHookEvent::DeleteTpmKey), "the TPM key step is reached");
    let names = |dir: &Path| -> Vec<String> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    };
    assert_eq!(names(&home), ["replays"]);
    assert_eq!(names(&home.join("replays")), [CLIP]);
    let detail = format_finish_outcome(Action::Uninstall, &out).detail;
    assert!(detail.contains(CLIP) && detail.contains(&home.join("replays").display().to_string()), "{detail}");
    assert!(!detail.contains("not created by BetterRecall"), "{detail}");
    drop(held);
}

#[test]
fn delete_everything_waits_for_a_file_that_is_closed_soon() {
    let _why = br_testwhy::why!("s21 I1: a file still open for a moment after the agent quit ended Delete everything; it is tried again for a short time");
    let env = TestEnv::new("i1-retry");
    let store = env.ctx.home.join("store.db");
    write_file(&store);
    install_plain(&env);
    let held = hold_open(&store);
    let closer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        drop(held);
    });
    assert_eq!(delete_everything(&env).expect("uninstall"), deleted_except(Vec::new()));
    closer.join().unwrap();
    assert!(!env.ctx.home.exists());
}

#[test]
fn delete_everything_reaches_the_data_when_the_shortcut_cannot_be_removed() {
    let _why = br_testwhy::why!("s21 I1: a shortcut or registry error returned before the data and the TPM key were deleted; the error is reported after them");
    use br_installer::{TestHookEvent, TestHookGuard};
    let env = TestEnv::new("i1-shortcut");
    write_file(&env.ctx.home.join("store.db"));
    install_plain(&env);
    let _held = hold_open(&shortcut_path(&env.ctx));
    let hooks = TestHookGuard::install(true);
    delete_everything(&env).expect_err("the shortcut error is reported");
    assert!(!env.ctx.home.exists());
    assert!(hooks.events().contains(&TestHookEvent::DeleteTpmKey));
}

#[test]
fn silent_delete_everything_exits_1_when_data_is_left() {
    let _why = br_testwhy::why!("s21 I1: a silent uninstall that leaves data must keep failing with exit code 1, not report success");
    let env = TestEnv::new("i1-silent");
    let store = env.ctx.home.join("store.db");
    write_file(&store);
    install_plain(&env);
    let _held = hold_open(&store);
    let args = parse_args(["/S", "/uninstall", "/deletedata"]).expect("args");
    let err = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, Path::new("unused.exe")).expect_err("data left");
    assert_eq!(err.exit_code(), exit_code::OTHER);
    assert!(err.to_string().contains("store.db"), "{err}");
}

#[test]
fn delete_everything_names_a_relay_an_ai_client_still_runs() {
    let _why = br_testwhy::why!("s21 I1: a relay in use by an AI client was reported as a file not created by BetterRecall; it is named, and a silent run still exits 0");
    let env = TestEnv::new("i1-relay");
    install_plain(&env);
    let relay = env.ctx.home.join("app").join("bin").join(InstallLayout::MCP_EXE);
    write_file(&relay);
    let _held = hold_open(&relay);
    let args = parse_args(["/S", "/uninstall", "/deletedata"]).expect("args");
    let out = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, Path::new("unused.exe")).expect("exit 0");
    assert_eq!(out, deleted_except(vec![relay]));
}

#[test]
fn delete_everything_never_follows_a_link_and_names_where_it_points() {
    let _why = br_testwhy::why!("s21 I1/I5: a replays folder moved with a junction lost only the link and uninstall reported that all data was gone; the target stays and is named");
    let env = TestEnv::new("i1-junction");
    let home = env.ctx.home.clone();
    let far = env.root.join("far");
    write_file(&far.join("replays").join(CLIP));
    write_file(&far.join("docs").join("mine.txt"));
    fs::create_dir_all(home.join("gate")).unwrap();
    make_junction(&home.join("replays"), &far.join("replays"));
    make_junction(&home.join("gate").join("docs"), &far.join("docs"));
    write_file(&home.join("gate").join("open.toml"));
    install_plain(&env);
    let held = hold_open(&home.join("gate").join("open.toml"));
    let out = delete_everything(&env).expect("uninstall");
    assert_eq!(out, deleted_except(vec![far.join("replays").join(CLIP), home.join("gate").join("open.toml")]));
    assert!(far.join("replays").join(CLIP).is_file());
    assert!(far.join("docs").join("mine.txt").is_file());
    assert!(fs::symlink_metadata(home.join("replays")).is_err());
    assert!(fs::symlink_metadata(home.join("gate").join("docs")).is_err());
    drop(held);
}

#[test]
fn delete_everything_through_a_linked_data_folder_keeps_the_link_while_data_is_left() {
    let _why = br_testwhy::why!("s21 I1: with the data folder itself moved by a junction, removing the link hid the data that could not be deleted");
    let env = TestEnv::new("i1-linked-home");
    let home = env.ctx.home.clone();
    let far = env.root.join("far-home");
    fs::create_dir_all(&far).unwrap();
    if home.exists() {
        fs::remove_dir_all(&home).unwrap();
    }
    make_junction(&home, &far);
    write_file(&home.join("store.db"));
    write_file(&home.join("replays").join(CLIP));
    install_plain(&env);
    let clip = home.join("replays").join(CLIP);
    let held = hold_open(&clip);
    assert_eq!(delete_everything(&env).expect("uninstall"), deleted_except(vec![clip.clone()]));
    assert!(clip.is_file() && !home.join("store.db").exists());
    drop(held);
    assert_eq!(delete_everything(&env).expect("second run"), deleted_except(Vec::new()));
    assert!(fs::symlink_metadata(&home).is_err());
}

#[test]
fn sweep_home_goes_on_after_an_open_file_and_never_enters_a_link() {
    let _why = br_testwhy::why!("s21 I1: the sweep of the default data folder stopped at the first open file; it must try the rest and must not delete behind a link");
    use br_installer::install::sweep_home;
    let env = TestEnv::new("i1-sweep");
    let home = env.ctx.home.clone();
    let far = env.root.join("far");
    write_file(&far.join("models").join("w.bin"));
    write_file(&far.join("mine.txt"));
    for file in ["a/open.bin", "a/other.bin", "b/x.bin", "z.bin"] {
        write_file(&home.join(file));
    }
    make_junction(&home.join("data"), &far);
    let held = hold_open(&home.join("a").join("open.bin"));
    let _ = sweep_home(&home, Some(&home.join("data").join("models")));
    assert!(home.join("a").join("open.bin").is_file());
    for gone in ["a/other.bin", "b", "z.bin"] {
        assert!(!home.join(gone).exists(), "{gone}");
    }
    assert!(far.join("mine.txt").is_file() && far.join("models").join("w.bin").is_file());
    drop(held);
}

#[test]
fn delete_everything_names_an_open_clip_in_a_custom_replay_folder() {
    let _why = br_testwhy::why!("s21 I2: a clip that could not be deleted in a custom replay folder was only counted in setup.log and Finish reported success; it is named, other files there stay");
    let env = TestEnv::new("i2-custom-clip");
    let clips = env.root.join("clips");
    let other = clips.join("20261213T101112345Z.mp4");
    for file in [clips.join(CLIP), other.clone(), clips.join("holiday.mp4"), clips.join("sub").join(CLIP)] {
        write_file(&file);
    }
    fs::create_dir_all(&env.ctx.home).unwrap();
    fs::write(
        env.ctx.home.join("settings.json"),
        serde_json::json!({"replay": {"exportDir": clips.to_string_lossy()}}).to_string(),
    )
    .unwrap();
    install_plain(&env);
    let held = hold_open(&clips.join(CLIP));
    assert_eq!(delete_everything(&env).expect("uninstall"), deleted_except(vec![clips.join(CLIP)]));
    assert!(!other.exists() && !env.ctx.home.exists());
    assert!(clips.join("holiday.mp4").is_file() && clips.join("sub").join(CLIP).is_file());
    drop(held);
}

#[test]
fn delete_everything_removes_read_only_files() {
    let _why = br_testwhy::why!("s21 I1: checked behaviour, a read-only clip is deleted too");
    let env = TestEnv::new("i1-readonly");
    for file in ["replays", "store.db"] {
        let path = if file == "replays" { env.ctx.home.join(file).join(CLIP) } else { env.ctx.home.join(file) };
        write_file(&path);
        let mut perm = fs::metadata(&path).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&path, perm).unwrap();
    }
    install_plain(&env);
    assert_eq!(delete_everything(&env).expect("uninstall"), deleted_except(Vec::new()));
    assert!(!env.ctx.home.exists());
}

struct OpenModel {
    downloading: AtomicBool,
    held: Mutex<Option<fs::File>>,
}

impl Progress for OpenModel {
    fn step(&self, step: Step) {
        if step == Step::DownloadingModels {
            self.downloading.store(true, AtomicOrdering::SeqCst);
        } else if step == Step::Closing && self.downloading.load(AtomicOrdering::SeqCst) {
            self.held.lock().unwrap().take();
        }
    }
    fn bytes(&self, _done: u64, _total: u64) {}
    fn cancelled(&self) -> bool {
        false
    }
}

fn install_with_models(env: &TestEnv, catalog: Catalog, progress: &dyn Progress) -> Outcome {
    let exe = env.build_installer("setup", b"MZ-STUB", "0.3.0-dev", &[(InstallLayout::AGENT_EXE, b"agent")]);
    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    install_with_progress(
        &ctx,
        &exe,
        &InstallOpts {
            model_mode: ModelMode::Minimal,
            catalog: Some(catalog),
            ..Default::default()
        },
        available_disk_space,
        progress,
    )
    .expect("install")
}

#[test]
fn install_closes_the_app_opened_during_the_download_to_replace_a_model() {
    let _why = br_testwhy::why!("s21 I3 (c399deff): BetterRecall opened during Setup's model download kept an old model open and the install ended with 'is open in another program'; Setup closes it, replaces the file and opens it again");
    use br_installer::{TestHookEvent, TestHookGuard};
    let env = TestEnv::new("i3-open-model");
    let (_server, catalog) = start_tiny_model_server();
    let comp = catalog.components_for(br_fetch::ModelSet::Minimal)[0];
    let file = comp.files.iter().find(|f| f.path != "manifest.json").unwrap();
    let model = env.ctx.home.join("models").join(&comp.id).join(&file.path);
    write_file(&model);
    let progress = OpenModel {
        downloading: AtomicBool::new(false),
        held: Mutex::new(Some(hold_open(&model))),
    };
    let hooks = TestHookGuard::install(true);
    hooks.pretend_ui_was_open();
    let out = install_with_models(&env, catalog.clone(), &progress);
    assert_eq!(out, Outcome::Installed { version: "0.3.0-dev".to_string(), models: ModelsResult::Complete });
    let events = hooks.events();
    let after = &events[events.iter().position(|e| *e == TestHookEvent::DownloadModels).unwrap()..];
    let count = |wanted: TestHookEvent| after.iter().filter(|e| **e == wanted).count();
    assert_eq!((count(TestHookEvent::StartAgent), count(TestHookEvent::StartUi)), (1, 1), "{events:?}");
}

#[test]
fn install_restarts_the_agent_opened_during_the_download() {
    let _why = br_testwhy::why!("s21 I3 (c399deff): an agent the user started during Setup's model download was not restarted and ran on without the new models");
    use br_installer::{TestHookEvent, TestHookGuard};
    let env = TestEnv::new("i3-agent-opened");
    let (_server, catalog) = start_tiny_model_server();
    let name: Vec<u16> = PipeNames::agent_mutex_for(&env.ctx.home).encode_utf16().chain(Some(0)).collect();
    // SAFETY: name is a NUL-terminated UTF-16 mutex name alive across the call.
    let agent = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.expect("agent mutex");
    let hooks = TestHookGuard::install(true);
    install_with_models(&env, catalog, &br_installer::NoProgress);
    let events = hooks.events();
    let download = events.iter().position(|e| *e == TestHookEvent::DownloadModels).unwrap();
    assert_eq!(
        events[download + 1..],
        [
            TestHookEvent::AcquireSetupMutex,
            TestHookEvent::CloseRunning,
            TestHookEvent::StartAgent,
            TestHookEvent::ReleaseSetupMutex
        ]
    );
    // SAFETY: agent is the handle from CreateMutexW above and is closed once.
    unsafe {
        let _ = CloseHandle(agent);
    }
}

#[test]
fn delete_everything_names_linked_folders_it_cannot_look_into() {
    let _why = br_testwhy::why!("s21 R1: a linked replays folder on an unplugged drive counted as empty, so the clips there were reported as deleted; a target that can't be read is named");
    let env = TestEnv::new("r1-dead-replays");
    let home = env.ctx.home.clone();
    let gone = env.root.join("gone");
    fs::create_dir_all(&home).unwrap();
    dead_junction(&home.join("replays"), &gone);
    fs::create_dir_all(env.root.join("empty")).unwrap();
    make_junction(&home.join("keyframes"), &env.root.join("empty"));
    install_plain(&env);
    let out = delete_everything(&env).expect("uninstall");
    assert_eq!(out, deleted_except_folders(vec![gone]), "an empty target that can be read is not named");
}

#[test]
fn delete_everything_names_the_target_of_a_linked_data_folder_that_is_missing() {
    let _why = br_testwhy::why!("s21 R1: with the data folder linked to a missing drive, Delete everything reported that all data was gone");
    let env = TestEnv::new("r1-dead-home");
    let gone = env.root.join("gone");
    install_plain(&env);
    fs::remove_dir_all(&env.ctx.home).unwrap();
    dead_junction(&env.ctx.home, &gone);
    assert_eq!(delete_everything(&env).expect("uninstall"), deleted_except_folders(vec![gone]));
    assert!(fs::symlink_metadata(&env.ctx.home).is_ok(), "the link stays while its target can't be read");
}

#[test]
fn delete_everything_names_a_custom_replay_folder_behind_a_dead_link() {
    let _why = br_testwhy::why!("s21 R1: a custom replay folder behind a link to a missing drive counted as deleted by the user; it is named, a folder that is really gone is not");
    for dead in [true, false] {
        let env = TestEnv::new("r1-dead-custom");
        let link = env.root.join("drive");
        if dead {
            dead_junction(&link, &env.root.join("gone"));
        }
        let clips = link.join("clips");
        fs::create_dir_all(&env.ctx.home).unwrap();
        fs::write(
            env.ctx.home.join("settings.json"),
            serde_json::json!({"replay": {"exportDir": clips.to_string_lossy()}}).to_string(),
        )
        .unwrap();
        install_plain(&env);
        let want = if dead { vec![clips] } else { Vec::new() };
        assert_eq!(delete_everything(&env).expect("uninstall"), deleted_except_folders(want));
    }
}

#[test]
fn delete_everything_never_tells_the_user_to_delete_a_folder_with_his_own_files() {
    let _why = br_testwhy::why!("s21 R4: the target of a linked folder was named as BetterRecall data to delete, also when it held only the user's own videos");
    use br_installer::wizard::model::format_finish_outcome;
    let env = TestEnv::new("r4-own-files");
    let home = env.ctx.home.clone();
    let videos = env.root.join("Videos");
    let frames = env.root.join("frames");
    write_file(&videos.join("holiday.mp4"));
    write_file(&frames.join("mine.txt"));
    fs::create_dir_all(&home).unwrap();
    make_junction(&home.join("replays"), &videos);
    make_junction(&home.join("keyframes"), &frames);
    install_plain(&env);
    let out = delete_everything(&env).expect("uninstall");
    assert_eq!(out, deleted_except_folders(vec![frames.clone()]));
    let detail = format_finish_outcome(Action::Uninstall, &out).detail;
    assert!(detail.contains("may also contain your own files") && detail.contains(&frames.display().to_string()), "{detail}");
    assert!(!detail.contains("delete it yourself") && !detail.contains("Videos"), "{detail}");
    assert!(videos.join("holiday.mp4").is_file() && frames.join("mine.txt").is_file());
}

#[test]
fn delete_everything_reports_a_tpm_key_it_could_not_delete() {
    let _why = br_testwhy::why!("s21 R2: a failed delete of the TPM key was only written to setup.log, which is deleted next, and a TPM that could not be opened counted as no key; PCs without a TPM key still report success");
    use br_installer::TestHookGuard;
    use br_installer::tpm::KeyDelete;
    use br_installer::wizard::model::format_finish_outcome;
    const NOT_READY: i32 = 0x8009_0030_u32 as i32;
    let with_tpm_key: &[u8] = b"BRK1\x01\x00\x00";
    let sealed: &[u8] = b"BRK1\x04\x00\x00";
    for (key_file, deleted, key_left) in [
        (Some(with_tpm_key), KeyDelete::Deleted, false),
        (Some(with_tpm_key), KeyDelete::NoKey, false),
        (Some(with_tpm_key), KeyDelete::Unreachable(NOT_READY), true),
        (Some(with_tpm_key), KeyDelete::Failed(5), true),
        (Some(sealed), KeyDelete::Unreachable(NOT_READY), false),
        (Some(sealed), KeyDelete::Failed(5), true),
        (None, KeyDelete::Unreachable(NOT_READY), false),
    ] {
        let env = TestEnv::new("r2-tpm");
        if let Some(bytes) = key_file {
            let path = DataPaths::key_file(&env.ctx.home);
            write_file(&path);
            fs::write(&path, bytes).unwrap();
        }
        install_plain(&env);
        let hooks = TestHookGuard::install(true);
        hooks.pretend_tpm_delete(deleted);
        let args = parse_args(["/S", "/uninstall", "/deletedata"]).expect("args");
        let silent = br_installer::cli::dispatch_silent_for_exe(&env.ctx, &args, Path::new("unused.exe"));
        assert_eq!(silent.is_err(), key_left, "{deleted:?}: {silent:?}");
        if let Err(e) = silent {
            assert_eq!(e.exit_code(), exit_code::OTHER);
        }
        assert!(!env.ctx.home.exists());
    }
    let mut out = deleted_except(Vec::new());
    assert_eq!(format_finish_outcome(Action::Uninstall, &out).detail, "");
    if let Outcome::Uninstalled { data_left, .. } = &mut out {
        data_left.tpm_key = true;
    }
    assert!(format_finish_outcome(Action::Uninstall, &out).detail.contains("TPM"));
}

#[test]
fn a_shortcut_error_does_not_hide_the_data_that_is_left() {
    let _why = br_testwhy::why!("s21 R3: with the shortcut and a clip both open, the error named only the shortcut and the clip that stayed was never named");
    use br_installer::wizard::model::format_finish_error;
    let env = TestEnv::new("r3-both");
    let clip = env.ctx.home.join("replays").join(CLIP);
    write_file(&clip);
    install_plain(&env);
    let shortcut = shortcut_path(&env.ctx);
    let _held = [hold_open(&clip), hold_open(&shortcut)];
    let err = delete_everything(&env).expect_err("the shortcut error is reported");
    assert_eq!(err.exit_code(), exit_code::OTHER);
    let page = format_finish_error(&err);
    assert!(page.summary.contains(&shortcut.display().to_string()), "{page:?}");
    assert!(page.detail.contains(CLIP), "{page:?}");
    assert!(!page.summary.contains(CLIP) && err.to_string().contains(CLIP), "{err}");
    assert!(!DataPaths::logs_dir(&env.ctx.home).exists());
}

#[test]
fn delete_everything_names_clips_in_an_earlier_replay_folder_it_cannot_delete() {
    let _why = br_testwhy::why!("s21 R1 with 0.7.1 replay folders: a replay folder used earlier that became a link, or lies behind a link to a missing drive, was skipped without a word");
    let env = TestEnv::new("r1-earlier");
    let home = env.ctx.home.clone();
    fs::create_dir_all(&home).unwrap();
    let target = env.root.join("target");
    write_file(&target.join(CLIP));
    write_file(&target.join("holiday.mp4"));
    let linked = env.root.join("linked");
    make_junction(&linked, &target);
    dead_junction(&env.root.join("drive"), &env.root.join("gone"));
    let behind = env.root.join("drive").join("clips");
    for dir in [&linked, &behind, &env.root.join("deleted")] {
        br_contracts::replay_folders::remember(&home, &dir.to_string_lossy()).unwrap();
    }
    br_contracts::replay_folders::forget_cleared(&home, "").unwrap();
    assert_eq!(
        br_contracts::replay_folders::known(&home),
        [linked.to_string_lossy(), behind.to_string_lossy()],
        "a link, whose clips are left alone, and a folder out of reach stay in the list"
    );
    install_plain(&env);
    let Outcome::Uninstalled { data_left, .. } = delete_everything(&env).expect("uninstall") else {
        panic!("not an uninstall");
    };
    assert_eq!(data_left, DataLeft { files: vec![linked.join(CLIP)], folders: vec![behind], exports: Vec::new(), tpm_key: false });
    assert!(target.join(CLIP).is_file() && target.join("holiday.mp4").is_file());
}

const U1_OLD: [(&str, &[u8]); 2] = [("weights.bin", b"old-weights"), ("manifest.json", br#"{"id":"comp-min-old"}"#)];

fn u1_old_install(env: &TestEnv) -> PathBuf {
    let v1 = env.build_installer("v1", b"MZ-STUB-V1", "0.3.0", &[(InstallLayout::AGENT_EXE, b"agent-v1")]);
    let opts = InstallOpts { model_mode: ModelMode::Minimal, skip_model_download: true, ..Default::default() };
    install(&env.ctx, &v1, &opts).expect("seed v1");
    let models = resolve_models_dir(&env.ctx.home);
    fs::create_dir_all(models.join("comp-min")).unwrap();
    for (name, data) in U1_OLD {
        fs::write(models.join("comp-min").join(name), data).unwrap();
    }
    models
}

fn u1_model_is_old(models: &Path) -> bool {
    U1_OLD.iter().all(|(n, d)| fs::read(models.join("comp-min").join(n)).is_ok_and(|b| b == *d))
}

fn u1_model_is_new(models: &Path) -> bool {
    let (_, files) = tiny_catalog_data();
    U1_OLD.iter().all(|(n, _)| fs::read(models.join("comp-min").join(n)).is_ok_and(|b| b == files[&format!("/comp-min/{n}")]))
}

fn u1_agent(env: &TestEnv) -> Vec<u8> {
    fs::read(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).unwrap()
}

#[test]
fn u1_upgrade_loads_new_models_before_it_closes_the_app() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: Setup's upgrade loads new models while the old version still runs, then swaps app and models together and starts the agent once");
    use br_installer::{TestHookEvent, TestHookGuard};
    let env = TestEnv::new("u1-upgrade");
    let models = u1_old_install(&env);
    let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.4.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
    let (_server, catalog) = start_tiny_model_server();
    let mut ctx = env.ctx.clone();
    ctx.start_after = true;
    let guard = TestHookGuard::install(true);
    let opts = InstallOpts { model_mode: ModelMode::Minimal, catalog: Some(catalog), ..Default::default() };
    let out = install(&ctx, &v2, &opts).expect("upgrade");
    assert_eq!(out, Outcome::Installed { version: "0.4.0".to_string(), models: ModelsResult::Complete });
    assert!(u1_model_is_new(&models));
    assert!(!models.join(br_fetch::STAGED_DIR).exists());
    let events = guard.events();
    let at = |e: TestHookEvent| events.iter().position(|x| *x == e);
    assert!(at(TestHookEvent::StageModels) < at(TestHookEvent::CloseRunning), "{events:?}");
    assert!(at(TestHookEvent::StageModels).is_some() && at(TestHookEvent::DownloadModels).is_none(), "{events:?}");
    assert_eq!(1, events.iter().filter(|e| **e == TestHookEvent::StartAgent).count());
}

#[test]
fn u1_upgrade_frees_the_models_folder_before_it_starts_the_new_agent() {
    let _why = br_testwhy::why!("U1 review 9: Setup still held the models folder lock when it started the new agent, so the agent put its model work off; the lock is free by then");
    use br_installer::{TestHookEvent, TestHookGuard};
    for offline in [false, true] {
        let env = TestEnv::new(&format!("u1-lock-{offline}"));
        u1_old_install(&env);
        let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.4.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
        let (_server, mut catalog) = start_tiny_model_server();
        if offline {
            catalog = catalog.with_base_url_for_test(format!("http://127.0.0.1:{}/", closed_loopback_port()));
        }
        let mut ctx = env.ctx.clone();
        ctx.start_after = true;
        let guard = TestHookGuard::install(true);
        let opts = InstallOpts { model_mode: ModelMode::Minimal, catalog: Some(catalog), ..Default::default() };
        install(&ctx, &v2, &opts).expect("upgrade");
        let events = guard.events();
        assert!(events.contains(&TestHookEvent::StageModels) && events.contains(&TestHookEvent::StartAgent), "{events:?}");
        assert!(!events.contains(&TestHookEvent::ModelsLockedAtStart), "{events:?}");
    }
}

#[test]
fn u1_upgrade_without_internet_keeps_the_old_model_and_leaves_the_rest_to_the_app() {
    let _why = br_testwhy::why!("U1 (user, 2026-12-25) verified: Setup carried over on a USB stick upgrades offline without a long wait or an error; the old model stays and the new one is planned for later");
    let env = TestEnv::new("u1-offline");
    let models = u1_old_install(&env);
    let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.4.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
    let (cat, _) = tiny_catalog_data();
    let cat = cat.with_base_url_for_test(format!("http://127.0.0.1:{}/", closed_loopback_port()));
    let started = Instant::now();
    let opts = InstallOpts { model_mode: ModelMode::Minimal, catalog: Some(cat), ..Default::default() };
    let out = install(&env.ctx, &v2, &opts).expect("offline upgrade");
    assert_eq!(out, Outcome::Installed { version: "0.4.0".to_string(), models: ModelsResult::LoadsLater });
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    assert_eq!(b"agent-v2".to_vec(), u1_agent(&env));
    assert!(u1_model_is_old(&models));
    let (plan, ready) = br_fetch::staged_plan(&models).expect("plan for the app");
    assert_eq!(("0.4.0", false), (plan.version.as_str(), ready));
}

#[test]
fn u1_cancel_while_models_load_leaves_the_old_version_unchanged() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: Cancel while the new models load ends the upgrade with the old app, the old model and no staging folder");
    struct CancelAtModels(AtomicBool);
    impl Progress for CancelAtModels {
        fn step(&self, step: Step) {
            if step == Step::StagingModels {
                self.0.store(true, AtomicOrdering::SeqCst);
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            self.0.load(AtomicOrdering::SeqCst)
        }
    }
    let env = TestEnv::new("u1-cancel");
    let models = u1_old_install(&env);
    let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.4.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
    let (_server, catalog) = start_tiny_model_server();
    let opts = InstallOpts { model_mode: ModelMode::Minimal, catalog: Some(catalog), ..Default::default() };
    let res = install_with_progress(&env.ctx, &v2, &opts, available_disk_space, &CancelAtModels(AtomicBool::new(false)));
    assert!(matches!(res, Err(InstallError::Cancelled)), "{res:?}");
    assert_eq!(b"agent-v1".to_vec(), u1_agent(&env));
    assert!(u1_model_is_old(&models));
    assert!(!models.join(br_fetch::STAGED_DIR).exists());
    assert!(!has_prefix_dir(&env.root, STAGING_PREFIX));
}

#[test]
fn u1_silent_setup_names_its_models_and_uses_the_ones_the_app_loaded() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: the app asks the verified Setup for the models (--model-plan), loads them and Setup /S switches them in without any download; damaged ones are dropped");
    for damaged in [false, true] {
        let env = TestEnv::new("u1-silent");
        let models = u1_old_install(&env);
        let (raw_cat, files) = tiny_catalog_data();
        let server = TinyHttpServer::start(files);
        let cat_path = env.root.join("cat.json");
        fs::write(&cat_path, serde_json::to_string(&raw_cat).unwrap()).unwrap();
        let zip = env.root.join("payload.zip");
        build_zip(&zip, "0.4.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
        let setup = env.root.join("Setup.exe");
        append_payload(Path::new(env!("CARGO_BIN_EXE_br-installer")), &zip, &setup).unwrap();
        let out = env.root.join("plan.json");
        let url = server.base_url();
        let dev = [
            "/S", "--dev-root", env.root.to_str().unwrap(), "--dev-reg-prefix", &env.reg_prefix,
            "--dev-models-catalog", cat_path.to_str().unwrap(), "--dev-models-url", &url,
        ];
        let run = |more: &[&str]| {
            Command::new(&setup).args(dev).args(more).creation_flags(CREATE_NO_WINDOW.0).status().unwrap().code()
        };
        assert_eq!(Some(exit_code::OK), run(&["--model-plan", "1", "--model-plan-out", out.to_str().unwrap()]));
        assert_eq!(b"agent-v1".to_vec(), u1_agent(&env), "asking changes nothing");
        let plan = br_fetch::ModelPlan::from_json(&fs::read(&out).unwrap()).unwrap();
        assert_eq!(("0.4.0", 1), (plan.version.as_str(), plan.components.len()));
        assert_eq!(Some(models.as_path()), plan.models_dir.as_deref());

        let mut opts = plan.install_options();
        opts.base_url = url.clone();
        {
            let lock = br_fetch::ModelsDirLock::try_acquire(&models).unwrap().unwrap();
            br_fetch::stage(&models, &plan, &opts, &lock, &br_fetch::NoFetchProgress, &|| false).unwrap();
        }
        if damaged {
            fs::write(models.join(br_fetch::STAGED_DIR).join("comp-min/weights.bin"), b"damaged-weights-data").unwrap();
        }
        let before = server.requests().len();
        assert_eq!(Some(exit_code::OK), run(&["/norun"]));
        assert_eq!(b"agent-v2".to_vec(), u1_agent(&env));
        assert!(if damaged { u1_model_is_old(&models) } else { u1_model_is_new(&models) });
        assert!(!models.join(br_fetch::STAGED_DIR).exists());
        assert_eq!(before, server.requests().len());
    }
}

#[test]
fn u1_the_filter_model_is_in_the_plan_only_where_its_level_uses_it() {
    let _why = br_testwhy::why!("U1 with D-58/D-63 verified 2026-12-25: an upgrade loads the explicit-image filter model at High, Strictest and in Lite, not in Full at Normal or with the filter off");
    let settings = |edition: &str, on: bool, level: &str| {
        serde_json::json!({"inference": {"edition": edition}, "privacy": {"nsfwFilter": on, "nsfwLevel": level}}).to_string()
    };
    for (edition, on, level, wanted) in [
        ("full", true, "fast", false),
        ("full", true, "balanced", true),
        ("full", true, "strongest", true),
        ("full", false, "strongest", false),
        ("lite", true, "fast", true),
    ] {
        let env = TestEnv::new(&format!("u1-filter-{edition}-{on}-{level}"));
        u1_old_install(&env);
        fs::write(DataPaths::settings_file(&env.ctx.home), settings(edition, on, level)).unwrap();
        let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.8.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
        let (mut cat, _) = tiny_catalog_data();
        for c in &mut cat.components {
            c.sets.push("lite".to_string());
        }
        let mut filter = cat.components[0].clone();
        filter.id = br_contracts::nsfw::FILTER_COMPONENT.to_string();
        cat.components.push(filter);
        let cat = cat.with_base_url_for_test(format!("http://127.0.0.1:{}/", closed_loopback_port()));
        let edition = br_contracts::Edition::parse(edition);
        let opts = InstallOpts { model_mode: ModelMode::Full, edition: Some(edition), catalog: Some(cat), ..Default::default() };
        install(&env.ctx, &v2, &opts).expect("upgrade");
        let (plan, _) = br_fetch::staged_plan(&resolve_models_dir(&env.ctx.home)).expect("plan for the app");
        let has = |id: &str| plan.components.iter().any(|c| c.id == id);
        assert_eq!((true, wanted), (has("comp-min"), has(br_contracts::nsfw::FILTER_COMPONENT)), "{edition:?} on={on} {level}");
    }
}

#[test]
fn u1_model_plan_flags_need_each_other_and_a_silent_run() {
    let _why = br_testwhy::why!("U1 (D-52) verified 2026-12-25: --model-plan only answers in a silent run; a Setup that doesn't know the flag ends with a usage error, which the app reads as no models");
    assert!(parse_args(["/S", "--model-plan", "1", "--model-plan-out", "x.json"]).unwrap().model_plan.is_some());
    for bad in [
        vec!["--model-plan", "1", "--model-plan-out", "x"],
        vec!["/S", "--model-plan", "1"],
        vec!["/S", "--model-plan-out", "x"],
        vec!["/S", "--model-plan", "0", "--model-plan-out", "x"],
        vec!["/S", "/uninstall", "--model-plan", "1", "--model-plan-out", "x"],
    ] {
        assert!(matches!(parse_args(&bad), Err(InstallError::Usage(_))), "{bad:?}");
    }
}

#[test]
fn cancelling_setup_keeps_models_that_the_app_already_loaded_s24_d4() {
    let _why = br_testwhy::why!("sweep 24 D4: Setup took over the folder with the new models that BetterRecall had loaded for its update and emptied it on Cancel, so the update came without them");
    struct CancelAtModels(AtomicBool);
    impl Progress for CancelAtModels {
        fn step(&self, step: Step) {
            if step == Step::StagingModels {
                self.0.store(true, AtomicOrdering::SeqCst);
            }
        }
        fn bytes(&self, _done: u64, _total: u64) {}
        fn cancelled(&self) -> bool {
            self.0.load(AtomicOrdering::SeqCst)
        }
    }
    let env = TestEnv::new("s24-cancel-keeps");
    let models = u1_old_install(&env);
    let v2 = env.build_installer("v2", b"MZ-STUB-V2", "0.4.0", &[(InstallLayout::AGENT_EXE, b"agent-v2")]);
    let (cat, _) = tiny_catalog_data();
    let cat = cat.with_base_url_for_test(format!("http://127.0.0.1:{}/", closed_loopback_port()));
    let opts = InstallOpts { model_mode: ModelMode::Minimal, catalog: Some(cat), ..Default::default() };
    install(&env.ctx, &v2, &opts).expect("offline upgrade");
    assert!(br_fetch::staged_plan(&models).is_some());
    let v3 = env.build_installer("v3", b"MZ-STUB-V3", "0.5.0", &[(InstallLayout::AGENT_EXE, b"agent-v3")]);
    let res = install_with_progress(&env.ctx, &v3, &opts, available_disk_space, &CancelAtModels(AtomicBool::new(false)));
    assert!(matches!(res, Err(InstallError::Cancelled)), "{res:?}");
    let (plan, _) = br_fetch::staged_plan(&models).expect("the models of the app went");
    assert_eq!("0.4.0", plan.version, "s25 A6: a cancelled Setup had put its own plan in their place");
}

fn names_beside_the_install(env: &TestEnv) -> Vec<String> {
    fs::read_dir(&env.root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(OLD_PREFIX) || n.starts_with(STAGING_PREFIX))
        .collect()
}

fn version_env(name: &str) -> (TestEnv, impl Fn(&TestEnv, &str) -> PathBuf) {
    let mut env = TestEnv::new(name);
    env.ctx.keep_old = true;
    let setup = |env: &TestEnv, version: &str| {
        let agent = format!("agent {version}");
        env.build_installer(version, b"MZ-STUB", version, &[(InstallLayout::AGENT_EXE, agent.as_bytes())])
    };
    (env, setup)
}

fn installed(env: &TestEnv) -> (String, Option<String>) {
    let marker = read_install_marker(&env.ctx.install_dir).expect("a whole program folder").version;
    let agent = fs::read_to_string(env.ctx.install_dir.join(InstallLayout::AGENT_EXE)).unwrap();
    assert_eq!(agent, format!("agent {marker}"));
    let key = env.ctx.reg_key(UNINSTALL_SUBKEY);
    (marker, read_reg_sz(&key, "DisplayVersion").unwrap())
}

#[test]
fn a_silent_update_keeps_the_old_version_until_it_is_put_back_or_dropped() {
    let _why = br_testwhy::why!("0.8.0 way back, verified 2026-12-28: Setup deleted the old program folder before the new version had started, so an update that did not start left the PC without a recorder until someone ran Setup again");
    use br_installer::rollback::{kept, put_back};
    let _guard = br_installer::TestHookGuard::install(true);
    let (mut env, setup) = version_env("way-back");
    install(&env.ctx, &setup(&env, "0.8.0"), &InstallOpts::default()).expect("0.8.0");
    assert!(kept(&env.ctx.home, &env.ctx.install_dir).is_none(), "a first install keeps nothing");

    install(&env.ctx, &setup(&env, "0.8.1"), &InstallOpts::default()).expect("0.8.1");
    assert_eq!(installed(&env), ("0.8.1".into(), Some("0.8.1".into())));
    let k = kept(&env.ctx.home, &env.ctx.install_dir).expect("0.8.0 is kept");
    assert_eq!((k.old.as_str(), k.new.as_str()), ("0.8.0", "0.8.1"));

    install(&env.ctx, &setup(&env, "0.8.2"), &InstallOpts::default()).expect("0.8.2");
    let k = kept(&env.ctx.home, &env.ctx.install_dir).expect("still kept");
    assert_eq!((k.old.as_str(), k.new.as_str()), ("0.8.0", "0.8.2"), "0.8.1 never proved that it runs");
    assert_eq!(names_beside_the_install(&env).len(), 1);

    put_back(&env.ctx, &k).expect("put back");
    assert_eq!(installed(&env), ("0.8.0".into(), Some("0.8.0".into())));
    let report = fs::read_to_string(br_contracts::DataPaths::updates_dir(&env.ctx.home).join("last-install.json")).unwrap();
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!((report["version"].as_str(), report["exitCode"].as_i64()), (Some("0.8.2"), Some(13)));
    assert!(kept(&env.ctx.home, &env.ctx.install_dir).is_none());
    assert_eq!(names_beside_the_install(&env), Vec::<String>::new());

    env.ctx.keep_old = false;
    install(&env.ctx, &setup(&env, "0.8.3"), &InstallOpts::default()).expect("0.8.3");
    assert!(kept(&env.ctx.home, &env.ctx.install_dir).is_none(), "nothing checks the start after an install by hand");
    assert_eq!(names_beside_the_install(&env), Vec::<String>::new());
}

#[test]
fn a_way_back_that_was_cut_off_between_its_two_renames_ends_with_the_proven_version() {
    let _why = br_testwhy::why!("0.8.0 way back, verified 2026-12-28: a stop between the two renames leaves no program folder; the next Setup must take the recorded folder, not another old one, and register its version");
    use br_installer::install::restore_interrupted_install;
    let _guard = br_installer::TestHookGuard::install(true);
    let (env, setup) = version_env("way-back-cut");
    install(&env.ctx, &setup(&env, "0.8.0"), &InstallOpts::default()).expect("0.8.0");
    install(&env.ctx, &setup(&env, "0.8.1"), &InstallOpts::default()).expect("0.8.1");
    fs::rename(&env.ctx.install_dir, env.root.join(format!("{OLD_PREFIX}ffffffffffffffff"))).unwrap();
    assert!(restore_interrupted_install(&env.ctx));
    assert_eq!(installed(&env), ("0.8.0".into(), Some("0.8.0".into())));
    assert!(br_installer::rollback::kept(&env.ctx.home, &env.ctx.install_dir).is_none());
}

#[test]
fn an_app_before_0_8_0_does_not_install_the_same_broken_version_every_night() {
    let _why = br_testwhy::why!("0.8.0 way back, 2026-12-28: 0.7.1 knows nothing of a version that was put back and started its Setup again each night, which closed the app for minutes; Setup refuses only that run, never the user's click");
    use br_installer::rollback::{is_repeat_by_old_app, kept, put_back};
    let _guard = br_installer::TestHookGuard::install(true);
    let (env, setup) = version_env("way-back-repeat");
    install(&env.ctx, &setup(&env, "0.7.1"), &InstallOpts::default()).expect("0.7.1");
    install(&env.ctx, &setup(&env, "0.8.0"), &InstallOpts::default()).expect("0.8.0");
    let exe = br_contracts::DataPaths::updates_dir(&env.ctx.home).join("0.8.0").join("Setup.exe");
    let away = Duration::from_secs(600);
    assert!(!is_repeat_by_old_app(&env.ctx, &exe, "0.8.0", false, away), "nothing was put back yet");
    put_back(&env.ctx, &kept(&env.ctx.home, &env.ctx.install_dir).unwrap()).unwrap();

    assert!(is_repeat_by_old_app(&env.ctx, &exe, "0.8.0", false, away));
    assert!(!is_repeat_by_old_app(&env.ctx, &exe, "0.8.0", false, Duration::from_secs(20)), "the user clicked");
    assert!(!is_repeat_by_old_app(&env.ctx, &exe, "0.8.0", true, away), "newer apps decide themselves");
    assert!(!is_repeat_by_old_app(&env.ctx, &exe, "0.8.1", false, away), "a newer version");
    assert!(!is_repeat_by_old_app(&env.ctx, &env.root.join("Setup.exe"), "0.8.0", false, away), "a loaded Setup");
}
