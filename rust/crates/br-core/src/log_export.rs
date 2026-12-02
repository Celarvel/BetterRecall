// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.4 item 7: "Export logs" bundle.
//!
//! A `.tar.gz` with one Markdown file per component: `README.md`, `system.md` (the agent's system,
//! configuration and capture diagnostics), `ui.md` (the UI's own diagnostics), and `agent.md`,
//! `worker.md`, `setup.md`, `other.md` holding the log files of the logs folder in fenced blocks.
//! The logs folder is pruned to 3 days and 50 MiB, so the bundle stays under that too.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;

/// Most log text taken into one bundle.
pub const MAX_LOG_BYTES: u64 = 50 * 1024 * 1024;

/// Component a log file belongs to, by name. Pure.
pub fn component_of(file_name: &str) -> &'static str {
    let n = file_name.to_ascii_lowercase();
    if n.starts_with("agent-") || n.starts_with("core-") {
        "agent"
    } else if n.starts_with("worker-") {
        "worker"
    } else if n.starts_with("setup") || n.starts_with("install") || n.starts_with("update") {
        "setup"
    } else {
        "other"
    }
}

const COMPONENTS: [(&str, &str); 4] = [
    ("agent", "Agent log"),
    ("worker", "Worker log (AI models, text recognition, transcription)"),
    ("setup", "Setup and update log"),
    ("other", "Other logs"),
];

/// A fence longer than any backtick run in `text`, so log lines cannot end the block. Pure.
fn fence_for(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// One component's Markdown: a title, the file list, then each file in a fenced block. Pure.
pub fn component_markdown(title: &str, files: &[(String, String)]) -> String {
    let mut md = format!("# {title}\n\n");
    if files.is_empty() {
        md.push_str("No log files.\n");
        return md;
    }
    md.push_str("Files:\n\n");
    for (name, text) in files {
        md.push_str(&format!("- {name} ({} bytes)\n", text.len()));
    }
    for (name, text) in files {
        let fence = fence_for(text);
        md.push_str(&format!("\n## {name}\n\n{fence}text\n{}", text.replace("\r\n", "\n")));
        if !text.ends_with('\n') {
            md.push('\n');
        }
        md.push_str(&fence);
        md.push('\n');
    }
    md
}

/// A ustar header for a regular file. Pure.
pub fn tar_header(name: &str, size: u64, mtime: u64) -> [u8; 512] {
    let mut h = [0u8; 512];
    let put = |h: &mut [u8; 512], at: usize, len: usize, s: &[u8]| {
        let n = s.len().min(len);
        h[at..at + n].copy_from_slice(&s[..n]);
    };
    let octal = |v: u64, width: usize| format!("{v:0w$o}\0", w = width - 1);
    put(&mut h, 0, 100, name.as_bytes());
    put(&mut h, 100, 8, octal(0o644, 8).as_bytes());
    put(&mut h, 108, 8, octal(0, 8).as_bytes());
    put(&mut h, 116, 8, octal(0, 8).as_bytes());
    put(&mut h, 124, 12, octal(size, 12).as_bytes());
    put(&mut h, 136, 12, octal(mtime, 12).as_bytes());
    h[148..156].copy_from_slice(b"        ");
    h[156] = b'0';
    put(&mut h, 257, 6, b"ustar\0");
    put(&mut h, 263, 2, b"00");
    put(&mut h, 265, 32, b"betterrecall");
    put(&mut h, 297, 32, b"betterrecall");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    put(&mut h, 148, 8, format!("{sum:06o}\0 ").as_bytes());
    h
}

/// Writes `entries` as a gzip-compressed tar. Pure apart from `out`.
pub fn write_tar_gz(entries: &[(String, Vec<u8>)], mtime: u64, out: impl Write) -> io::Result<()> {
    let mut gz = GzEncoder::new(out, Compression::default());
    for (name, data) in entries {
        gz.write_all(&tar_header(name, data.len() as u64, mtime))?;
        gz.write_all(data)?;
        let pad = (512 - data.len() % 512) % 512;
        gz.write_all(&vec![0u8; pad])?;
    }
    gz.write_all(&[0u8; 1024])?;
    gz.finish()?.flush()
}

/// Log files of `logs_dir`, oldest first, grouped by component, up to [`MAX_LOG_BYTES`].
pub fn read_logs(logs_dir: &Path) -> Vec<(&'static str, String, String)> {
    let Ok(rd) = fs::read_dir(logs_dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, String, std::path::PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let meta = e.metadata().ok()?;
            (meta.is_file() && name.to_ascii_lowercase().ends_with(".log")).then(|| {
                (
                    meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    name,
                    e.path(),
                )
            })
        })
        .collect();
    files.sort();
    let mut total = 0u64;
    let mut out = Vec::new();
    // Newest are kept when the cap is reached: walk newest first, then restore the order.
    for (_, name, path) in files.into_iter().rev() {
        let Ok(bytes) = fs::read(&path) else { continue };
        if total + bytes.len() as u64 > MAX_LOG_BYTES {
            break;
        }
        total += bytes.len() as u64;
        out.push((component_of(&name), name, String::from_utf8_lossy(&bytes).into_owned()));
    }
    out.reverse();
    out
}

/// What was written.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsExportResult {
    pub bytes: u64,
    pub log_files: usize,
}

/// The bundle's entries (file name, Markdown bytes).
pub fn bundle_entries(
    logs: &[(&'static str, String, String)],
    system_text: &str,
    ui_text: &str,
    version: &str,
    created: &str,
) -> Vec<(String, Vec<u8>)> {
    let mut entries = Vec::new();
    let readme = format!(
        "# BetterRecall logs\n\nBetterRecall {version}, exported {created}.\n\n\
         Logs never hold captured content: no screen text, titles, searches or transcripts. \
         Settings that are lists or paths are shown only as a count or as set/empty.\n\n\
         - system.md: system, configuration and capture diagnostics from the agent\n\
         - ui.md: the app window's diagnostics\n\
         - agent.md, worker.md, setup.md, other.md: the log files of the last 3 days\n"
    );
    entries.push(("README.md".to_string(), readme.into_bytes()));
    let block = |title: &str, body: &str| {
        let fence = fence_for(body);
        format!("# {title}\n\n{fence}text\n{}\n{fence}\n", body.trim_end().replace("\r\n", "\n"))
    };
    entries.push((
        "system.md".to_string(),
        block("System and configuration", if system_text.is_empty() { "Not available." } else { system_text }).into_bytes(),
    ));
    entries.push((
        "ui.md".to_string(),
        block("App window diagnostics", if ui_text.is_empty() { "Not available." } else { ui_text }).into_bytes(),
    ));
    for (component, title) in COMPONENTS {
        let files: Vec<(String, String)> = logs
            .iter()
            .filter(|(c, _, _)| *c == component)
            .map(|(_, n, t)| (n.clone(), t.clone()))
            .collect();
        entries.push((format!("{component}.md"), component_markdown(title, &files).into_bytes()));
    }
    entries
}

/// Writes the bundle to `dest` (through a `.part` file renamed at the end).
pub fn write_bundle(
    logs_dir: &Path,
    dest: &Path,
    system_text: &str,
    ui_text: &str,
    version: &str,
) -> io::Result<LogsExportResult> {
    let logs = read_logs(logs_dir);
    let now = chrono::Local::now();
    let entries = bundle_entries(
        &logs,
        system_text,
        ui_text,
        version,
        &now.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
    );
    let part = dest.with_extension("gz.part");
    {
        let f = fs::File::create(&part)?;
        let w = io::BufWriter::new(f);
        if let Err(e) = write_tar_gz(&entries, now.timestamp().max(0) as u64, w) {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
    }
    if let Err(e) = fs::rename(&part, dest) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    Ok(LogsExportResult {
        bytes: fs::metadata(dest).map(|m| m.len()).unwrap_or(0),
        log_files: logs.len(),
    })
}

/// A destination the agent writes: absolute, `.tar.gz`, no wildcard or quote characters. Pure.
pub fn valid_dest(path: &str) -> bool {
    let p = path.trim();
    let lower = p.to_ascii_lowercase();
    !p.is_empty()
        && Path::new(p).is_absolute()
        && lower.ends_with(".tar.gz")
        && !p.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
}
