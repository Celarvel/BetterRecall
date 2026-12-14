// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.4 item 7: the "Export logs" bundle.

mod common;

use std::fs;
use std::io::Read;

use br_core::log_export::{
    bundle_entries, component_markdown, component_of, tar_header, valid_dest, write_bundle,
    write_tar_gz,
};
use flate2::read::GzDecoder;

fn untar(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 512 <= bytes.len() {
        let h = &bytes[at..at + 512];
        if h.iter().all(|&b| b == 0) {
            break;
        }
        let name = String::from_utf8(h[..100].split(|&b| b == 0).next().unwrap().to_vec()).unwrap();
        let size = u64::from_str_radix(
            std::str::from_utf8(&h[124..135]).unwrap().trim_matches(char::from(0)),
            8,
        )
        .unwrap() as usize;
        let stored = u32::from_str_radix(
            std::str::from_utf8(&h[148..154]).unwrap(),
            8,
        )
        .unwrap();
        let mut sum = 0u32;
        for (i, &b) in h.iter().enumerate() {
            sum += if (148..156).contains(&i) { 32 } else { u32::from(b) };
        }
        assert_eq!(stored, sum, "checksum of {name}");
        assert_eq!(b"ustar\0", &h[257..263]);
        at += 512;
        out.push((name, bytes[at..at + size].to_vec()));
        at += size.div_ceil(512) * 512;
    }
    out
}

#[test]
fn tar_gz_round_trips_with_valid_headers() {
    let _why = br_testwhy::why!("documented: logs-export writes a valid 512-byte-aligned ustar gzip tar archive (agents.md 2.2, 3.4)");
    let entries = vec![
        ("a.md".to_string(), b"hello".to_vec()),
        ("b.md".to_string(), vec![b'x'; 1024]),
        ("empty.md".to_string(), Vec::new()),
    ];
    let mut gz = Vec::new();
    write_tar_gz(&entries, 1_764_000_000, &mut gz).unwrap();
    let mut tar = Vec::new();
    GzDecoder::new(&gz[..]).read_to_end(&mut tar).unwrap();
    assert_eq!(0, tar.len() % 512);
    assert_eq!(entries, untar(&tar));
    assert_eq!(512, tar_header("x", 1, 0).len());
}

#[test]
fn logs_are_grouped_by_component_and_fenced_safely() {
    let _why = br_testwhy::why!("documented: logs-export groups log files into agent/worker/setup/other Markdown and widens code fences past inner backticks (agents.md 2.2)");
    assert_eq!("agent", component_of("agent-20261202.log"));
    assert_eq!("worker", component_of("Worker-20261202-101010.log"));
    assert_eq!("setup", component_of("setup.log"));
    assert_eq!("other", component_of("ui-crash.log"));
    let md = component_markdown(
        "Agent log",
        &[("agent-1.log".into(), "line ``` inside\r\nnext\r\n".into())],
    );
    assert!(md.starts_with("# Agent log\n"));
    assert!(md.contains("- agent-1.log ("));
    assert!(md.contains("````text\nline ``` inside\nnext\n````\n"), "{md}");
    assert!(component_markdown("Setup", &[]).contains("No log files."));
}

#[test]
fn only_absolute_tar_gz_paths_are_written() {
    let _why = br_testwhy::why!("documented: logs-export rejects relative paths, non-.tar.gz extensions and invalid characters (agents.md 2.2)");
    assert!(valid_dest(r"C:\Users\x\Downloads\logs.tar.gz"));
    assert!(valid_dest(r"D:\a\LOGS.TAR.GZ"));
    assert!(!valid_dest("logs.tar.gz"));
    assert!(!valid_dest(r"C:\a\logs.zip"));
    assert!(!valid_dest(r"C:\a\lo*gs.tar.gz"));
    assert!(!valid_dest(""));
}

#[test]
fn bundle_has_one_markdown_file_per_component() {
    let _why = br_testwhy::why!("documented: logs-export bundle contains README.md, system.md, ui.md, agent.md, worker.md, setup.md and other.md (agents.md 2.2)");
    let logs = vec![
        ("agent", "agent-20261202.log".to_string(), "INF agent start\n".to_string()),
        ("worker", "worker-20261202.log".to_string(), "INF worker up\n".to_string()),
    ];
    let e = bundle_entries(&logs, "diag system: x", "BetterRecall UI 0.4.4", "0.4.4", "now");
    let names: Vec<&str> = e.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        vec!["README.md", "system.md", "ui.md", "agent.md", "worker.md", "setup.md", "other.md"],
        names
    );
    let text = |n: &str| String::from_utf8(e.iter().find(|(x, _)| x == n).unwrap().1.clone()).unwrap();
    assert!(text("agent.md").contains("INF agent start"));
    assert!(text("system.md").contains("diag system: x"));
    assert!(text("ui.md").contains("BetterRecall UI 0.4.4"));
    assert!(text("setup.md").contains("No log files."));
}

#[test]
fn write_bundle_reads_the_logs_folder() {
    let _why = br_testwhy::why!("documented: logs-export reads only .log files from logs/ and atomically renames from .part to final .tar.gz (agents.md 2.2)");
    let root = common::test_tmp_root()
        .join("br-core-logexport")
        .join(format!("{}", std::process::id()));
    let logs = root.join("logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("agent-20261202.log"), "INF agent running\r\n").unwrap();
    fs::write(logs.join("setup.log"), "setup done\r\n").unwrap();
    fs::write(logs.join("notes.txt"), "not a log").unwrap();
    let dest = root.join("out.tar.gz");
    let r = write_bundle(&logs, &dest, "sys", "ui", "0.4.4").unwrap();
    assert_eq!(2, r.log_files);
    assert!(r.bytes > 0);
    assert!(!root.join("out.tar.gz.part").exists());
    let mut tar = Vec::new();
    GzDecoder::new(fs::File::open(&dest).unwrap()).read_to_end(&mut tar).unwrap();
    let entries = untar(&tar);
    let agent = entries.iter().find(|(n, _)| n == "agent.md").unwrap();
    assert!(String::from_utf8_lossy(&agent.1).contains("INF agent running"));
    assert!(!entries.iter().any(|(_, d)| String::from_utf8_lossy(d).contains("not a log")));
    let _ = fs::remove_dir_all(&root);
}
