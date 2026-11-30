//! Embeds the UI's Win32 resources into the exe: the application icon (`assets\icons\app.ico`) as
//! resource 1 and version information. GPUI's Windows backend registers its window class with icon
//! resource 1 of the exe (`LoadImageW(module, 1)`); without it the taskbar and Alt+Tab show the
//! generic window icon (0.4.2-Prerelease.hotfix1). The linker's own manifest is left as it is.
//!
//! The resource script is compiled with the Windows SDK's `rc.exe` (the `RC` environment variable, or the
//! newest `Windows Kits\10\bin\<version>\x64\rc.exe`) and the `.res` is passed to the linker, as in
//! br-agent's build.rs.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let crate_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon = crate_dir.join("..\\..\\..\\assets\\icons\\app.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RC");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let rc_path = out.join("ui.rc");
    std::fs::write(&rc_path, resource_script(&version, &icon)).unwrap();
    let res_path = out.join("ui.res");
    let rc = find_rc().unwrap_or_else(|| {
        panic!("rc.exe not found: install the Windows 10/11 SDK or set RC to its path")
    });
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|e| panic!("running {}: {e}", rc.display()));
    assert!(status.success(), "rc.exe failed on {}", rc_path.display());
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn rc_string(p: &Path) -> String {
    p.display().to_string().replace('\\', "\\\\")
}

fn resource_script(version: &str, icon: &Path) -> String {
    let core = version.split(['-', '+']).next().unwrap_or("0.0.0");
    let mut nums: Vec<u16> = core.split('.').map(|n| n.parse().unwrap_or(0)).collect();
    nums.resize(4, 0);
    let commas = format!("{},{},{},{}", nums[0], nums[1], nums[2], nums[3]);
    let dotted = format!("{}.{}.{}.{}", nums[0], nums[1], nums[2], nums[3]);
    format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "000004b0"
    BEGIN
      VALUE "CompanyName", "Celarvel"
      VALUE "FileDescription", "BetterRecall"
      VALUE "FileVersion", "{dotted}"
      VALUE "InternalName", "BetterRecall.UI"
      VALUE "LegalCopyright", "BetterRecall contributors, AGPL-3.0-only"
      VALUE "OriginalFilename", "BetterRecall.UI.exe"
      VALUE "ProductName", "BetterRecall"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0, 1200
  END
END
"#,
        icon = rc_string(icon),
    )
}

fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RC")
        && Path::new(&p).is_file()
    {
        return Some(PathBuf::from(p));
    }
    let kits = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());
    let bin = Path::new(&kits).join(r"Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join(r"x64\rc.exe").is_file())
        .collect();
    versions.sort();
    versions.pop().map(|p| p.join(r"x64\rc.exe"))
}
