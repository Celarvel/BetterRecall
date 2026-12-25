//! Lists the pages of `docs\wiki` and their short versions in `docs\wiki\ai` for `src\lib.rs`.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("..\\..\\..\\docs\\wiki");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut pages = String::from("&[\n");
    let mut short = String::from("&[\n");
    for file in markdown_files(&dir) {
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
                format!("Some({})", include(&path))
            }
            None => "None".to_string(),
        };
        let id = file.file_stem().unwrap().to_string_lossy().into_owned();
        pages.push_str(&format!("({id:?}, {}, {body}),\n", include(&file)));
        let ai = dir.join("ai").join(format!("{id}.md"));
        if ai.is_file() {
            println!("cargo:rerun-if-changed={}", ai.display());
            short.push_str(&format!("({id:?}, {}),\n", include(&ai)));
        }
    }
    pages.push(']');
    short.push(']');
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("wiki_pages.rs"), pages).unwrap();
    std::fs::write(out.join("wiki_short.rs"), short).unwrap();
}

fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "md") && p.file_stem().is_some_and(|s| s != "README"))
        .collect();
    files.sort();
    files
}

fn include(path: &Path) -> String {
    format!("include_str!({:?})", path.display().to_string())
}
