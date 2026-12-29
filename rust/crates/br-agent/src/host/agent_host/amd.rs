// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Acts on the AMD rule: tells the worker whether AMD graphics are allowed, records the faults models
//! had there, and shows or ends the notice. Devices of other makers get a rest after a fault.

use br_contracts::{CheckResult, CheckVerdict, DeviceId, GraphicsCard, Trouble};

use super::measuring::{Measuring, set_by_hand};
use super::*;
use crate::host::fallbacks;
use crate::worker::amd_gate::{Answer, Fault, Notice};
use crate::worker::device_check::Outcome;
use crate::worker::run_figures::Block;

const REST_SECONDS: i64 = 6 * 60 * 60;
const ADAPTERS_ENV: &str = "BR_ADAPTERS";
const RUNTIMES: [&str; 3] = ["DirectML", "CPU", "ONNX Runtime"];

pub(super) fn is_shown(part: &str) -> bool {
    let Ok(list) = std::env::var(ADAPTERS_ENV) else {
        return true;
    };
    if !cfg!(debug_assertions) {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| AgentLog::warn("BR_ADAPTERS is not read by a release build"));
        return true;
    }
    list.split(',').any(|p| p.trim().eq_ignore_ascii_case(part))
}

pub(super) fn cards_of_this_pc() -> Vec<GraphicsCard> {
    let mut cards = br_contracts::graphics_cards();
    cards.retain(|c| is_shown(&format!("{:04x}", c.vendor_id)));
    cards
}

fn is_card_memory(detail: &str) -> bool {
    detail.to_ascii_lowercase().contains("8007000e")
}

fn is_reset(detail: &str) -> bool {
    detail.to_ascii_lowercase().contains("887a00")
}

fn fault_of_check(o: &Outcome) -> Option<Fault> {
    match o {
        Outcome::Crashed(..) => Some(Fault::Crash),
        Outcome::TooLong => Some(Fault::NoAnswer),
        Outcome::Answered(CheckResult { verdict, detail, .. }) => {
            let detail = detail.as_deref().unwrap_or("");
            match verdict {
                CheckVerdict::Wrong => Some(Fault::WrongAnswer),
                CheckVerdict::WrongDevice => Some(Fault::DoesNotRun),
                CheckVerdict::Failed if is_card_memory(detail) => None,
                CheckVerdict::Failed if is_reset(detail) => Some(Fault::Reset),
                CheckVerdict::Failed => Some(Fault::DoesNotLoad),
                CheckVerdict::Correct | CheckVerdict::NoReference => None,
            }
        }
        Outcome::TooLarge(_) | Outcome::Stopped(_) | Outcome::Broken(_) => None,
    }
}

impl AgentHost {
    pub(super) fn prepare_places(self: &Arc<Self>) {
        let Some(m) = &self.measuring else { return };
        let host = Arc::downgrade(self);
        self.supervisor.placement().call_on_fault(move || {
            let Some(h) = host.upgrade() else { return };
            let _ = thread::Builder::new().name("BetterRecall.DeviceFault".to_string()).spawn(move || {
                if let Some(m) = &h.measuring {
                    h.act_on_tests(m);
                    h.amd_tick(m);
                }
            });
        });
        let s = self.core.settings().effective();
        m.set_choice(&s.performance);
        let mode = br_contracts::LaptopMode::parse(&s.inference.laptop_mode);
        let on_battery = self.core.settings().perf_context().on_battery;
        m.set_power(br_contracts::PowerPlan::of(mode, self.laptop_power.state_of(on_battery)));
        let placement = self.supervisor.placement();
        let allowed = {
            let mut gate = m.gate();
            gate.set_mode(s.inference.amd_choice());
            gate.is_allowed()
        };
        placement.allow_amd(allowed);
        let cards = m.cards();
        for c in &cards {
            m.measure.driver_is(&c.id, &c.driver);
        }
        let here = |d: &DeviceId| {
            let present = cards.iter().any(|c| c.id.same_device(d)) || (*d == DeviceId::npu() && m.has_npu());
            present && !m.is_off(d) && (allowed || !d.is_amd_card())
        };
        let (barred, hand) = (m.gate().barred(), set_by_hand(&s));
        let mut places = m.measure.places_to_restore(Utc::now().timestamp(), here);
        places.retain(|k, p| !hand.contains(k) && !barred.iter().any(|(b, d)| b == k && d.same_device(&p.device)));
        if !places.is_empty() {
            let line = places.iter().map(|(k, p)| format!("{k} {}", p.device)).collect::<Vec<_>>().join(", ");
            AgentLog::info(&format!("places of the last run: {line}"));
            placement.restore(places);
        }
        self.show_amd_notice(m);
    }

    pub(super) fn keep_places(&self, m: &Measuring) {
        let placement = self.supervisor.placement();
        if self.gpu_yield.active() || placement.is_moving(None) || m.moving.is_off_cards() {
            return;
        }
        let hand = set_by_hand(&self.core.settings().effective());
        let mut places = placement.wanted().models;
        places.retain(|k, _| !hand.contains(k));
        if !places.is_empty() {
            m.measure.save_places(places, Instant::now());
        }
    }

    pub(super) fn amd_tick(&self, m: &Measuring) {
        let s = self.core.settings().effective();
        let now = Utc::now().timestamp();
        let placement = self.supervisor.placement();
        let cards = m.cards_now();
        let retried = {
            let mut gate = m.gate();
            let before = gate.is_allowed();
            gate.set_mode(s.inference.amd_choice());
            gate.note_cards(&cards, Instant::now());
            if let Some(v) = m.measure.runtime_version(&RUNTIMES) {
                gate.note_runtime(&v);
            }
            let retried = gate.try_after_change(now);
            if gate.is_allowed() != before {
                AgentLog::info(&format!("AMD graphics: {}", if gate.is_allowed() { "allowed" } else { "not used" }));
            }
            retried
        };
        if retried {
            AgentLog::info("AMD graphics: new driver or runtime, tried again");
            m.measure.start_amd_cards_again(Instant::now());
        }
        self.apply_amd(m);
        for e in placement.take_bad_ends() {
            let what = if e.hung { Fault::NoAnswer } else { Fault::Crash };
            let how = match (e.hung, e.loading) {
                (true, _) => "gave no answer",
                (false, true) => "crashed the worker while loading",
                (false, false) => "crashed the worker",
            };
            self.device_fault(m, what, &e.model, &e.device, e.others, how);
        }
        for t in placement.take_troubles() {
            let what = match t.what {
                Trouble::DoesNotLoad => Fault::DoesNotLoad,
                Trouble::DoesNotRun => Fault::DoesNotRun,
                Trouble::DeviceReset => Fault::Reset,
                Trouble::NotANumber => Fault::WrongAnswer,
                Trouble::CardMemory => {
                    self.rest(m, &t.model, &t.device, "not enough memory on the card");
                    continue;
                }
            };
            let others = placement.running().values().any(|r| r.device != DeviceId::cpu() && !r.device.same_device(&t.device));
            self.device_fault(m, what, &t.model, &t.device, others, &t.detail);
        }
        self.show_amd_notice(m);
    }

    fn apply_amd(&self, m: &Measuring) {
        let placement = self.supervisor.placement();
        let (allowed, barred) = {
            let gate = m.gate();
            (gate.is_allowed(), gate.barred())
        };
        for model in placement.allow_amd(allowed) {
            AgentLog::info(&format!("{model} leaves the AMD graphics"));
        }
        for (model, card) in barred {
            self.move_off_after(m, &model, &card, "a fault on the AMD graphics");
        }
        self.supervisor.send_placement_if_changed();
    }

    fn move_off_after(&self, m: &Measuring, model: &str, device: &DeviceId, why: &str) {
        if self.supervisor.placement().move_off(model, device) {
            m.measure.note_moved(model, Instant::now());
            m.planner().note_moved(Instant::now(), super::moving::planned(model, device, &DeviceId::cpu(), why));
        }
    }

    fn rest(&self, m: &Measuring, model: &str, device: &DeviceId, why: &str) {
        let now = Utc::now().timestamp();
        for r in m.measure.rows_on(model, device).into_iter().filter(|r| !r.is_blocked(now)) {
            let block = Block { reason: why.to_string(), until: Some(now + REST_SECONDS) };
            m.measure.block(&r.setup, Some(block), Instant::now());
        }
        self.move_off_after(m, model, device, why);
        self.supervisor.send_placement_if_changed();
    }

    pub(super) fn device_fault(&self, m: &Measuring, what: Fault, model: &str, device: &DeviceId, others_ran: bool, how: &str) -> Answer {
        AgentLog::warn(&format!("{model} on {device}: {} ({how})", what.name()));
        if !device.is_amd_card() {
            self.rest(m, model, device, how);
            return Answer::ModelOff;
        }
        let answer = m.gate().note(what, model, device, others_ran, Utc::now().timestamp());
        self.save_amd(m);
        let line = match answer {
            Answer::Wait => "noted, no fault yet",
            Answer::ModelOff => "this model does not use the AMD graphics any more",
            Answer::AllOff => "AMD graphics turned off",
        };
        AgentLog::warn(&format!("AMD graphics: {line}"));
        self.apply_amd(m);
        self.show_amd_notice(m);
        answer
    }

    pub(super) fn note_amd_check(&self, m: &Measuring, model: &str, device: &DeviceId, outcome: &Outcome) -> Option<Answer> {
        if !device.is_amd_card() {
            return None;
        }
        if matches!(outcome, Outcome::Answered(r) if r.verdict == CheckVerdict::Correct) {
            m.gate().note_passed(model);
            self.show_amd_notice(m);
        }
        let what = fault_of_check(outcome)?;
        Some(self.device_fault(m, what, model, device, false, "in the check"))
    }

    fn save_amd(&self, m: &Measuring) {
        let gate = m.gate();
        m.measure.save_amd(gate.record(), Instant::now());
    }

    fn show_amd_notice(&self, m: &Measuring) {
        let (notice, told) = {
            let mut gate = m.gate();
            let told = gate.record().told;
            let notice = gate.notice();
            if notice.is_some() {
                gate.note_told();
            }
            (notice, told)
        };
        let (off, models) = match notice {
            Some(Notice::Off(why)) => (Some(why.name().to_string()), None),
            Some(Notice::Models(list)) => (None, Some(list.join(","))),
            None => (None, None),
        };
        for (id, why) in [(fallbacks::AMD_OFF_ID, off), (fallbacks::AMD_MODEL_ID, models)] {
            match why {
                Some(why) => fallbacks::set_once(id, &why, told),
                None => fallbacks::clear(id),
            }
        }
        self.save_amd(m);
    }

    pub(super) fn close_amd_notice(&self) {
        if let Some(m) = &self.measuring {
            m.gate().close();
            self.show_amd_notice(m);
        }
    }

    pub(super) fn try_amd_again(&self) -> Result<(), String> {
        let Some(m) = &self.measuring else {
            return Err("automatic hardware use is off".to_string());
        };
        AgentLog::info("AMD graphics: tried again, asked for by the user");
        m.gate().try_again();
        m.measure.start_amd_cards_again(Instant::now());
        m.checks.ask_again_on_amd();
        self.apply_amd(m);
        self.show_amd_notice(m);
        Ok(())
    }
}
