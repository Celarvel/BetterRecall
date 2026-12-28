// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Installer target locations (`install_dir`, `home`, HKCU registry prefix, Start menu folder).

use std::env;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use br_contracts::{DataPaths, InstallLayout, full_path};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_UserProgramFiles, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::InstallError;

pub const TEST_REG_PREFIX: &str = r"Software\BetterRecallTests\";

const EXTRA_INSTALL_FILES: u64 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ctx {
    pub install_dir: PathBuf,
    pub home: PathBuf,
    pub reg_prefix: String,
    pub start_menu_dir: PathBuf,
    pub temp_dir: PathBuf,
    pub start_after: bool,
    pub reopen_ui: bool,
    pub keep_old: bool,
}

impl Ctx {
    pub fn production() -> Self {
        let programs = known_folder(&FOLDERID_UserProgramFiles)
            .unwrap_or_else(|| local_app_data().join("Programs"));
        let start_menu_dir = known_folder(&FOLDERID_Programs).unwrap_or_else(|| {
            env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(local_app_data)
                .join(r"Microsoft\Windows\Start Menu\Programs")
        });
        Self {
            install_dir: programs.join("BetterRecall"),
            home: DataPaths::home(),
            reg_prefix: String::new(),
            start_menu_dir,
            temp_dir: env::temp_dir(),
            start_after: true,
            reopen_ui: true,
            keep_old: false,
        }
    }

    pub fn from_dev_root(root: &Path, reg_prefix: &str) -> Result<Self, InstallError> {
        let trimmed_prefix = reg_prefix.trim_end_matches('\\');
        if !reg_prefix.starts_with(TEST_REG_PREFIX) || trimmed_prefix.len() < TEST_REG_PREFIX.len()
        {
            return Err(InstallError::Usage(format!(
                "test/dev registry prefix must be under {TEST_REG_PREFIX} (got '{reg_prefix}')"
            )));
        }
        let root_full = full_path(root).unwrap_or_else(|_| root.to_path_buf());
        let home = root_full.join("home");
        if DataPaths::is_default_home(&root_full) || DataPaths::is_default_home(&home) {
            return Err(InstallError::Usage(
                "test/dev root must not target the default BetterRecall data folder".to_string(),
            ));
        }
        Ok(Self {
            install_dir: root_full.join("install"),
            home,
            reg_prefix: trimmed_prefix.to_string(),
            start_menu_dir: root_full.join("start-menu"),
            temp_dir: root_full.join("temp"),
            start_after: false,
            reopen_ui: true,
            keep_old: false,
        })
    }

    pub fn for_test(root: &Path, reg_prefix: &str) -> Self {
        Self::from_dev_root(root, reg_prefix)
            .unwrap_or_else(|e| panic!("invalid Ctx::for_test parameters: {e}"))
    }

    // PRIVACY: Upgrade and uninstall replace the whole folder, so a registered folder is only used when it holds BetterRecall and nothing else.
    pub fn use_registered_dir(&mut self) {
        self.find_registered_dir();
        self.follow_link();
    }

    // PRIVACY: the folder behind a link is replaced or removed as a whole, so it is only used when it holds BetterRecall and nothing else, or nothing at all.
    fn follow_link(&mut self) {
        if !crate::install::is_link(&self.install_dir) {
            return;
        }
        let target = crate::install::link_target(&self.install_dir);
        let ours = if target.exists() {
            let empty = std::fs::read_dir(&target).is_ok_and(|mut d| d.next().is_none());
            let files = if empty { Some(0) } else { crate::read_install_marker(&target).map(|m| m.file_count) };
            files.is_some_and(|n| self.is_alone(&target, n))
        } else {
            target.is_absolute() && target.parent().is_some_and(Path::is_dir)
        };
        crate::log_line(
            &self.home,
            &format!(
                "install folder {} is a link to {}: {}",
                self.install_dir.display(),
                target.display(),
                if ours { "followed" } else { "not followed, it holds other files" }
            ),
        );
        if ours {
            self.install_dir = target;
        }
    }

    fn is_alone(&self, dir: &Path, payload_files: u64) -> bool {
        let real_home = InstallLayout::real_path(&self.home);
        let real_dir = InstallLayout::real_path(dir);
        dir.parent().is_some()
            && !real_home.starts_with(&real_dir)
            && !real_dir.starts_with(&real_home)
            && count_files(dir, payload_files + EXTRA_INSTALL_FILES) <= payload_files + EXTRA_INSTALL_FILES
    }

    fn find_registered_dir(&mut self) {
        let same = |a: &Path, b: &Path| InstallLayout::real_path(a) == InstallLayout::real_path(b);
        let found = crate::registry::registered_install_dirs(self)
            .into_iter()
            .filter(|dir| dir.is_absolute() && dir.join(InstallLayout::AGENT_EXE).is_file())
            .find_map(|dir| Some((crate::read_install_marker(&dir)?.file_count, dir)));
        let Some((payload_files, dir)) = found else {
            return;
        };
        if same(&dir, &self.install_dir) {
            return;
        }
        let alone = self.is_alone(&dir, payload_files);
        crate::log_line(
            &self.home,
            &format!(
                "registered install folder {}: {}",
                dir.display(),
                if alone { "used" } else { "not used, it holds other files" }
            ),
        );
        if alone {
            self.install_dir = dir;
        }
    }

    pub fn is_dev(&self) -> bool {
        !self.reg_prefix.is_empty()
    }

    pub fn mcp_client_env(&self) -> Option<br_mcp_clients::ClientEnv> {
        if !self.is_dev() {
            return br_mcp_clients::ClientEnv::from_system();
        }
        let root = self.home.parent().unwrap_or(&self.home);
        let profile = root.join("client-profile");
        Some(br_mcp_clients::ClientEnv {
            appdata: profile.join(r"AppData\Roaming"),
            local_appdata: Some(profile.join(r"AppData\Local")),
            xdg_config_home: None,
            codex_home: None,
            home: profile,
        })
    }

    pub fn reg_key(&self, subkey: &str) -> String {
        let clean_sub = subkey.trim_start_matches('\\');
        if self.reg_prefix.is_empty() {
            clean_sub.to_string()
        } else {
            format!("{}\\{clean_sub}", self.reg_prefix.trim_end_matches('\\'))
        }
    }
}

pub(crate) fn count_files(dir: &Path, stop_above: u64) -> u64 {
    let mut count = 0;
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => dirs.push(entry.path()),
                _ => count += 1,
            }
            if count > stop_above {
                return count;
            }
        }
    }
    count
}

pub(crate) fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: id is a valid GUID; on Ok SHGetKnownFolderPath returns a non-null, NUL-terminated UTF-16
    //  buffer that we copy into OsString before freeing once with CoTaskMemFree.
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let mut len = 0usize;
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(pwstr.0, len);
        let s = OsString::from_wide(slice);
        CoTaskMemFree(Some(pwstr.0.cast()));
        Some(PathBuf::from(s))
    }
}

pub(crate) fn to_wide_nul(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

fn local_app_data() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
        .or_else(|| env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_default()
}
