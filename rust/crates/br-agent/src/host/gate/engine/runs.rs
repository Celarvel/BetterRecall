// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! End, cancel and variables of runs.

use super::*;

impl Scheduler {
    pub(super) fn finish_run(&mut self, run_id: u64, result: String, ok: bool) {
        let Some(mut run) = self.runs.remove(&run_id) else {
            return;
        };
        if run.parent_parallel.is_none()
            && let Some((root, _)) = run.reply_run
        {
            self.replies.finish(root);
        }
        run.images.clear();
        run.cancel.store(true, Ordering::Release);
        self.cleanup_run_children(&run);
        for pid in [run.parent_parallel.map(|p| p.0), run.parent_call.map(|p| p.0)].into_iter().flatten() {
            if let Some(parent) = self.runs.get_mut(&pid) {
                parent.tainted |= run.tainted;
                parent.outside |= run.outside;
                parent.vars = parent.vars.join(run.vars);
            }
        }
        if let Some((pid, ..)) = run.parent_parallel
            && let Some(parent) = self.runs.get_mut(&pid)
        {
            for (k, t) in std::mem::take(&mut run.taint.locals) {
                raise_taint(&mut parent.taint.locals, k, t);
            }
            for (k, t) in std::mem::take(&mut run.taint.steps) {
                raise_taint(&mut parent.taint.steps, k, t);
            }
        }

        if let Some((parent_id, parent_token, branch_idx)) = run.parent_parallel {
            self.on_parallel_branch_done(
                parent_id,
                parent_token,
                branch_idx,
                run_id,
                ok,
                result,
                run.step_records,
                (run.locals_written, run.steps_written),
            );
            return;
        }

        if run.suppressed_records > 0 {
            run.step_records.push(StepRecord {
                step: "...".to_string(),
                result: format!("... {} more", run.suppressed_records),
            });
        }

        let elapsed = run.started.elapsed().as_millis() as i64;
        let end_ms = run.start_ms.saturating_add(elapsed);
        let locked_tag = if run.locked_run { " [locked]" } else { "" };
        let log_res = classify_result(&result);
        self.host.log(
            GateLogLevel::Info,
            &format!(
                "gate run {} #{} {} in {} ms{}",
                run.rule_name, run.run_id, log_res, elapsed, locked_tag
            ),
        );

        let record = RunRecord {
            run_id: run.run_id,
            rule: run.rule_name.clone(),
            start: run.start_ms,
            end: Some(end_ms),
            result: result.clone(),
            dry: run.dry,
            trigger: run.trigger_desc,
            steps: run.step_records,
        };

        let ridx_opt = self.rule_index.get(&run.rule_name).copied();
        if !run.dry
            && let Some(ridx) = ridx_opt
        {
            let class = classify_result(&result);
            let event = if !ok && public_class(&class) == "error" { "failed" } else { "finished" };
            self.public_event(
                ridx,
                json!({ "event": event, "runId": run.run_id, "ts": end_ms, "result": public_class(&class) }),
            );
        }
        if let Some(ridx) = ridx_opt {
            let rt = &mut self.rules[ridx];
            if !run.dry {
                rt.last_finished = Some(Stamp::now());
                rt.last_result = Some(result.clone());
            }
            rt.push_history(record);
        }

        if let Some((caller_id, caller_token)) = run.parent_call {
            self.on_call_child_done(caller_id, caller_token, ok, result, (run.last_value, run.taint.last));
        }

        if !run.dry
            && let Some(ridx) = ridx_opt
        {
            self.drain_rule_queue(ridx);
        }
    }

    pub(super) fn on_call_child_done(
        &mut self,
        caller_id: u64,
        caller_token: u64,
        ok: bool,
        result: String,
        (val, taint): (Value, Taint),
    ) {
        let valid = self.runs.get(&caller_id).is_some_and(|r| {
            matches!(r.wait, WaitState::WaitingForCall { token, .. } if token == caller_token)
        });
        if !valid {
            return;
        }
        if ok {
            if let Some(run) = self.runs.get_mut(&caller_id) {
                run.wait = WaitState::Ready;
                let sid = run
                    .stack
                    .last()
                    .and_then(|f| f.steps.get(f.idx))
                    .and_then(|s| s.id.clone());
                if let Some(sid) = sid {
                    put_taint(&mut run.taint.steps, &sid, taint);
                    run.steps_results.insert(sid.clone(), val.clone());
                    run.steps_written.insert(sid, val.clone());
                }
                run.last_value = val;
                run.taint.last = taint;
                push_step_record(run, "call".to_string(), "ok".to_string());
                if let Some(frame) = run.stack.last_mut() {
                    frame.idx += 1;
                    frame.attempt = 0;
                }
            }
            self.enqueue_ready(caller_id);
        } else {
            if let Some(run) = self.runs.get_mut(&caller_id) {
                run.wait = WaitState::Ready;
            }
            self.handle_step_error(caller_id, "call", result);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_parallel_branch_done(
        &mut self,
        parent_id: u64,
        parent_token: u64,
        branch_idx: usize,
        branch_id: u64,
        ok: bool,
        result: String,
        branch_steps: Vec<StepRecord>,
        merge_data: BranchMergeData,
    ) {
        let mut finish_action: Option<FinishAction> = None;
        if let Some(parent) = self.runs.get_mut(&parent_id) {
            for rec in branch_steps {
                push_step_record(parent, rec.step, rec.result);
            }
            if let WaitState::WaitingForParallel {
                token,
                join,
                total,
                succeeded,
                failed,
                last_err,
                child_ids,
                branch_merges,
            } = &mut parent.wait
                && *token == parent_token
            {
                child_ids.retain(|id| *id != branch_id);
                if ok {
                    *succeeded += 1;
                    if let Some(slot) = branch_merges.get_mut(branch_idx) {
                        *slot = Some(merge_data);
                    }
                } else {
                    *failed += 1;
                    *last_err = Some(result);
                }
                match *join {
                    JoinMode::All => {
                        if !ok {
                            let rem = std::mem::take(child_ids);
                            finish_action = Some((
                                Err(last_err
                                    .clone()
                                    .unwrap_or_else(|| "parallel branch failed".to_string())),
                                rem,
                            ));
                        } else if *succeeded >= *total {
                            let merges = std::mem::take(branch_merges)
                                .into_iter()
                                .flatten()
                                .collect();
                            finish_action = Some((Ok(merges), Vec::new()));
                        }
                    }
                    JoinMode::First => {
                        if ok {
                            let rem = std::mem::take(child_ids);
                            let winner = branch_merges
                                .get_mut(branch_idx)
                                .and_then(Option::take)
                                .into_iter()
                                .collect();
                            finish_action = Some((Ok(winner), rem));
                        } else if *failed >= *total {
                            finish_action = Some((
                                Err(last_err
                                    .clone()
                                    .unwrap_or_else(|| "all parallel branches failed".to_string())),
                                Vec::new(),
                            ));
                        }
                    }
                }
            }
        }
        if let Some((outcome, siblings_to_cancel)) = finish_action {
            for cid in siblings_to_cancel {
                self.cancel_run(cid, "cancelled: parallel finished");
            }
            match outcome {
                Ok(merges) => {
                    if let Some(parent) = self.runs.get_mut(&parent_id) {
                        for (loc_w, step_w) in merges {
                            for (k, v) in loc_w {
                                parent.locals.insert(k.clone(), v.clone());
                                parent.locals_written.insert(k, v);
                            }
                            for (k, v) in step_w {
                                parent.steps_results.insert(k.clone(), v.clone());
                                parent.steps_written.insert(k, v);
                            }
                        }
                        parent.wait = WaitState::Ready;
                        push_step_record(parent, "parallel".to_string(), "ok".to_string());
                        if let Some(frame) = parent.stack.last_mut() {
                            frame.idx += 1;
                            frame.attempt = 0;
                        }
                    }
                    self.enqueue_ready(parent_id);
                }
                Err(e) => {
                    if let Some(parent) = self.runs.get_mut(&parent_id) {
                        parent.wait = WaitState::Ready;
                    }
                    self.handle_step_error(parent_id, "parallel", e);
                }
            }
        }
    }

    pub(super) fn cancel_run(&mut self, run_id: u64, reason: &str) {
        self.cancel_run_inner(run_id, reason, true);
    }

    pub(super) fn cancel_run_inner(&mut self, run_id: u64, reason: &str, drain_queue: bool) {
        let Some(mut run) = self.runs.remove(&run_id) else {
            return;
        };
        if run.parent_parallel.is_none()
            && let Some((root, _)) = run.reply_run
        {
            self.replies.cancel(root);
        }
        run.images.clear();
        run.cancel.store(true, Ordering::Release);
        if let WaitState::WaitingForAction {
            ref action_cancel, ..
        } = run.wait
        {
            action_cancel.store(true, Ordering::Release);
        }
        self.cleanup_run_children(&run);
        if run.internal {
            return;
        }
        if run.suppressed_records > 0 {
            run.step_records.push(StepRecord {
                step: "...".to_string(),
                result: format!("... {} more", run.suppressed_records),
            });
        }
        let elapsed = run.started.elapsed().as_millis() as i64;
        let end_ms = run.start_ms.saturating_add(elapsed);
        self.host.log(
            GateLogLevel::Info,
            &format!(
                "gate run {} #{} {} in {} ms",
                run.rule_name, run.run_id, reason, elapsed
            ),
        );
        let record = RunRecord {
            run_id: run.run_id,
            rule: run.rule_name.clone(),
            start: run.start_ms,
            end: Some(end_ms),
            result: reason.to_string(),
            dry: run.dry,
            trigger: run.trigger_desc,
            steps: run.step_records,
        };
        let ridx_opt = self.rule_index.get(&run.rule_name).copied();
        if !run.dry && run.parent_parallel.is_none() {
            let class = classify_result(reason);
            let res_class = public_class(&class);
            let event = if res_class == "error" { "failed" } else { "finished" };
            let line = json!({ "event": event, "runId": run.run_id, "ts": end_ms, "result": res_class });
            match ridx_opt {
                Some(ridx) => self.public_event(ridx, line),
                None => self.host.public_event(&line.to_string()),
            }
        }
        if let Some(ridx) = ridx_opt {
            let rt = &mut self.rules[ridx];
            if !run.dry {
                rt.last_finished = Some(Stamp::now());
                rt.last_result = Some(reason.to_string());
            }
            rt.push_history(record);
        }
        if let Some((caller_id, caller_token)) = run.parent_call {
            self.on_call_child_done(
                caller_id,
                caller_token,
                false,
                reason.to_string(),
                (Value::Null, Taint::Clean),
            );
        }
        if drain_queue
            && !run.dry
            && let Some(ridx) = ridx_opt
        {
            self.drain_rule_queue(ridx);
        }
    }

    pub(super) fn cleanup_run_children(&mut self, run: &RunState) {
        match &run.wait {
            WaitState::WaitingForMsg { message, .. } => {
                if let Some(list) = self.waiters.get_mut(message) {
                    list.retain(|id| *id != run.run_id);
                    if list.is_empty() {
                        self.waiters.remove(message);
                    }
                }
            }
            WaitState::WaitingForCall {
                token,
                child_id,
                target_rule,
            } => {
                if let Some(cid) = child_id {
                    self.cancel_run(*cid, "cancelled: caller stopped");
                } else if let Some(&ridx) = self.rule_index.get(target_rule) {
                    self.rules[ridx]
                        .queue
                        .retain(|q| q.parent_call != Some((run.run_id, *token)));
                }
            }
            WaitState::WaitingForParallel { child_ids, .. } => {
                for cid in child_ids.clone() {
                    self.cancel_run(cid, "cancelled: parent stopped");
                }
            }
            _ => {}
        }
    }

    pub(super) fn stop_rule_runs(&mut self, rule_name: &str, exclude_run: Option<u64>) {
        if let Some(&ridx) = self.rule_index.get(rule_name) {
            let dropped: Vec<QueuedTrigger> = self.rules[ridx].queue.drain(..).collect();
            for q in dropped {
                if let Some((caller_id, caller_token)) = q.parent_call {
                    self.on_call_child_done(
                        caller_id,
                        caller_token,
                        false,
                        "cancelled: stopped".to_string(),
                        (Value::Null, Taint::Clean),
                    );
                }
            }
        }
        let ids: Vec<u64> = self
            .runs
            .iter()
            .filter(|(id, r)| {
                !r.internal && r.rule_name == rule_name && Some(**id) != exclude_run
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.cancel_run_inner(id, "cancelled: stopped", false);
        }
    }

    pub(super) fn fresh_vars(&self) -> VarsMark {
        VarsMark { epoch: self.vars_epoch, holds: false }
    }

    // PRIVACY: a clean variable can hold a value from before outside data was marked, so a run that read one is dropped with the data.
    pub(super) fn mark_vars_read(&mut self, run_id: u64, action: &ActionDef) {
        let Some(run) = self.runs.get_mut(&run_id) else {
            return;
        };
        if run.vars.holds || run.locals.contains_key("state") {
            return;
        }
        let vars = run.dry_vars.as_ref().unwrap_or(&self.vars);
        let own = |name: &String, v: &Value| !matches!(v, Value::Null | Value::Bool(_)) && self.var_defaults.get(name) != Some(v);
        run.vars.holds = step_roots(action).iter().filter(|r| r.name == "state").any(|r| match &r.field {
            Some(f) => vars.get(f).is_some_and(|v| own(f, v)),
            None => vars.iter().any(|(k, v)| own(k, v)),
        });
    }

    pub(super) fn mark_vars_dirty(&mut self) {
        self.vars_dirty = true;
        if !self.vars_save_scheduled {
            self.vars_save_scheduled = true;
            let due = steady_ms().saturating_add(SAVE_VARS_DEBOUNCE_MS);
            self.push_timer(due, TimerKind::SaveVars);
        }
    }

    pub(super) fn persist_vars(&mut self) {
        let saved = format_persisted_vars(&self.vars, &self.tainted_vars).is_some_and(|s| self.host.save_vars(&s));
        self.vars_dirty = false;
        if saved {
            self.vars_clear_owed = false;
        } else if self.vars_clear_owed {
            self.mark_vars_dirty();
        }
    }

    // PRIVACY: every variable goes back to its value in the rules file, also a clean one: nothing records where a value came from before its mark. The saved copy is replaced at once, and again until it works.
    pub(super) fn clear_vars(&mut self) {
        self.vars = self.var_defaults.clone();
        self.tainted_vars.clear();
        for run in self.runs.values_mut() {
            if let Some(dry) = &mut run.dry_vars {
                *dry = self.var_defaults.clone();
            }
        }
        self.vars_epoch += 1;
        self.vars_clear_owed = true;
        self.persist_vars();
    }

    pub(super) fn record_and_advance(&mut self, run_id: u64, step: String, result: &str) {
        if let Some(run) = self.runs.get_mut(&run_id) {
            push_step_record(run, step, result.to_string());
            if let Some(frame) = run.stack.last_mut() {
                frame.idx += 1;
                frame.attempt = 0;
            }
        }
    }

    pub(super) fn render_tpl(
        &self,
        run_id: u64,
        tpl: &super::super::expr::Template,
        now_str: &str,
    ) -> Result<String, String> {
        let Some(run) = self.runs.get(&run_id) else {
            return Err("run not found".to_string());
        };
        let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
        let ctx = EvalContext {
            payload: &run.payload,
            state: state_ref,
            run_id: run.run_id,
            rule_name: &run.rule_name,
            run_start: run.start_ms,
            steps: &run.steps_results,
            locals: &run.locals,
            now: now_str,
        };
        tpl.render(&ctx)
    }

    pub(super) fn render_payload(
        &self,
        run_id: u64,
        pt: &PayloadTemplate,
        now_str: &str,
    ) -> Result<Value, String> {
        let val = self.render_payload_inner(run_id, pt, now_str)?;
        check_json_payload_size(&val)?;
        Ok(val)
    }

    pub(super) fn render_payload_inner(
        &self,
        run_id: u64,
        pt: &PayloadTemplate,
        now_str: &str,
    ) -> Result<Value, String> {
        match pt {
            PayloadTemplate::Bool(b) => Ok(Value::Bool(*b)),
            PayloadTemplate::Number(n) => Ok(Value::Number(n.clone())),
            PayloadTemplate::Str(t) => Ok(Value::String(self.render_tpl(run_id, t, now_str)?)),
            PayloadTemplate::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(self.render_payload_inner(run_id, item, now_str)?);
                }
                Ok(Value::Array(out))
            }
            PayloadTemplate::Object(entries) => {
                let mut map = Map::new();
                for (k, v) in entries {
                    map.insert(k.clone(), self.render_payload_inner(run_id, v, now_str)?);
                }
                Ok(Value::Object(map))
            }
        }
    }

    pub(super) fn render_emit(
        &self,
        run_id: u64,
        msg: &super::super::expr::Template,
        payload: Option<&PayloadTemplate>,
        now_str: &str,
    ) -> Result<(String, Value), String> {
        let name = self.render_tpl(run_id, msg, now_str)?;
        let val = match payload {
            Some(pt) => self.render_payload(run_id, pt, now_str)?,
            None => Value::Null,
        };
        Ok((name, val))
    }

    pub(super) fn eval_assignments(
        &self,
        run_id: u64,
        pairs: &[(String, ValueExpr)],
        now_str: &str,
    ) -> Result<Vec<(String, Value)>, String> {
        let Some(run) = self.runs.get(&run_id) else {
            return Err("run not found".to_string());
        };
        let state_ref = run.dry_vars.as_ref().unwrap_or(&self.vars);
        let ctx = EvalContext {
            payload: &run.payload,
            state: state_ref,
            run_id: run.run_id,
            rule_name: &run.rule_name,
            run_start: run.start_ms,
            steps: &run.steps_results,
            locals: &run.locals,
            now: now_str,
        };
        let mut out = Vec::with_capacity(pairs.len());
        for (k, ve) in pairs {
            let v = match ve {
                ValueExpr::Expr(e) => e.eval(&ctx)?,
                ValueExpr::Literal(val) => val.clone(),
            };
            check_json_payload_size(&v)?;
            out.push((k.clone(), v));
        }
        Ok(out)
    }

    pub(super) fn active_top_runs(&self) -> usize {
        self.runs.values().filter(|r| !r.internal).count()
    }

    pub(super) fn active_runs_for_rule(&self, rule_name: &str) -> u32 {
        self.runs
            .values()
            .filter(|r| !r.internal && r.rule_name == rule_name)
            .count() as u32
    }

    pub(super) fn publish_snapshot(&self) {
        let mut rule_statuses = Vec::with_capacity(self.rules.len());
        let mut history = HashMap::with_capacity(self.rules.len());
        let mut enabled_count = 0u32;
        for rt in &self.rules {
            if rt.def.enabled {
                enabled_count += 1;
            }
            let running = self.active_runs_for_rule(&rt.def.name);
            rule_statuses.push(RuleStatus {
                name: rt.def.name.clone(),
                enabled: rt.def.enabled,
                trigger: rt.def.trigger.summary.clone(),
                last_run: rt.last_run.map(|s| s.wall),
                last_result: rt.last_result.clone(),
                running,
                locked_run: rt.locked_run,
                while_locked: rt.def.while_locked.unwrap_or(self.default_while_locked),
                while_locked_default: rt.def.while_locked.is_none(),
            });
            history.insert(rt.def.name.clone(), Arc::clone(&rt.history));
        }
        let status = GateStatus {
            rules: self.rules.len() as u32,
            enabled: enabled_count,
            running: self.active_top_runs() as u32,
            paused: self.paused,
        };
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snap.rules = rule_statuses;
        snap.history = history;
        snap.status = status;
    }
}

pub(super) fn push_step_record(run: &mut RunState, step: String, result: String) {
    if run.step_records.len() < MAX_STEP_RECORDS {
        run.step_records.push(StepRecord { step, result });
    } else {
        run.suppressed_records = run.suppressed_records.saturating_add(1);
    }
}

pub(super) fn protect_blocked(host: &dyn GateHost, rule: &str, reason: &str) -> Result<Value, String> {
    host.log(
        GateLogLevel::Warn,
        &format!("gate protection blocked rule {rule}: {reason}"),
    );
    host.notify(
        "Recall Gate",
        &format!("Blocked the rule \"{rule}\" because it {reason}. Recall Gate protection is on in Settings."),
    );
    Err(format!("blocked by Recall Gate protection: it {reason}"))
}

// LOCK: a rule with while_locked = true that locks BetterRecall itself may start its next steps for a moment, as long as no panic came.
pub(super) fn in_grace(until: Option<Instant>) -> bool {
    until.is_some_and(|t| Instant::now() < t)
}

pub(super) fn is_shot_action(action: &ActionDef) -> bool {
    matches!(
        action,
        ActionDef::Screenshot { .. }
            | ActionDef::Reply { .. }
            | ActionDef::Http { image: Some(_), .. }
            | ActionDef::WriteFile { image: Some(_), .. }
            | ActionDef::Pipe { image: Some(_), .. }
    )
}

pub(super) fn is_pause_gated_action(action: &ActionDef) -> bool {
    matches!(
        action,
        ActionDef::Ipc { .. }
            | ActionDef::Notify { .. }
            | ActionDef::PowerShell { .. }
            | ActionDef::Program { .. }
            | ActionDef::Pipe { .. }
            | ActionDef::WriteFile { .. }
            | ActionDef::Http { .. }
            | ActionDef::Webhook { .. }
            | ActionDef::HomeAssistant { .. }
            | ActionDef::Screenshot { .. }
            | ActionDef::Reply { .. }
            | ActionDef::Emit { .. }
            | ActionDef::Call { .. }
    )
}

pub(super) fn cap_error_msg(err: &str) -> String {
    if err.chars().count() <= MAX_ERROR_CHARS {
        err.to_string()
    } else {
        let cut: String = err.chars().take(MAX_ERROR_CHARS.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

pub(super) fn classify_error(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.starts_with("refused: ") {
        return "outside data refused".to_string();
    }
    if let Some(code) = lower.strip_prefix("exit code ")
        && code.trim().chars().all(|c| c.is_ascii_digit())
        && !code.trim().is_empty()
    {
        return format!("exit code {}", code.trim());
    }
    if lower.contains("timed out") {
        "timed out".to_string()
    } else if lower.contains("cancelled") {
        "cancelled".to_string()
    } else if lower.contains("rate limited") {
        "rate limited".to_string()
    } else if lower.contains("host not allowed") {
        "host not allowed".to_string()
    } else if lower.contains("invalid http url") {
        "invalid http url".to_string()
    } else if lower.contains("off (settings > integrations)") {
        "integration off".to_string()
    } else if lower.contains("token not set") || lower.contains("secret not found") {
        "secret missing".to_string()
    } else if lower.contains("url is not set") {
        "integration not set up".to_string()
    } else if lower.contains("larger than") {
        "payload too large".to_string()
    } else if lower.contains("http") {
        "http error".to_string()
    } else if lower.contains("call cycle") {
        "call cycle".to_string()
    } else if lower.contains("call depth") {
        "call depth exceeded".to_string()
    } else if lower.contains("ipc") {
        "ipc error".to_string()
    } else if lower.contains("reply too large") {
        "reply too large".to_string()
    } else if lower.contains("rule disabled") {
        "rule disabled".to_string()
    } else if lower.contains("rule not found") {
        "rule not found".to_string()
    } else if lower.contains("outside time window") {
        "outside time window".to_string()
    } else if lower.contains("condition false") {
        "condition false".to_string()
    } else if lower.contains("queue full") {
        "queue full".to_string()
    } else if lower.contains("busy") {
        "busy".to_string()
    } else if lower.contains("maximum concurrent runs") {
        "max runs reached".to_string()
    } else if lower.contains("reparse") {
        "reparse point blocked".to_string()
    } else if lower.contains("write path must be absolute") {
        "write path not absolute".to_string()
    } else if lower.contains("write") || lower.contains("parent directory") {
        "write error".to_string()
    } else if lower.contains("program path must be absolute") {
        "invalid program path".to_string()
    } else if lower.contains("createprocess") || lower.contains("jobobject") {
        "process error".to_string()
    } else if lower.contains("payload") || lower.contains("state size") {
        "payload too large".to_string()
    } else if lower.contains("budget") {
        "step budget exceeded".to_string()
    } else if lower.contains("division by zero") || lower.contains("overflow") {
        "arithmetic error".to_string()
    } else if lower.contains("panic") {
        "internal panic".to_string()
    } else {
        "step error".to_string()
    }
}

pub(super) fn classify_result(result: &str) -> String {
    if result == "ok" || result == "dry" || result.starts_with("cancelled") || result.starts_with("skipped") {
        result.to_string()
    } else if let Some(rest) = result.strip_prefix("error: ") {
        format!("error: {}", classify_error(rest))
    } else {
        classify_error(result)
    }
}
