// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Checks one model on one device in a helper process: when that may start, how much memory it may
//! use, and what its answer means. The helper uses built-in test pages, never a screen.

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
use br_contracts::{CheckRequest, CheckResult, CheckVerdict, DeviceClass, DeviceId, ModelSetup};
use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::worker::kill_on_close_job::MemoryLimitedJob;
use crate::worker::measure::SLEPT;
use crate::worker::prepare_helper::HELPER_LIMIT;
use crate::worker::run_figures::{Block, Figure};

pub const LOOK_WHILE_RUNNING: Duration = Duration::from_secs(1);
const MEMORY_RESERVE_MB: u32 = 1024;
const MAX_FOREIGN_PROCESSOR: f64 = 50.0;
pub const MAX_FOREIGN_CARD: f64 = 30.0;
const SEARCH_ON_PROCESSOR_MB: u32 = 1200;
const FAILED_FOR_SECONDS: i64 = 24 * 60 * 60;
const MAX_ANSWER: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotNow {
    Closing,
    Battery,
    OtherProgram,
    FullScreen,
    BusyProcessor,
    BusyDevice,
    Memory,
    Slept,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Situation {
    pub closing: bool,
    pub on_battery: bool,
    pub other_program: bool,
    pub full_screen: bool,
    pub others_processor: f64,
    pub others_device: f64,
    pub free_memory_mb: u32,
    pub free_commit_mb: u32,
}

impl Situation {
    pub fn memory() -> (u32, u32) {
        let mut st = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: st is a valid stack MEMORYSTATUSEX with dwLength initialized to its exact size.
        if unsafe { GlobalMemoryStatusEx(&mut st) }.is_err() {
            return (0, 0);
        }
        ((st.ullAvailPhys >> 20) as u32, (st.ullAvailPageFile >> 20) as u32)
    }

    pub fn quiet(&self) -> Result<(), NotNow> {
        let reasons = [
            (self.closing, NotNow::Closing),
            (self.on_battery, NotNow::Battery),
            (self.other_program, NotNow::OtherProgram),
            (self.full_screen, NotNow::FullScreen),
            (self.others_processor >= MAX_FOREIGN_PROCESSOR, NotNow::BusyProcessor),
            (self.others_device >= MAX_FOREIGN_CARD, NotNow::BusyDevice),
        ];
        reasons.iter().find(|r| r.0).map_or(Ok(()), |r| Err(r.1))
    }

    pub fn may_start(&self, limit_mb: u32) -> Result<(), NotNow> {
        self.quiet()?;
        if self.free_memory_mb.min(self.free_commit_mb) < limit_mb + MEMORY_RESERVE_MB {
            return Err(NotNow::Memory);
        }
        Ok(())
    }

    pub fn enough_without_search(&self, limit_mb: u32) -> bool {
        let more = Self {
            free_memory_mb: self.free_memory_mb + SEARCH_ON_PROCESSOR_MB,
            free_commit_mb: self.free_commit_mb + SEARCH_ON_PROCESSOR_MB,
            ..*self
        };
        more.may_start(limit_mb).is_ok()
    }
}

pub fn is_about(row: &Figure, req: &CheckRequest) -> bool {
    row.setup.model == req.model
        && row.setup.device.same_device(&req.on.device)
        && (req.on.precision.is_none() || req.on.precision == row.setup.precision)
}

pub fn limit_mb(req: &CheckRequest, rows: &[Figure]) -> u32 {
    let measured = rows.iter().filter(|r| is_about(r, req)).filter_map(|r| r.peak_mb).max();
    let peak = usual_peak_mb(&req.model, req.on.device.class()).max(measured.unwrap_or(0));
    peak + peak / 5
}

fn usual_peak_mb(model: &str, class: Option<DeviceClass>) -> u32 {
    let [npu, igpu, gpu, cpu] = match model {
        KIND_OCR => [2850, 2730, 3620, 600],
        KIND_NSFW => [250, 660, 760, 260],
        KIND_NER => [510, 1390, 930, 450],
        KIND_EMBEDDER => [4660, 3160, 1970, 1480],
        KIND_WHISPER => [4480, 2200, 4000, 700],
        _ => [4000; 4],
    };
    match class {
        Some(DeviceClass::Npu) => npu,
        Some(DeviceClass::Igpu) => igpu,
        Some(DeviceClass::Gpu) => gpu,
        _ => cpu,
    }
}

pub fn next_to_check(order: &[CheckRequest], rows: &[Figure], asked: &[CheckRequest], now: i64) -> Option<CheckRequest> {
    order
        .iter()
        .find(|req| {
            let known = rows.iter().any(|r| is_about(r, req) && (r.tested.is_some() || r.is_blocked(now)));
            !known && !asked.contains(req)
        })
        .cloned()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Answered(CheckResult),
    TooLarge(Option<ModelSetup>),
    TooLong,
    Stopped(NotNow),
    Broken(String),
    Crashed(Option<ModelSetup>, i32),
}

pub fn is_crash(code: i32) -> bool {
    const ENDED_BY_WINDOWS: [u32; 3] = [0xC000_013A, 0xC000_0142, 0xC000_026B];
    let code = code as u32;
    code >= 0xC000_0000 && !ENDED_BY_WINDOWS.contains(&code)
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Answered(r) => write!(
                f,
                "{:?} ({}), load {} ms, median {:.0} ms, slowest {} ms, ran on {}",
                r.verdict,
                r.detail.as_deref().unwrap_or("-"),
                r.load_ms,
                r.totals.times.median().unwrap_or(0.0),
                r.slowest_ms,
                r.ran_on.join("; ")
            ),
            Self::TooLarge(_) => f.write_str("too large"),
            Self::TooLong => f.write_str("took too long"),
            Self::Stopped(why) => write!(f, "stopped ({why:?})"),
            Self::Broken(why) => f.write_str(why),
            Self::Crashed(_, code) => write!(f, "the check crashed ({code:#x})"),
        }
    }
}

impl Outcome {
    pub fn is_usable(&self) -> bool {
        let Self::Answered(CheckResult { verdict, setup: Some(setup), .. }) = self else {
            return false;
        };
        let answered = matches!(verdict, CheckVerdict::Correct | CheckVerdict::Wrong | CheckVerdict::NoReference);
        *verdict == CheckVerdict::Correct || (answered && setup.device == DeviceId::cpu())
    }

    pub fn block(&self, limit_mb: u32, now: i64) -> Option<(ModelSetup, Block)> {
        if self.is_usable() {
            return None;
        }
        let day = Some(now + FAILED_FOR_SECONDS);
        let (setup, reason, until) = match self {
            Self::TooLarge(setup) => (setup.clone(), format!("too large: needs more than {limit_mb} MB"), day),
            Self::Answered(r) => {
                let detail = r.detail.as_deref().unwrap_or("no reason");
                match r.verdict {
                    CheckVerdict::Correct | CheckVerdict::NoReference => return None,
                    CheckVerdict::Wrong => (r.setup.clone(), format!("wrong answer in the check: {detail}"), None),
                    CheckVerdict::WrongDevice => (r.setup.clone(), detail.to_string(), None),
                    CheckVerdict::Failed => (r.setup.clone(), format!("does not run: {detail}"), day),
                }
            }
            Self::Crashed(setup, _) => (setup.clone(), "the check crashed".to_string(), day),
            Self::TooLong | Self::Stopped(_) | Self::Broken(_) => return None,
        };
        Some((setup?, Block { reason, until }))
    }
}

fn last_answer(text: &str) -> Option<CheckResult> {
    text.lines().rev().find_map(|l| serde_json::from_str(l).ok())
}

pub fn run_check(
    start: impl FnOnce(&MemoryLimitedJob) -> std::io::Result<Child>,
    limit_mb: u32,
    mut look: impl FnMut() -> Result<(), NotNow>,
) -> (Outcome, u32) {
    let Some(job) = MemoryLimitedJob::create(limit_mb) else {
        return (Outcome::Broken("no job object".to_string()), 0);
    };
    let mut child = match start(&job) {
        Ok(c) => c,
        Err(e) => return (Outcome::Broken(format!("not started: {}", e.kind())), 0),
    };
    let answer = child.stdout.take().map(|out| {
        thread::spawn(move || {
            let mut text = String::new();
            let _ = out.take(MAX_ANSWER).read_to_string(&mut text);
            text
        })
    });
    let started = Instant::now();
    let mut looked = started;
    let early = loop {
        // SAFETY: the handle belongs to child, which lives until the end of this function.
        let wait = unsafe {
            WaitForSingleObject(HANDLE(child.as_raw_handle()), LOOK_WHILE_RUNNING.as_millis() as u32)
        };
        if looked.elapsed() > SLEPT {
            break Some(Outcome::Stopped(NotNow::Slept));
        }
        looked = Instant::now();
        if wait != WAIT_TIMEOUT {
            break None;
        }
        if let Err(why) = look() {
            break Some(Outcome::Stopped(why));
        }
        if started.elapsed() >= HELPER_LIMIT {
            break Some(Outcome::TooLong);
        }
    };
    if early.is_some() {
        job.end();
    }
    let code = child.wait().ok().and_then(|s| s.code());
    let text = answer.and_then(|a| a.join().ok()).unwrap_or_default();
    let (hit, peak) = (job.hit_the_limit(), job.peak_mb());
    if let Some(o) = early {
        return (o, peak);
    }
    let answer = last_answer(&text);
    let failed = answer.as_ref().is_none_or(|a| a.verdict == CheckVerdict::Failed);
    let outcome = match answer {
        a if hit && failed => Outcome::TooLarge(a.and_then(|a| a.setup)),
        a if failed && code.is_some_and(is_crash) => Outcome::Crashed(a.and_then(|a| a.setup), code.unwrap_or(0)),
        Some(a) => Outcome::Answered(a),
        None => Outcome::Broken(format!("ended with {code:?} and no answer")),
    };
    (outcome, peak)
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    use br_contracts::ModelPlacement;

    use super::*;

    fn request(model: &str, device: DeviceId) -> CheckRequest {
        CheckRequest { model: model.into(), on: ModelPlacement { device, precision: None, runtime: None } }
    }

    fn setup(model: &str) -> ModelSetup {
        ModelSetup {
            model: model.into(),
            variant: None,
            model_hash: "aa".into(),
            device: DeviceId::npu(),
            precision: Some("fp16".into()),
            runtime: "OpenVINO".into(),
            runtime_version: "1".into(),
            driver: "1".into(),
        }
    }

    fn answer(verdict: CheckVerdict) -> CheckResult {
        CheckResult { setup: Some(setup(KIND_OCR)), ..CheckResult::without_run(verdict, "reason".into()) }
    }

    fn command(line: &str) -> impl FnOnce(&MemoryLimitedJob) -> std::io::Result<Child> {
        let mut c = Command::new("cmd.exe");
        c.raw_arg(format!("/d /c {line}"));
        start(c)
    }

    fn start(mut c: Command) -> impl FnOnce(&MemoryLimitedJob) -> std::io::Result<Child> {
        c.creation_flags(0x0800_0000);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        move |job| {
            let child = c.spawn()?;
            // SAFETY: the child is alive in this scope, so its handle is valid.
            assert!(unsafe { job.assign(HANDLE(child.as_raw_handle())) });
            Ok(child)
        }
    }

    #[test]
    fn a_check_only_starts_on_a_quiet_pc_with_enough_memory() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): a check never starts on battery, next to a game, a full-screen program or a busy card, nor without free memory for its whole limit");
        let quiet = Situation { free_memory_mb: 9_000, free_commit_mb: 9_000, ..Default::default() };
        assert_eq!(quiet.may_start(5_000), Ok(()));
        let cases = [
            (Situation { on_battery: true, ..quiet }, NotNow::Battery),
            (Situation { other_program: true, ..quiet }, NotNow::OtherProgram),
            (Situation { full_screen: true, ..quiet }, NotNow::FullScreen),
            (Situation { others_processor: 60.0, ..quiet }, NotNow::BusyProcessor),
            (Situation { others_device: 40.0, ..quiet }, NotNow::BusyDevice),
            (Situation { free_commit_mb: 5_500, ..quiet }, NotNow::Memory),
            (Situation { free_memory_mb: 5_500, ..quiet }, NotNow::Memory),
        ];
        for (now, why) in cases {
            assert_eq!(now.may_start(5_000), Err(why));
        }
        assert!(Situation { free_memory_mb: 5_500, ..quiet }.enough_without_search(5_000));
        assert!(!Situation { free_memory_mb: 4_000, ..quiet }.enough_without_search(5_000));
    }

    #[test]
    fn what_is_known_is_not_checked_again() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): after a restart the agent checked only what had no result yet; a block that ran out is checked again");
        let order = [request(KIND_OCR, DeviceId::npu()), request(KIND_NER, DeviceId::npu())];
        let mut row = Figure::new(setup(KIND_OCR));
        assert_eq!(next_to_check(&order, &[row.clone()], &[], 100).as_ref(), Some(&order[0]));
        row.blocked = Some(Block { reason: "x".into(), until: Some(200) });
        assert_eq!(next_to_check(&order, &[row.clone()], &[], 100).as_ref(), Some(&order[1]));
        assert_eq!(next_to_check(&order, &[row.clone()], &[], 300).as_ref(), Some(&order[0]));
        row.blocked = None;
        row.tested = Some(50);
        assert_eq!(next_to_check(&order, &[row], &order[1..], 300), None);
    }

    #[test]
    fn only_a_wrong_answer_blocks_a_device_for_good() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): a model too large for the memory left or one that does not run is tried again after a day; only a wrong answer blocks without an end, and a missing reference or a stop blocks nothing");
        let until = |o: Outcome| o.block(1_000, 0).map(|b| b.1.until);
        assert_eq!(until(Outcome::Answered(answer(CheckVerdict::Wrong))), Some(None));
        assert_eq!(until(Outcome::Answered(answer(CheckVerdict::WrongDevice))), Some(None));
        assert_eq!(until(Outcome::Answered(answer(CheckVerdict::Failed))), Some(Some(FAILED_FOR_SECONDS)));
        assert_eq!(until(Outcome::TooLarge(Some(setup(KIND_OCR)))), Some(Some(FAILED_FOR_SECONDS)));
        for o in [
            Outcome::Answered(answer(CheckVerdict::NoReference)),
            Outcome::Answered(answer(CheckVerdict::Correct)),
            Outcome::Stopped(NotNow::Battery),
            Outcome::TooLong,
        ] {
            assert_eq!(until(o), None);
        }
    }

    #[test]
    fn the_processor_stays_usable_with_other_answers() {
        let _why = br_testwhy::why!("hand-check round 1 of 0.8.0: the int8 name model found 16 of 19 places on an older processor and the check blocked the processor, the last device a model can fall back to; its answers never block it");
        let on_processor = |verdict| {
            let mut r = answer(verdict);
            r.setup = r.setup.map(|s| ModelSetup { device: DeviceId::cpu(), ..s });
            Outcome::Answered(r)
        };
        for v in [CheckVerdict::Correct, CheckVerdict::Wrong, CheckVerdict::NoReference] {
            assert!(on_processor(v).is_usable());
            assert_eq!(on_processor(v).block(1_000, 0), None);
        }
        assert!(!on_processor(CheckVerdict::Failed).is_usable());
        assert!(!Outcome::Answered(answer(CheckVerdict::Wrong)).is_usable());
        assert!(!Outcome::Answered(answer(CheckVerdict::NoReference)).is_usable());
    }

    #[test]
    fn a_check_ends_when_the_pc_gets_busy_and_the_last_line_counts() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): the helper first prints what it is about to load and the result last; it is stopped at once when a game starts");
        let line = |v| serde_json::to_string(&answer(v)).unwrap();
        let both = format!("\"echo {}&echo {}\"", line(CheckVerdict::Failed), line(CheckVerdict::Correct));
        let (outcome, _) = run_check(command(&both), 500, || Ok(()));
        assert_eq!(outcome, Outcome::Answered(answer(CheckVerdict::Correct)));

        let started = Instant::now();
        let (outcome, _) = run_check(command("ping -n 30 127.0.0.1"), 500, || Err(NotNow::OtherProgram));
        assert_eq!(outcome, Outcome::Stopped(NotNow::OtherProgram));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn running_out_of_memory_is_too_large_and_no_fault_of_the_device() {
        let _why = br_testwhy::why!("verified behavior (hardware order, step D): the search model ended with a load error at 1200 MB on every device; the message of the job must win, else a good device is called broken");
        if std::env::var_os("BR_TEST_USE_MEMORY").is_some() {
            println!("\n{}", serde_json::to_string(&answer(CheckVerdict::Failed)).unwrap());
            let mut kept: Vec<Vec<u8>> = Vec::new();
            while kept.len() < 40 {
                let mut block = Vec::new();
                if block.try_reserve_exact(16 << 20).is_err() {
                    break;
                }
                kept.push(block);
            }
            return;
        }
        let this = "worker::device_check::tests::running_out_of_memory_is_too_large_and_no_fault_of_the_device";
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", this, "--nocapture"]).env("BR_TEST_USE_MEMORY", "1");
        let (outcome, peak) = run_check(start(c), 200, || Ok(()));
        assert_eq!(outcome, Outcome::TooLarge(Some(setup(KIND_OCR))));
        assert!(peak <= 260, "{peak} MB");
    }
}
