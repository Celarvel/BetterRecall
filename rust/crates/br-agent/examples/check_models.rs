// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Checks models on the devices of this PC the way the agent does it and prints one line each.
//! Usage: check_models <br-worker.exe> <home> <models folder> <limit in MB> <model> <device> [precision] [runtime]
//! Device: cpu, npu, igpu, or a part of the instance id of a card such as VEN_10DE.

use std::path::Path;

use br_agent::worker::device_check::{Situation, run_check};
use br_agent::worker::worker_supervisor::ProcessWorkerLauncher;
use br_contracts::{CheckRequest, DeviceId, ModelPlacement, graphics_cards};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [worker, home, models, limit, model, device, more @ ..] = args.as_slice() else {
        eprintln!("see the head of this file");
        return;
    };
    let device = match device.as_str() {
        "cpu" => DeviceId::cpu(),
        "npu" => DeviceId::npu(),
        part => {
            let fits = |c: &br_contracts::GraphicsCard| {
                if part == "igpu" { c.integrated } else { c.id.as_str().contains(part) }
            };
            match graphics_cards().into_iter().find(fits) {
                Some(c) => c.id,
                None => return println!("{model} {part}: no such card"),
            }
        }
    };
    let settings = serde_json::json!({"inference": {"modelDir": models}, "log": {"level": "info"}}).to_string();
    let launcher = ProcessWorkerLauncher::new(worker.into(), || false, Some(std::sync::Arc::new(move || settings.clone())));
    let request = CheckRequest {
        model: model.clone(),
        on: ModelPlacement {
            device,
            precision: more.first().filter(|p| *p != "-").cloned(),
            runtime: more.get(1).filter(|r| *r != "-").cloned(),
        },
    };
    let before = Situation::memory();
    let mut least = before;
    let limit: u32 = limit.parse().unwrap_or(12_000);
    let (outcome, peak) = run_check(
        |job| launcher.start_check(&request, Path::new(home), job),
        limit,
        || {
            let now = Situation::memory();
            least = (least.0.min(now.0), least.1.min(now.1));
            if now.1 < 8000 { Err(br_agent::worker::device_check::NotNow::Memory) } else { Ok(()) }
        },
    );
    let system = before.1.saturating_sub(least.1);
    match outcome {
        br_agent::worker::device_check::Outcome::Answered(r) => {
            let s = r.setup.as_ref();
            println!(
                "{model} {} {} {} | {:?} {} | load {} first {} median {:.0} slowest {} | job {peak} MB, whole PC {system} MB | {}",
                request.on.device,
                s.and_then(|s| s.precision.as_deref()).unwrap_or("-"),
                s.and_then(|s| s.variant.as_deref()).unwrap_or("-"),
                r.verdict,
                r.detail.as_deref().unwrap_or(""),
                r.load_ms,
                r.totals.first_us / 1000,
                r.totals.times.median().unwrap_or(0.0),
                r.slowest_ms,
                r.ran_on.join("; "),
            );
        }
        other => println!("{model} {} | {other:?} | job {peak} MB, whole PC {system} MB", request.on.device),
    }
}
