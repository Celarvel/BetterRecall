// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Retrieval benchmark harness (port of Scripts/retrieval/agent). Copied into an install folder as
//! `BetterRecall.Agent.exe` next to `worker\`, it starts the real worker, embeds every image and
//! query of a `render.py` set and writes the vectors as JSON for `Scripts/retrieval/score.py`.
//!
//! `br-retrieval-harness <home> <imgDir> <out.json>`
//!
//! Output: `{"device","model","helloMs","imageMs":[..],"queryMs":[..],"images":{name:[f32..]},"queries":{text:[f32..]}}`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use br_conformance::worker::{ChildGuard, WorkerServer};
use br_contracts::{BinaryFrame, InstallLayout, PipeNames, WorkerRequest, WorkerResponse};
use serde::Serialize;
use serde::ser::SerializeMap;
use serde_json::Value;

/// A JSON object that keeps insertion order (a later duplicate key replaces the value in place).
#[derive(Default)]
struct Ordered(Vec<(String, Vec<f32>)>);

impl Ordered {
    fn insert(&mut self, k: String, v: Vec<f32>) {
        match self.0.iter_mut().find(|(key, _)| *key == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k, v)),
        }
    }
}

impl Serialize for Ordered {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    device: String,
    model: String,
    hello_ms: u64,
    image_ms: Vec<u64>,
    query_ms: Vec<u64>,
    images: Ordered,
    queries: Ordered,
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(1);
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [home, img_dir, out_file] = args.as_slice() else {
        fail("usage: BetterRecall.Agent.exe (retrieval harness) <home> <imgDir> <out.json>");
    };
    let img_dir = Path::new(img_dir);
    let set_text = fs::read_to_string(img_dir.join("set.json"))
        .unwrap_or_else(|e| fail(format!("read set.json: {e}")));
    let set: Value =
        serde_json::from_str(&set_text).unwrap_or_else(|e| fail(format!("set.json: {e}")));

    let worker_exe = InstallLayout::full(&exe_dir(), InstallLayout::WORKER_EXE);
    let name = PipeNames::new_worker();
    let server = WorkerServer::create(&name, Duration::from_secs(30 * 60))
        .unwrap_or_else(|e| fail(format!("pipe create: {e}")));
    let mut worker = ChildGuard::new(
        Command::new(&worker_exe)
            .args(["--pipe", name.as_str(), "--home", home.as_str()])
            .spawn()
            .unwrap_or_else(|e| fail(format!("start {}: {e}", worker_exe.display()))),
    );
    server
        .accept()
        .unwrap_or_else(|e| fail(format!("worker did not connect: {e}")));

    let mut id = 0i64;
    let mut send = |mut r: WorkerRequest, payload: &[u8]| -> (WorkerResponse, Vec<f32>, u64) {
        id += 1;
        r.id = id;
        let sw = Instant::now();
        let op = r.op.clone();
        let (resp, p) = server
            .send(&r, payload)
            .unwrap_or_else(|e| fail(format!("{op}: {e}")));
        if !resp.ok {
            fail(format!("{op}: {}", resp.error.as_deref().unwrap_or("")));
        }
        let ms = sw.elapsed().as_millis() as u64;
        (resp, BinaryFrame::bytes_to_floats(&p), ms)
    };

    let (hello, _, hello_ms) = send(
        WorkerRequest {
            op: "hello".into(),
            ..Default::default()
        },
        &[],
    );
    let hello = hello
        .hello
        .unwrap_or_else(|| fail("hello: no hello in the reply"));

    let mut images = Ordered::default();
    let mut image_ms = Vec::new();
    for img in strings(&set["images"]) {
        let bytes = fs::read(img_dir.join(format!("{img}.png")))
            .unwrap_or_else(|e| fail(format!("read {img}.png: {e}")));
        let (_, v, ms) = send(
            WorkerRequest {
                op: "embed_image".into(),
                format: Some("png".into()),
                width: Some(1280),
                height: Some(720),
                ..Default::default()
            },
            &bytes,
        );
        images.insert(img, v);
        image_ms.push(ms);
    }

    let mut texts = Vec::new();
    if let Some(q) = set["queries"].as_object() {
        for v in q.values() {
            texts.extend(strings(v));
        }
    }
    texts.extend(strings(&set["negatives"]));
    let mut queries = Ordered::default();
    let mut query_ms = Vec::new();
    for t in texts {
        let (_, v, ms) = send(
            WorkerRequest {
                op: "embed_text".into(),
                text: Some(t.clone()),
                kind: Some("query".into()),
                ..Default::default()
            },
            &[],
        );
        queries.insert(t, v);
        query_ms.push(ms);
    }
    // Shutdown: the reply (or the pipe closing first) does not matter.
    id += 1;
    let _ = server.send(
        &WorkerRequest {
            id,
            op: "shutdown".into(),
            ..Default::default()
        },
        &[],
    );

    let avg = |v: &[u64]| -> f64 {
        let rest = &v[v.len().min(1)..];
        if rest.is_empty() {
            0.0
        } else {
            rest.iter().sum::<u64>() as f64 / rest.len() as f64
        }
    };
    let (img_avg, q_avg) = (avg(&image_ms), avg(&query_ms));
    let out = Output {
        device: hello.device,
        model: hello.model,
        hello_ms,
        image_ms,
        query_ms,
        images,
        queries,
    };
    let json = serde_json::to_string(&out).unwrap_or_else(|e| fail(format!("serialize: {e}")));
    fs::write(out_file, json).unwrap_or_else(|e| fail(format!("write {out_file}: {e}")));
    let _ = worker.wait_timeout(Duration::from_secs(30));
    println!(
        "ok device={} model={} hello={hello_ms}ms image≈{img_avg:.0}ms query≈{q_avg:.0}ms",
        out.device, out.model
    );
}
