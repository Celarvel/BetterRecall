// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Stable MCP relay copy, CLI shim placement/removal under `<home>\app\bin`,
//! and launcher-era install cleanup under `<home>\app`.

use std::fs;
use std::path::{Component, Path, PathBuf};

use br_contracts::{DataPaths, InstallLayout};
use br_mcp_clients::RELAY_INSTALL_FILE;

use crate::InstallError;
use crate::ctx::Ctx;
use crate::log::log_line;

const OLD_SUFFIX: &str = ".old-";
const TMP_PREFIX: &str = ".tmp-";
const LEGACY_CURRENT: &str = "current";
const LEGACY_AUTOSTART_EXE: &str = "BetterRecall.exe";

/// Returns `<home>\app`.
pub fn app_dir(home: &Path) -> PathBuf {
    home.join("app")
}

/// Returns `<home>\app\bin`.
pub fn bin_dir(home: &Path) -> PathBuf {
    app_dir(home).join("bin")
}

/// Returns `<home>\app\bin\betterrecall-mcp.exe`.
pub fn relay_path(home: &Path) -> PathBuf {
    DataPaths::mcp_relay(home)
}

/// Returns `<home>\app\bin\betterrecall.cmd`.
pub fn cli_shim_path(home: &Path) -> PathBuf {
    bin_dir(home).join(InstallLayout::CLI_SHIM)
}

/// Copies `<install>\betterrecall-mcp.exe` to `<home>\app\bin\betterrecall-mcp.exe` (renaming
/// an in-use destination to `betterrecall-mcp.exe.old-<n>` first), sweeps stale `.old-*` files
/// in `<home>\app\bin`, and writes `<home>\app\bin\betterrecall.cmd`.
pub fn place_relay_and_shim(ctx: &Ctx) -> Result<(), InstallError> {
    let bin = bin_dir(&ctx.home);
    fs::create_dir_all(&bin).map_err(|e| {
        InstallError::io(
            format!("creating relay/shim folder {}", bin.display()),
            e,
        )
    })?;

    sweep_old_files(&bin, &ctx.home);

    let src_mcp = ctx.install_dir.join(InstallLayout::MCP_EXE);
    if src_mcp.is_file() {
        let dst_mcp = bin.join(InstallLayout::MCP_EXE);
        copy_with_rename_aside(&src_mcp, &dst_mcp, &ctx.home)?;
        log_line(
            &ctx.home,
            &format!("shims: updated MCP relay {}", dst_mcp.display()),
        );
    } else {
        log_line(
            &ctx.home,
            &format!(
                "shims: {} not present in install dir; skipped relay copy",
                InstallLayout::MCP_EXE
            ),
        );
    }

    // D3: the relay reads this record before the registry, so it starts the server of this
    // installation (dev-root and other non-default data folders included), not the production one.
    let record = bin.join(RELAY_INSTALL_FILE);
    let install_full =
        br_contracts::full_path(&ctx.install_dir).unwrap_or_else(|_| ctx.install_dir.clone());
    let record_text = format!("{}\r\n", install_full.display());
    write_with_rename_aside(&record, record_text.as_bytes(), &ctx.home)?;
    log_line(
        &ctx.home,
        &format!("shims: wrote relay install record {}", record.display()),
    );

    let cli_exe = install_full.join(InstallLayout::CLI_EXE);
    let shim_content = shim_text(&bin, &cli_exe, short_path);
    let dst_shim = bin.join(InstallLayout::CLI_SHIM);
    write_with_rename_aside(&dst_shim, shim_content.as_bytes(), &ctx.home)?;
    log_line(
        &ctx.home,
        &format!("shims: wrote CLI shim {}", dst_shim.display()),
    );
    if !shim_content.is_ascii() {
        log_line(
            &ctx.home,
            "shims: CLI shim names a non-ASCII path cmd.exe may misread; run betterrecall.exe from the install folder if it fails",
        );
    }

    Ok(())
}

/// Text of `<bin>\betterrecall.cmd` starting `cli_exe` (sweep 9 D2). cmd.exe decodes batch
/// lines with the console (OEM) code page and expands `%` even inside quotes, so the shim must
/// not carry a literal non-ASCII path or a bare `%`. Preferred form: `%~dp0`-relative
/// (`@"%~dp0..\..\..\Programs\BetterRecall\betterrecall.exe" %*`); cmd fills `%~dp0` from the
/// shim's real (Unicode) location and never re-expands it. When the part after the common folder
/// is not ASCII, or the two paths share no root, the 8.3 short path from `short` (if ASCII), else
/// the absolute path. Every literal `%` is written as `%%`.
pub(crate) fn shim_text(
    bin: &Path,
    cli_exe: &Path,
    short: impl FnOnce(&Path) -> Option<PathBuf>,
) -> String {
    let target = match relative_path(bin, cli_exe) {
        Some(rel) if rel.is_ascii() => format!("%~dp0{}", batch_literal(&rel)),
        _ => {
            let abs = short(cli_exe)
                .filter(|p| p.to_string_lossy().is_ascii())
                .unwrap_or_else(|| cli_exe.to_path_buf());
            batch_literal(&abs.to_string_lossy())
        }
    };
    format!("@\"{target}\" %*\r\n")
}

fn batch_literal(s: &str) -> String {
    s.replace('%', "%%")
}

/// `file` relative to `dir` (`..\..\x\y`), when both are absolute paths on the same root.
/// Components compare case-insensitively, as Windows does.
fn relative_path(dir: &Path, file: &Path) -> Option<String> {
    let a: Vec<Component> = dir.components().collect();
    let b: Vec<Component> = file.components().collect();
    let plain = |c: &&Component| {
        matches!(
            c,
            Component::Prefix(_) | Component::RootDir | Component::Normal(_)
        )
    };
    if !a.iter().all(|c| plain(&c)) || !b.iter().all(|c| plain(&c)) {
        return None;
    }
    if !matches!(a.first(), Some(Component::Prefix(_))) || a.get(1) != Some(&Component::RootDir) {
        return None;
    }
    let same = |x: &Component, y: &Component| {
        x.as_os_str().to_string_lossy().to_lowercase()
            == y.as_os_str().to_string_lossy().to_lowercase()
    };
    let common = a.iter().zip(&b).take_while(|(x, y)| same(x, y)).count();
    if common < 2 || common >= b.len() {
        return None;
    }
    let mut parts: Vec<String> = vec!["..".to_string(); a.len() - common];
    parts.extend(
        b[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    Some(parts.join("\\"))
}

/// 8.3 short form of an existing path, `None` when the volume has no short names.
fn short_path(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let needed = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), None) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let len = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

/// C4: removes the `betterrecall` entry from every AI client config (Claude Desktop, Cursor,
/// Codex, ...) whose command points into `<home>`, i.e. at the relay this uninstall removes.
/// Other entries and the `.bak-betterrecall` files stay. Logs each result; never fails.
/// The profile comes from [`Ctx::mcp_client_env`]: tests and dev roots use a fake one under the
/// dev root, never the user's real AI client configs.
pub fn remove_client_entries(ctx: &Ctx) {
    let Some(env) = ctx.mcp_client_env() else {
        log_line(
            &ctx.home,
            "shims: USERPROFILE or APPDATA unset; MCP client entries not checked",
        );
        return;
    };
    for (id, res) in br_mcp_clients::remove_entries_into(&env, &ctx.home) {
        match res {
            Ok(change) => log_line(
                &ctx.home,
                &format!(
                    "shims: removed MCP client entry {id} from {}",
                    change.path.display()
                ),
            ),
            Err(e) => log_line(
                &ctx.home,
                &format!("shims: could not remove MCP client entry {id}: {e}"),
            ),
        }
    }
}

/// Removes `<home>\app\bin\betterrecall-mcp.exe`, its `install.path` record and
/// `<home>\app\bin\betterrecall.cmd` (renaming any in-use file to `.old-<n>` and logging; never
/// fails the uninstall), sweeps stale `.old-*` files, and removes `<home>\app\bin` and
/// `<home>\app` if empty.
pub fn remove_relay_and_shim(ctx: &Ctx) {
    let bin = bin_dir(&ctx.home);
    if bin.is_dir() {
        for name in [
            InstallLayout::MCP_EXE,
            RELAY_INSTALL_FILE,
            InstallLayout::CLI_SHIM,
        ] {
            remove_or_rename_aside(&bin.join(name), &ctx.home);
        }
        sweep_old_files(&bin, &ctx.home);
        let _ = fs::remove_dir(&bin);
    }
    let app = app_dir(&ctx.home);
    if app.is_dir() {
        let _ = fs::remove_dir(&app);
    }
}

/// Cleans up launcher-era installs under `<home>\app`:
/// - version folders (`InstallLayout::is_version_folder`)
/// - `.tmp-*` leftovers in `<home>\app` and `<home>\app\bin`
/// - `bin\current` and `bin\BetterRecall.exe`
///
/// Anything in use is skipped and logged on one line; never fails the install.
/// Never touches anything else in `<home>`.
pub fn cleanup_launcher_installs(home: &Path) {
    let app = app_dir(home);
    if !app.is_dir() {
        return;
    }

    let images = crate::running::running_images();
    if let Ok(entries) = fs::read_dir(&app) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir()
                && (InstallLayout::is_version_folder(name_str) || name_str.starts_with(TMP_PREFIX))
            {
                if crate::running::any_image_under(&images, &path) {
                    log_line(
                        home,
                        &format!("cleanup: skipped folder a running program uses {}", path.display()),
                    );
                    continue;
                }
                match fs::remove_dir_all(&path) {
                    Ok(()) => log_line(
                        home,
                        &format!("cleanup: removed launcher folder {}", path.display()),
                    ),
                    Err(e) => log_line(
                        home,
                        &format!("cleanup: skipped in-use folder {}: {e}", path.display()),
                    ),
                }
            } else if meta.is_file() && name_str.starts_with(TMP_PREFIX) {
                match fs::remove_file(&path) {
                    Ok(()) => log_line(
                        home,
                        &format!("cleanup: removed leftover file {}", path.display()),
                    ),
                    Err(e) => log_line(
                        home,
                        &format!("cleanup: skipped in-use file {}: {e}", path.display()),
                    ),
                }
            }
        }
    }

    let bin = bin_dir(home);
    if bin.is_dir() {
        for legacy in [LEGACY_CURRENT, LEGACY_AUTOSTART_EXE] {
            let path = bin.join(legacy);
            if path.exists() {
                match fs::remove_file(&path) {
                    Ok(()) => log_line(
                        home,
                        &format!("cleanup: removed launcher file {}", path.display()),
                    ),
                    Err(e) => log_line(
                        home,
                        &format!("cleanup: skipped in-use file {}: {e}", path.display()),
                    ),
                }
            }
        }
        if let Ok(entries) = fs::read_dir(&bin) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if !name_str.starts_with(TMP_PREFIX) {
                    continue;
                }
                let path = entry.path();
                let res = if entry.metadata().is_ok_and(|m| m.is_dir()) {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                match res {
                    Ok(()) => log_line(
                        home,
                        &format!("cleanup: removed leftover {}", path.display()),
                    ),
                    Err(e) => log_line(
                        home,
                        &format!("cleanup: skipped in-use {}: {e}", path.display()),
                    ),
                }
            }
        }
    }
}

/// Best-effort deletion of stale `*.old-*` files in `dir`.
pub fn sweep_old_files(dir: &Path, home: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.contains(OLD_SUFFIX) {
            continue;
        }
        let path = entry.path();
        if entry.metadata().is_ok_and(|m| m.is_file()) {
            match fs::remove_file(&path) {
                Ok(()) => log_line(
                    home,
                    &format!("shims: swept stale file {}", path.display()),
                ),
                Err(e) => {
                    // C8: Still in use by an open relay session; log and leave for next run.
                    log_line(
                        home,
                        &format!("shims: skipped locked relay file {}: {e}", path.display()),
                    );
                }
            }
        }
    }
}

fn copy_with_rename_aside(src: &Path, dst: &Path, home: &Path) -> Result<(), InstallError> {
    match fs::copy(src, dst) {
        Ok(_) => Ok(()),
        Err(_) if dst.exists() => {
            let aside = next_old_path(dst);
            fs::rename(dst, &aside).map_err(|e| {
                InstallError::io(
                    format!(
                        "renaming in-use {} to {}",
                        dst.display(),
                        aside.display()
                    ),
                    e,
                )
            })?;
            log_line(
                home,
                &format!(
                    "shims: renamed in-use {} to {}",
                    dst.display(),
                    aside.display()
                ),
            );
            fs::copy(src, dst).map_err(|e| {
                InstallError::io(format!("copying {} to {}", src.display(), dst.display()), e)
            })?;
            Ok(())
        }
        Err(e) => Err(InstallError::io(
            format!("copying {} to {}", src.display(), dst.display()),
            e,
        )),
    }
}

fn write_with_rename_aside(dst: &Path, data: &[u8], home: &Path) -> Result<(), InstallError> {
    match fs::write(dst, data) {
        Ok(()) => Ok(()),
        Err(_) if dst.exists() => {
            let aside = next_old_path(dst);
            fs::rename(dst, &aside).map_err(|e| {
                InstallError::io(
                    format!(
                        "renaming in-use {} to {}",
                        dst.display(),
                        aside.display()
                    ),
                    e,
                )
            })?;
            log_line(
                home,
                &format!(
                    "shims: renamed in-use {} to {}",
                    dst.display(),
                    aside.display()
                ),
            );
            fs::write(dst, data)
                .map_err(|e| InstallError::io(format!("writing {}", dst.display()), e))
        }
        Err(e) => Err(InstallError::io(format!("writing {}", dst.display()), e)),
    }
}

fn remove_or_rename_aside(path: &Path, home: &Path) {
    if !path.exists() {
        return;
    }
    match fs::remove_file(path) {
        Ok(()) => log_line(home, &format!("shims: removed {}", path.display())),
        Err(remove_err) => {
            let aside = next_old_path(path);
            match fs::rename(path, &aside) {
                Ok(()) => log_line(
                    home,
                    &format!(
                        "shims: renamed in-use {} to {} during uninstall ({remove_err})",
                        path.display(),
                        aside.display()
                    ),
                ),
                Err(rename_err) => log_line(
                    home,
                    &format!(
                        "shims: could not remove or rename {} during uninstall ({remove_err}; {rename_err})",
                        path.display()
                    ),
                ),
            }
        }
    }
}

fn next_old_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for n in 1u64.. {
        let cand = parent.join(format!("{base}{OLD_SUFFIX}{n}"));
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!("u64 counter exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn no_short(_: &Path) -> Option<PathBuf> {
        None
    }

    #[test]
    fn shim_text_is_dp0_relative_for_production_and_dev_layouts() {
        let prod = shim_text(
            Path::new(r"C:\Users\Nguyễn\AppData\Local\BetterRecall\app\bin"),
            Path::new(r"C:\Users\Nguyễn\AppData\Local\Programs\BetterRecall\betterrecall.exe"),
            no_short,
        );
        assert_eq!(
            prod,
            "@\"%~dp0..\\..\\..\\Programs\\BetterRecall\\betterrecall.exe\" %*\r\n"
        );
        assert!(prod.is_ascii());

        let dev = shim_text(
            Path::new(r"C:\Users\W\Desktop\pct%root\home\app\bin"),
            Path::new(r"c:\users\w\desktop\PCT%ROOT\install\betterrecall.exe"),
            no_short,
        );
        assert_eq!(
            dev,
            "@\"%~dp0..\\..\\..\\install\\betterrecall.exe\" %*\r\n"
        );
    }

    #[test]
    fn shim_text_escapes_percent_and_falls_back_for_other_roots() {
        let rel_pct = shim_text(
            Path::new(r"C:\r\home\app\bin"),
            Path::new(r"C:\r\in%st%\betterrecall.exe"),
            no_short,
        );
        assert_eq!(
            rel_pct,
            "@\"%~dp0..\\..\\..\\in%%st%%\\betterrecall.exe\" %*\r\n"
        );

        // Different drives: absolute path, `%` doubled.
        let abs = shim_text(
            Path::new(r"C:\h\app\bin"),
            Path::new(r"D:\a%b\betterrecall.exe"),
            no_short,
        );
        assert_eq!(abs, "@\"D:\\a%%b\\betterrecall.exe\" %*\r\n");

        // Non-ASCII part below the common folder: the ASCII short path is used when there is one.
        let short = shim_text(
            Path::new(r"C:\h\app\bin"),
            Path::new(r"C:\Tést\betterrecall.exe"),
            |_| Some(PathBuf::from(r"C:\TST~1\BETTER~1.EXE")),
        );
        assert_eq!(short, "@\"C:\\TST~1\\BETTER~1.EXE\" %*\r\n");
        let no_short_name = shim_text(
            Path::new(r"C:\h\app\bin"),
            Path::new(r"C:\Tést\betterrecall.exe"),
            |_| Some(PathBuf::from(r"C:\Tést\betterrecall.exe")),
        );
        assert_eq!(no_short_name, "@\"C:\\Tést\\betterrecall.exe\" %*\r\n");
    }

    fn test_base() -> PathBuf {
        std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"))
    }

    /// Writes a shim for `<root>\home\app\bin` -> `<install>\betterrecall.exe` (a copy of
    /// hostname.exe) and runs it through cmd.exe from its own folder, as a user would.
    fn run_shim(root: &Path, install: &Path) -> (Option<i32>, String) {
        let bin = root.join("home").join("app").join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(install).unwrap();
        let system = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        fs::copy(
            system.join("System32").join("HOSTNAME.EXE"),
            install.join(InstallLayout::CLI_EXE),
        )
        .unwrap();
        let cli_exe = install.join(InstallLayout::CLI_EXE);
        let text = shim_text(&bin, &cli_exe, short_path);
        fs::write(bin.join(InstallLayout::CLI_SHIM), text.as_bytes()).unwrap();
        let out = Command::new("cmd.exe")
            // `.\` because cmd may not search the current folder (NoDefaultCurrentDirectoryInExePath).
            .args(["/d", "/c", r".\betterrecall.cmd"])
            .current_dir(&bin)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )
    }

    #[test]
    fn shim_runs_from_non_ascii_and_percent_paths() {
        let expected = Command::new("hostname").output().unwrap();
        let expected = String::from_utf8_lossy(&expected.stdout).trim().to_string();
        assert!(!expected.is_empty());

        let base = test_base().join(format!(
            "shim-d2-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        for name in ["Tést root", "pct%root", "Nguyễn"] {
            let root = base.join(name);
            let (code, out) = run_shim(&root, &root.join("install"));
            assert_eq!(code, Some(0), "{name}: {out}");
            assert_eq!(out, expected, "{name}");
        }
        // `%` below the common folder is written as `%%`.
        let root = base.join("plain");
        let (code, out) = run_shim(&root, &root.join("in%st%x"));
        assert_eq!(code, Some(0), "{out}");
        assert_eq!(out, expected);
        let _ = fs::remove_dir_all(&base);
    }
}
