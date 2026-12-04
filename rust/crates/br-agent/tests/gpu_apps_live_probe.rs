// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Live check of the 0.4.5 GPU yield probe on this PC (ignored: needs real GPU counters).
//! `cargo test -p br-agent --test gpu_apps_live_probe -- --ignored --nocapture`

use std::path::Path;

use br_agent::scheduling::GpuApps;

#[test]
#[ignore]
fn lists_programs_running_ai_on_the_gpu() {
    let mut apps = GpuApps::new(Path::new(r"C:\Program Files\BetterRecall"));
    assert!(apps.scan().is_empty(), "the first sample has no rates yet");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let t = std::time::Instant::now();
    let found = apps.scan();
    println!("scan took {:?}", t.elapsed());
    for p in &found {
        println!("{} pid {} {} {} MB", p.name, p.pid, p.runtime, p.vram_mb);
    }
    println!("{} program(s)", found.len());
}
