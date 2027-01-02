// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Bypass permissions (0.8.0): the section in Settings > Security, the dialog that turns it on, and the texts of the red banner.

use std::sync::Arc;

use br_contracts::bypass::{BYPASS_FOREVER, BYPASS_MINUTES, BypassActive, BypassFeature, ProgramBypass, bypass_is_long};
use chrono::{DateTime, Local, Utc};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _,
    AnyElement, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentToggleSwitch, dialog_error, fluent_card, keyboard_target, keyed_focus_handle,
    render_content_dialog,
};
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, AgentErrorKind, AgentErrors, AgentStatus, Settings, friendly_error_text};
use crate::prompt_guard::{ALLOW_DELAY, AllowDelay};
use crate::views::detail_pane::breakable;
use crate::views::presence::{PresenceCall, PresencePrompt};

pub const NO_METHOD_TEXT: &str =
    "This needs Windows Hello or an unlock password. Set a password in Settings > Privacy & Security > Security, then try again.";

pub fn page_frame(t: &FluentTheme, on: bool, child: impl IntoElement) -> Div {
    let d = div().size_full().rounded(px(8.0)).border_2();
    let d = if on {
        d.border_color(t.system_critical)
    } else {
        d.border_color(gpui::transparent_black())
    };
    d.child(child)
}

pub(crate) fn error_is_one_of(message: &str, raw: &[&str]) -> bool {
    raw.iter().any(|r| {
        message.contains(r) || message == crate::mock::friendly_server_error(Some(r))
    })
}

pub type Shown = Option<(Vec<BypassActive>, Vec<ProgramBypass>, bool, AgentErrorKind)>;

pub fn shown(agent: &dyn AgentApi) -> Shown {
    let st = agent.status();
    Some((st.bypass, st.bypass_programs, st.locked, agent.connection_state()))
}

pub fn feature_on(st: &AgentStatus, features: &[BypassFeature]) -> bool {
    features.iter().any(|f| st.bypass.iter().any(|a| a.feature == f.id()))
}

pub fn feature_label(f: BypassFeature) -> &'static str {
    match f {
        BypassFeature::Programs => tr("Other programs"),
        BypassFeature::Mcp => tr("AI clients (MCP)"),
        BypassFeature::McpImages => tr("AI clients (MCP): screenshots"),
        BypassFeature::Gate => tr("Recall Gate screenshots"),
        BypassFeature::Ai => tr("AI Ask: text"),
        BypassFeature::AiImages => tr("AI Ask: images"),
    }
}

fn feature_text(f: BypassFeature) -> &'static str {
    match f {
        BypassFeature::Programs => tr("Programs on this PC read your history and use Recall Gate."),
        BypassFeature::Mcp => tr("AI clients search and read your history and use the tools that are on."),
        BypassFeature::McpImages => tr("AI clients get screenshots."),
        BypassFeature::Gate => tr("Recall Gate rules send screenshots."),
        BypassFeature::Ai => tr("AI Ask sends text from your captures."),
        BypassFeature::AiImages => tr("AI Ask sends images."),
    }
}

pub fn minutes_label(minutes: i64) -> String {
    match minutes {
        5 => tr("5 minutes").to_string(),
        10 => tr("10 minutes").to_string(),
        30 => tr("30 minutes").to_string(),
        60 => tr("60 minutes").to_string(),
        300 => tr("5 hours").to_string(),
        720 => tr("12 hours").to_string(),
        1440 => tr("1 day").to_string(),
        BYPASS_FOREVER => tr("Until I turn it off").to_string(),
        m => trf("{0} minutes", &[&m]),
    }
}

fn clock(until: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if until.with_timezone(&Local).date_naive() == now.with_timezone(&Local).date_naive() {
        crate::i18n::local_short_time(until)
    } else {
        crate::i18n::local_short_date_time(until)
    }
}

fn on_text(until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    match until {
        Some(u) => trf("On until {0}", &[&clock(u, now)]),
        None => tr("On until you turn it off").to_string(),
    }
}

pub fn kind_text(kind: &str, what: &str) -> String {
    match kind {
        "read" | "mcpText" => tr("read your history").to_string(),
        "gate" => tr("use Recall Gate").to_string(),
        "mcpImages" => tr("get screenshots from your history").to_string(),
        "screenshots" => match what.strip_prefix("send screenshots to ") {
            Some(to) => trf("send screenshots to {0}", &[&to]),
            None => tr(what).to_string(),
        },
        _ => kind
            .strip_prefix("mcpTool:")
            .and_then(br_contracts::mcp_tools::mcp_tool)
            .map_or_else(|| what.to_string(), |d| tr(d.title).to_string()),
    }
}

pub fn kinds_text(kinds: &[String], what: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    for (k, w) in kinds.iter().zip(what) {
        let text = kind_text(k, w);
        if !out.contains(&text) {
            out.push(text);
        }
    }
    out.join(", ")
}

pub fn banner_message(active: &[BypassActive], programs: &[ProgramBypass], now: DateTime<Utc>) -> Option<String> {
    let mut groups: Vec<(Option<DateTime<Utc>>, Vec<&str>)> = Vec::new();
    for a in active {
        let name = match BypassFeature::parse(&a.feature) {
            Some(f) => feature_label(f),
            None => a.feature.as_str(),
        };
        match groups.iter_mut().find(|(until, _)| *until == a.until) {
            Some((_, names)) => names.push(name),
            None => groups.push((a.until, vec![name])),
        }
    }
    let line = |who: &str, until: Option<DateTime<Utc>>| match until {
        Some(u) => trf("{0}: until {1}.", &[&who, &clock(u, now)]),
        None => trf("{0}: until you turn it off.", &[&who]),
    };
    let lines: Vec<String> = groups
        .iter()
        .map(|(until, names)| line(&names.join(", "), *until))
        .chain(programs.iter().map(|p| {
            line(&format!("{} ({})", p.name, kinds_text(&p.kinds, &p.what)), Some(p.until))
        }))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

fn guarantee_note(s: &Settings) -> Option<&'static str> {
    use crate::views::notices::{DataExit, data_exits};
    let exits = data_exits(s, Default::default());
    let cloud = exits.iter().any(|e| matches!(e, DataExit::CloudAi | DataExit::LocalCloudModel));
    match (exits.contains(&DataExit::Mcp), cloud) {
        (true, true) => Some(tr("The no-network guarantee is already off, because MCP and cloud AI are on.")),
        (true, false) => Some(tr("The no-network guarantee is already off, because MCP is on.")),
        (false, true) => Some(tr("The no-network guarantee is already off, because cloud AI is on.")),
        (false, false) => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TurnOn {
    features: Vec<BypassFeature>,
    minutes: i64,
    confirm_long: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Nothing,
    AskAgain,
    Send { long_confirmed: bool },
}

impl TurnOn {
    fn new(features: Vec<BypassFeature>) -> Self {
        Self { features, minutes: BYPASS_MINUTES[0], confirm_long: false }
    }

    fn toggle(&mut self, f: BypassFeature, on: bool) {
        self.features = BypassFeature::ALL
            .into_iter()
            .filter(|x| if *x == f { on } else { self.features.contains(x) })
            .collect();
    }

    fn next(&self) -> Next {
        if self.features.is_empty() {
            Next::Nothing
        } else if bypass_is_long(self.minutes) && !self.confirm_long {
            Next::AskAgain
        } else {
            Next::Send { long_confirmed: self.confirm_long }
        }
    }
}

pub struct BypassView {
    agent: Arc<dyn AgentApi>,
    can_turn_on: bool,
    dialog: Option<TurnOn>,
    long_wait: AllowDelay,
    busy: bool,
    error: Option<String>,
    presence: PresencePrompt,
    _enter: Subscription,
}

impl BypassView {
    pub fn new(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let presence = PresencePrompt::new(window, cx);
        let enter = presence.subscribe_enter(|v: &mut Self| &mut v.presence, agent.clone(), Self::done, window, cx);
        Self { agent, can_turn_on: true, dialog: None, long_wait: AllowDelay::default(), busy: false, error: None, presence, _enter: enter }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.bypass_state() }).await;
            let _ = weak.update(cx, |this, cx| {
                if let Ok(state) = res {
                    this.can_turn_on = state.can_turn_on;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // PRIVACY: a dialog or a check that is still open when the page is left or BetterRecall locks turns nothing on.
    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.take().is_some() {
            cx.notify();
        }
        if self.presence.is_waiting() {
            PresencePrompt::cancel(|v: &mut Self| &mut v.presence, Self::done, window, cx, self);
        }
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    fn open(&mut self, features: Vec<BypassFeature>, cx: &mut Context<Self>) {
        self.error = None;
        self.dialog = Some(TurnOn::new(features));
        cx.notify();
    }

    fn done(&mut self, res: Result<(), String>, _window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = res.err().map(|e| {
            if e == AgentErrors::STORE_LOCKED {
                friendly_error_text(AgentErrorKind::Locked, None)
            } else {
                e
            }
        });
        self.reload(cx);
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        // PRIVACY: a double click on "Continue" does not reach "Turn on" of the question that follows it.
        if dialog.confirm_long && !self.long_wait.over() {
            return;
        }
        let long_confirmed = match dialog.next() {
            Next::Nothing => return,
            Next::AskAgain => {
                dialog.confirm_long = true;
                self.long_wait = AllowDelay::started();
                cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(ALLOW_DELAY + std::time::Duration::from_millis(20)).await;
                    let _ = weak.update(cx, |_, cx| cx.notify());
                })
                .detach();
                cx.notify();
                return;
            }
            Next::Send { long_confirmed } => long_confirmed,
        };
        let TurnOn { features, minutes, .. } = dialog.clone();
        self.dialog = None;
        self.busy = true;
        let call: PresenceCall = Arc::new(move |agent| agent.bypass_on(&features, minutes, long_confirmed));
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            call,
            Self::done,
            window,
            cx,
        );
        cx.notify();
    }

    fn send(&mut self, call: impl FnOnce(&dyn AgentApi) -> Result<(), crate::mock::AgentError> + Send + 'static, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { call(agent.as_ref()) }).await;
            let _ = weak.update(cx, |this, cx| {
                this.error = res.err().map(|e| e.message);
                this.reload(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn turn_off(&mut self, features: Vec<BypassFeature>, cx: &mut Context<Self>) {
        self.send(move |agent| agent.bypass_off(&features), cx);
    }

    fn why_disabled(&self, st: &AgentStatus) -> Option<&'static str> {
        if self.agent.connection_state() != AgentErrorKind::None {
            Some(tr("BetterRecall is not running"))
        } else if st.locked {
            Some(tr("Unlock BetterRecall to turn this on."))
        } else if !self.can_turn_on {
            Some(tr(NO_METHOD_TEXT))
        } else {
            None
        }
    }

    fn feature_row(
        &self,
        f: BypassFeature,
        st: &AgentStatus,
        now: DateTime<Utc>,
        blocked: bool,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = st.bypass.iter().find(|a| a.feature == f.id());
        let checked = on.is_some();
        let weak = cx.entity().downgrade();
        let settings = self.agent.settings();
        let lasting = f == BypassFeature::Gate && settings.gate.screenshots_out && !settings.gate.screenshots_out_confirm;
        row(t)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(body(feature_label(f)).text_color(t.text_primary))
                    .child(caption(feature_text(f)).text_color(t.text_secondary))
                    .when(lasting, |d| {
                        d.child(
                            caption(tr("Never asked now: Ask before each screenshot is sent is off in Recall Gate settings."))
                                .text_color(t.system_critical),
                        )
                    })
                    .when_some(on, |d, a| {
                        d.child(caption(on_text(a.until, now)).text_color(t.system_critical))
                    }),
            )
            .child(
                div().flex_shrink_0().child(
                    FluentToggleSwitch::new(("bypass-feature", f as usize), checked)
                        .disabled(!checked && blocked)
                        .accessible_name(feature_label(f))
                        .on_off_content(tr("On"), tr("Off"))
                        .on_toggle(move |next, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                if next {
                                    this.open(vec![f], cx);
                                } else {
                                    this.turn_off(vec![f], cx);
                                }
                            });
                        }),
                ),
            )
            .into_any_element()
    }

    fn choose_dialog(&self, d: &TurnOn, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut features = v_flex().w_full().gap(px(2.0));
        for f in BypassFeature::ALL {
            let weak = cx.entity().downgrade();
            features = features.child(
                FluentCheckBox::new(("bypass-pick", f as usize), d.features.contains(&f))
                    .label(feature_label(f))
                    .on_toggle(move |on, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(d) = this.dialog.as_mut() {
                                d.toggle(f, on);
                            }
                            cx.notify();
                        });
                    }),
            );
        }
        let mut times = h_flex()
            .id("bypass-times")
            .role(gpui::Role::RadioGroup)
            .aria_label(tr("For how long"))
            .w_full()
            .flex_wrap()
            .gap(px(6.0));
        for (i, minutes) in BYPASS_MINUTES.into_iter().enumerate() {
            let picked = d.minutes == minutes;
            let label = minutes_label(minutes);
            let id: gpui::ElementId = ("bypass-time", i).into();
            let focus = keyed_focus_handle(window, cx, &id, "bypass-time-focus");
            let hover = t.fill(t.subtle_fill_secondary, t.text_primary);
            times = times.child(
                keyboard_target(div().id(id), &focus, gpui::Role::RadioButton, label.clone(), t)
                    .aria_toggled(if picked { gpui::Toggled::True } else { gpui::Toggled::False })
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .border_1()
                    .cursor_pointer()
                    .map(|b| {
                        if picked {
                            b.painted(t.fill(t.accent_fill_default, t.text_on_accent_primary)).border_color(t.accent_fill_default)
                        } else {
                            b.text_color(t.text_primary).border_color(t.control_stroke_default).hover(move |s| s.painted(hover))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog.as_mut() {
                            d.minutes = minutes;
                        }
                        cx.notify();
                    }))
                    .child(body(label)),
            );
        }
        let body_el = v_flex()
            .w_full()
            .max_w(px(480.0))
            .gap(px(10.0))
            .child(body(tr("BetterRecall does not ask before these can:")).text_color(t.text_primary))
            .child(features)
            .child(body_strong(tr("For how long")).text_color(t.text_primary))
            .child(times)
            .child(caption(tr(LOCK_TEXT)).text_color(t.text_secondary))
            .when_some(guarantee_note(&self.agent.settings()), |b, note| {
                b.child(caption(note).text_color(t.text_secondary))
            })
            .into_any_element();
        render_content_dialog(
            "bypass-choose",
            tr("Turn on Bypass permissions?"),
            body_el,
            if bypass_is_long(d.minutes) { tr("Continue") } else { tr("Turn on") },
            tr("Cancel"),
            true,
            d.features.is_empty(),
            t,
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx.listener(|this, _, _, cx| {
                this.dialog = None;
                cx.notify();
            }),
        )
    }

    fn long_dialog(&self, d: &TurnOn, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let names = d.features.iter().map(|f| feature_label(*f)).collect::<Vec<_>>().join(", ");
        let body_el = v_flex()
            .w_full()
            .max_w(px(480.0))
            .gap(px(10.0))
            .child(
                body(if d.minutes == BYPASS_FOREVER {
                    trf("BetterRecall does not ask again until you turn this off: {0}.", &[&names])
                } else {
                    trf("BetterRecall does not ask for {0}: {1}.", &[&minutes_label(d.minutes), &names])
                })
                .text_color(t.text_primary),
            )
            .child(
                body(tr("In that time, programs and AI clients can read or send what is on your screen, and you see no question. The audit log lists it afterwards."))
                    .text_color(t.text_primary),
            )
            .child(
                body(tr("It also goes on while this PC is locked, while BetterRecall has locked itself, and after a restart. When you lock BetterRecall yourself, programs cannot read until you unlock it, and then it goes on. The panic shortcut ends it."))
                    .text_color(t.text_primary),
            )
            .into_any_element();
        render_content_dialog(
            "bypass-long",
            tr("Stop the questions for this long?"),
            body_el,
            tr("Turn on"),
            tr("Cancel"),
            true,
            !self.long_wait.over(),
            t,
            cx.listener(|this, _, window, cx| this.submit(window, cx)),
            cx.listener(|this, _, _, cx| {
                this.dialog = None;
                cx.notify();
            }),
        )
    }

    pub fn render_dialogs(&self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(d) = self.dialog.as_ref() {
            return Some(if d.confirm_long {
                self.long_dialog(d, t, cx)
            } else {
                self.choose_dialog(d, t, window, cx)
            });
        }
        self.presence.render(
            "bypass-presence-dlg",
            "bypass-presence-box",
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Self::done,
            t,
            window,
            cx,
        )
    }
}

const LOCK_TEXT: &str = "Locking BetterRecall does not end it. The panic shortcut does.";

pub(super) fn row(t: &FluentTheme) -> Div {
    h_flex()
        .w_full()
        .min_h(px(52.0))
        .gap(px(16.0))
        .items_center()
        .px(px(16.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(t.card_stroke_default)
}

impl Render for BypassView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let st = self.agent.status();
        let now = self.agent.now();
        let any = !st.bypass.is_empty();
        let all = BypassFeature::ALL.into_iter().all(|f| feature_on(&st, &[f]));
        let why = self.why_disabled(&st);
        let blocked = why.is_some() || self.busy;
        let something = any || !st.bypass_programs.is_empty();
        let weak = cx.entity().downgrade();
        let master = FluentToggleSwitch::new("bypass-master", any)
            .disabled(!any && blocked)
            .accessible_name(tr("Bypass permissions"))
            .on_off_content(if all { tr("On") } else { tr("On for some") }, tr("Off"))
            .on_toggle(move |next, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if next {
                        this.open(BypassFeature::ALL.to_vec(), cx);
                    } else {
                        this.turn_off(Vec::new(), cx);
                    }
                });
            });

        let mut card = fluent_card(&t).p(px(0.0)).when(something, |c| c.border_color(t.system_critical)).child(
            v_flex()
                .w_full()
                .px(px(16.0))
                .py(px(12.0))
                .gap(px(8.0))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(16.0))
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(body(tr("Bypass permissions")).text_color(t.text_primary))
                                .child(
                                    caption(tr("For a time you choose, BetterRecall does not ask before programs, AI clients, rules and AI Ask get to your history. The lock, blocked programs, redaction, tool switches and limits stay as they are. Each use is in the audit log."))
                                        .text_color(t.text_secondary),
                                )
                                .child(caption(tr(LOCK_TEXT)).text_color(t.text_secondary))
                                .when_some(why.filter(|_| !any), |d, why| {
                                    d.child(caption(why).text_color(t.text_primary))
                                }),
                        )
                        .child(div().flex_shrink_0().child(master)),
                )
                .when(something, |d| {
                    d.child(h_flex().child(
                        FluentButton::new("bypass-off")
                            .label(tr("Ask again now"))
                            .on_click(cx.listener(|this, _, _, cx| this.turn_off(Vec::new(), cx))),
                    ))
                })
                .when_some(self.error.clone(), |d, e| d.child(dialog_error(e, &t))),
        );
        for f in BypassFeature::ALL {
            card = card.child(self.feature_row(f, &st, now, blocked, &t, cx));
        }
        for (i, p) in st.bypass_programs.iter().enumerate() {
            let id = p.id.clone();
            card = card.child(
                row(&t)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(body(trf("Only {0}", &[&p.name])).text_color(t.text_primary))
                            .when(!p.display.is_empty(), |d| d.child(caption(breakable(&p.display)).text_color(t.text_secondary)))
                            .child(caption(kinds_text(&p.kinds, &p.what)).text_color(t.text_secondary))
                            .child(caption(on_text(Some(p.until), now)).text_color(t.system_critical)),
                    )
                    .child(
                        FluentButton::new(("bypass-program-end", i))
                            .label(tr("Ask again now"))
                            .accessible_name(format!("{}: {}", p.name, tr("Ask again now")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = id.clone();
                                this.send(move |agent| agent.bypass_end(&id), cx);
                            })),
                    ),
            );
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::friendly_server_error;

    #[test]
    fn the_end_of_a_bypass_is_seen_as_a_change() {
        let _why = br_testwhy::why!("0.8.0 sandbox low C: nobody told the Security page that a bypass had ended, so it kept its old height and the old switch; the shell compares this value on every status and redraws the pages");
        let agent = crate::mock::MockAgent::new(crate::mock::MockOptions { bypass: true, ..Default::default() });
        let on = shown(&agent);
        assert!(on == shown(&agent));
        agent.bypass_off(&[]).unwrap();
        assert!(on != shown(&agent));
    }

    #[test]
    fn friendly_and_wire_errors_both_match() {
        let _why = br_testwhy::why!("Dc14 (86e9aac): Bypass matched only raw wire errors; error_is_one_of must match both friendly translated messages and raw wire codes (agents.md 5)");
        let friendly = friendly_server_error(Some(AgentErrors::HELLO_MISSING));
        assert!(error_is_one_of(&friendly, &[AgentErrors::HELLO_MISSING]));
        assert!(error_is_one_of(AgentErrors::HELLO_MISSING, &[AgentErrors::HELLO_MISSING]));
        assert!(error_is_one_of("Windows Hello is disabled by policy.", &[AgentErrors::HELLO_DISABLED_BY_POLICY]));
        assert!(!error_is_one_of("Wrong password.", &[AgentErrors::HELLO_MISSING, AgentErrors::NO_PASSWORD]));
    }

    #[test]
    fn a_long_time_is_sent_only_after_the_second_question() {
        let _why = br_testwhy::why!("0.8.0 D-27 verified 2026-12-24: 5 hours and longer needs one more confirmation, and only that one sets longConfirmed; shorter times are sent at once, nothing without a feature");
        for minutes in BYPASS_MINUTES {
            let mut d = TurnOn::new(vec![BypassFeature::Mcp]);
            assert_eq!(5, d.minutes, "5 minutes is preselected");
            d.minutes = minutes;
            if minutes == BYPASS_FOREVER || minutes >= 300 {
                assert_eq!(Next::AskAgain, d.next(), "{minutes}");
                d.confirm_long = true;
                assert_eq!(Next::Send { long_confirmed: true }, d.next(), "{minutes}");
            } else {
                assert_eq!(Next::Send { long_confirmed: false }, d.next(), "{minutes}");
            }
            d.toggle(BypassFeature::Mcp, false);
            assert_eq!(Next::Nothing, d.next(), "{minutes}");
        }
    }

    #[test]
    fn names_and_times_are_the_agents_own() {
        let _why = br_testwhy::why!("0.8.0 D-27, D-34 verified 2026-12-24: tray and notifications use the names of br-contracts; the window must show the same six names and the same last choice");
        for f in BypassFeature::ALL {
            assert_eq!(f.label(), feature_label(f));
        }
        assert_eq!(br_contracts::bypass::UNTIL_OFF, minutes_label(BYPASS_FOREVER));
    }

    #[test]
    fn the_banner_names_what_is_on_and_until_when() {
        let _why = br_testwhy::why!("0.8.0 D-27, D-33 verified 2026-12-24: the red banner lists features with the same end together, those without an end, and single programs with what they asked for; nothing on, no banner");
        use crate::mock::{MockAgent, MockOptions};
        let quiet = MockAgent::new(MockOptions::default());
        let st = quiet.status();
        assert_eq!(None, banner_message(&st.bypass, &st.bypass_programs, quiet.now()));
        let agent = MockAgent::new(MockOptions { access: true, bypass: true, ..Default::default() });
        let st = agent.status();
        let text = banner_message(&st.bypass, &st.bypass_programs, agent.now()).unwrap();
        assert!(text.starts_with("Other programs, AI clients (MCP): until "), "{text}");
        assert!(text.contains("AI Ask: text: until you turn it off."), "{text}");
        assert!(text.contains("claude.exe (get screenshots from your history): until "), "{text}");
        agent.bypass_off(&[]).unwrap();
        let st = agent.status();
        assert_eq!(None, banner_message(&st.bypass, &st.bypass_programs, agent.now()));
    }
}
