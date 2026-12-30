// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Actions that run on a thread of their own.

use super::*;

pub(super) struct ActionJob {
    pub(super) run_id: u64,
    pub(super) token: u64,
    pub(super) rule_name: String,
    pub(super) while_locked: Option<bool>,
    pub(super) own_lock: Option<Instant>,
    pub(super) cfg: GateConfig,
    pub(super) timeout: Duration,
    pub(super) action_cancel: Arc<AtomicBool>,
    pub(super) action_done: Arc<AtomicBool>,
    pub(super) run_cancel: Arc<AtomicBool>,
    pub(super) kind: ActionJobKind,
}

pub(super) enum ActionJobKind {
    Ipc {
        line: String,
        relock_ok: bool,
        outside: bool,
        started_by: Option<(String, i64)>,
    },
    Notify {
        title: String,
        text: String,
    },
    PowerShell {
        file: Option<String>,
        command: Option<String>,
        args: Vec<String>,
        own_args: Vec<String>,
        timeout_ms: Option<u64>,
    },
    Program {
        path: String,
        args: Vec<String>,
        timeout_ms: Option<u64>,
        io: ProgramIo,
    },
    WriteFile {
        path: String,
        text: String,
        append: bool,
    },
    Http {
        url: String,
        method: HttpMethod,
        body: Option<String>,
        headers: Vec<(String, String)>,
        timeout_ms: Option<u64>,
    },
    Screenshot {
        req: ShotRequest,
        slots: Arc<Mutex<HashMap<u64, Arc<ShotImage>>>>,
    },
    ShotOut {
        image: Arc<ShotImage>,
        to: ShotOut,
    },
    Webhook {
        url: String,
        secret: Option<String>,
        event: String,
        data: String,
        timeout_ms: Option<u64>,
    },
    HomeAssistant {
        service: String,
        data: Value,
        timeout_ms: Option<u64>,
    },
    Pipe {
        name: String,
        send: String,
        read: bool,
        server: Option<super::super::pipe_action::PipePin>,
        timeout_ms: Option<u64>,
    },
}

impl ActionJobKind {
    pub(super) fn is_quick(&self) -> bool {
        match self {
            ActionJobKind::Ipc { .. } | ActionJobKind::Notify { .. } => true,
            ActionJobKind::WriteFile { path, .. } => !on_network_drive(path),
            _ => false,
        }
    }
}

pub(crate) fn on_network_drive(path: &str) -> bool {
    let p = path.replace('/', "\\");
    let p = match p.strip_prefix(r"\\?\").or_else(|| p.strip_prefix(r"\\.\")) {
        Some(rest) if rest.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\")) => return true,
        Some(rest) => rest,
        None if p.starts_with(r"\\") => return true,
        None => &p,
    };
    let Some(drive) = p.get(..2).filter(|d| d.ends_with(':')) else {
        return false;
    };
    let root = to_wide_z(&format!("{drive}\\"));
    // SAFETY: root is NUL-terminated UTF-16 alive for the call.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

pub(super) enum ShotOut {
    Http {
        url: String,
        method: HttpMethod,
        headers: Vec<(String, String)>,
        multipart: Option<String>,
        timeout_ms: Option<u64>,
    },
    File {
        path: String,
    },
    Pipe {
        name: String,
        read: bool,
        server: Option<super::super::pipe_action::PipePin>,
        timeout_ms: Option<u64>,
    },
    Reply {
        run_id: u64,
        caller: String,
        replies: Arc<ReplyBox>,
    },
}

impl ShotOut {
    fn dest(&self) -> ShotDest {
        match self {
            ShotOut::Http { url, .. } => ShotDest::Http { host: extract_http_host(url).unwrap_or_default() },
            ShotOut::File { path } => ShotDest::File { path: path.clone() },
            ShotOut::Pipe { name, .. } => ShotDest::Pipe { name: name.clone() },
            ShotOut::Reply { caller, .. } => ShotDest::Caller { display: caller.clone() },
        }
    }
}

pub(super) fn http_shot_allowed(url: &str, cfg: &GateConfig) -> Result<(), String> {
    let Some(host) = extract_http_host(url) else {
        return Err("invalid http url".to_string());
    };
    let host_ok = is_local_host(&host)
        || cfg
            .allow_hosts
            .iter()
            .any(|h| h.trim().eq_ignore_ascii_case(&host));
    if !host_ok {
        return Err("host not allowed".to_string());
    }
    if !is_local_host(&host) && !cfg.http_out {
        return Err(super::super::integrations::HTTP_OFF.to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn deliver_shot(
    host: &dyn GateHost,
    rule: &str,
    image: &Arc<ShotImage>,
    to: ShotOut,
    cfg: &GateConfig,
    switches: &IntegrationSwitches,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, String> {
    use super::super::shots::{ERR_SHOT_CANCELLED, ERR_SHOT_RATE, ERR_SHOTS_OFF, still_valid};
    let dest = to.dest();
    let n = image.bytes.len();
    let what = if image.shipped { "changelog picture" } else { "screenshot" };
    let note = |outcome: &str| {
        if !image.shipped {
            host.shot_audit(rule, &dest, n, outcome);
        }
        host.log(GateLogLevel::Info, &format!("gate {what} {}: {outcome}, {n} bytes", dest.kind()));
    };
    let refuse = |outcome: &str, err: &str| -> Result<Value, String> {
        note(outcome);
        Err(err.to_string())
    };
    // PRIVACY: a screenshot leaves only when screenshots out is on, the store is unlocked and the image predates no lock, panic or purge. The changelog picture ships with the app and shows nothing of the user.
    if !cfg.screenshots_out && !image.shipped {
        return refuse("refused, screenshots out off", ERR_SHOTS_OFF);
    }
    if !still_valid(image) || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return refuse("cancelled", ERR_SHOT_CANCELLED);
    }
    let mut live_cfg = cfg.clone();
    switches.apply(&mut live_cfg);
    if let ShotOut::Http { url, .. } = &to
        && let Err(e) = http_shot_allowed(url, &live_cfg)
    {
        return refuse("refused, http not allowed", &e);
    }
    if !br_core::ipc::image_budget::ImageBudget::try_take(n) {
        return refuse("refused, image rate limit", ERR_SHOT_RATE);
    }
    let confirmed = if image.shipped {
        false
    } else {
        match host.confirm_shot(rule, &dest, image, cancel) {
            Ok(c) => c,
            Err(e) => return refuse("blocked", &e),
        }
    };
    if !still_valid(image) || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return refuse("cancelled after confirm", ERR_SHOT_CANCELLED);
    }
    // PRIVACY: re-check current integration switches and allowHosts right after confirmation before sending.
    switches.apply(&mut live_cfg);
    let asked = if confirmed { "confirmed" } else { "not asked" };
    let res = match to {
        ShotOut::Http { url, method, mut headers, multipart, timeout_ms } => {
            let (ctype, mut body) = match &multipart {
                Some(field) => super::super::shots::multipart_body(field, image),
                None => (image.mime.to_string(), image.bytes.clone()),
            };
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                headers.push(("Content-Type".to_string(), ctype));
            }
            let r = super::super::actions::run_http_bytes(
                &url, method, Some(&body), &headers, timeout_ms, &live_cfg, deadline, cancel, shutdown,
            );
            zeroize::Zeroize::zeroize(&mut body);
            r
        }
        ShotOut::File { path } => match live_cfg
            .protect_system
            .then(|| ProtectScan::write_path(Path::new(&path), &live_cfg.data_home))
            .flatten()
        {
            Some(reason) => Err(format!("blocked by Recall Gate protection: it {reason}")),
            None => super::super::actions::run_write_bytes(&path, &image.bytes, false, &live_cfg, super::super::shots::MAX_SHOT_BYTES),
        },
        ShotOut::Pipe { name, read, server, timeout_ms } => {
            host.program_starts();
            super::super::pipe_action::run_pipe_bytes(
                &name,
                &image.bytes,
                super::super::shots::MAX_SHOT_BYTES,
                read,
                server.as_ref(),
                timeout_ms,
                (!image.shipped).then_some(image.epoch),
                cancel,
                shutdown,
            )
        }
        ShotOut::Reply { run_id, replies, .. } => {
            if n > super::super::shots::MAX_REPLY_BYTES {
                Err("reply image is larger than 8 MB; set a smaller max_px or use jpg".to_string())
            } else {
                replies.put(run_id, image.clone()).map(|_| json!({ "bytes": n }))
            }
        }
    };
    let outcome = if res.is_ok() { format!("sent, {asked}") } else { format!("failed, {asked}") };
    note(&outcome);
    res
}

pub(super) fn action_worker(
    rx: Arc<Mutex<mpsc::Receiver<ActionJob>>>,
    tx_back: mpsc::Sender<SchedMsg>,
    host: Arc<dyn GateHost>,
    shutdown: Arc<AtomicBool>,
    switches: Arc<IntegrationSwitches>,
    hold: Arc<HoldFlags>,
) {
    Governance::apply_eco_qos_to_current_thread();
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
            guard.recv()
        };
        let Ok(job) = job else {
            break;
        };
        if shutdown.load(Ordering::Acquire)
            || job.action_cancel.load(Ordering::Acquire)
            || job.run_cancel.load(Ordering::Acquire)
        {
            let _ = tx_back.send(SchedMsg::ActionDone {
                run_id: job.run_id,
                token: job.token,
                res: Err("cancelled".to_string()),
            });
            continue;
        }
        if hold.held(job.while_locked) && !in_grace(job.own_lock) {
            let _ = tx_back.send(SchedMsg::ActionHeld { run_id: job.run_id, token: job.token });
            continue;
        }
        let deadline = Instant::now() + job.timeout;
        let _ = tx_back.send(SchedMsg::ActionStarted {
            run_id: job.run_id,
            token: job.token,
            timeout: job.timeout,
        });
        let combined_cancel = if job.run_cancel.load(Ordering::Acquire) {
            job.run_cancel.clone()
        } else {
            job.action_cancel.clone()
        };
        let mut live_cfg = job.cfg.clone();
        switches.apply(&mut live_cfg);
        let integration: Option<(&'static str, Option<&'static str>, String)> = match &job.kind {
            ActionJobKind::Webhook { url, .. } => Some((
                "webhook",
                Some(super::super::integrations::WEBHOOK_FALLBACK_ID),
                extract_http_host(url).unwrap_or_default(),
            )),
            ActionJobKind::HomeAssistant { .. } => Some((
                "home_assistant",
                Some(super::super::integrations::HOME_ASSISTANT_FALLBACK_ID),
                extract_http_host(&live_cfg.home_assistant_url).unwrap_or_default(),
            )),
            ActionJobKind::Http { url, .. } => extract_http_host(url)
                .filter(|h| !is_local_host(h))
                .map(|h| ("http", None, h)),
            _ => None,
        };
        let res = catch_unwind(AssertUnwindSafe(|| match job.kind {
            ActionJobKind::Ipc { line, relock_ok, outside, started_by } => match host.ipc(&job.rule_name, &line, relock_ok, outside, started_by) {
                Ok(reply) => {
                    if reply.len() > GateLimits::MAX_PAYLOAD_BYTES {
                        Err("reply too large".to_string())
                    } else {
                        Ok(serde_json::from_str::<Value>(&reply).unwrap_or(Value::String(reply)))
                    }
                }
                Err(e) => Err(format!("ipc: {e}")),
            },
            ActionJobKind::Notify { title, text } => {
                host.notify(&title, &text);
                Ok(Value::Null)
            }
            ActionJobKind::PowerShell {
                file,
                command,
                args,
                own_args,
                timeout_ms,
            } => {
                let hit = if job.cfg.protect_system {
                    ProtectScan::powershell_step(
                        file.as_deref(),
                        command.as_deref(),
                        &args,
                        &own_args,
                        &job.cfg.data_home,
                    )
                } else {
                    None
                };
                match hit {
                    Some(reason) => protect_blocked(&*host, &job.rule_name, reason),
                    None => {
                        host.program_starts();
                        run_powershell(
                            file.as_deref(),
                            command.as_deref(),
                            &args,
                            timeout_ms,
                            &job.cfg,
                            &combined_cancel,
                            &shutdown,
                        )
                    }
                }
            }
            ActionJobKind::Program {
                path,
                args,
                timeout_ms,
                io,
            } => match job
                .cfg
                .protect_system
                .then(|| ProtectScan::program(&path, &args))
                .flatten()
            {
                Some(reason) => protect_blocked(&*host, &job.rule_name, reason),
                None => {
                    host.program_starts();
                    run_program_outbound(
                        &path,
                        &args,
                        &io,
                        timeout_ms,
                        job.cfg.protect_system,
                        &combined_cancel,
                        &shutdown,
                    )
                }
            },
            ActionJobKind::WriteFile { path, text, append } => match job
                .cfg
                .protect_system
                .then(|| ProtectScan::write_path(Path::new(&path), &job.cfg.data_home))
                .flatten()
            {
                Some(reason) => protect_blocked(&*host, &job.rule_name, reason),
                None => run_write_file(&path, &text, append, &job.cfg),
            },
            ActionJobKind::Http {
                url,
                method,
                body,
                headers,
                timeout_ms,
            } => run_http(
                &url,
                method,
                body.as_deref(),
                &headers,
                timeout_ms,
                &live_cfg,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::Webhook {
                url,
                secret,
                event,
                data,
                timeout_ms,
            } => super::super::integrations::run_webhook(
                &url,
                secret.as_deref(),
                &event,
                &data,
                timeout_ms,
                &live_cfg,
                &switches,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::HomeAssistant { service, data, timeout_ms } => super::super::integrations::run_home_assistant(
                &service,
                &data,
                timeout_ms,
                &live_cfg,
                &switches,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::Screenshot { req, slots } => {
                let cancel = combined_cancel.clone();
                match host.screenshot(&job.rule_name, &req, &cancel) {
                    Ok(img) if img.bytes.len() > super::super::shots::MAX_SHOT_BYTES => {
                        drop(img);
                        Err(super::super::shots::ERR_SHOT_TOO_BIG.to_string())
                    }
                    Ok(img) => {
                        let meta = img.meta_json();
                        slots
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(job.token, Arc::new(img));
                        Ok(meta)
                    }
                    Err(e) => Err(e),
                }
            }
            ActionJobKind::ShotOut { image, to } => deliver_shot(
                &*host,
                &job.rule_name,
                &image,
                to,
                &live_cfg,
                &switches,
                deadline,
                &combined_cancel,
                &shutdown,
            ),
            ActionJobKind::Pipe {
                name,
                send,
                read,
                server,
                timeout_ms,
            } => {
                host.program_starts();
                super::super::pipe_action::run_pipe(
                    &name,
                    &send,
                    read,
                    server.as_ref(),
                    timeout_ms,
                    &combined_cancel,
                    &shutdown,
                )
            }
        }))
        .unwrap_or_else(|_| Err("action panicked".to_string()));

        if let Some((kind, fallback_id, dest)) = integration {
            if let Some(id) = fallback_id {
                super::super::integrations::note_delivery(id, &res);
            }
            let outcome = super::super::integrations::result_summary(&res, classify_error);
            let dest = if dest.is_empty() { "-".to_string() } else { dest };
            let line = format!("integration {kind} -> {dest}: {outcome}");
            host.log(GateLogLevel::Info, &line);
            host.audit(&line, res.is_ok());
        }

        job.action_done.store(true, Ordering::Release);
        let _ = tx_back.send(SchedMsg::ActionDone {
            run_id: job.run_id,
            token: job.token,
            res,
        });
    }
}
