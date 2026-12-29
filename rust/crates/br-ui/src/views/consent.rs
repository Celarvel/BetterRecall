// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `ConsentPage.xaml(.cs)` port (`--page consent` and `--mock-firstrun`):
//! First-run consent explanation ("Before BetterRecall starts"), 3 info cards, "The limit"
//! Warning InfoBar, "I agree, start capturing" / "Not now", and post-consent Benchmark offer.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use br_contracts::edition::Feature;

use crate::fluent::scroll_line::ScrollLines as _;
use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card, render_content_dialog_async,
    render_fluent_text_box,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, title};
use crate::i18n::tr;
use crate::mock::{
    AgentApi, AgentError, EffectiveUnlockMode, effective_unlock_mode, friendly_error_text,
};
use crate::views::presence::{DialogEpoch, DialogTicket, HelloPresenceOutcome, classify_hello_presence};
use crate::views::settings::SettingsNavigateCb;

pub type ConsentHideCb = Rc<dyn Fn(&mut Window, &mut App)>;

pub enum ConsentEvent {
    Agreed,
}

impl gpui::EventEmitter<ConsentEvent> for ConsentView {}

pub struct ConsentView {
    agent: Arc<dyn AgentApi>,
    on_navigate: SettingsNavigateCb,
    on_not_now: ConsentHideCb,
    consented_here: bool,
    agree_busy: bool,
    error: Option<String>,
    pw_dialog: Option<Option<String>>,
    epoch: DialogEpoch,
    pw_input: Option<Entity<InputState>>,
    _pw_enter: Option<Subscription>,
    focus_handle: FocusHandle,
    agree_focus_handle: FocusHandle,
}

impl ConsentView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_navigate: SettingsNavigateCb,
        on_not_now: ConsentHideCb,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let agree_focus_handle = cx.focus_handle().tab_stop(true);
        Self {
            agent,
            on_navigate,
            on_not_now,
            consented_here: false,
            agree_busy: false,
            error: None,
            pw_dialog: None,
            epoch: DialogEpoch::default(),
            pw_input: None,
            _pw_enter: None,
            focus_handle,
            agree_focus_handle,
        }
    }

    pub fn agree_focus_handle(&self) -> FocusHandle {
        self.agree_focus_handle.clone()
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.consented_here = false;
        self.error = None;
        self.pw_dialog = None;
        self.epoch.close();
        cx.notify();
    }

    pub fn on_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pw_dialog.is_some() {
            self.cancel_password(window, cx);
        }
    }

    fn cancel_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.epoch.close();
        if let Some(ref inp) = self.pw_input {
            inp.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        self.pw_dialog = None;
        cx.notify();
    }

    fn ensure_pw_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(ref inp) = self.pw_input {
            return inp.clone();
        }
        let inp = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr("Unlock password"))
        });
        self._pw_enter = Some(cx.subscribe_in(&inp, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) && this.pw_dialog.is_some() {
                this.submit_password(window, cx);
            }
        }));
        self.pw_input = Some(inp.clone());
        inp
    }

    fn open_pw_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inp = self.ensure_pw_input(window, cx);
        inp.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.focus(window, cx);
        });
        self.pw_dialog = Some(None);
        cx.notify();
    }

    fn submit_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inp) = self.pw_input.clone() else {
            return;
        };
        let pass = inp.read(cx).value().to_string();
        if pass.is_empty() || self.agree_busy {
            return;
        }
        // PRIVACY: Wipe the password field before spawning presence confirmation so the secret is not left in UI state.
        inp.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.run_consent_call(Some(pass), true, window, cx);
    }

    fn run_consent_call(
        &mut self,
        secret: Option<String>,
        confirm_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agree_busy {
            return;
        }
        self.agree_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        let hello_confirm = confirm_first && secret.is_none();
        let ticket = self.epoch.ticket();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let ticket = ticket.clone();
                    let agent = agent.clone();
                    async move { give_consent(agent.as_ref(), secret.as_deref(), confirm_first, &ticket) }
                })
                .await;
            // PRIVACY: Cancel can land while the agent records consent; it is withdrawn again.
            let res = if matches!(res, Ok(true)) && !ticket.is_open() {
                cx.background_spawn(async move { Ok(!withdraw_consent(agent.as_ref())) }).await
            } else {
                res
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                this.agree_busy = false;
                match res {
                    Ok(false) => {}
                    Err(_) if !ticket.is_open() => {}
                    Err(e)
                        if hello_confirm
                            && this.pw_dialog.is_none()
                            && matches!(
                                classify_hello_presence(Err(e.clone()), this.agent.password_status().set),
                                HelloPresenceOutcome::FallbackToPassword
                            ) =>
                    {
                        this.open_pw_dialog(window, cx);
                    }
                    Ok(true) => {
                        this.error = None;
                        this.pw_dialog = None;
                        this.consented_here = true;
                        cx.emit(ConsentEvent::Agreed);
                    }
                    Err(e) => {
                        if this.pw_dialog.is_some() {
                            this.pw_dialog = Some(Some(friendly_error_text(
                                e.kind,
                                Some(&e.message),
                            )));
                        } else {
                            this.error = Some(e.message);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

// PRIVACY: Confirm user presence before recording consent, and record nothing once the user cancelled, so capture cannot start unattended.
fn give_consent(
    agent: &dyn AgentApi,
    secret: Option<&str>,
    confirm_first: bool,
    ticket: &DialogTicket,
) -> Result<bool, AgentError> {
    if confirm_first {
        agent.confirm_presence_until(secret, ticket.cancel_token())?;
    }
    if !ticket.is_open() {
        return Ok(false);
    }
    agent.consent().map(|()| true)
}

fn withdraw_consent(agent: &dyn AgentApi) -> bool {
    agent.set_bool_setting("capture.consented", false).is_ok_and(|s| !s.capture.consented)
}

// PRIVACY: consent names everything the installed edition keeps, and nothing it does not do.
fn captured_lines(s: &crate::mock::Settings) -> (&'static str, Vec<&'static str>) {
    let on = |f: Feature| crate::views::edition::is_on(f, s);
    let sound = on(Feature::InstantReplay) || on(Feature::Audio);
    let intro = if sound {
        "BetterRecall keeps a searchable history of what you see and hear on this PC. Nothing is captured until you agree."
    } else {
        "BetterRecall keeps a searchable history of what you see on this PC. Nothing is captured until you agree."
    };
    let mut lines = vec!["• A screen image (keyframe) about every 2 seconds while the screen changes, with the window title, app name and, in browsers, the website."];
    if on(Feature::InstantReplay) {
        lines.push("• The last 2 minutes of screen video and desktop audio, in memory only. It reaches disk only when you save a replay.");
    }
    if on(Feature::Audio) {
        lines.push("• Audio transcripts, only if you turn on system audio or the microphone in Settings.");
    }
    lines.push(if on(Feature::ImageSearch) {
        "• The text on each kept screen image, read on this PC (OCR) and stored encrypted for search. Screen images are also searched by an AI model that runs on this PC."
    } else {
        "• The text on each kept screen image, read on this PC (OCR) and stored encrypted for search. An AI model on this PC also indexes this text, so you can search by meaning."
    });
    lines.push("• What you search for in BetterRecall, stored encrypted and shown as recent searches. You can turn this off in Settings.");
    lines.push("• An audit log of requests to BetterRecall: when, which program and what kind, such as a search. It does not contain the search text.");
    if !sound {
        lines.push("• BetterRecall Lite records no video and no sound.");
    }
    (intro, lines)
}

fn limit_text(hello_available: bool, unlock_method: &str) -> &'static str {
    if hello_available && unlock_method != "password" {
        "Windows Hello unlock protects your history from disk theft and from other accounts. It cannot protect it from malware running as you while you are signed in."
    } else {
        "The unlock password protects your history from disk theft and from other accounts. It cannot protect it from malware running as you while you are signed in."
    }
}

impl Render for ConsentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let on_not_now = self.on_not_now.clone();
        let epoch = self.epoch.clone();
        let on_nav_bench = self.on_navigate.clone();
        let on_nav_skip = self.on_navigate.clone();
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let col_w = viewport_w;
        let inner_card_w = (col_w - 48.0).max(240.0);
        let bullet_w = (inner_card_w - 34.0).max(200.0);

        let wrap_body = |text: &'static str| {
            body(tr(text))
                .w(px(bullet_w))
                .min_w_0()
                .text_color(t.text_primary)
        };

        let (intro, captured) = captured_lines(&self.agent.settings());

        v_flex()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && this.pw_dialog.is_some() {
                    this.cancel_password(window, cx);
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                v_flex()
                    .id("consent-scroll")
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .scroll_y().page_line()
                    .overflow_x_hidden()
                    .child(
                v_flex()
                    .w(px(col_w))
                    .min_w_0()
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(14.0))
                    .child(
                        title(tr("Before BetterRecall starts"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(12.0)),
                    )
                    .child(
                        body(tr(intro))
                            .w(px(inner_card_w))
                            .min_w_0()
                            .text_color(t.text_primary),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("What is captured")).text_color(t.text_primary))
                                .children(captured.into_iter().map(&wrap_body)),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("Where it is stored")).text_color(t.text_primary))
                                .child(wrap_body("• Only on this PC, in your user profile (%LOCALAPPDATA%\\BetterRecall), encrypted with a key protected by the TPM, a passphrase or Windows. Data protected by the TPM or Windows cannot be opened on another PC, after a TPM clear or a Windows reinstall; a passphrase or a recovery code can."))
                                .child(wrap_body("• On a PC without a TPM, BetterRecall still runs but makes no security guarantee: Windows protects the key, so anyone signed in to your Windows account could open the history. A passphrase closes that gap."))
                                .child(wrap_body(if crate::views::edition::is_on(Feature::InstantReplay, &self.agent.settings()) {
                                    "• Kept for 30 days by default. Saved replays stay until you delete them. You can delete a time range, an app, or everything at any time."
                                } else {
                                    "• Kept for 30 days by default. You can delete a time range, an app, or everything at any time."
                                }))
                                .child(wrap_body("• Your captures never leave this PC unless you turn on a feature that sends them, such as cloud AI, the MCP server or web requests in Recall Gate. All of these are off by default."))
                                .child(wrap_body("• BetterRecall goes online to check for updates and to download the models you choose. You can turn off automatic update checks in Settings.")),
                        ),
                    )
                    .child(
                        fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("What is never captured")).text_color(t.text_primary))
                                .child(wrap_body("• Password managers, remote desktop, sign-in and UAC screens, and private windows of the browsers BetterRecall knows, such as Chrome, Edge, Brave and Firefox. Add any other browser to the excluded apps."))
                                .child(wrap_body("• Explicit images are filtered out before indexing. BetterRecall's own windows are hidden from capture.")),
                        ),
                    )
                    .child(
                        FluentInfoBar::new(
                            "consent-limit-bar",
                            InfoBarSeverity::Warning,
                            tr("The limit"),
                            tr(limit_text(
                                self.agent.password_status().hello_available,
                                &self.agent.settings().security.unlock_method,
                            )),
                        )
                        .closable(false)
                        .available_width(inner_card_w),
                    )
                    .when_some(self.error.clone(), |col, err| {
                        col.child(
                            FluentInfoBar::new("consent-err-bar", InfoBarSeverity::Error, "", err)
                                .closable(false),
                        )
                    })
                    .when(self.consented_here && crate::views::bench::BENCH_OFFERED, |col| {
                        col.child(
                            fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                                v_flex()
                                    .w_full()
                                    .gap(px(8.0))
                                    .child(
                                        body_strong(tr("Tune BetterRecall for this PC?"))
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        body(tr("A benchmark measures your graphics adapters and AI devices and proposes settings. It takes 5 to 30 minutes, depending on the PC, and changes nothing until you apply."))
                                            .text_color(t.text_primary),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap(px(8.0))
                                            .child(
                                                FluentButton::new("consent-bench-run")
                                                    .accent()
                                                    .label(tr("Run benchmark now"))
                                                    .on_click(move |_, window, cx| {
                                                        on_nav_bench(
                                                            Page::Bench,
                                                            Some("run".to_string()),
                                                            window,
                                                            cx,
                                                        );
                                                    }),
                                            )
                                            .child(
                                                FluentButton::new("consent-bench-skip")
                                                    .label(tr("Skip"))
                                                    .on_click(move |_, window, cx| {
                                                        on_nav_skip(Page::Home, None, window, cx);
                                                    }),
                                            ),
                                    ),
                            ),
                        )
                    }),
                    ),
            )
            .when(!self.consented_here, |root| {
                root.child(
                            h_flex()
                                .w_full()
                                .flex_none()
                                .px(px(24.0))
                                .py(px(16.0))
                                .gap(px(8.0))
                                .items_center()
                                .justify_between()
                                .child(
                                    FluentButton::new("consent-not-now-btn")
                                        .label(tr("Not now"))
                                        .on_click(move |_, window, cx| {
                                            epoch.close();
                                            on_not_now(window, cx);
                                        }),
                                )
                                .child(
                                    FluentButton::new("consent-agree-btn")
                                        .accent()
                                        .focus_handle(self.agree_focus_handle.clone())
                                        .label(tr("I agree, start capturing"))
                                        .disabled(self.agree_busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if this.agree_busy {
                                                return;
                                            }
                                            // PRIVACY: Require presence confirmation before enabling capture whenever Hello or a password is set.
                                            let pw = this.agent.password_status();
                                            if !pw.hello_available && !pw.set {
                                                this.run_consent_call(None, false, window, cx);
                                            } else if effective_unlock_mode(this.agent.as_ref())
                                                == EffectiveUnlockMode::Password
                                            {
                                                this.open_pw_dialog(window, cx);
                                            } else {
                                                this.run_consent_call(None, true, window, cx);
                                            }
                                        })),
                                ),
                )
            })
            .when_some(self.pw_dialog.clone(), |root, dlg_err| {
                if let Some(ref inp) = self.pw_input {
                    let body_el = v_flex()
                        .gap(px(8.0))
                        .min_w(px(320.0))
                        .child(
                            body(tr("Enter your unlock password to start capturing."))
                                .text_color(t.text_primary),
                        )
                        .child(render_fluent_text_box(
                            "consent-presence-box",
                            inp,
                            false,
                            true,
                            None,
                            window,
                            cx,
                        ))
                        .when_some(dlg_err, |col, e| {
                            col.child(crate::fluent::controls::dialog_error(e, &t))
                        })
                        .into_any_element();
                    root.child(render_content_dialog_async(
                        "consent-presence-dlg",
                        tr("Confirm it is you"),
                        body_el,
                        tr("Continue"),
                        tr("Cancel"),
                        true,
                        false,
                        &t,
                        cx.listener(|this, _, window, cx| this.submit_password(window, cx)),
                        cx.listener(|this, _, window, cx| this.cancel_password(window, cx)),
                    ))
                } else {
                    root
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{captured_lines, give_consent, limit_text, withdraw_consent};
    use crate::mock::{AgentApi as _, MockAgent, MockOptions};
    use crate::views::presence::DialogEpoch;

    #[test]
    fn a_cancelled_password_check_gives_no_consent_s20_h7() {
        let _why = br_testwhy::why!("s20 H7: Cancel while the password was checked closed the consent dialog but consent was still recorded and capture started; a closed ticket stops it");
        let agent = MockAgent::new(MockOptions { first_run: true, ..Default::default() });
        let epoch = DialogEpoch::default();
        let ticket = epoch.ticket();
        epoch.close();
        assert!(!give_consent(&agent, Some("secret1"), true, &ticket).unwrap());
        assert!(!agent.settings().capture.consented);
        assert!(give_consent(&agent, Some("secret1"), true, &epoch.ticket()).unwrap());
        assert!(agent.settings().capture.consented);
    }

    #[test]
    fn recorded_consent_can_be_withdrawn_r9() {
        let _why = br_testwhy::why!("R9: Cancel while the agent recorded consent came too late and capture ran; the page takes the consent back");
        let agent = MockAgent::new(MockOptions { first_run: true, ..Default::default() });
        assert!(give_consent(&agent, Some("secret1"), true, &DialogEpoch::default().ticket()).unwrap());
        assert!(withdraw_consent(&agent));
        assert!(!agent.settings().capture.consented);
    }

    #[test]
    fn consent_names_what_each_edition_keeps_f4() {
        let _why = br_testwhy::why!("0.7.0 sandbox F4: the consent page in Lite claimed video and sound in memory, audio transcripts and image search, which Lite does not have; the lines follow the edition");
        let mut s = crate::mock::Settings::default();
        s.inference.edition = "lite".to_string();
        let (intro, lines) = captured_lines(&s);
        let lite = lines.join("\n");
        assert!(!intro.contains("hear"), "{intro}");
        for claim in ["2 minutes", "transcripts", "Screen images are also searched"] {
            assert!(!lite.contains(claim), "{claim}: {lite}");
        }
        for kept in ["screen image", "window title", "OCR", "AI model on this PC", "search for", "no video and no sound"] {
            assert!(lite.contains(kept), "{kept}: {lite}");
        }
        s.inference.edition = "full".to_string();
        let (intro, lines) = captured_lines(&s);
        let full = lines.join("\n");
        assert!(intro.contains("see and hear"), "{intro}");
        for kept in ["2 minutes", "transcripts", "Screen images are also searched", "OCR", "search for"] {
            assert!(full.contains(kept), "{kept}: {full}");
        }
        assert!(!full.contains("Lite"), "{full}");
    }

    #[test]
    fn consent_names_website_and_audit_log_l3() {
        let _why = br_testwhy::why!("0.7.0 Lite review L3: the website of browser captures and the audit log are kept by default, but the consent page named neither");
        let mut s = crate::mock::Settings::default();
        for edition in ["lite", "full"] {
            s.inference.edition = edition.to_string();
            let text = captured_lines(&s).1.join("\n");
            assert!(text.contains("the website") && text.contains("audit log"), "{edition}: {text}");
        }
    }

    #[test]
    fn limit_names_the_real_unlock_method() {
        let _why = br_testwhy::why!("V24 (9b2dcaa): Consent page mentioned Windows Hello even on PCs without Hello or using password; limit_text must name the real unlock method (agents.md 3.12, 5)");
        assert!(limit_text(true, "hello").contains("Windows Hello"));
        assert!(!limit_text(false, "hello").contains("Hello"));
        assert!(!limit_text(true, "password").contains("Hello"));
        assert!(limit_text(false, "hello").contains("password"));
    }
}
