//! Embeds the UI's Win32 resources into the exe: the application icon (`assets\icons\app.ico`) as
//! resource 1 and version information. Leaves the mock agent out of signed release builds (BR_TRUST_ROOT set).
//! Lists the wiki pages of `docs\wiki` for `src\wiki.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let crate_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon = crate_dir.join("..\\..\\..\\assets\\icons\\app.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=BR_TRUST_ROOT");
    println!("cargo::rustc-check-cfg=cfg(mock_agent)");
    if std::env::var("BR_TRUST_ROOT").map_or(true, |v| v.trim().is_empty()) {
        println!("cargo:rustc-cfg=mock_agent");
    }
    list_wiki_pages(&crate_dir.join("..\\..\\..\\docs\\wiki"));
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

fn list_wiki_pages(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "md") && p.file_stem().is_some_and(|s| s != "README"))
        .collect();
    files.sort();
    let mut code = String::from("&[\n");
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let head = |key: &str| {
            text.lines().skip(1).take_while(|l| *l != "---").find_map(|l| l.strip_prefix(key).map(|v| v.trim().to_string()))
        };
        if head("draft:").as_deref() == Some("true") {
            continue;
        }
        let body = match head("source:") {
            Some(source) => {
                let path = dir.join(source);
                println!("cargo:rerun-if-changed={}", path.display());
                format!("Some(include_str!({:?}))", path.display().to_string())
            }
            None => "None".to_string(),
        };
        let id = file.file_stem().unwrap().to_string_lossy();
        code.push_str(&format!("({id:?}, include_str!({:?}), {body}),\n", file.display().to_string()));
    }
    code.push(']');
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("wiki_pages.rs"), code).unwrap();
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
      VALUE "LegalCopyright", "Celarvel, AGPL-3.0-only"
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
