// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! One step of a run and its result.

use super::*;

impl Scheduler {
    pub(super) fn advance_run_one_burst(&mut self, run_id: u64) {
        loop {
            let Some(is_ready) = self
                .runs
                .get(&run_id)
                .map(|r| matches!(r.wait, WaitState::Ready))
            else {
                return;
            };
            if !is_ready {
                return;
            }
            let next_step = {
                let Some(run) = self.runs.get_mut(&run_id) else {
                    return;
                };
                loop {
                    let Some(frame) = run.stack.last_mut() else {
                        break None;
                    };
                    if frame.idx < frame.steps.len() {
                        break Some(frame.steps[frame.idx].clone());
                    }
                    if let Some(ref mut fe) = frame.for_each {
                        fe.item_idx += 1;
                        if fe.item_idx < fe.items.len() {
                            let val = fe.items[fe.item_idx].clone();
                            let var = fe.item_var.clone();
                            frame.idx = 0;
                            frame.attempt = 0;
                            put_taint(&mut run.taint.locals, &var, fe.taint);
                            run.locals.insert(var.clone(), val.clone());
                            run.locals_written.insert(var, val);
                            continue;
                        }
                    }
                    run.stack.pop();
                }
            };
            let Some(step) = next_step else {
                let dry = self.runs.get(&run_id).is_some_and(|r| r.dry);
                let result = if dry { "dry" } else { "ok" };
                self.finish_run(run_id, result.to_string(), true);
                return;
            };

            let over_budget = if let Some(run) = self.runs.get(&run_id) {
                run.steps_executed.fetch_add(1, Ordering::AcqRel) + 1 > MAX_STEPS_PER_RUN
            } else {
                return;
            };
            if over_budget {
                self.finish_run(run_id, "error: step budget exceeded".to_string(), false);
                return;
            }

            let step_outcome = catch_unwind(AssertUnwindSafe(|| self.exec_step(run_id, &step)));
            match step_outcome {
                Ok(StepControl::Continue) => {}
                Ok(StepControl::Parked) => return,
                Ok(StepControl::Failed(label, err)) => {
                    self.handle_step_error(run_id, &label, err);
                }
                Err(_) => {
                    self.finish_run(run_id, "error: internal error".to_string(), false);
                    return;
                }
            }
        }
    }

    pub(super) fn exec_step(&mut self, run_id: u64, step: &StepDef) -> StepControl {
        let now_str = now_iso();
        if let Some(w) = step.between
            && !w.contains_now()
        {
            self.record_and_advance(
                run_id,
                step_label(&step.action),
                "skipped: outside time window",
            );
            return StepControl::Continue;
        }
        if let Some(ref guard) = step.guard {
            let guard_res = {
                let Some(run) = self.runs.get(&run_id) else {
                    return StepControl::Parked;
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
                    now: &now_str,
                };
                guard.eval_bool(&ctx)
            };
            match guard_res {
                Ok(true) => {}
                Ok(false) => {
                    self.record_and_advance(
                        run_id,
                        step_label(&step.action),
                        "skipped: condition false",
                    );
                    return StepControl::Continue;
                }
                Err(e) => return StepControl::Failed(step_label(&step.action), e),
            }
        }

        let dry = self.runs.get(&run_id).is_some_and(|r| r.dry);
        let held = self
            .runs
            .get(&run_id)
            .is_some_and(|r| self.run_held(&r.rule_name) && !in_grace(r.own_lock));
        if held && !dry && is_pause_gated_action(&step.action) {
            if let Some(run) = self.runs.get_mut(&run_id) {
                run.wait = WaitState::PausedAtStep;
            }
            return StepControl::Parked;
        }
        if let Some(refused) = self.taint_refusal(run_id, &step.action) {
            return StepControl::Failed(step_label(&step.action), refused.to_string());
        }
        self.mark_vars_read(run_id, &step.action);

        match &step.action {
            ActionDef::Sleep { ms } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        "sleep".to_string(),
                        &format!("dry: would sleep {ms}ms"),
                    );
                    return StepControl::Continue;
                }
                let token = self.alloc_token();
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Sleeping(token);
                    push_step_record(run, format!("sleep {ms}ms"), "ok".to_string());
                }
                let due = steady_ms().saturating_add(*ms as i64);
                self.push_timer(due, TimerKind::RunResume { run_id, token });
                StepControl::Parked
            }
            ActionDef::Emit { message, payload, public } => {
                let (msg_name, val) =
                    match self.render_emit(run_id, message, payload.as_ref(), &now_str) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed("emit".to_string(), e),
                    };
                if dry {
                    self.record_and_advance(run_id, "emit".to_string(), "dry: would emit");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("emit".to_string(), "rate limited".to_string());
                }
                let next_hop = self
                    .runs
                    .get(&run_id)
                    .map(|r| r.hop.saturating_add(1))
                    .unwrap_or(1);
                self.record_and_advance(run_id, "emit".to_string(), "ok");
                let taint = self.payload_taint(run_id, payload.as_ref());
                let (tainted, outside, ridx, vars) = self
                    .runs
                    .get(&run_id)
                    .map(|r| (r.tainted, r.outside, self.rule_index.get(&r.rule_name).copied(), r.vars))
                    .unwrap_or((true, true, None, VarsMark::default()));
                // PRIVACY: only emit steps marked public = true reach gate subscribe listeners.
                if *public && let Some(ridx) = ridx {
                    self.public_event(
                        ridx,
                        json!({ "event": "emit", "message": msg_name, "payload": val, "ts": now_ms() }),
                    );
                }
                if next_hop > MAX_MESSAGE_HOPS {
                    self.host.log(
                        GateLogLevel::Warn,
                        "gate message dropped: hop limit exceeded",
                    );
                } else {
                    let _ = self.sched_tx.send(SchedMsg::EmittedMessage {
                        name: msg_name,
                        payload: val,
                        hop: next_hop,
                        tainted,
                        outside,
                        taint,
                        vars,
                    });
                }
                StepControl::Continue
            }
            ActionDef::Set { assignments } => {
                let evaluated = match self.eval_assignments(run_id, assignments, &now_str) {
                    Ok(v) => v,
                    Err(e) => return StepControl::Failed("set".to_string(), e),
                };
                if dry {
                    if let Some(run) = self.runs.get_mut(&run_id)
                        && let Some(ref mut dv) = run.dry_vars
                    {
                        for (k, v) in evaluated {
                            dv.insert(k, v);
                        }
                    }
                    self.record_and_advance(run_id, "set".to_string(), "dry: set state");
                    return StepControl::Continue;
                }
                // PRIVACY: a run from before the last delete can still hold a deleted value, also an unmarked one, so it changes no variable any more.
                if self.runs.get(&run_id).is_none_or(|r| r.vars.epoch != self.vars_epoch) {
                    self.record_and_advance(run_id, "set".to_string(), "skipped: variables were cleared");
                    return StepControl::Continue;
                }
                let taints = self.assignment_taints(run_id, assignments);
                let mut candidate = self.vars.clone();
                let mut changed = false;
                let mut taint_changed = false;
                for (k, v) in evaluated {
                    if candidate.get(&k) != Some(&v) {
                        candidate.insert(k, v);
                        changed = true;
                    }
                }
                if changed
                    && serde_json::to_vec(&candidate)
                        .is_ok_and(|b| b.len() > GateLimits::MAX_PAYLOAD_BYTES)
                {
                    return StepControl::Failed(
                        "set".to_string(),
                        "state size limit exceeded".to_string(),
                    );
                }
                for (k, t) in taints {
                    taint_changed |= put_taint(&mut self.tainted_vars, &k, t);
                }
                if changed {
                    self.vars = candidate;
                }
                if changed || taint_changed {
                    self.mark_vars_dirty();
                }
                self.record_and_advance(run_id, "set".to_string(), "ok");
                StepControl::Continue
            }
            ActionDef::Let { bindings } => {
                let evaluated = match self.eval_assignments(run_id, bindings, &now_str) {
                    Ok(v) => v,
                    Err(e) => return StepControl::Failed("let".to_string(), e),
                };
                let taints = self.assignment_taints(run_id, bindings);
                if let Some(run) = self.runs.get_mut(&run_id) {
                    for (k, t) in taints {
                        put_taint(&mut run.taint.locals, &k, t);
                    }
                    for (k, v) in evaluated {
                        run.locals.insert(k.clone(), v.clone());
                        run.locals_written.insert(k, v);
                    }
                }
                self.record_and_advance(run_id, "let".to_string(), "ok");
                StepControl::Continue
            }
            ActionDef::Ipc { line } => {
                let rendered = match self.render_tpl(run_id, line, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("ipc".to_string(), e),
                };
                if dry {
                    self.record_and_advance(run_id, "ipc".to_string(), "dry: would run ipc");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("ipc".to_string(), "rate limited".to_string());
                }
                let relock_ok = self
                    .runs
                    .get(&run_id)
                    .and_then(|r| self.rule_index.get(&r.rule_name))
                    .is_some_and(|&idx| self.runs_while_locked(idx));
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Ipc {
                        line: rendered,
                        relock_ok,
                        outside: self.runs.get(&run_id).is_none_or(|r| r.outside),
                        started_by: self.runs.get(&run_id).and_then(|r| starting_capture(&r.trigger_desc, &r.payload)),
                    },
                )
            }
            ActionDef::Notify { title, text } => {
                let (t, body) = match (
                    self.render_tpl(run_id, title, &now_str),
                    self.render_tpl(run_id, text, &now_str),
                ) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => return StepControl::Failed("notify".to_string(), e),
                };
                if dry {
                    self.record_and_advance(run_id, "notify".to_string(), "dry: would notify");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("notify".to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Notify { title: t, text: body },
                )
            }
            ActionDef::PowerShell {
                file,
                command,
                args,
            } => {
                let f = match file {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    },
                    None => None,
                };
                let c = match command {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    },
                    None => None,
                };
                let mut r_args = Vec::with_capacity(args.len());
                let mut own_args = Vec::with_capacity(args.len());
                for a in args {
                    match self.render_tpl(run_id, a, &now_str) {
                        Ok(s) => {
                            // PRIVACY: PowerShell reads an argument that starts with a dash as a parameter name, so such a value keeps the full scan.
                            let names_parameter = s.starts_with(super::super::protect::is_ps_dash) && !a.literal_prefix().contains(':');
                            own_args.push(if a.has_expr() && !names_parameter { a.raw().to_string() } else { s.clone() });
                            r_args.push(s);
                        }
                        Err(e) => return StepControl::Failed("powershell".to_string(), e),
                    }
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        "powershell".to_string(),
                        "dry: would run powershell",
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed(
                        "powershell".to_string(),
                        "rate limited".to_string(),
                    );
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::PowerShell {
                        file: f,
                        command: c,
                        args: r_args,
                        own_args,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::Program { path, args, capture, stdin, wait } => {
                let stdin_text = match stdin {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) if s.len() > MAX_PROGRAM_STDIN => {
                            return StepControl::Failed("program".to_string(), "stdin is longer than 60 KB".to_string());
                        }
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("program".to_string(), e),
                    },
                    None => None,
                };
                let p = match self.render_tpl(run_id, path, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("program".to_string(), e),
                };
                let mut r_args = Vec::with_capacity(args.len());
                for a in args {
                    match self.render_tpl(run_id, a, &now_str) {
                        Ok(s) => r_args.push(s),
                        Err(e) => return StepControl::Failed("program".to_string(), e),
                    }
                }
                if super::super::protect::is_shell_program(&p)
                    && let Some(run) = self.runs.get(&run_id)
                {
                    let bad = |t: &Template| roots_taint(&t.roots(), run, &self.tainted_vars) > Taint::Clean;
                    // PRIVACY: a shell (cmd.exe, powershell.exe, ...) run as a program parses its own command line, so outside data never reaches its arguments or stdin, whatever protectSystem says.
                    if args.iter().any(bad) || stdin.as_ref().is_some_and(bad) {
                        return StepControl::Failed(
                            "program".to_string(),
                            "refused: the shell command line is built from outside data. Use a powershell step and pass the value with args.".to_string(),
                        );
                    }
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        "program".to_string(),
                        "dry: would run program",
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("program".to_string(), "rate limited".to_string());
                }
                if *capture {
                    self.mark_tainted(run_id);
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Program {
                        path: p,
                        args: r_args,
                        timeout_ms: step.timeout_ms,
                        io: ProgramIo { capture: *capture, stdin: stdin_text, detach: !*wait },
                    },
                )
            }
            ActionDef::WriteFile { path, image: Some(img_id), .. } => {
                let p = match self.render_tpl(run_id, path, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("write".to_string(), e),
                };
                self.dispatch_shot(run_id, step, img_id, "write", dry, ShotOut::File { path: p })
            }
            ActionDef::WriteFile { path, text, append, .. } => {
                let label = if *append { "append" } else { "write" };
                let (p, body) = match (
                    self.render_tpl(run_id, path, &now_str),
                    self.render_tpl(run_id, text, &now_str),
                ) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => return StepControl::Failed(label.to_string(), e),
                };
                if dry {
                    self.record_and_advance(
                        run_id,
                        label.to_string(),
                        &format!("dry: would {label} file"),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed(label.to_string(), "rate limited".to_string());
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::WriteFile {
                        path: p,
                        text: body,
                        append: *append,
                    },
                )
            }
            ActionDef::Http {
                url,
                method,
                body,
                headers,
                timeout_ms,
                image,
                multipart,
            } => {
                let mut r_headers = Vec::with_capacity(headers.len());
                for (hk, hv) in headers {
                    match self.render_tpl(run_id, hv, &now_str) {
                        Ok(s) if s.contains(['\r', '\n']) => {
                            return StepControl::Failed("http".to_string(), "header value has a line break".to_string());
                        }
                        Ok(s) => r_headers.push((hk.clone(), s)),
                        Err(e) => return StepControl::Failed("http".to_string(), e),
                    }
                }
                let u = match self.render_tpl(run_id, url, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("http".to_string(), e),
                };
                let b = match body {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => Some(s),
                        Err(e) => return StepControl::Failed("http".to_string(), e),
                    },
                    None => None,
                };
                if let Some(img_id) = image {
                    let eff_timeout = timeout_ms.or(step.timeout_ms);
                    let remote_host = extract_http_host(&u).filter(|h| !is_local_host(h));
                    let to = ShotOut::Http {
                        url: u,
                        method: *method,
                        headers: r_headers,
                        multipart: multipart.clone(),
                        timeout_ms: eff_timeout,
                    };
                    let ctl = self.dispatch_shot(run_id, step, img_id, "http", dry, to);
                    if let Some(host) = remote_host
                        && let Some(RunState { wait: WaitState::WaitingForAction { token, .. }, .. }) = self.runs.get(&run_id)
                    {
                        self.remote_http.insert(run_id, (*token, host));
                    }
                    return ctl;
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        "http".to_string(),
                        &format!("dry: would http {}", method.as_str()),
                    );
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("http".to_string(), "rate limited".to_string());
                }
                self.mark_tainted(run_id);
                let eff_timeout = timeout_ms.or(step.timeout_ms);
                let remote_host = extract_http_host(&u).filter(|h| !is_local_host(h));
                let ctl = self.dispatch_action(
                    run_id,
                    eff_timeout,
                    ActionJobKind::Http {
                        url: u,
                        method: *method,
                        body: b,
                        headers: r_headers,
                        timeout_ms: eff_timeout,
                    },
                );
                if let Some(host) = remote_host
                    && let Some(RunState { wait: WaitState::WaitingForAction { token, .. }, .. }) = self.runs.get(&run_id)
                {
                    self.remote_http.insert(run_id, (*token, host));
                }
                ctl
            }
            ActionDef::Webhook { url, secret, event, data } => {
                let u = match self.render_tpl(run_id, url, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("webhook".to_string(), e),
                };
                let d = match data {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) => s,
                        Err(e) => return StepControl::Failed("webhook".to_string(), e),
                    },
                    None => String::new(),
                };
                if dry {
                    self.record_and_advance(run_id, "webhook".to_string(), "dry: would send webhook");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("webhook".to_string(), "rate limited".to_string());
                }
                self.mark_tainted(run_id);
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Webhook {
                        url: u,
                        secret: secret.clone(),
                        event: event.clone(),
                        data: d,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::HomeAssistant { service, data } => {
                let data = match self.render_payload(run_id, data, &now_str) {
                    Ok(d) => d,
                    Err(e) => return StepControl::Failed("home_assistant".to_string(), e),
                };
                if data.to_string().len() > super::super::integrations::MAX_HA_DATA {
                    return StepControl::Failed("home_assistant".to_string(), "home_assistant.data is larger than 16 KB".to_string());
                }
                if dry {
                    self.record_and_advance(run_id, "home_assistant".to_string(), "dry: would call Home Assistant");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("home_assistant".to_string(), "rate limited".to_string());
                }
                self.mark_tainted(run_id);
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::HomeAssistant {
                        service: service.clone(),
                        data,
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::Pipe { name, read, server, image: Some(img_id), .. } => {
                let to = ShotOut::Pipe {
                    name: name.clone(),
                    read: *read,
                    server: server.clone(),
                    timeout_ms: step.timeout_ms,
                };
                self.dispatch_shot(run_id, step, img_id, "pipe", dry, to)
            }
            ActionDef::Screenshot { source, app, monitor, id, format, max_px } => {
                let app_s = match app {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) if !s.trim().is_empty() => Some(s),
                        Ok(_) => return StepControl::Failed("screenshot".to_string(), "screenshot.app is empty".to_string()),
                        Err(e) => return StepControl::Failed("screenshot".to_string(), e),
                    },
                    None => None,
                };
                let id_s = match id {
                    Some(t) => match self.render_tpl(run_id, t, &now_str) {
                        Ok(s) if !s.trim().is_empty() && s.len() <= 128 => Some(s.trim().to_string()),
                        Ok(_) => return StepControl::Failed("screenshot".to_string(), "screenshot.id is empty or too long".to_string()),
                        Err(e) => return StepControl::Failed("screenshot".to_string(), e),
                    },
                    None => None,
                };
                if dry {
                    self.record_and_advance(run_id, "screenshot".to_string(), "dry: would take a screenshot");
                    return StepControl::Continue;
                }
                // PRIVACY: screenshot steps refuse while screenshots out is off or the store is locked; held runs never capture.
                if !self.cfg.screenshots_out {
                    return StepControl::Failed("screenshot".to_string(), super::super::shots::ERR_SHOTS_OFF.to_string());
                }
                if self.locked || super::super::shots::locked() {
                    return StepControl::Failed("screenshot".to_string(), super::super::shots::ERR_SHOT_LOCKED.to_string());
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("screenshot".to_string(), "rate limited".to_string());
                }
                let req = ShotRequest {
                    source: *source,
                    app: app_s,
                    monitor: *monitor,
                    id: id_s,
                    format: *format,
                    max_px: *max_px,
                };
                let slots = self.shot_slots.clone();
                self.dispatch_action(run_id, Some(step.timeout_ms.unwrap_or(120_000)), ActionJobKind::Screenshot { req, slots })
            }
            ActionDef::Reply { image } => {
                let Some((root, caller)) = self.runs.get(&run_id).and_then(|r| r.reply_run.clone()) else {
                    return StepControl::Failed(
                        "reply".to_string(),
                        "reply needs a caller: start the rule with gate run from another program".to_string(),
                    );
                };
                let to = ShotOut::Reply { run_id: root, caller, replies: self.replies.clone() };
                self.dispatch_shot(run_id, step, image, "reply", dry, to)
            }
            ActionDef::Pipe { name, send, read, server, .. } => {
                let body = match self.render_tpl(run_id, send, &now_str) {
                    Ok(s) => s,
                    Err(e) => return StepControl::Failed("pipe".to_string(), e),
                };
                if dry {
                    self.record_and_advance(run_id, "pipe".to_string(), "dry: would send to pipe");
                    return StepControl::Continue;
                }
                if !self.rate_limiter.try_take() {
                    return StepControl::Failed("pipe".to_string(), "rate limited".to_string());
                }
                if *read {
                    self.mark_tainted(run_id);
                }
                self.dispatch_action(
                    run_id,
                    step.timeout_ms,
                    ActionJobKind::Pipe {
                        name: name.clone(),
                        send: body,
                        read: *read,
                        server: server.clone(),
                        timeout_ms: step.timeout_ms,
                    },
                )
            }
            ActionDef::WaitFor {
                message,
                where_expr,
                timeout_ms,
            } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        "wait_for".to_string(),
                        "dry: would wait_for",
                    );
                    return StepControl::Continue;
                }
                let token = self.alloc_token();
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForMsg {
                        token,
                        message: message.clone(),
                        where_expr: where_expr.clone(),
                    };
                }
                self.waiters.entry(message.clone()).or_default().push(run_id);
                let due = steady_ms().saturating_add(*timeout_ms as i64);
                self.push_timer(due, TimerKind::WaitTimeout { run_id, token });
                StepControl::Parked
            }
            ActionDef::Call { rule, payload } => {
                let Some(&target_idx) = self.rule_index.get(rule) else {
                    return StepControl::Failed("call".to_string(), "rule not found".to_string());
                };
                if !self.rules[target_idx].def.enabled {
                    return StepControl::Failed("call".to_string(), "rule disabled".to_string());
                }
                let val = match payload {
                    Some(pt) => match self.render_payload(run_id, pt, &now_str) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed("call".to_string(), e),
                    },
                    None => Value::Null,
                };
                let val_taint = self.payload_taint(run_id, payload.as_ref());
                if let Some(w) = self.rules[target_idx].def.between
                    && !w.contains_now()
                {
                    return StepControl::Failed(
                        "call".to_string(),
                        "outside time window".to_string(),
                    );
                }
                if let Some(ref when_expr) = self.rules[target_idx].def.trigger.when {
                    let empty_steps = HashMap::new();
                    let empty_locals = HashMap::new();
                    let state_ref = self
                        .runs
                        .get(&run_id)
                        .and_then(|r| r.dry_vars.as_ref())
                        .unwrap_or(&self.vars);
                    let ctx = EvalContext {
                        payload: &val,
                        state: state_ref,
                        run_id: 0,
                        rule_name: rule,
                        run_start: now_ms(),
                        steps: &empty_steps,
                        locals: &empty_locals,
                        now: &now_str,
                    };
                    match when_expr.eval_bool(&ctx) {
                        Ok(true) => {}
                        Ok(false) => {
                            return StepControl::Failed(
                                "call".to_string(),
                                "condition false".to_string(),
                            );
                        }
                        Err(e) => return StepControl::Failed("call".to_string(), e),
                    }
                }
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("call {rule}"),
                        &format!("dry: would call {rule}"),
                    );
                    return StepControl::Continue;
                }
                let (caller_hop, caller_chain, vars, outside) = match self.runs.get(&run_id) {
                    Some(r) => (r.hop, r.call_chain.clone(), r.vars, r.outside),
                    None => return StepControl::Parked,
                };
                if caller_chain.iter().any(|r| r == rule) {
                    return StepControl::Failed("call".to_string(), "call cycle".to_string());
                }
                if caller_chain.len() >= GateLimits::MAX_DEPTH {
                    return StepControl::Failed(
                        "call".to_string(),
                        "call depth exceeded".to_string(),
                    );
                }
                let fire = Firing {
                    payload: val,
                    desc: format!("call:{run_id}"),
                    hop: caller_hop.saturating_add(1),
                    outside,
                    taint: val_taint,
                    vars,
                };
                let token = self.alloc_token();
                let wait_timeout_ms = step.timeout_ms.unwrap_or(MAX_ACTION_TIMEOUT_MS);
                let active_for_target = self.active_runs_for_rule(rule);
                if active_for_target >= self.rules[target_idx].def.max_running {
                    match self.rules[target_idx].def.on_busy {
                        OnBusy::Drop => {
                            return StepControl::Failed("call".to_string(), "busy".to_string());
                        }
                        OnBusy::Queue => {
                            if self.rules[target_idx].queue.len() >= MAX_RULE_QUEUE {
                                return StepControl::Failed(
                                    "call".to_string(),
                                    "queue full".to_string(),
                                );
                            }
                            if let Some(run) = self.runs.get_mut(&run_id) {
                                run.wait = WaitState::WaitingForCall {
                                    token,
                                    child_id: None,
                                    target_rule: rule.clone(),
                                };
                            }
                            self.rules[target_idx].queue.push_back(QueuedTrigger {
                                fire,
                                parent_call: Some((run_id, token)),
                                call_chain: Some(caller_chain),
                            });
                            let due = steady_ms().saturating_add(wait_timeout_ms as i64);
                            self.push_timer(due, TimerKind::CallTimeout { run_id, token });
                            return StepControl::Parked;
                        }
                        OnBusy::Replace => {
                            let existing: Vec<u64> = self
                                .runs
                                .iter()
                                .filter(|(_, r)| !r.internal && r.rule_name == *rule)
                                .map(|(id, _)| *id)
                                .collect();
                            for id in existing {
                                self.cancel_run_inner(id, "cancelled: replaced", false);
                            }
                        }
                    }
                }
                if self.active_top_runs() >= GateLimits::MAX_RUNS {
                    return StepControl::Failed(
                        "call".to_string(),
                        "maximum concurrent runs reached".to_string(),
                    );
                }
                let child_id = self.start_run(
                    target_idx,
                    fire,
                    false,
                    Some((run_id, token)),
                    Some(caller_chain),
                );
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForCall {
                        token,
                        child_id: Some(child_id),
                        target_rule: rule.clone(),
                    };
                }
                let due = steady_ms().saturating_add(wait_timeout_ms as i64);
                self.push_timer(due, TimerKind::CallTimeout { run_id, token });
                StepControl::Parked
            }
            ActionDef::Stop { rule } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("stop {rule}"),
                        &format!("dry: would stop {rule}"),
                    );
                    return StepControl::Continue;
                }
                self.stop_rule_runs(rule, Some(run_id));
                self.record_and_advance(run_id, format!("stop {rule}"), "ok");
                StepControl::Continue
            }
            ActionDef::Reset { rule } => {
                if dry {
                    self.record_and_advance(
                        run_id,
                        format!("reset {rule}"),
                        &format!("dry: would reset {rule}"),
                    );
                    return StepControl::Continue;
                }
                self.stop_rule_runs(rule, Some(run_id));
                if let Some(&ridx) = self.rule_index.get(rule) {
                    let dt = self.alloc_token();
                    let rt = &mut self.rules[ridx];
                    rt.last_run = None;
                    rt.last_finished = None;
                    rt.debounce_pending = None;
                    rt.debounce_token = dt;
                    rt.missed_while_paused = None;
                    rt.queue.clear();
                    self.schedule_rule_next(ridx, steady_ms());
                }
                self.record_and_advance(run_id, format!("reset {rule}"), "ok");
                StepControl::Continue
            }
            ActionDef::ForEach {
                expr,
                item_var,
                max,
                body,
            } => {
                let list_val = {
                    let Some(run) = self.runs.get(&run_id) else {
                        return StepControl::Parked;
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
                        now: &now_str,
                    };
                    match expr.eval(&ctx) {
                        Ok(v) => v,
                        Err(e) => return StepControl::Failed("for_each".to_string(), e),
                    }
                };
                let items: Vec<Value> = match list_val {
                    Value::Array(arr) => arr
                        .into_iter()
                        .take((*max).min(GateLimits::MAX_FOR_EACH))
                        .collect(),
                    Value::Null => Vec::new(),
                    _ => {
                        return StepControl::Failed(
                            "for_each".to_string(),
                            "for_each expression did not evaluate to an array".to_string(),
                        );
                    }
                };
                self.record_and_advance(
                    run_id,
                    "for_each".to_string(),
                    &format!("{} item(s)", items.len()),
                );
                let mut roots = Vec::new();
                expr.roots(&mut roots);
                let taint = self.taint_of(run_id, &roots);
                if !items.is_empty()
                    && !body.is_empty()
                    && let Some(run) = self.runs.get_mut(&run_id)
                {
                    let first = items[0].clone();
                    put_taint(&mut run.taint.locals, item_var, taint);
                    run.locals.insert(item_var.clone(), first.clone());
                    run.locals_written.insert(item_var.clone(), first);
                    run.stack.push(ExecFrame {
                        steps: body.clone(),
                        idx: 0,
                        attempt: 0,
                        for_each: Some(ForEachState {
                            item_var: item_var.clone(),
                            items,
                            item_idx: 0,
                            taint,
                        }),
                    });
                }
                StepControl::Continue
            }
            ActionDef::Parallel { branches, join } => {
                if branches.is_empty() {
                    self.record_and_advance(run_id, "parallel".to_string(), "ok");
                    return StepControl::Continue;
                }
                let token = self.alloc_token();
                let mut child_ids = Vec::with_capacity(branches.len());
                for (b_idx, b) in branches.iter().enumerate() {
                    if let Some(cid) =
                        self.start_parallel_branch(run_id, token, b_idx, b.clone())
                    {
                        child_ids.push(cid);
                    }
                }
                let total = child_ids.len();
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::WaitingForParallel {
                        token,
                        join: *join,
                        total,
                        succeeded: 0,
                        failed: 0,
                        last_err: None,
                        child_ids,
                        branch_merges: vec![None; total],
                    };
                }
                let wait_timeout_ms = step.timeout_ms.unwrap_or(MAX_ACTION_TIMEOUT_MS);
                let due = steady_ms().saturating_add(wait_timeout_ms as i64);
                self.push_timer(due, TimerKind::ParallelTimeout { run_id, token });
                StepControl::Parked
            }
        }
    }

    pub(super) fn mark_tainted(&mut self, run_id: u64) {
        if let Some(run) = self.runs.get_mut(&run_id) {
            run.tainted = true;
        }
    }

    pub(super) fn taint_of(&self, run_id: u64, roots: &[ExprRoot]) -> Taint {
        self.runs
            .get(&run_id)
            .map(|run| roots_taint(roots, run, &self.tainted_vars))
            .unwrap_or(Taint::Full)
    }

    pub(super) fn assignment_taints(&self, run_id: u64, pairs: &[(String, ValueExpr)]) -> Vec<(String, Taint)> {
        let run_tainted = self.runs.get(&run_id).is_none_or(|r| r.tainted);
        pairs
            .iter()
            .map(|(k, v)| {
                let mut roots = Vec::new();
                if let ValueExpr::Expr(e) = v {
                    e.roots(&mut roots);
                }
                let t = if run_tainted { Taint::Full } else { self.taint_of(run_id, &roots) };
                (k.clone(), t)
            })
            .collect()
    }

    pub(super) fn payload_taint(&self, run_id: u64, payload: Option<&PayloadTemplate>) -> TaintMap {
        let of = |p: &PayloadTemplate| {
            let mut roots = Vec::new();
            payload_roots(p, &mut |t| roots.extend(t.roots()));
            self.taint_of(run_id, &roots)
        };
        let mut out = TaintMap::new();
        match payload {
            Some(PayloadTemplate::Object(fields)) => {
                for (k, v) in fields {
                    put_taint(&mut out, k, of(v));
                }
            }
            Some(p) => {
                put_taint(&mut out, "", of(p));
            }
            None => {}
        }
        out
    }

    pub(super) fn taint_refusal(&self, run_id: u64, action: &ActionDef) -> Option<&'static str> {
        let run = self.runs.get(&run_id)?;
        let taint = |t: &Template| roots_taint(&t.roots(), run, &self.tainted_vars);
        let bad = |t: &Template| taint(t) > Taint::Clean;
        // PRIVACY: values from outside (screen text, titles, transcripts, payloads, program output, http bodies, pipe replies) never pick a file path, a host, a program or PowerShell text; an app name may name a file.
        match action {
            ActionDef::WriteFile { path, .. } if taint(path) == Taint::Full => Some(
                "refused: the file path is built from outside data. Write the path out and put the value in the text.",
            ),
            ActionDef::Http { url, .. } if !url_host_literal(url) && bad(url) => Some(
                "refused: the web address host is built from outside data. Write the host out and put the value in the body.",
            ),
            ActionDef::Webhook { url, .. } if !url_host_literal(url) && bad(url) => Some(
                "refused: the webhook host is built from outside data. Write the host out and put the value in data.",
            ),
            ActionDef::Program { path, .. } if bad(path) => Some(
                "refused: the program path is built from outside data. Write the path out and pass the value with args.",
            ),
            ActionDef::PowerShell { command: Some(c), .. } if bad(c) => Some(
                "refused: the PowerShell command is built from outside data, such as screen text or a window title. Pass it with args and read it from $args.",
            ),
            ActionDef::PowerShell { file: Some(f), .. } if bad(f) => Some(
                "refused: the PowerShell script path is built from outside data. Write the path out and pass the value with args.",
            ),
            _ => None,
        }
    }

    pub(super) fn dispatch_shot(
        &mut self,
        run_id: u64,
        step: &StepDef,
        img_id: &str,
        label: &str,
        dry: bool,
        to: ShotOut,
    ) -> StepControl {
        if dry {
            self.record_and_advance(run_id, label.to_string(), &format!("dry: would send screenshot {img_id}"));
            return StepControl::Continue;
        }
        let taken = self.runs.get(&run_id).and_then(|r| r.images.get(img_id).cloned());
        let shipped = taken.is_none() && img_id == CHANGELOG_IMAGE && self.run_wants_changelog(run_id);
        let taken = if shipped {
            let sent = self.runs.get(&run_id).is_some_and(|r| r.payload.get("banner") == Some(&Value::Bool(true)));
            let Some(banner) = sent.then(|| self.host.changelog_banner()).flatten() else {
                self.record_and_advance(run_id, label.to_string(), "skipped: no changelog picture");
                return StepControl::Continue;
            };
            Some(Arc::new(banner))
        } else {
            taken
        };
        if !shipped && (self.locked || super::super::shots::locked()) {
            return StepControl::Failed(label.to_string(), super::super::shots::ERR_SHOT_LOCKED.to_string());
        }
        let image = match taken {
            Some(i) if super::super::shots::still_valid(&i) => i,
            _ => {
                return StepControl::Failed(
                    label.to_string(),
                    format!("no screenshot '{img_id}' in this run (it failed, was skipped, or BetterRecall was locked)"),
                );
            }
        };
        if !self.rate_limiter.try_take() {
            return StepControl::Failed(label.to_string(), "rate limited".to_string());
        }
        let timeout = step
            .timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .max(super::super::shots::CONFIRM_TIMEOUT_MS + DEFAULT_ACTION_TIMEOUT_MS);
        self.dispatch_action(run_id, Some(timeout), ActionJobKind::ShotOut { image, to })
    }

    fn run_wants_changelog(&self, run_id: u64) -> bool {
        self.runs
            .get(&run_id)
            .and_then(|r| self.rule_index.get(&r.rule_name))
            .is_some_and(|&i| matches!(self.rules[i].def.trigger.kind, TriggerKind::Update { changelog: true, .. }))
    }

    pub(super) fn dispatch_action(
        &mut self,
        run_id: u64,
        timeout_ms: Option<u64>,
        kind: ActionJobKind,
    ) -> StepControl {
        let token = self.alloc_token();
        let eff_ms = timeout_ms
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS)
            .clamp(GateLimits::MIN_TIMER_MS, MAX_ACTION_TIMEOUT_MS);
        let action_cancel = Arc::new(AtomicBool::new(false));
        let action_done = Arc::new(AtomicBool::new(false));
        let (rule_name, own_lock, run_cancel) = match self.runs.get_mut(&run_id) {
            Some(run) => {
                run.wait = WaitState::WaitingForAction {
                    token,
                    action_cancel: action_cancel.clone(),
                    done: action_done.clone(),
                };
                (run.rule_name.clone(), run.own_lock, run.cancel.clone())
            }
            None => return StepControl::Parked,
        };
        // LOCK: the step's clock starts when a worker takes the job; steps that end quickly have their own worker, so long programs and writes to a network folder never hold them up.
        let lane = if kind.is_quick() { &self.quick_tx } else { &self.act_tx };
        let while_locked = self.rule_index.get(&rule_name).and_then(|&i| self.rules[i].def.while_locked);
        let job = ActionJob {
            run_id,
            token,
            rule_name,
            while_locked,
            own_lock,
            cfg: self.cfg.clone(),
            timeout: Duration::from_millis(eff_ms),
            action_cancel,
            action_done,
            run_cancel,
            kind,
        };
        if lane.send(job).is_err() {
            return StepControl::Failed("action".to_string(), "action pool closed".to_string());
        }
        StepControl::Parked
    }

    // LOCK: lock, panic and purge drop every held screenshot and cancel screenshot steps and sends in flight.
    pub(super) fn cancel_shot_sends(&mut self) {
        self.shot_slots.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let mut hits: Vec<(u64, u64)> = Vec::new();
        for (id, run) in self.runs.iter_mut() {
            run.images.clear();
            let WaitState::WaitingForAction { token, action_cancel, .. } = &run.wait else {
                continue;
            };
            let Some(step) = run.stack.last().and_then(|f| f.steps.get(f.idx)) else {
                continue;
            };
            if !is_shot_action(&step.action) {
                continue;
            }
            action_cancel.store(true, Ordering::Release);
            hits.push((*id, *token));
        }
        for (run_id, token) in hits {
            self.handle_action_done(run_id, token, Err(super::super::shots::ERR_SHOT_CANCELLED.to_string()));
        }
    }

    pub(super) fn drop_integration_sends(&mut self, webhooks_off: bool, home_assistant_off: bool) {
        let mut hits: Vec<(u64, u64, &'static str)> = Vec::new();
        for (id, run) in &self.runs {
            let WaitState::WaitingForAction { token, action_cancel, .. } = &run.wait else {
                continue;
            };
            let Some(step) = run.stack.last().and_then(|f| f.steps.get(f.idx)) else {
                continue;
            };
            let reason = match step.action {
                ActionDef::Webhook { .. } if webhooks_off => super::super::integrations::WEBHOOKS_OFF,
                ActionDef::HomeAssistant { .. } if home_assistant_off => super::super::integrations::HOME_ASSISTANT_OFF,
                _ => continue,
            };
            action_cancel.store(true, Ordering::Release);
            hits.push((*id, *token, reason));
        }
        for (run_id, token, reason) in hits {
            self.handle_action_done(run_id, token, Err(reason.to_string()));
        }
    }

    pub(super) fn drop_remote_http(&mut self, all: bool, allow_hosts: &[String]) {
        let mut keep = HashMap::new();
        let mut hits = Vec::new();
        for (run_id, (token, host)) in self.remote_http.drain() {
            let disallowed = all || !allow_hosts.iter().any(|h| h.trim().eq_ignore_ascii_case(&host));
            if disallowed {
                if let Some(RunState { wait: WaitState::WaitingForAction { token: t, action_cancel, .. }, .. }) = self.runs.get(&run_id)
                    && *t == token
                {
                    action_cancel.store(true, Ordering::Release);
                    let reason = if all {
                        super::super::integrations::HTTP_OFF
                    } else {
                        "host not allowed"
                    };
                    hits.push((run_id, token, reason));
                }
            } else {
                keep.insert(run_id, (token, host));
            }
        }
        self.remote_http = keep;
        for (run_id, token, reason) in hits {
            self.handle_action_done(run_id, token, Err(reason.to_string()));
        }
    }

    // LOCK: a step that waited for a worker while BetterRecall locked starts over at the unlock.
    pub(super) fn handle_action_held(&mut self, run_id: u64, token: u64) {
        let Some(run) = self.runs.get_mut(&run_id) else { return };
        if !matches!(run.wait, WaitState::WaitingForAction { token: t, .. } if t == token) {
            return;
        }
        run.wait = WaitState::PausedAtStep;
        let rule = run.rule_name.clone();
        self.remote_http.remove(&run_id);
        if !self.run_held(&rule) {
            if let Some(run) = self.runs.get_mut(&run_id) {
                run.wait = WaitState::Ready;
            }
            self.enqueue_ready(run_id);
        }
    }

    pub(super) fn handle_action_done(&mut self, run_id: u64, token: u64, res: Result<Value, String>) {
        let shot = self
            .shot_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        if self.remote_http.get(&run_id).is_some_and(|(t, _)| *t == token) {
            self.remote_http.remove(&run_id);
        }
        let valid = self.runs.get(&run_id).is_some_and(|r| {
            matches!(r.wait, WaitState::WaitingForAction { token: t, .. } if t == token)
        });
        if !valid {
            return;
        }
        let step_info = self.runs.get(&run_id).and_then(|r| {
            let f = r.stack.last()?;
            let s = f.steps.get(f.idx)?;
            let taint = if reads_outside_data(&s.action) {
                Taint::Full
            } else {
                roots_taint(&step_roots(&s.action), r, &self.tainted_vars)
            };
            let locks = matches!(&s.action, ActionDef::Ipc { line }
                if line.literal_prefix().split_whitespace().next().is_some_and(|v| v.eq_ignore_ascii_case("lock")));
            let runs_on = self.rule_index.get(&r.rule_name).is_some_and(|&i| self.rules[i].def.while_locked == Some(true));
            let integration = matches!(&s.action, ActionDef::Webhook { .. } | ActionDef::HomeAssistant { .. });
            Some((step_label(&s.action), s.id.clone(), taint, locks && runs_on, integration))
        });
        let Some((label, step_id, taint, locked_itself, integration)) = step_info else {
            return;
        };
        match res {
            Ok(val) => {
                let refused = super::super::integrations::refused_status(&val).filter(|_| integration);
                let record = refused.map_or("ok".to_string(), |code| format!("error: answered HTTP {code}"));
                let val = if check_json_payload_size(&val).is_ok() {
                    val
                } else {
                    clamp_json_payload(val)
                };
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Ready;
                    if let (Some(img), Some(sid)) = (shot, step_id.as_ref())
                        && super::super::shots::still_valid(&img)
                    {
                        run.images.insert(sid.clone(), img);
                    }
                    let taint = if val.is_null() { Taint::Clean } else { taint };
                    if let Some(sid) = step_id {
                        put_taint(&mut run.taint.steps, &sid, taint);
                        run.steps_results.insert(sid.clone(), val.clone());
                        run.steps_written.insert(sid, val.clone());
                    }
                    run.last_value = val;
                    run.taint.last = taint;
                    if locked_itself {
                        run.own_lock = Some(Instant::now() + OWN_LOCK_GRACE);
                    }
                    push_step_record(run, label, record);
                    if let Some(frame) = run.stack.last_mut() {
                        frame.idx += 1;
                        frame.attempt = 0;
                    }
                }
                self.enqueue_ready(run_id);
            }
            Err(err) => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.wait = WaitState::Ready;
                }
                self.handle_step_error(run_id, &label, err);
            }
        }
    }

    pub(super) fn handle_step_error(&mut self, run_id: u64, label: &str, err: String) {
        let Some((rule_name, step_idx, step_id)) = self.runs.get(&run_id).map(|r| {
            let (idx, sid) = r
                .stack
                .last()
                .map(|f| (f.idx, f.steps.get(f.idx).and_then(|s| s.id.clone())))
                .unwrap_or((0, None));
            (r.rule_name.clone(), idx, sid)
        }) else {
            return;
        };
        let err_class = classify_error(&err);
        let full_err = cap_error_msg(&err);
        let id_tag = step_id
            .as_deref()
            .map(|id| format!(" id={id}"))
            .unwrap_or_default();
        self.host.log(
            GateLogLevel::Warn,
            &format!(
                "gate run {rule_name} #{run_id} step #{step_idx}{id_tag} ({label}) failed: {err_class}"
            ),
        );
        let retry_and_fallback = self.runs.get(&run_id).and_then(|r| {
            let f = r.stack.last()?;
            let s = f.steps.get(f.idx)?;
            let taint = if matches!(s.action, ActionDef::Call { .. } | ActionDef::Parallel { .. }) {
                Taint::Full
            } else {
                roots_taint(&step_roots(&s.action), r, &self.tainted_vars)
            };
            Some((f.attempt, s.retry.clone(), s.on_error.clone(), taint))
        });
        let Some((attempt, retry, on_error, taint)) = retry_and_fallback else {
            self.finish_run(run_id, format!("error: {full_err}"), false);
            return;
        };

        if let Some(ref rt) = retry
            && attempt < rt.times
        {
            let token = self.alloc_token();
            if let Some(run) = self.runs.get_mut(&run_id) {
                if let Some(frame) = run.stack.last_mut() {
                    frame.attempt += 1;
                }
                push_step_record(
                    run,
                    label.to_string(),
                    format!("retry {}: {full_err}", attempt + 1),
                );
                run.wait = WaitState::Retrying(token);
            }
            let due = steady_ms().saturating_add(rt.backoff_ms as i64);
            self.push_timer(due, TimerKind::RunRetry { run_id, token });
            return;
        }

        if !on_error.is_empty() {
            if let Some(run) = self.runs.get_mut(&run_id) {
                push_step_record(
                    run,
                    label.to_string(),
                    format!("error (handled): {full_err}"),
                );
                put_taint(&mut run.taint.locals, "error", taint);
                run.locals
                    .insert("error".to_string(), Value::String(full_err.clone()));
                run.locals_written
                    .insert("error".to_string(), Value::String(full_err));
                if let Some(frame) = run.stack.last_mut() {
                    frame.idx += 1;
                    frame.attempt = 0;
                }
                run.stack.push(ExecFrame {
                    steps: on_error,
                    idx: 0,
                    attempt: 0,
                    for_each: None,
                });
                run.wait = WaitState::Ready;
            }
            self.enqueue_ready(run_id);
            return;
        }

        if let Some(run) = self.runs.get_mut(&run_id) {
            push_step_record(run, label.to_string(), format!("error: {full_err}"));
        }
        self.finish_run(run_id, format!("error: {full_err}"), false);
    }
}
