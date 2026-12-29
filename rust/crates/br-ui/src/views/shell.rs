// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `MainWindow` shell port (`src/BetterRecall.UI/Views/MainWindow.xaml(.cs)`):
//! 48px Fluent TitleBar, `NavigationView` (Expanded/Compact/Minimal, Settings footer),
//! top InfoBar banners (`StorageBar`, `ActionBar`), page content host + `UnlockPanel` overlay,

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::agent::start;
use crate::args::{LaunchArgs, Page};
use crate::fluent::controls::{
    FluentButton, FluentInfoBar, InfoBarSeverity, fluent_card, render_fluent_text_box,
};
use crate::fluent::icons::{CHAT, CODE_PROMPT, HISTORY, HOME, ROBOT, SETTINGS, VIDEO, WARNING};
use crate::fluent::nav_view::{
    COMPACT_PANE_LENGTH, FluentNavigationView, MINIMAL_CONTENT_INDENT, NavDisplayMode, NavItemSpec,
    OPEN_PANE_LENGTH,
};
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::{tr, trf};
use crate::mock::{
    AgentApi, AgentError, AgentErrorKind, GateCallerAnswer, GateCallerPrompt, GateCallersReply,
    friendly_error_text, is_user_paused, pause_button_label, status_detail_parts, status_state_parts,
};
use crate::views::about::{AboutEvent, AboutView};
use crate::views::notices::{hide_notice, notice_is_hidden};
use br_contracts::notices::NAMES_READABLE;
use crate::views::presence::PresencePrompt;
use crate::views::donate::DonateFocus;
use crate::views::audit::AuditView;
use crate::views::bench::BenchView;
use crate::views::chat::ChatPageView;
use crate::views::consent::ConsentView;
use crate::views::danger::DangerZoneView;
use crate::views::consent::ConsentEvent;
use crate::views::onboarding::{OnboardingEvent, OnboardingMode, OnboardingView};
use crate::views::help::{HelpEvent, HelpView};
use crate::views::home::{HomeAgentCall, HomeCallbacks, home_banners, render_home_page};
use crate::views::templates::{flush_retired_images, flush_retired_images_later};
use crate::views::bypass::BypassView;
use crate::views::mcp::McpView;
use crate::views::program_access::ProgramAccessView;
use crate::views::capture_actions::CaptureHost as _;
use crate::views::player::PlayerView;
use crate::views::replays::ReplaysView;
use crate::views::settings::SettingsShellView;
use crate::views::shortcuts::ShortcutsView;
use crate::views::timeline::TimelineView;
use crate::views::unlock::UnlockPanelView;
use crate::views::update_page::SettingsChangedCallback;

pub type ShowLauncherCallback = Rc<dyn Fn(&mut Window, &mut App)>;

const DIALOG_PAGE_MIN_H: f32 = 640.0;

fn fold_banners(dialog: bool, folded: bool, page_h: f32) -> bool {
    dialog && (folded || page_h < DIALOG_PAGE_MIN_H)
}

fn banner_stack_max_h(viewport_h: f32) -> f32 {
    let host_h = (viewport_h - crate::fluent::title_bar::FLUENT_TITLE_BAR_HEIGHT).max(0.0);
    (host_h * 0.25).max((host_h * 0.5).min(216.0))
}

const NAV_MENU: [(Page, &str, &str, &str); 7] = [
    (Page::Home, "home", "Home", HOME),
    (Page::Timeline, "timeline", "Timeline", HISTORY),
    (Page::Chat, "chat", "AI Ask", CHAT),
    (Page::Replays, "replays", "Replays", VIDEO),
    (Page::Danger, "danger", "Danger zone", WARNING),
    (Page::Mcp, "mcp", "MCP", ROBOT),
    (Page::Gate, "gate", "Recall Gate", CODE_PROMPT),
];

fn in_settings(page: Page) -> bool {
    page == Page::Settings || crate::views::settings_schema::group_of_page(page).is_some()
}

fn is_data_page(page: Page) -> bool {
    matches!(
        page,
        Page::Timeline | Page::Chat | Page::Replays | Page::Bench | Page::Danger | Page::Audit | Page::Gate
    )
}

// PRIVACY: a hidden window loads no history; showing it goes through navigate, which loads the page.
fn reload_now(shown: bool, page: Page) -> bool {
    shown || !matches!(page, Page::Timeline | Page::Chat | Page::Replays | Page::Audit)
}

pub type HideMainFn = Rc<dyn Fn(&mut Window, &mut App)>;
pub type HideMainHook = Rc<std::cell::RefCell<Option<HideMainFn>>>;

pub struct MainShell {
    agent: Arc<dyn AgentApi>,
    pub hide_main_hook: HideMainHook,
    active_page: Page,
    danger_wipe_mode: bool,
    show_intro_wizard: bool,
    explicit_unlock_overlay: bool,
    viewer_seen: bool,
    hello_in_flight: bool,
    pane_open: bool,
    last_display_mode: Option<NavDisplayMode>,
    last_settings_fit: Option<bool>,
    storage_bar_closed: bool,
    offline_bar_closed: bool,
    update_bar_closed: Option<br_contracts::UpdateOffer>,
    store_bar_closed: bool,
    banner_scroll: gpui::ScrollHandle,
    banners_folded: bool,
    closed_warnings: Vec<(String, std::time::Instant)>,
    reindex_dismissed: bool,
    last_reindex: Option<crate::mock::ReindexStatus>,
    last_bypass: crate::views::bypass::Shown,
    ocr_retry_busy: bool,
    ocr_models_missing: bool,
    last_warning_codes: Vec<String>,
    action_bar: Option<(InfoBarSeverity, String)>,
    home_error: Option<String>,
    home_presence: PresencePrompt,
    gate_callers: GateCallersReply,
    gate_callers_loading: bool,
    gate_callers_dirty: bool,
    gate_callers_hidden: Vec<String>,
    caller_answering: Option<String>,
    caller_presence: PresencePrompt,
    shown: bool,
    reset_confirm_open: bool,
    border_dialog: Option<WarningBanner>,
    border_dialog_checked: bool,
    border_recheck_busy: bool,
    modal_exit: Rc<std::cell::Cell<(bool, Option<std::time::Instant>)>>,
    recovery_open: bool,
    recovery_input: Entity<InputState>,
    recovery_error: Option<String>,
    recovery_set: Option<bool>,
    recovery_asking: bool,
    player_full_window: bool,
    timeline_full_window: bool,
    agent_call_busy: bool,
    on_show_launcher: ShowLauncherCallback,
    on_settings_changed: SettingsChangedCallback,
    timeline_view: Entity<TimelineView>,
    chat_view: Entity<ChatPageView>,
    replays_view: Entity<ReplaysView>,
    bench_view: Entity<BenchView>,
    danger_view: Entity<DangerZoneView>,
    audit_view: Entity<AuditView>,
    settings_view: Entity<SettingsShellView>,
    shortcuts_view: Entity<ShortcutsView>,
    consent_view: Entity<ConsentView>,
    unlock_view: Entity<UnlockPanelView>,
    about_view: Entity<AboutView>,
    help_view: Entity<HelpView>,
    player_view: Entity<PlayerView>,
    mcp_view: Entity<McpView>,
    mcp_settings_view: Entity<McpView>,
    bypass_view: Entity<BypassView>,
    program_access_view: Entity<ProgramAccessView>,
    gate_main: Entity<crate::views::gate_main::GateMainView>,
    onboarding_view: Entity<OnboardingView>,
    whats_new_checked: bool,
    backup_notices: [bool; 5],
    release_window_due: bool,
    donate_open: bool,
    dev_machine_flag: Arc<dyn crate::platform::dev_mode::DevModeMachineFlag>,
    donate_hide: bool,
    donate_focus: DonateFocus,
    modal_buttons: (FocusHandle, FocusHandle),
    donate_checked: bool,
    donate_deferred: bool,
    donate_after_onboarding: bool,
    bench_was_running: bool,
    bench_offer: Option<&'static str>,
    bench_after_unlock: bool,
    bench_asked: bool,
    bench_download: Option<String>,
    wizard_bench_after_unlock: bool,
    intro_after_unlock: bool,
    finish_after_unlock: bool,
    no_shell: bool,
    focus_handle: FocusHandle,
    nav_toggle_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl MainShell {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        agent: Arc<dyn AgentApi>,
        args: &LaunchArgs,
        show_main: bool,
        assets_dir: Option<PathBuf>,
        on_show_launcher: ShowLauncherCallback,
        on_settings_changed: SettingsChangedCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::presence::watch(crate::presence::Slot::Main, window, cx);
        let on_settings_changed_shell: SettingsChangedCallback = {
            let ext = on_settings_changed.clone();
            let weak = cx.entity().downgrade();
            Rc::new(move |window, cx| {
                ext(window, cx);
                let weak = weak.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                });
            })
        };

        let make_nav_cb = |cx: &Context<Self>| {
            let weak = cx.entity().downgrade();
            Rc::new(move |page: Page, param: Option<String>, window: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |this, cx| {
                    this.navigate(page, param, window, cx);
                });
            })
        };

        let weak_for_player = cx.entity().downgrade();
        let player_view = cx.new(|cx| {
            let mut p = PlayerView::new(
                args.video.clone(),
                args.offset_ms,
                args.stats,
                args.mock_tips,
                window,
                cx,
            );
            p.set_on_full_window(Rc::new(move |full, _window, cx| {
                let weak = weak_for_player.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.player_full_window = full;
                        cx.notify();
                    });
                });
            }));
            p
        });

        let nav_tl = make_nav_cb(cx);
        let weak_for_timeline = cx.entity().downgrade();
        let timeline_view = cx.new(|cx| {
            let mut v = TimelineView::new(agent.clone(), assets_dir.clone(), nav_tl, cx);
            v.set_on_full_window(Rc::new(move |full, _window, cx| {
                let weak = weak_for_timeline.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.timeline_full_window = full;
                        cx.notify();
                    });
                });
            }));
            v
        });

        let nav_chat = make_nav_cb(cx);
        let chat_view =
            cx.new(|cx| ChatPageView::new(agent.clone(), assets_dir.clone(), nav_chat, window, cx));

        let replays_view = cx.new(|cx| {
            ReplaysView::new(
                agent.clone(),
                assets_dir.clone(),
                args.video.clone(),
                args.replay_link.clone(),
                window,
                cx,
            )
        });

        let bench_view =
            cx.new(|cx| BenchView::new(agent.clone(), on_settings_changed_shell.clone(), cx));

        let weak_for_wipe_cancel = cx.entity().downgrade();
        let danger_view = cx.new(|cx| {
            DangerZoneView::new(
                agent.clone(),
                on_settings_changed_shell.clone(),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_for_wipe_cancel.update(cx, |this, cx| {
                        this.danger_wipe_mode = false;
                        this.navigate(Page::Danger, None, window, cx);
                    });
                })),
                window,
                cx,
            )
        });

        let audit_view = cx.new(|cx| AuditView::new(agent.clone(), cx));

        let nav_settings = make_nav_cb(cx);
        let settings_view = cx.new(|cx| {
            SettingsShellView::new(
                agent.clone(),
                args.settings_group.clone(),
                nav_settings,
                on_settings_changed_shell.clone(),
                window,
                cx,
            )
        });

        let weak_timeline_unlock = cx.entity().downgrade();
        timeline_view.update(cx, |v, cx| {
            if args.mock_calendar {
                v.toggle_calendar(cx);
            }
            v.set_on_unlock(Rc::new(move |window, cx| {
                let _ = weak_timeline_unlock
                    .update(cx, |this, cx| this.show_unlock_overlay(window, cx));
            }));
        });

        let weak_settings_unlock = cx.entity().downgrade();
        settings_view.update(cx, |v, _| {
            v.set_on_unlock(Rc::new(move |window, cx| {
                let _ = weak_settings_unlock
                    .update(cx, |this, cx| this.show_unlock_overlay(window, cx));
            }));
        });

        let nav_gate = make_nav_cb(cx);
        let gate_shared = settings_view.read(cx).gate_view();
        let weak_gate_on = cx.entity().downgrade();
        gate_shared.update(cx, |v, _| {
            v.set_on_turn_on(Rc::new(move |window, cx| {
                let _ = weak_gate_on.update(cx, |this, cx| {
                    this.navigate(Page::Settings, Some("gate".to_string()), window, cx);
                    this.settings_view.update(cx, |v, cx| v.ask_gate_turn_on(cx));
                });
            }));
        });
        let gate_main = cx.new(|cx| crate::views::gate_main::GateMainView::new(gate_shared, nav_gate, cx));

        let shortcuts_view =
            cx.new(|cx| ShortcutsView::new(agent.clone(), on_settings_changed_shell.clone(), cx));

        let nav_consent = make_nav_cb(cx);
        let hide_main_hook: HideMainHook = Rc::new(std::cell::RefCell::new(None));
        let hook_consent = hide_main_hook.clone();
        let consent_view = cx.new(|cx| {
            ConsentView::new(
                agent.clone(),
                nav_consent,
                Rc::new(move |window, cx| {
                    let hook = hook_consent.borrow().clone();
                    match hook {
                        Some(f) => f(window, cx),
                        None => window.set_visible(false),
                    }
                }),
                cx,
            )
        });

        let weak_for_unlock = cx.entity().downgrade();
        let weak_for_wipe = cx.entity().downgrade();
        let unlock_view = cx.new(|cx| {
            UnlockPanelView::new(
                agent.clone(),
                Rc::new(move |window, cx| {
                    let _ = weak_for_unlock.update(cx, |this, cx| this.after_unlock(window, cx));
                }),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_for_wipe.update(cx, |this, cx| {
                        this.explicit_unlock_overlay = false;
                        this.navigate(Page::Danger, Some("wipe".to_string()), window, cx);
                    });
                })),
                window,
                cx,
            )
        });

        let mcp_home = args.mock_mcp_home.clone();
        let show_tips = args.mock_tips;
        let mcp_agent = agent.clone();
        let mcp_view =
            cx.new(|cx| McpView::new(mcp_agent, mcp_home.as_deref(), show_tips, window, cx));
        let mcp_settings_view = cx.new(|cx| McpView::settings_panel(agent.clone(), window, cx));
        let weak_mcp_settings = cx.entity().downgrade();
        mcp_view.update(cx, |v, _| {
            v.set_on_open_settings(Rc::new(move |group, window, cx| {
                let _ = weak_mcp_settings.update(cx, |this, cx| {
                    this.navigate(Page::Settings, Some(group.to_string()), window, cx);
                });
            }));
        });
        let no_shell = args.mock_no_shell;
        let dev_machine_flag: Arc<dyn crate::platform::dev_mode::DevModeMachineFlag> = if no_shell {
            Arc::new(crate::platform::dev_mode::MemoryDevModeMachineFlag::new(false))
        } else {
            Arc::new(crate::platform::dev_mode::WindowsDevModeMachineFlag)
        };
        let about_agent = agent.clone();
        let about_on_settings = on_settings_changed_shell.clone();
        let about_flag = dev_machine_flag.clone();
        let about_view = cx.new(|cx| {
            AboutView::new(
                no_shell,
                about_agent,
                about_flag,
                about_on_settings,
                window,
                cx,
            )
        });
        let diagnostics_view =
            cx.new(|_| crate::views::diagnostics::DiagnosticsView::new(no_shell, agent.clone()));
        let help_view = cx.new(|cx| HelpView::new(no_shell, agent.clone(), window, cx));
        let wiki_shell = cx.entity().downgrade();
        cx.set_global(crate::wiki::WikiOpener(Rc::new(move |id, window, cx| {
            let _ = wiki_shell.update(cx, |this, cx| {
                if in_settings(this.active_page) {
                    this.settings_view.update(cx, |v, _| v.remember_page("help"));
                }
                this.navigate(Page::Help, Some(id.to_string()), window, cx);
            });
        })));
        let bypass_view = cx.new(|cx| BypassView::new(agent.clone(), window, cx));
        let program_access_view = cx.new(|cx| ProgramAccessView::new(agent.clone(), window, cx));
        settings_view.update(cx, |v, _| {
            v.set_page_view("shortcuts", shortcuts_view.clone().into());
            v.set_page_view("bench", bench_view.clone().into());
            v.set_page_view("audit", audit_view.clone().into());
            v.set_page_view("help", help_view.clone().into());
            v.set_page_view("about", about_view.clone().into());
            v.set_page_view("mcpTools", mcp_settings_view.clone().into());
            let arrive_mcp = mcp_settings_view.clone();
            v.set_page_arrive(
                "mcpTools",
                Rc::new(move |cx| arrive_mcp.update(cx, |m, cx| m.refresh(cx))),
            );
            v.set_group_extra("security", bypass_view.clone().into());
            v.set_group_extra("ipc", program_access_view.clone().into());
            let arrive_bypass = bypass_view.clone();
            v.set_page_arrive("security", Rc::new(move |cx| arrive_bypass.update(cx, |b, cx| b.reload(cx))));
            let arrive_programs = program_access_view.clone();
            v.set_page_arrive("ipc", Rc::new(move |cx| arrive_programs.update(cx, |p, cx| p.arrive(cx))));
        });
        let log_level = cx.new(|_| crate::views::settings::LogLevelRow(settings_view.clone()));
        help_view.update(cx, |v, _| {
            v.set_control("log-level", log_level.into());
            v.set_control("logs", diagnostics_view.into());
        });
        let _ = assets_dir;
        let onboarding_view = cx.new(|cx| OnboardingView::new(agent.clone(), cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &onboarding_view,
            window,
            |this, _, ev: &OnboardingEvent, window, cx| match ev {
                OnboardingEvent::Done(page, param) => {
                    this.show_intro_wizard = false;
                    this.whats_new_checked = true;
                    this.navigate(*page, param.clone(), window, cx);
                    window.focus(&this.focus_handle, cx);
                    this.maybe_show_donate(true, window, cx);
                    cx.notify();
                }
                OnboardingEvent::RunBench => {
                    if this.agent.status().locked {
                        this.wizard_bench_after_unlock = true;
                    } else {
                        this.bench_view.update(cx, |v, cx| v.run_benchmark(cx));
                    }
                    cx.notify();
                }
                OnboardingEvent::NeedsUnlock => {
                    this.show_intro_wizard = false;
                    this.whats_new_checked = true;
                    this.finish_after_unlock = true;
                    this.show_unlock_overlay(window, cx);
                }
            },
        ));
        subscriptions.push(cx.observe_in(&settings_view, window, |this, _, window, cx| {
            this.drop_left_prompts(window, cx);
        }));
        subscriptions.push(cx.observe_in(&bench_view, window, |this, _, window, cx| {
            this.on_bench_changed(window, cx);
        }));
        subscriptions.push(cx.subscribe_in(
            &consent_view,
            window,
            |this, _, _ev: &ConsentEvent, window, cx| {
                this.start_onboarding(OnboardingMode::Full, 0, window, cx);
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &help_view,
            window,
            |this, _, ev: &HelpEvent, window, cx| match ev {
                HelpEvent::ShowIntroduction => {
                    if this.agent.status().locked {
                        this.intro_after_unlock = true;
                        this.show_unlock_overlay(window, cx);
                        return;
                    }
                    if this.active_page == Page::Player {
                        this.player_view.update(cx, |p, cx| p.on_leave(cx));
                    }
                    this.start_onboarding(OnboardingMode::Full, 0, window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &about_view,
            window,
            |this, _, ev: &AboutEvent, window, cx| match ev {
                AboutEvent::ShowDonate => this.open_donate(false, window, cx),
                AboutEvent::OpenSettings(group) => {
                    this.navigate(Page::Settings, Some(group.to_string()), window, cx);
                }
            },
        ));
        subscriptions.push(cx.observe(&bypass_view, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&program_access_view, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active()
                && this.agent.status().warnings.iter().any(|c| border_switch(c).is_some())
            {
                this.recheck_capture_border(false, cx);
            }
            cx.notify();
        }));
        subscriptions.push(cx.on_focus_lost(window, |_, window, cx| {
            crate::fluent::controls::restore_dialog_focus(window, cx);
        }));
        let home_presence = PresencePrompt::new(window, cx);
        subscriptions.push(home_presence.subscribe_enter(
            |v: &mut Self| &mut v.home_presence,
            agent.clone(),
            Self::home_presence_done,
            window,
            cx,
        ));
        let caller_presence = PresencePrompt::new(window, cx);
        subscriptions.push(caller_presence.subscribe_enter(
            |v: &mut Self| &mut v.caller_presence,
            agent.clone(),
            Self::caller_presence_done,
            window,
            cx,
        ));

        let initial_page = if args.mock_firstrun && !args.page_explicit {
            Page::Consent
        } else {
            args.page
        };

        if show_main && initial_page == Page::Player {
            player_view.update(cx, |p, cx| p.on_enter(cx));
        }
        if show_main {
            cx.defer_in(window, |this: &mut Self, window, cx| this.load_first_page(window, cx));
        }

        let focus_handle = cx.focus_handle();
        let nav_toggle_focus = cx.focus_handle().tab_stop(true);
        let initial_focus = if initial_page == Page::Consent {
            consent_view.read(cx).agree_focus_handle()
        } else {
            nav_toggle_focus.clone()
        };
        window.focus(&initial_focus, cx);
        if initial_page == Page::Help && args.help_target.is_some() {
            let target = args.help_target.clone();
            help_view.update(cx, |v, cx| v.arrive(target, window, cx));
        }

        let initial_pane_open = !in_settings(initial_page);
        if let Some(g) = crate::views::settings_schema::group_of_page(initial_page) {
            settings_view.update(cx, |v, cx| v.show_page_group(g, true, window, cx));
        }

        let mock_onboarding_page = args
            .mock_onboarding
            .as_deref()
            .and_then(|v| v.parse::<usize>().ok());
        cx.defer_in(window, |this: &mut Self, _window, cx| this.check_bench_offer(cx));
        cx.defer_in(window, move |this: &mut Self, window, cx| match mock_onboarding_page {
            Some(n) => {
                this.onboarding_view.update(cx, |v, _| v.set_show_all_pages(true));
                this.start_onboarding(OnboardingMode::Full, n.saturating_sub(1), window, cx)
            }
            None => this.maybe_show_whats_new(window, cx),
        });

        let mut shell = Self {
            hide_main_hook,
            agent,
            active_page: initial_page,
            danger_wipe_mode: false,
            show_intro_wizard: false,
            explicit_unlock_overlay: false,
            viewer_seen: false,
            hello_in_flight: false,
            pane_open: initial_pane_open,
            last_display_mode: None,
            last_settings_fit: None,
            storage_bar_closed: false,
            offline_bar_closed: false,
            update_bar_closed: None,
            store_bar_closed: false,
            banner_scroll: gpui::ScrollHandle::new(),
            banners_folded: false,
            closed_warnings: Vec::new(),
            reindex_dismissed: false,
            last_reindex: None,
            last_bypass: Default::default(),
            ocr_retry_busy: false,
            ocr_models_missing: false,
            last_warning_codes: Vec::new(),
            action_bar: None,
            home_error: None,
            home_presence,
            gate_callers: GateCallersReply::default(),
            gate_callers_loading: false,
            gate_callers_dirty: false,
            gate_callers_hidden: Vec::new(),
            caller_answering: None,
            caller_presence,
            shown: show_main,
            reset_confirm_open: false,
            border_dialog: None,
            border_dialog_checked: false,
            border_recheck_busy: false,
            modal_exit: Rc::new(std::cell::Cell::new((false, None))),
            recovery_open: false,
            recovery_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder("XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX")
            }),
            recovery_error: None,
            recovery_set: None,
            recovery_asking: false,
            player_full_window: false,
            timeline_full_window: false,
            agent_call_busy: false,
            on_show_launcher,
            on_settings_changed,
            timeline_view,
            chat_view,
            replays_view,
            bench_view,
            danger_view,
            audit_view,
            settings_view,
            shortcuts_view,
            consent_view,
            unlock_view,
            about_view,
            help_view,
            player_view,
            mcp_view,
            mcp_settings_view,
            bypass_view,
            program_access_view,
            gate_main,
            onboarding_view,
            whats_new_checked: false,
            backup_notices: [false; 5],
            release_window_due: false,
            donate_open: args.mock_dialog,
            dev_machine_flag,
            donate_hide: false,
            donate_focus: DonateFocus::new(cx),
            modal_buttons: (cx.focus_handle().tab_stop(true), cx.focus_handle().tab_stop(true)),
            donate_checked: false,
            donate_deferred: false,
            donate_after_onboarding: false,
            bench_was_running: false,
            bench_offer: None,
            bench_after_unlock: false,
            bench_asked: false,
            bench_download: None,
            wizard_bench_after_unlock: false,
            intro_after_unlock: false,
            finish_after_unlock: false,
            no_shell,
            focus_handle,
            nav_toggle_focus,
            _subscriptions: subscriptions,
        };
        shell.refresh_gate_callers(cx);
        shell
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        let target = if self.active_page == Page::Consent {
            self.consent_view.read(cx).agree_focus_handle()
        } else {
            self.nav_toggle_focus.clone()
        };
        window.focus(&target, cx);
        cx.notify();
    }

    fn load_first_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_page {
            Page::Settings => self.settings_view.update(cx, |v, cx| v.reload_shown(window, cx)),
            Page::Shortcuts => self.shortcuts_view.update(cx, |v, cx| v.reload(cx)),
            Page::About => self.about_view.update(cx, |v, cx| v.reload(cx)),
            Page::Gate => self.gate_main.update(cx, |v, cx| v.reload(cx)),
            _ => {}
        }
    }

    pub fn reload_active_data_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !reload_now(self.shown, self.active_page) {
            return;
        }
        match self.active_page {
            Page::Timeline => self.timeline_view.update(cx, |v, cx| v.reload(cx)),
            Page::Chat => self.chat_view.update(cx, |v, cx| v.reload(cx)),
            Page::Replays => self.replays_view.update(cx, |v, cx| v.reload(cx)),
            Page::Bench => self.bench_view.update(cx, |v, cx| v.reload(cx)),
            Page::Danger => self
                .danger_view
                .update(cx, |v, cx| v.reload(self.danger_wipe_mode, window, cx)),
            Page::Audit => self.audit_view.update(cx, |v, cx| v.reload(cx)),
            Page::Mcp => self.mcp_view.update(cx, |v, cx| v.refresh(cx)),
            Page::Gate => self.gate_main.update(cx, |v, cx| v.reload_after_unlock(cx)),
            Page::Settings => {
                self.refresh_mcp_settings_if_shown(cx);
                self.settings_view.update(cx, |v, cx| v.reload_after_unlock(cx));
                self.program_access_view.update(cx, |v, cx| v.reload(cx));
            }
            _ => {}
        }
    }

    fn after_unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.explicit_unlock_overlay = false;
        self.reload_active_data_page(window, cx);
        self.run_bench_after_unlock(cx);
        self.run_intro_after_unlock(window, cx);
        (self.on_settings_changed)(window, cx);
        self.maybe_show_deferred_donate(window, cx);
        cx.notify();
    }

    pub fn show_unlock_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.danger_wipe_mode = false;
        if self.agent.is_live()
            && crate::mock::effective_unlock_mode(self.agent.as_ref()) == crate::mock::EffectiveUnlockMode::Hello
        {
            if self.hello_in_flight {
                return;
            }
            self.hello_in_flight = true;
            let agent = self.agent.clone();
            cx.spawn_in(window, async move |weak, cx| {
                let res = cx.background_spawn(async move { agent.unlock(None) }).await;
                let _ = weak.update_in(cx, |this, window, cx| {
                    this.hello_in_flight = false;
                    match res {
                        Ok(_) => this.after_unlock(window, cx),
                        Err(e) if needs_first_password(&e.message) => this.open_unlock_panel(window, cx),
                        Err(e) => {
                            this.action_bar = Some((
                                InfoBarSeverity::Warning,
                                friendly_error_text(e.kind, Some(&e.message)),
                            ));
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }
        self.open_unlock_panel(window, cx);
    }

    fn open_unlock_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.explicit_unlock_overlay = true;
        self.unlock_view
            .update(cx, |v, cx| v.refresh(true, window, cx));
        cx.notify();
    }

    fn close_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recovery_open = false;
        self.recovery_error = None;
        self.recovery_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
    }

    pub fn on_hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.intro_after_unlock = false;
        self.shown = false;
        crate::views::home::clear_pending_warning();
        match self.active_page {
            Page::Player => {
                self.player_view.update(cx, |p, cx| {
                    p.exit_full_window(window, cx);
                    p.on_leave(cx);
                });
                self.player_full_window = false;
            }
            Page::Timeline => {
                self.timeline_view.update(cx, |v, cx| {
                    v.close_viewer(window, cx);
                    v.on_leave(cx);
                });
                self.timeline_full_window = false;
            }
            Page::Replays => self.replays_view.update(cx, |r, cx| r.on_leave(cx)),
            Page::Chat => self.chat_view.update(cx, |c, cx| c.on_leave(window, cx)),
            Page::Danger => self.danger_view.update(cx, |d, cx| d.on_leave(window, cx)),
            _ => {}
        }
        self.settings_view.update(cx, |v, cx| {
            v.stop_status_retry();
            v.clear_unsaved_keys(window, cx);
        });
        self.explicit_unlock_overlay = false;
        self.unlock_view.update(cx, |v, cx| v.wipe_inputs(window, cx));
        self.close_recovery(window, cx);
        self.reset_confirm_open = false;
        cx.notify();
    }

    pub fn on_status_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown && self.is_show_unlock(self.agent.status().locked) {
            self.unlock_view.update(cx, |v, cx| v.follow_mode(window, cx));
        }
        let now = self.agent.status().reindex;
        if crate::views::reindex::pictures_may_have_changed(self.last_reindex.as_ref(), now.as_ref()) {
            self.timeline_view.update(cx, |v, cx| v.on_pictures_changed(cx));
            self.chat_view.update(cx, |v, cx| v.on_pictures_changed(cx));
        }
        self.last_reindex = now;
        let notices = backup_notices(&self.agent.status().fallbacks);
        if std::mem::replace(&mut self.backup_notices, notices) != notices {
            self.settings_view.update(cx, |v, cx| v.reload_backup(cx));
        }
        self.refresh_bypass(cx);
        self.on_bench_changed(window, cx);
        self.maybe_show_deferred_donate(window, cx);
        self.refresh_gate_callers(cx);
        cx.notify();
    }

    fn refresh_bypass(&mut self, cx: &mut Context<Self>) {
        let now = crate::views::bypass::shown(self.agent.as_ref());
        if now == self.last_bypass {
            return;
        }
        self.last_bypass = now;
        self.bypass_view.update(cx, |_, cx| cx.notify());
        self.mcp_view.update(cx, |_, cx| cx.notify());
        self.mcp_settings_view.update(cx, |_, cx| cx.notify());
        self.chat_view.update(cx, |_, cx| cx.notify());
    }

    fn refresh_gate_callers(&mut self, cx: &mut Context<Self>) {
        let s = self.agent.settings();
        if !(s.gate.enabled && s.gate.allow_outside_trigger) {
            if !self.gate_callers.pending.is_empty() {
                self.gate_callers.pending.clear();
                cx.notify();
            }
            return;
        }
        if self.gate_callers_loading {
            self.gate_callers_dirty = true;
            return;
        }
        self.gate_callers_loading = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_callers() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.gate_callers_loading = false;
                if let Ok(reply) = res
                    && reply != this.gate_callers
                {
                    this.gate_callers_hidden
                        .retain(|id| reply.pending.iter().any(|p| &p.id == id));
                    this.settings_view
                        .update(cx, |v, cx| v.set_gate_callers(reply.clone(), cx));
                    this.gate_callers = reply;
                    cx.notify();
                }
                if std::mem::take(&mut this.gate_callers_dirty) {
                    this.refresh_gate_callers(cx);
                }
            });
        })
        .detach();
    }

    fn answer_gate_caller(
        &mut self,
        id: String,
        answer: GateCallerAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.caller_answering.is_some() || self.caller_presence.is_open() {
            return;
        }
        if !self.gate_callers_hidden.contains(&id) {
            self.gate_callers_hidden.push(id.clone());
        }
        self.caller_answering = Some(id.clone());
        cx.notify();
        let call: crate::views::presence::PresenceCall =
            Arc::new(move |agent| agent.gate_caller_answer(&id, answer));
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.caller_presence,
            self.agent.clone(),
            call,
            Self::caller_presence_done,
            window,
            cx,
        );
    }

    fn caller_presence_done(
        &mut self,
        res: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answered = self.caller_answering.take();
        if let Err(e) = res {
            if let Some(id) = answered {
                self.gate_callers_hidden.retain(|h| *h != id);
            }
            self.action_bar = Some((InfoBarSeverity::Warning, e));
        }
        (self.on_settings_changed)(window, cx);
        self.refresh_gate_callers(cx);
        cx.notify();
    }

    pub fn on_connection_changed(&mut self, cx: &mut Context<Self>) {
        start::note_connection(self.agent.connection_state());
        self.refresh_bypass(cx);
        cx.notify();
    }

    pub fn on_reconnected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        start::note_connected();
        if self.action_bar.as_ref().is_some_and(|(_, m)| m == tr("Could not start BetterRecall.")) {
            self.action_bar = None;
        }
        self.refresh_gate_callers(cx);
        if self.agent.status().locked && is_data_page(self.active_page) && !self.danger_wipe_mode {
            self.unlock_view
                .update(cx, |v, cx| v.on_reconnected(window, cx));
        } else {
            self.unlock_view.update(cx, |v, cx| v.load_code_status(cx));
            self.reload_active_data_page(window, cx);
            if self.active_page == Page::Settings {
                self.settings_view
                    .update(cx, |v, cx| v.reload_shown(window, cx));
            } else if self.active_page == Page::Shortcuts {
                self.shortcuts_view.update(cx, |v, cx| v.reload(cx));
            } else if self.active_page == Page::About {
                self.about_view.update(cx, |v, cx| v.reload(cx));
            }
        }
        self.check_bench_offer(cx);
        cx.notify();
    }

    pub fn on_locked_changed(
        &mut self,
        locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_view
            .update(cx, |v, cx| v.on_locked_changed(locked, window, cx));
        if locked {
            cx.defer_in(window, |this, window, cx| this.drop_password_prompts(window, cx));
            // PRIVACY: drop all cached history, thumbnails, replays, and active playback immediately when the store locks.
            self.drop_data_pages(window, cx);
            crate::views::home::clear_pending_warning();
            // LOCK: the Recall Gate Editor holds the rules text; close it. Unsaved edits stay in this process's memory only and come back after unlock.
            cx.defer(crate::views::gate_editor::close_now);
            if is_data_page(self.active_page) && !self.danger_wipe_mode {
                self.unlock_view
                    .update(cx, |v, cx| v.refresh(true, window, cx));
            }
        } else {
            self.explicit_unlock_overlay = false;
            self.danger_view.update(cx, |d, _| d.end_panic_ask());
            self.unlock_view.update(cx, |v, cx| v.wipe_inputs(window, cx));
            self.close_recovery(window, cx);
            self.reload_active_data_page(window, cx);
            self.run_bench_after_unlock(cx);
            self.run_intro_after_unlock(window, cx);
            self.maybe_show_deferred_donate(window, cx);
            self.check_bench_offer(cx);
        }
        cx.notify();
    }

    // PRIVACY: a lock wipes typed passwords and drops the actions that wait for them.
    fn drop_password_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_home_presence(window, cx);
        if self.caller_presence.is_waiting() {
            PresencePrompt::cancel(
                |v: &mut Self| &mut v.caller_presence,
                Self::caller_presence_done,
                window,
                cx,
                self,
            );
        }
        self.consent_view.update(cx, |v, cx| v.on_lock(window, cx));
        self.bypass_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        self.program_access_view.update(cx, |v, cx| {
            v.drop_prompts(window, cx);
            v.reload(cx);
        });
    }

    fn end_bypass(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.bypass_off(&[]) }).await;
            let _ = weak.update(cx, |this, cx| {
                if let Err(e) = res {
                    this.action_bar = Some((InfoBarSeverity::Error, friendly_error_text(e.kind, Some(&e.message))));
                }
                cx.notify();
            });
        })
        .detach();
    }

    // PRIVACY: a check that is still running when Home is left must not change a switch there.
    fn cancel_home_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home_presence.is_waiting() {
            PresencePrompt::cancel(
                |v: &mut Self| &mut v.home_presence,
                Self::home_presence_done,
                window,
                cx,
                self,
            );
        }
    }

    fn run_intro_after_unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.status().locked {
            return;
        }
        if std::mem::take(&mut self.finish_after_unlock) {
            self.show_intro_wizard = true;
            let h = self.onboarding_view.read(cx).focus_handle();
            window.focus(&h, cx);
            self.onboarding_view.update(cx, |v, cx| v.finish_again(window, cx));
            cx.notify();
            return;
        }
        if std::mem::take(&mut self.intro_after_unlock) {
            if self.active_page == Page::Player {
                self.player_view.update(cx, |p, cx| p.on_leave(cx));
            }
            self.start_onboarding(OnboardingMode::Full, 0, window, cx);
        }
    }

    fn run_bench_after_unlock(&mut self, cx: &mut Context<Self>) {
        if self.wizard_bench_after_unlock && !self.agent.status().locked {
            self.wizard_bench_after_unlock = false;
            self.bench_after_unlock = false;
            self.bench_view.update(cx, |v, cx| v.run_benchmark(cx));
            return;
        }
        if std::mem::take(&mut self.bench_after_unlock)
            && self.active_page == Page::Bench
            && !self.agent.status().locked
        {
            self.bench_view.update(cx, |v, cx| v.run_benchmark(cx));
        }
    }

    fn drop_data_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_page == Page::Player {
            self.player_view.update(cx, |p, cx| {
                p.exit_full_window(window, cx);
                p.on_leave(cx);
            });
            self.player_full_window = false;
        }
        self.replays_view.update(cx, |r, cx| r.on_lock(window, cx));
        self.timeline_view.update(cx, |v, cx| {
            v.close_viewer(window, cx);
            v.on_lock(window, cx);
        });
        self.timeline_full_window = false;
        self.chat_view.update(cx, |c, cx| c.on_lock(window, cx));
        self.audit_view.update(cx, |v, cx| v.on_lock(cx));
        cx.defer_in(window, |this, window, cx| {
            this.mcp_view.update(cx, |v, cx| v.drop_prompts(window, cx));
            this.mcp_settings_view.update(cx, |v, cx| v.drop_prompts(window, cx));
            this.about_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        });
        self.danger_view.update(cx, |v, cx| v.on_lock(window, cx));
        flush_retired_images_later(cx);
    }

    fn run_agent_call(
        &mut self,
        call: impl FnOnce(&dyn AgentApi) -> Result<(), AgentError> + Send + 'static,
        done: impl FnOnce(&mut Self, Result<(), AgentError>, &mut Window, &mut Context<Self>)
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_call_busy {
            return;
        }
        self.agent_call_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { call(agent.as_ref()) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.agent_call_busy = false;
                done(this, res, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_windows_settings(&mut self, uri: &str, cx: &mut Context<Self>) {
        if let Err(e) = crate::links::open_url(uri, self.no_shell) {
            self.action_bar = Some((
                InfoBarSeverity::Error,
                trf("Could not open Windows Settings: {0}", &[&e]),
            ));
            cx.notify();
        }
    }

    fn recheck_capture_border(&mut self, report: bool, cx: &mut Context<Self>) {
        if self.border_recheck_busy {
            return;
        }
        self.border_recheck_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.capture_recheck() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.border_recheck_busy = false;
                if report {
                    this.action_bar = Some(match res {
                        Ok(r) => border_recheck_message(&r),
                        Err(e) => (InfoBarSeverity::Warning, e.message),
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_border_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.border_dialog = None;
        self.maybe_show_deferred_donate(window, cx);
        cx.notify();
    }

    fn retry_text_recognition(&mut self, cx: &mut Context<Self>) {
        if self.ocr_retry_busy {
            return;
        }
        self.ocr_retry_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.ocr_retry() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.ocr_retry_busy = false;
                match res {
                    Ok(r) => {
                        this.ocr_models_missing = !r.models_missing.is_empty();
                        this.action_bar = Some(ocr_retry_message(&r));
                    }
                    Err(e) => {
                        this.action_bar = Some((InfoBarSeverity::Warning, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_pause_from_status_bar(
        &mut self,
        resume: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_agent_call(
            move |agent| if resume { agent.resume() } else { agent.pause(None) },
            |this, res, window, cx| match res {
                Ok(()) => {
                    this.action_bar = None;
                    this.reload_active_data_page(window, cx);
                }
                Err(e) => {
                    this.action_bar = Some((InfoBarSeverity::Warning, e.message));
                }
            },
            window,
            cx,
        );
    }

    fn lock_from_status_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_agent_call(
            |agent| agent.lock(),
            |this, res, window, cx| match res {
                Ok(()) => {
                    this.action_bar = None;
                    if is_data_page(this.active_page) {
                        this.unlock_view
                            .update(cx, |v, cx| v.refresh(true, window, cx));
                    }
                    (this.on_settings_changed)(window, cx);
                }
                Err(e) => {
                    this.action_bar = Some((InfoBarSeverity::Warning, e.message));
                }
            },
            window,
            cx,
        );
    }

    fn home_presence_done(
        &mut self,
        res: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.home_error = res.err();
        (self.on_settings_changed)(window, cx);
        cx.notify();
    }

    fn open_whats_new(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.release_window_due) {
            self.open_release_window(cx);
        } else {
            crate::views::whats_new::open(self.agent.clone(), cx);
        }
    }

    fn open_release_window(&mut self, cx: &mut Context<Self>) {
        let ui = self.agent.settings().ui;
        let agent = self.agent.clone();
        cx.background_spawn(async move {
            if let Err(e) = agent.set_string_setting(crate::views::whats_new::SEEN_KEY, env!("CARGO_PKG_VERSION").to_string()) {
                br_core::Log::warn(&format!("what's new window: not noted as shown | {}", e.message));
            }
        })
        .detach();
        crate::views::whats_new::open_since(self.agent.clone(), Some((ui.whats_new_seen, ui.onboarded)), cx);
    }

    fn run_home_call(&mut self, call: HomeAgentCall, window: &mut Window, cx: &mut Context<Self>) {
        if let HomeAgentCall::SetBool(key, value) = call {
            self.home_error = None;
            PresencePrompt::set_bool_with_presence(
                |v: &mut Self| &mut v.home_presence,
                self.agent.clone(),
                key.to_string(),
                value,
                Self::home_presence_done,
                window,
                cx,
                self,
            );
            return;
        }
        self.run_agent_call(
            move |agent| match call {
                HomeAgentCall::Pause => agent.pause(None),
                HomeAgentCall::Resume => agent.resume(),
                HomeAgentCall::Lock => agent.lock(),
                HomeAgentCall::SetBool(..) => Ok(()),
                HomeAgentCall::ReindexStop => agent.reindex_stop().map(|_| ()),
            },
            |this, res, window, cx| {
                this.home_error = res.err().map(|e| e.message);
                (this.on_settings_changed)(window, cx);
            },
            window,
            cx,
        );
    }

    pub fn start_onboarding(
        &mut self,
        mode: OnboardingMode,
        page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.onboarding_view.update(cx, |v, cx| v.start(mode, page, cx));
        self.show_intro_wizard = true;
        let h = self.onboarding_view.read(cx).focus_handle();
        window.focus(&h, cx);
        cx.notify();
    }

    pub fn maybe_show_whats_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.whats_new_checked || self.show_intro_wizard || self.active_page == Page::Consent {
            return;
        }
        let s = self.agent.settings();
        if !s.capture.consented {
            return;
        }
        self.whats_new_checked = true;
        self.release_window_due =
            crate::views::whats_new::due(&s.ui.whats_new_seen, &s.ui.onboarded, env!("CARGO_PKG_VERSION"));
        if let Some(mode) =
            crate::views::onboarding::start_mode(&s.ui.onboarded, env!("CARGO_PKG_VERSION"))
        {
            self.start_onboarding(mode, 0, window, cx);
        } else {
            self.maybe_show_donate(false, window, cx);
        }
    }

    fn maybe_open_release_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        use crate::fluent::controls::{modal_shown, question_shown};
        if !self.release_window_due
            || self.donate_open
            || !window.is_window_active()
            || modal_shown(window)
            || question_shown(window)
        {
            return;
        }
        let locked = self.agent.status().locked;
        if self.show_intro_wizard
            || self.is_show_unlock(locked)
            || self.recovery_open
            || self.reset_confirm_open
            || self.border_dialog.is_some()
        {
            return;
        }
        self.release_window_due = false;
        self.open_release_window(cx);
    }

    fn is_show_unlock(&self, locked: bool) -> bool {
        !self.show_intro_wizard
            && locked
            && (self.explicit_unlock_overlay
                || (is_data_page(self.active_page) && !self.danger_wipe_mode))
    }

    fn maybe_show_donate(&mut self, after_onboarding: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.donate_checked || self.donate_open {
            return;
        }
        let s = self.agent.settings();
        let current = env!("CARGO_PKG_VERSION");
        let onboarded = if after_onboarding { current } else { s.ui.onboarded.as_str() };
        if !crate::views::donate::should_auto_show(s.ui.donate_hidden, &s.ui.donate_shown, onboarded, current) {
            return;
        }
        let locked = self.agent.status().locked || !self.agent.status_known();
        let show_unlock = self.is_show_unlock(locked);
        let gate = DonateGate {
            onboarding: self.show_intro_wizard,
            locked,
            unlock_shown: show_unlock,
            recovery_open: self.recovery_open,
            reset_confirm_open: self.reset_confirm_open,
            border_dialog_open: self.border_dialog.is_some(),
            bench_running: self.bench_running(cx),
        };
        if !donate_prompt_allowed(gate) {
            self.donate_deferred = true;
            self.donate_after_onboarding |= after_onboarding;
            return;
        }
        self.donate_deferred = false;
        self.donate_checked = true;
        let agent = self.agent.clone();
        cx.background_spawn(async move {
            let _ = agent.set_string_setting("ui.donateShown", current.to_string());
        })
        .detach();
        self.open_donate(true, window, cx);
    }

    fn bench_running(&self, cx: &App) -> bool {
        self.bench_view.read(cx).is_running()
            || self.agent.status().pause_reason.as_deref() == Some("bench")
    }

    fn on_bench_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = self.bench_running(cx);
        if self.bench_was_running && !running {
            self.maybe_show_deferred_donate(window, cx);
        }
        self.bench_was_running = running;
        let asks = self.bench_view.read(cx).asks_to_download();
        let bench = self.bench_view.read(cx);
        let download = bench.download_text().or_else(|| bench.download_error());
        if self.bench_asked != asks || self.bench_download != download {
            self.bench_asked = asks;
            self.bench_download = download;
            cx.notify();
        }
    }

    fn check_bench_offer(&mut self, cx: &mut Context<Self>) {
        if !crate::views::bench::BENCH_OFFERED {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let due = cx
                .background_spawn(async move {
                    let has_replay =
                        crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &agent.settings());
                    crate::views::home::bench_offer(
                        agent.status().store.oldest,
                        chrono::Utc::now(),
                        agent.bench_last().ok().flatten().as_ref(),
                        has_replay,
                        &agent.settings().ui.notices_hidden,
                    )
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.bench_offer = due;
                cx.notify();
            });
        })
        .detach();
    }

    fn hide_bench_offer(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.bench_offer.take() else { return };
        let agent = self.agent.clone();
        cx.background_spawn(async move {
            let _ = hide_notice(&*agent, id);
        })
        .detach();
        cx.notify();
    }

    fn ignore_readable_names(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { hide_notice(&*agent, NAMES_READABLE) }).await;
            let _ = weak.update(cx, |this, cx| {
                if let Err(e) = res {
                    this.action_bar = Some((InfoBarSeverity::Warning, friendly_error_text(e.kind, Some(&e.message))));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_bench(&mut self, cx: &mut Context<Self>) {
        self.bench_view.update(cx, |v, cx| v.cancel_run(cx));
        let agent = self.agent.clone();
        cx.background_spawn(async move { agent.bench_cancel() }).detach();
        cx.notify();
    }

    fn maybe_show_deferred_donate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.donate_deferred {
            let after = self.donate_after_onboarding;
            self.maybe_show_donate(after, window, cx);
        }
    }

    pub fn open_donate(&mut self, auto: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_intro_wizard || self.recovery_open || self.reset_confirm_open || self.border_dialog.is_some() {
            return;
        }
        if !auto {
            self.donate_checked = true;
            self.donate_deferred = false;
        } else {
            crate::fluent::controls::take_return_focus(window);
        }
        self.donate_hide = self.agent.settings().ui.donate_hidden;
        self.donate_open = true;
        window.focus(&self.donate_focus.buttons.1, cx);
        cx.notify();
    }

    fn close_donate(&mut self, donate: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.donate_open {
            return;
        }
        self.donate_open = false;
        if donate && let Err(e) = crate::links::open_url(crate::links::DONATE, self.no_shell) {
            self.action_bar = Some((InfoBarSeverity::Error, trf("Could not open the donations page: {0}", &[&e])));
        }
        let hide = self.donate_hide;
        if hide != self.agent.settings().ui.donate_hidden {
            let agent = self.agent.clone();
            cx.background_spawn(async move {
                let _ = agent.set_bool_setting("ui.donateHidden", hide);
            })
            .detach();
        }
        let back = crate::fluent::controls::take_return_focus(window).unwrap_or_else(|| self.focus_handle.clone());
        window.focus(&back, cx);
        cx.notify();
    }

    fn render_donate(&self, t: &FluentTheme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let toggle = cx.entity().downgrade();
        let donate = cx.entity().downgrade();
        let close = cx.entity().downgrade();
        let dialog = crate::views::donate::render_donate_dialog(
            self.donate_hide,
            &self.donate_focus,
            t,
            move |v, _, cx| {
                let _ = toggle.update(cx, |this, cx| {
                    this.donate_hide = v;
                    cx.notify();
                });
            },
            move |_, window, cx| {
                let _ = donate.update(cx, |this, cx| this.close_donate(true, window, cx));
            },
            move |_, window, cx| {
                let _ = close.update(cx, |this, cx| this.close_donate(false, window, cx));
            },
        );
        let tab = cx.entity().downgrade();
        let layer = div()
            .id("donate-layer")
            .absolute()
            .inset_0()
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.close_donate(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(dialog);
        crate::fluent::controls::trap_tab(layer, cx, move |back, window, cx| {
            let _ = tab.update(cx, |this, cx| {
                let next = this.donate_focus.next(window, back);
                window.focus(&next, cx);
            });
        })
        .into_any_element()
    }

    fn drop_left_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.active_page;
        if page != Page::Home {
            self.cancel_home_presence(window, cx);
        }
        if !in_settings(page) {
            self.settings_view.update(cx, |v, cx| v.on_leave(window, cx));
        }
        if !in_settings(page) || self.settings_view.read(cx).route().sub() != Some("mcpTools") {
            self.mcp_settings_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        }
        if !in_settings(page) || self.settings_view.read(cx).route().sub() != Some("security") {
            self.bypass_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        }
        if !in_settings(page) || self.settings_view.read(cx).route().sub() != Some("ipc") {
            self.program_access_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        }
        if page != Page::Gate && (!in_settings(page) || self.settings_view.read(cx).route().sub() != Some("gate")) {
            self.settings_view.read(cx).gate_view().update(cx, |v, cx| v.drop_prompts(window, cx));
        }
        if page != Page::Bench {
            self.bench_view.update(cx, |v, cx| v.drop_prompts(cx));
        }
        if page != Page::Shortcuts {
            self.shortcuts_view.update(cx, |v, cx| v.drop_prompts(cx));
        }
        if page != Page::Mcp {
            self.mcp_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        }
        if page != Page::About {
            self.about_view.update(cx, |v, cx| v.drop_prompts(window, cx));
        }
    }

    fn refresh_mcp_settings_if_shown(&mut self, cx: &mut Context<Self>) {
        if self.settings_view.read(cx).route().sub() == Some("mcpTools") {
            self.mcp_settings_view.update(cx, |v, cx| v.refresh(cx));
        }
    }

    pub fn on_settings_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.maybe_show_whats_new(window, cx);
        self.refresh_gate_callers(cx);
        if matches!(self.active_page, Page::Settings | Page::Help) {
            self.settings_view
                .update(cx, |v, cx| v.on_settings_loaded(window, cx));
            self.refresh_mcp_settings_if_shown(cx);
        } else if self.active_page == Page::Shortcuts {
            self.shortcuts_view.update(cx, |v, cx| v.on_settings_loaded(cx));
        } else if self.active_page == Page::Mcp {
            self.mcp_view.update(cx, |v, cx| v.refresh(cx));
        }
        self.chat_view.update(cx, |_, cx| cx.notify());
        self.mcp_view.update(cx, |_, cx| cx.notify());
        self.mcp_settings_view.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    pub fn on_removed(&mut self, ev: &br_contracts::RemovedEvent, cx: &mut Context<Self>) {
        if self.active_page == Page::Timeline && self.shown {
            self.timeline_view.update(cx, |v, cx| v.on_removed(ev, cx));
        }
        self.chat_view.update(cx, |v, cx| v.on_removed(ev, cx));
        cx.notify();
    }

    pub fn page(&self) -> Page {
        self.active_page
    }

    pub fn navigate(
        &mut self,
        page: Page,
        param: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shown = true;
        if self.show_intro_wizard {
            return;
        }
        self.intro_after_unlock = false;
        self.finish_after_unlock = false;
        crate::views::home::clear_pending_warning();
        let (page, param) = if page == Page::Bench && !crate::views::bench::BENCH_OFFERED {
            (Page::Settings, Some("performance".to_string()))
        } else {
            (page, param)
        };
        let page = if page == Page::Replays
            && !crate::views::edition::is_on(
                br_contracts::Feature::InstantReplay,
                &self.agent.settings(),
            ) {
            Page::Home
        } else {
            page
        };
        let settings_route = (page == Page::Settings).then(|| match param.as_deref() {
            Some(p) => crate::views::settings_schema::resolve_route(Some(p)),
            None => self.settings_view.read(cx).route(),
        });
        let (page, param) = match settings_route.and_then(crate::views::settings_schema::page_of_route) {
            Some(there) => there,
            None => (page, param),
        };
        if let Some(route) = settings_route.filter(|_| page == Page::Help) {
            self.settings_view.update(cx, |v, cx| v.mark_setting(route, cx));
        }
        let prev = self.active_page;
        let settings_from_outside = !in_settings(prev);
        if prev == Page::Player && page != Page::Player {
            self.player_view.update(cx, |p, cx| {
                p.exit_full_window(window, cx);
                p.on_leave(cx);
            });
            self.player_full_window = false;
        } else if prev == Page::Timeline && page != Page::Timeline {
            self.timeline_view.update(cx, |v, cx| {
                v.close_viewer(window, cx);
                v.on_leave(cx);
            });
            self.timeline_full_window = false;
        } else if prev == Page::Replays && page != Page::Replays {
            self.replays_view.update(cx, |r, cx| r.on_leave(cx));
        } else if prev == Page::Chat && page != Page::Chat {
            self.chat_view.update(cx, |c, cx| c.on_leave(window, cx));
        } else if prev == Page::Danger && page != Page::Danger {
            self.danger_view.update(cx, |d, cx| d.on_leave(window, cx));
        }

        self.active_page = page;
        if prev == Page::Gate && page != Page::Gate {
            self.gate_main.update(cx, |v, cx| v.set_active(false, cx));
        }
        if let Some(g) = crate::views::settings_schema::group_of_page(page) {
            self.settings_view
                .update(cx, |v, cx| v.show_page_group(g, settings_from_outside, window, cx));
        }
        cx.defer_in(window, |this, window, cx| this.drop_left_prompts(window, cx));
        self.explicit_unlock_overlay = false;
        self.danger_wipe_mode =
            page == Page::Danger && param.as_deref().is_some_and(|p| p.eq_ignore_ascii_case("wipe"));

        let viewport_now = f32::from(window.viewport_size().width);
        let mode = NavDisplayMode::from_width(viewport_now);
        self.pane_open = mode == NavDisplayMode::Expanded
            && (!in_settings(page) || crate::views::settings::settings_fits_open_nav(viewport_now));
        self.action_bar = None;

        if matches!(page, Page::Home | Page::Settings | Page::Gate) {
            self.refresh_gate_callers(cx);
        }
        let locked = self.agent.status().locked;
        if locked && is_data_page(page) && !self.danger_wipe_mode {
            self.bench_after_unlock = page == Page::Bench && param.as_deref() == Some("run");
            self.unlock_view
                .update(cx, |v, cx| v.refresh(true, window, cx));
            cx.notify();
            return;
        }

        match page {
            Page::Timeline => {
                self.timeline_view.update(cx, |v, cx| v.reload(cx));
                let h = self.timeline_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Chat => {
                self.chat_view.update(cx, |v, cx| v.reload(cx));
                let h = self.chat_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Replays => {
                self.replays_view.update(cx, |v, cx| {
                    if param.is_some() {
                        v.set_link(param, cx);
                    } else {
                        v.reload(cx);
                    }
                });
                let h = self.replays_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Bench => {
                let run_now = param.as_deref() == Some("run");
                self.bench_view.update(cx, |v, cx| {
                    if run_now {
                        v.run_benchmark(cx);
                    } else {
                        v.reload(cx);
                    }
                });
                let h = self.bench_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Danger => {
                let wipe = self.danger_wipe_mode;
                self.danger_view
                    .update(cx, |v, cx| v.reload(wipe, window, cx));
                let h = self.danger_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Audit => {
                self.audit_view.update(cx, |v, cx| v.reload(cx));
                let h = self.audit_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Settings => {
                let route = settings_route
                    .unwrap_or_else(|| crate::views::settings_schema::resolve_route(param.as_deref()));
                self.settings_view.update(cx, |v, cx| {
                    v.reload_from_agent(window, cx);
                    v.arrive(route, settings_from_outside, window, cx);
                });
                let h = self.settings_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Shortcuts => {
                self.shortcuts_view.update(cx, |v, cx| v.reload(cx));
                let h = self.shortcuts_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::About => {
                self.about_view.update(cx, |v, cx| v.reload(cx));
            }
            Page::Help => {
                self.help_view.update(cx, |v, cx| v.arrive(param, window, cx));
            }
            Page::Consent => {
                self.consent_view.update(cx, |v, cx| v.reset(cx));
                let h = self.consent_view.read(cx).agree_focus_handle();
                window.focus(&h, cx);
            }
            Page::Player => {
                self.player_view.update(cx, |p, cx| p.on_enter(cx));
                let h = self.player_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Mcp => {
                self.mcp_view.update(cx, |v, cx| v.refresh(cx));
                let h = self.mcp_view.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            Page::Gate => {
                self.gate_main.update(cx, |v, cx| v.reload(cx));
                let h = self.gate_main.read(cx).focus_handle();
                window.focus(&h, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn render_status_bar(
        &self,
        viewport_width: f32,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let st = self.agent.status();
        let now = self.agent.now();
        let conn = self.agent.connection_state();
        let is_offline = matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
        let is_connecting = !is_offline && !self.agent.has_status();
        let state_str = if is_offline {
            friendly_error_text(conn, None)
        } else if is_connecting {
            tr("Connecting to BetterRecall…").to_string()
        } else {
            status_state_parts(&st, now).join("  ·  ")
        };
        let detail = if is_offline || is_connecting {
            String::new()
        } else {
            status_detail_parts(&st, viewport_width).join("  ·  ")
        };
        let status_str = if detail.is_empty() {
            String::new()
        } else {
            format!("·  {detail}")
        };
        let user_paused = is_user_paused(&st);
        let is_locked = st.locked;
        let show_launcher = self.on_show_launcher.clone();
        let call_busy = self.agent_call_busy;

        h_flex()
            .id("main-status-bar")
            .w_full()
            .h(px(41.0))
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(4.0))
            .gap(px(8.0))
            .items_center()
            .bg(t.layer_fill_default)
            .border_t_1()
            .border_color(t.card_stroke_default)
            .child(
                caption(state_str)
                    .text_color(t.text_secondary)
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
            .child(
                caption(status_str)
                    .text_color(t.text_secondary)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        FluentButton::new("status-pause-btn")
                            .disabled(
                                is_offline
                                    || is_connecting
                                    || call_busy
                                    || crate::mock::types::is_panic_paused(&st),
                            )
                            .label(pause_button_label(&st))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.toggle_pause_from_status_bar(user_paused, window, cx);
                            })),
                    )
                    .child(
                        FluentButton::new("status-lock-btn")
                            .disabled(is_offline || is_connecting || (call_busy && !is_locked))
                            .label(if is_locked { tr("Unlock") } else { tr("Lock") })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if is_locked {
                                    this.show_unlock_overlay(window, cx);
                                    return;
                                }
                                this.lock_from_status_bar(window, cx);
                            })),
                    )
                    .child(
                        FluentButton::new("status-search-btn")
                            .label(tr("Search"))
                            .on_click(move |_, window, cx| {
                                show_launcher(window, cx);
                            }),
                    ),
            )
    }
}

impl MainShell {
    fn modal_exit_layer(&self, t: &FluentTheme, reduced: bool) -> impl IntoElement {
        let state = self.modal_exit.clone();
        let smoke = t.smoke_fill_default;
        gpui::canvas(
            move |_, window, cx| {
                crate::fluent::controls::note_return_focus(window, cx);
                let now_modal = crate::fluent::controls::modal_shown(window);
                let (was_modal, start) = state.get();
                let faded = !now_modal && was_modal && crate::fluent::controls::take_faded_out(window);
                let start = if now_modal {
                    None
                } else if was_modal && !reduced && !faded {
                    Some(std::time::Instant::now())
                } else {
                    start
                };
                state.set((now_modal, start));
                start
            },
            move |bounds, start, window, _| {
                let Some(start) = start else { return };
                if let Some(f) = crate::motion::exit_fade(start.elapsed(), reduced) {
                    let mut c = smoke;
                    c.alpha *= f;
                    window.paint_quad(gpui::PaintQuad::new(bounds).background(c));
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

impl Render for MainShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::views::frame_stats::tick(self.active_page, window);
        flush_retired_images(Some(window), cx);
        let had_modal = crate::fluent::controls::modal_shown(window);
        let viewer_open = match self.active_page {
            Page::Timeline => self.timeline_full_window,
            Page::Replays => self.replays_view.read(cx).player_fills_window(cx),
            _ => false,
        };
        let opened = viewer_open && !self.viewer_seen;
        self.viewer_seen = viewer_open;
        crate::fluent::controls::begin_modal_frame(window);
        let has_question =
            self.recovery_open || self.reset_confirm_open || self.border_dialog.is_some() || self.donate_open;
        if has_question {
            crate::fluent::controls::note_dialog();
        }
        if had_modal || has_question || opened {
            window.rerender_retained_views();
        }
        if self.release_window_due {
            cx.defer_in(window, |this, window, cx| this.maybe_open_release_window(window, cx));
        }
        if !window.is_window_hovered() {
            crate::platform::schedule_hover_check(window, cx);
        }
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(1.0);
        let display_mode = NavDisplayMode::from_width(viewport_w);

        let settings_fit = crate::views::settings::settings_fits_open_nav(viewport_w);
        if self.last_display_mode != Some(display_mode) {
            self.last_display_mode = Some(display_mode);
            self.last_settings_fit = Some(settings_fit);
            self.pane_open = match display_mode {
                NavDisplayMode::Expanded => !in_settings(self.active_page) || settings_fit,
                NavDisplayMode::Compact | NavDisplayMode::Minimal => false,
            };
        } else if self.last_settings_fit != Some(settings_fit) {
            self.last_settings_fit = Some(settings_fit);
            if in_settings(self.active_page) && display_mode == NavDisplayMode::Expanded {
                self.pane_open = settings_fit;
            }
        }

        let full_window = (self.active_page == Page::Player && self.player_full_window)
            || (self.active_page == Page::Timeline && self.timeline_full_window);

        let pane_visible =
            !self.show_intro_wizard && self.active_page != Page::Consent && !full_window;
        let show_status_bar = !self.show_intro_wizard
            && !full_window
            && !matches!(self.active_page, Page::Home | Page::Consent);

        let inline_pane_w = if !pane_visible {
            0.0
        } else {
            match display_mode {
                NavDisplayMode::Expanded => {
                    if self.pane_open {
                        OPEN_PANE_LENGTH
                    } else {
                        COMPACT_PANE_LENGTH
                    }
                }
                NavDisplayMode::Compact => COMPACT_PANE_LENGTH,
                NavDisplayMode::Minimal => MINIMAL_CONTENT_INDENT,
            }
        };
        let content_width = (viewport_w - inline_pane_w - 1.0).max(0.0);
        crate::views::settings::set_nav_inset(
            (display_mode == NavDisplayMode::Expanded && self.pane_open && pane_visible).then_some(inline_pane_w),
        );

        let replays_on = crate::views::edition::is_on(
            br_contracts::Feature::InstantReplay,
            &self.agent.settings(),
        );
        let nav_items: Vec<NavItemSpec> = NAV_MENU
            .iter()
            .filter(|(page, ..)| *page != Page::Replays || replays_on)
            .map(|(page, id, label, glyph)| NavItemSpec {
                id,
                label: tr(label),
                glyph,
                selected: !self.show_intro_wizard && self.active_page == *page,
            })
            .collect();
        let footer_item = Some(NavItemSpec {
            id: "settings",
            label: tr("Settings"),
            glyph: SETTINGS,
            selected: !self.show_intro_wizard && in_settings(self.active_page),
        });

        let st = self.agent.status();
        let conn = self.agent.connection_state();
        let is_offline = matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
        let storage_paused = st.paused && st.pause_reason.as_deref() == Some("storage");
        if !storage_paused {
            self.storage_bar_closed = false;
        }
        let show_banners = !self.show_intro_wizard && self.active_page != Page::Consent;
        let win_build = crate::views::edition::build();
        let (storage_title, storage_text) = crate::mock::types::storage_bar_texts(&st);
        let show_storage_bar = storage_paused && !self.storage_bar_closed && show_banners;
        let store_reason = st
            .pause_reason
            .as_deref()
            .filter(|r| matches!(*r, "keylost" | "storeerror" | br_contracts::PAUSE_HISTORY_NEWER) && show_banners && !is_offline)
            .map(str::to_string);
        let key_detail = st.pause_detail.clone();
        let wrong_account = st.wrong_account;
        if store_reason.as_deref() == Some("keylost") {
            if self.recovery_set.is_none() && !self.recovery_asking {
                self.recovery_asking = true;
                let agent = self.agent.clone();
                cx.spawn(async move |weak, cx| {
                    let r = cx.background_spawn(async move { agent.recovery_status_checked() }).await;
                    if r.is_none() {
                        cx.background_executor().timer(std::time::Duration::from_secs(5)).await;
                    }
                    let _ = weak.update(cx, |this, cx| {
                        this.recovery_asking = false;
                        this.recovery_set = r.map(|r| r.set);
                        cx.notify();
                    });
                })
                .detach();
            }
        } else {
            self.recovery_set = None;
        }
        let recovery_set = self.recovery_set;
        if !is_offline {
            self.offline_bar_closed = false;
        }
        if store_reason.as_deref() != Some("storeerror") {
            self.store_bar_closed = false;
        }
        update_closed_warnings(&mut self.closed_warnings, &st.warnings, std::time::Instant::now());
        if st.warnings != self.last_warning_codes {
            self.last_warning_codes = st.warnings.clone();
            if !st.warnings.iter().any(|c| is_text_recognition_warning(c)) {
                self.ocr_models_missing = false;
            }
        }
        let warnings: Vec<WarningBanner> = if show_banners && !is_offline {
            let lite = st.warnings.iter().any(|c| matches!(c.as_str(), "ocr-missing" | "ocr-missing-saving" | "ocr-windows-language-saving"))
                && !crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &self.agent.settings());
            warning_banners(&st.warnings, win_build)
                .into_iter()
                .map(|w| if lite { without_replays(w) } else { w })
                .filter_map(|w| names_banner(w, &st.warnings, &self.agent.settings()))
                .filter(|w| !self.closed_warnings.iter().any(|(c, _)| *c == w.code))
                .chain(fallback_banners(&st.fallbacks))
                .collect()
        } else {
            Vec::new()
        };
        let caller_prompts: Vec<GateCallerPrompt> = if show_banners && !is_offline {
            self.gate_callers
                .pending
                .iter()
                .filter(|p| !self.gate_callers_hidden.contains(&p.id))
                .take(3)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let action_bar = self.action_bar.clone();
        let ocr_retry_busy = self.ocr_retry_busy;
        let ocr_models_missing = self.ocr_models_missing;
        let border_recheck_busy = self.border_recheck_busy;
        let dim_data_page = is_offline && is_data_page(self.active_page);

        let show_unlock = self.is_show_unlock(st.locked);
        if !self.border_dialog_checked
            && show_banners
            && !is_offline
            && !show_unlock
            && !self.recovery_open
            && !self.reset_confirm_open
            && !self.donate_open
            && st.warnings.iter().any(|c| border_switch(c).is_some())
        {
            self.border_dialog_checked = true;
            let hidden = self.agent.settings().ui.notices_hidden;
            if border_dialog_due(&st.warnings, &hidden) {
                self.border_dialog = warning_banners(&st.warnings, win_build)
                    .into_iter()
                    .find(|w| border_switch(&w.code).is_some());
                if self.border_dialog.is_some() {
                    crate::fluent::controls::note_dialog();
                    window.rerender_retained_views();
                }
                let agent = self.agent.clone();
                cx.background_spawn(async move {
                    let _ = hide_notice(&*agent, NOTICE_CAPTURE_BORDER);
                })
                .detach();
            }
        }

        let page_body: gpui::AnyElement = if self.show_intro_wizard {
            self.onboarding_view.clone().into_any_element()
        } else if show_unlock {
            self.unlock_view.clone().into_any_element()
        } else {
            match self.active_page {
                Page::Home => {
                    let entity_nav = cx.entity().downgrade();
                    let entity_unlock = cx.entity().downgrade();
                    let entity_call = cx.entity().downgrade();
                    let entity_donate = cx.entity().downgrade();
                    let entity_news = cx.entity().downgrade();
                    let show_launcher = self.on_show_launcher.clone();
                    let callbacks = HomeCallbacks {
                        on_navigate: Rc::new(move |page, group, window, cx| {
                            let _ = entity_nav.update(cx, |this, cx| {
                                this.navigate(page, group, window, cx);
                            });
                        }),
                        on_show_launcher: show_launcher,
                        on_show_unlock: Rc::new(move |window, cx| {
                            let _ = entity_unlock.update(cx, |this, cx| {
                                this.show_unlock_overlay(window, cx);
                            });
                        }),
                        on_agent_call: Rc::new(move |call, window, cx| {
                            let _ = entity_call.update(cx, |this, cx| {
                                this.run_home_call(call, window, cx);
                            });
                        }),
                        on_show_donate: Rc::new(move |window, cx| {
                            let _ = entity_donate.update(cx, |this, cx| {
                                this.open_donate(false, window, cx);
                            });
                        }),
                        on_whats_new: Rc::new(move |_, cx| {
                            let _ = entity_news.update(cx, |this, cx| {
                                this.open_whats_new(cx);
                            });
                        }),
                    };
                    render_home_page(
                        &self.agent,
                        content_width,
                        self.agent_call_busy,
                        self.home_presence.switches(),
                        callbacks,
                        window,
                        cx,
                    )
                    .into_any_element()
                }
                Page::Timeline => self.timeline_view.clone().into_any_element(),
                Page::Chat => self.chat_view.clone().into_any_element(),
                Page::Replays => self.replays_view.clone().into_any_element(),
                Page::Danger => self.danger_view.clone().into_any_element(),
                Page::Settings
                | Page::Bench
                | Page::Help
                | Page::About
                | Page::Audit
                | Page::Shortcuts => self.settings_view.clone().into_any_element(),
                Page::Consent => self.consent_view.clone().into_any_element(),
                Page::Player => self.player_view.clone().into_any_element(),
                Page::Mcp => self.mcp_view.clone().into_any_element(),
                Page::Gate => self.gate_main.clone().into_any_element(),
            }
        };

        let bar_avail_w = (content_width - 48.0).max(240.0);
        let bench_running = self.bench_running(cx);
        let banner_stack = v_flex()
            .id("content-banners")
            .w_full()
            .min_h_0()
            .scroll_y()
            .track_scroll(&self.banner_scroll)
            .when(bench_running && show_banners, |d| {
                let bar = FluentInfoBar::new(
                    "main-bench-bar",
                    InfoBarSeverity::Warning,
                    "",
                    tr("Capture is paused while BetterRecall tests this PC. It resumes when the test is done. The proposed settings are used only after you apply them."),
                )
                .closable(false)
                .available_width(bar_avail_w)
                .action(
                    tr("Cancel test"),
                    cx.listener(|this, _, _window, cx| this.cancel_bench(cx)),
                );
                d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
            })
            .when_some(self.danger_view.read(cx).panic_ask(), |d, minutes| {
                let danger = self.danger_view.clone();
                let bar = FluentInfoBar::new(
                    "main-panic-bar",
                    InfoBarSeverity::Warning,
                    tr("BetterRecall is locked"),
                    trf("Delete the last {0} minutes as well? Nothing is deleted if you do not answer within 10 seconds.", &[&minutes]),
                )
                .closable(false)
                .available_width(bar_avail_w)
                .action(tr("Delete"), move |_, window, cx| {
                    danger.update(cx, |v, cx| v.run_panic(window, cx));
                });
                d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
            })
            .when_some(
                self.bench_view
                    .read(cx)
                    .download_text()
                    .filter(|_| show_banners && self.active_page != Page::Bench),
                |d, text| {
                    let bar = FluentInfoBar::new("main-bench-download-bar", InfoBarSeverity::Informational, "", text)
                        .closable(false)
                        .available_width(bar_avail_w)
                        .action(
                            tr("Cancel"),
                            cx.listener(|this, _, _window, cx| this.cancel_bench(cx)),
                        );
                    d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
                },
            )
            .when_some(
                self.bench_view
                    .read(cx)
                    .download_error()
                    .filter(|_| show_banners && self.active_page != Page::Bench),
                |d, text| {
                    let bar = FluentInfoBar::new("main-bench-download-failed-bar", InfoBarSeverity::Error, "", text)
                        .closable(true)
                        .available_width(bar_avail_w)
                        .on_close(cx.listener(|this, _, _window, cx| {
                            this.bench_view.update(cx, |v, cx| v.dismiss_download_error(cx));
                        }));
                    d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
                },
            )
            .when(is_offline && show_banners && !self.offline_bar_closed, |d| {
                let title = friendly_error_text(conn, None);
                let msg = if conn == AgentErrorKind::NotRunning {
                    tr("Start BetterRecall to resume capturing and searching.")
                } else {
                    tr("BetterRecall on this pipe did not match the installed binary.")
                };
                let mut bar = FluentInfoBar::new(
                    "main-offline-bar",
                    InfoBarSeverity::Warning,
                    title,
                    msg,
                )
                .closable(true)
                .available_width(bar_avail_w)
                .on_close(cx.listener(|this, _, _window, cx| {
                    this.offline_bar_closed = true;
                    cx.notify();
                }));
                if conn == AgentErrorKind::NotRunning
                    && let Some(exe_dir) = self.agent.ui_exe_dir()
                    && !start::is_starting()
                {
                    bar = bar.action(
                        tr("Start BetterRecall"),
                        cx.listener(move |this, _, _, cx| {
                            start::start(
                                &this.agent,
                                exe_dir.clone(),
                                |this: &mut Self| {
                                    this.action_bar = Some((
                                        InfoBarSeverity::Warning,
                                        tr("Could not start BetterRecall.").to_string(),
                                    ));
                                },
                                cx,
                            );
                        }),
                    );
                }
                d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
            })
            .when_some(
                st.update_offer
                    .clone()
                    .filter(|o| show_banners && self.update_bar_closed.as_ref() != Some(o)),
                |d, offer| {
                    let (severity, title, text) = update_bar_texts(&offer);
                    let bar = FluentInfoBar::new("main-update-bar", severity, title, text)
                    .closable(true)
                    .available_width(bar_avail_w)
                    .action(
                        tr("Open update"),
                        cx.listener(|this, _, window, cx| {
                            this.navigate(Page::About, None, window, cx);
                        }),
                    )
                    .on_close(cx.listener(move |this, _, _window, cx| {
                        this.update_bar_closed = Some(offer.clone());
                        cx.notify();
                    }));
                    d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
                },
            )
            .when_some(store_reason.filter(|_| !self.store_bar_closed), |d, reason| {
                let lost = reason == "keylost";
                let newer = reason == br_contracts::PAUSE_HISTORY_NEWER;
                let (title, message) = if newer {
                    newer_history_texts(key_detail.as_deref())
                } else {
                    key_lost_texts(lost, wrong_account, key_detail.as_deref(), recovery_set)
                };
                let mut bar = FluentInfoBar::new(
                    "main-store-bar",
                    if lost || newer { InfoBarSeverity::Error } else { InfoBarSeverity::Warning },
                    title,
                    message,
                )
                .closable(!lost && !newer)
                .available_width(bar_avail_w)
                .on_close(cx.listener(|this, _, _window, cx| {
                    this.store_bar_closed = true;
                    cx.notify();
                }));
                if newer {
                    let (label, page, section) = if key_detail.as_deref() == Some(br_contracts::HISTORY_UNREADABLE) {
                        (tr("Restore a backup"), Page::Settings, Some("backup"))
                    } else {
                        (tr("Update"), Page::About, None)
                    };
                    bar = bar
                        .action(
                            label,
                            cx.listener(move |this, _, window, cx| {
                                this.navigate(page, section.map(str::to_string), window, cx);
                            }),
                        )
                        .secondary_action(
                            tr("Delete everything"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(Page::Danger, None, window, cx);
                            }),
                        );
                } else if lost && recovery_set == Some(true) {
                    bar = bar.action(
                        tr("Use a recovery code"),
                        cx.listener(|this, _, window, cx| {
                            this.recovery_error = None;
                            this.recovery_input.update(cx, |i, cx| {
                                i.set_value(String::new(), window, cx);
                                i.focus(window, cx);
                            });
                            this.recovery_open = true;
                            cx.notify();
                        }),
                    );
                } else if lost && !wrong_account {
                    bar = bar.action(
                        tr("Open Danger zone"),
                        cx.listener(|this, _, window, cx| {
                            this.navigate(Page::Danger, None, window, cx);
                        }),
                    );
                }
                d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
            })
            .when(!caller_prompts.is_empty(), |d| {
                d.children(caller_prompts.into_iter().enumerate().map(|(idx, p)| {
                    let (title, message) = gate_caller_banner_text(&p);
                    let mut bar = FluentInfoBar::new(
                        ("main-gate-caller-bar", idx),
                        InfoBarSeverity::Warning,
                        title,
                        message,
                    )
                    .closable(true)
                    .available_width(bar_avail_w);
                    let hide_id = p.id.clone();
                    bar = bar.on_close(cx.listener(move |this, _, _window, cx| {
                        if !this.gate_callers_hidden.contains(&hide_id) {
                            this.gate_callers_hidden.push(hide_id.clone());
                        }
                        cx.notify();
                    }));
                    for (n, answer) in gate_caller_answers(&p).into_iter().enumerate() {
                        let id = p.id.clone();
                        let on = cx.listener(move |this, _, window, cx| {
                            this.answer_gate_caller(id.clone(), answer, window, cx);
                        });
                        let label = gate_caller_answer_label(answer);
                        bar = match n {
                            0 => bar.action(label, on),
                            1 => bar.secondary_action(label, on),
                            _ => bar.more_action(label, on),
                        };
                    }
                    div().pb(px(9.0)).px(px(24.0)).child(bar)
                }))
            })
            .when(!warnings.is_empty(), |d| {
                d.children(warnings.into_iter().enumerate().map(|(idx, w)| {
                    let code = w.code.clone();
                    let mut bar = FluentInfoBar::new(
                        ("main-warning-bar", idx),
                        w.severity,
                        w.title,
                        w.message,
                    )
                    .closable(w.closable)
                    .available_width(bar_avail_w)
                    .on_close(cx.listener(move |this, _, _window, cx| {
                        if code == "fallback:restore-unread" {
                            let agent = this.agent.clone();
                            cx.background_spawn(async move { agent.backup(&crate::mock::BackupCall::Seen).map(drop) }).detach();
                        }
                        if code == "key-protection-dpapi" {
                            let agent = this.agent.clone();
                            cx.background_spawn(async move { agent.notice_dismiss("key-protection-dpapi") })
                                .detach();
                        } else if code.starts_with("fallback:amd-") {
                            let agent = this.agent.clone();
                            cx.background_spawn(async move { agent.notice_dismiss("amd-off") }).detach();
                        } else if code == "fallback:shortage" || code == "fallback:hardware-moved" {
                            let agent = this.agent.clone();
                            let id = if code == "fallback:shortage" { "shortage" } else { "hardware-moved" };
                            cx.background_spawn(async move { agent.notice_dismiss(id) }).detach();
                        } else if code == BYPASS_REPLACED {
                            let agent = this.agent.clone();
                            cx.background_spawn(async move { agent.notice_dismiss(BYPASS_REPLACED) }).detach();
                        } else if code.starts_with("privacy-restored:")
                            || code == "privacy-tampered"
                            || code.starts_with("privacy-tampered:")
                        {
                            let agent = this.agent.clone();
                            cx.background_spawn(async move { agent.notice_dismiss("privacy-restored") })
                                .detach();
                        }
                        this.closed_warnings.push((code.clone(), std::time::Instant::now()));
                        cx.notify();
                    }));
                    if w.code == "os-integrity" {
                        bar = bar
                            .action(
                                tr("Open OS Integrity"),
                                cx.listener(|this, _, window, cx| {
                                    this.navigate(
                                        Page::Settings,
                                        Some("osIntegrity".to_string()),
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .secondary_action(
                                tr("Ignore all"),
                                cx.listener(|this, _, window, cx| {
                                    this.run_agent_call(
                                        |agent| agent.os_integrity_ignore_all().map(|_| ()),
                                        |this, res, window, cx| match res {
                                            Ok(()) => {}
                                            Err(e) if e.kind == AgentErrorKind::Locked => {
                                                this.show_unlock_overlay(window, cx);
                                            }
                                            Err(e) => {
                                                this.action_bar = Some((
                                                    InfoBarSeverity::Error,
                                                    friendly_error_text(e.kind, Some(&e.message)),
                                                ));
                                            }
                                        },
                                        window,
                                        cx,
                                    );
                                }),
                            );
                    }
                    let border = border_actions(&w.code, win_build);
                    if border.check_again {
                        let check_label = if border_recheck_busy { tr("Checking…") } else { tr("Check again") };
                        let check = cx.listener(|this, _, _window, cx| this.recheck_capture_border(true, cx));
                        bar = match border.open_settings {
                            Some(uri) => bar
                                .action(
                                    tr("Open Windows settings"),
                                    cx.listener(move |this, _, _window, cx| this.open_windows_settings(uri, cx)),
                                )
                                .secondary_action(check_label, check),
                            None => bar.action(check_label, check),
                        };
                    }
                    if w.code == "replay-text-behind" {
                        bar = bar.action(
                            tr("Performance settings"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(Page::Settings, Some("performance".to_string()), window, cx);
                            }),
                        );
                    }
                    if w.code == BYPASS_REPLACED {
                        bar = bar.action(
                            tr("Open settings"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(Page::Settings, Some("security.bypass".to_string()), window, cx);
                            }),
                        );
                    }
                    if w.code == "tpm-key-at-risk" {
                        bar = bar.action(
                            tr("Protect with a passphrase now"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(Page::Settings, Some("security".to_string()), window, cx);
                                this.settings_view
                                    .update(cx, |v, cx| v.open_passphrase_rescue(window, cx));
                            }),
                        );
                    }
                    let opens = match w.code.as_str() {
                        "fallback:no-unlock-password" => Some((tr("Set a password"), "security")),
                        "fallback:backup-failed" | "fallback:restore-unread" => Some((tr("Open Backup"), "backup")),
                        "fallback:recovery-code" => Some((tr("Create a recovery code"), "security")),
                        "fallback:restored-rules" => Some((tr("Open Recall Gate"), "gate")),
                        "fallback:shortage" => Some((tr("Open Models"), "models")),
                        "fallback:hardware-moved" => Some((tr("Open settings"), "performance")),
                        c if c.starts_with("fallback:device-") => Some((tr("Open settings"), "performance")),
                        _ => None,
                    };
                    if let Some((label, group)) = opens {
                        bar = bar.action(
                            label,
                            cx.listener(move |this, _, window, cx| {
                                this.navigate(Page::Settings, Some(group.to_string()), window, cx);
                            }),
                        );
                    }
                    let noted = match w.code.as_str() {
                        "fallback:no-unlock-password" => Some(crate::mock::BackupCall::PasswordNoted),
                        "fallback:restored-rules" => Some(crate::mock::BackupCall::RulesNoted),
                        "fallback:recovery-code" => Some(crate::mock::BackupCall::RecoveryNoted),
                        "fallback:restore-unread" => Some(crate::mock::BackupCall::Seen),
                        _ => None,
                    };
                    if let Some(call) = noted {
                        bar = bar.secondary_action(
                            tr("Dismiss"),
                            cx.listener(move |this, _, _window, cx| {
                                let (agent, call) = (this.agent.clone(), call.clone());
                                cx.background_spawn(async move {
                                    let _ = agent.backup(&call);
                                })
                                .detach();
                            }),
                        );
                    }
                    if w.code.starts_with("fallback:amd-") {
                        bar = bar.action(
                            tr("Try again"),
                            cx.listener(|this, _, window, cx| {
                                this.run_agent_call(
                                    |agent| agent.retry_amd(),
                                    |this, res, _, _| {
                                        if let Err(e) = res {
                                            this.action_bar = Some((InfoBarSeverity::Error, friendly_error_text(e.kind, Some(&e.message))));
                                        }
                                    },
                                    window,
                                    cx,
                                );
                            }),
                        );
                    }
                    if w.code.starts_with("ocr-missing") || w.code == br_contracts::FILTER_MODEL_MISSING {
                        bar = bar.action(
                            tr("Open Models"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(Page::Settings, Some("models".to_string()), window, cx);
                            }),
                        );
                    }
                    if w.code == "ner-unavailable" {
                        bar = if names_model_installed(&self.agent.models_list()) {
                            bar.action(
                                if ocr_retry_busy { tr("Retrying...") } else { tr("Retry") },
                                cx.listener(|this, _, _window, cx| this.retry_text_recognition(cx)),
                            )
                        } else {
                            bar.action(
                                tr("Open Models"),
                                cx.listener(|this, _, window, cx| {
                                    this.navigate(Page::Settings, Some("models".to_string()), window, cx);
                                }),
                            )
                        };
                        bar = bar.secondary_action(tr("Ignore"), cx.listener(|this, _, _, cx| this.ignore_readable_names(cx)));
                    }
                    if w.code.starts_with("ocr-windows-language") {
                        bar = bar.action(
                            tr("Text recognition"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(Page::Settings, Some("ocr".to_string()), window, cx);
                            }),
                        );
                    }
                    if is_text_recognition_warning(&w.code) {
                        bar = bar.action(
                            if ocr_retry_busy { tr("Retrying...") } else { tr("Retry") },
                            cx.listener(|this, _, _window, cx| this.retry_text_recognition(cx)),
                        );
                        if ocr_models_missing {
                            bar = bar.secondary_action(
                                tr("Open Models"),
                                cx.listener(|this, _, window, cx| {
                                    this.navigate(
                                        Page::Settings,
                                        Some("models".to_string()),
                                        window,
                                        cx,
                                    );
                                }),
                            );
                        }
                    }
                    if w.can_reset {
                        bar = bar.action(
                            tr("Reset settings"),
                            cx.listener(|this, _, _window, cx| {
                                this.reset_confirm_open = true;
                                cx.notify();
                            }),
                        );
                    }
                    div().pb(px(9.0)).px(px(24.0)).child(bar)
                }))
            })
            .when(
                show_banners
                    && !show_unlock
                    && crate::views::reindex::reindex_prompt_visible(
                        st.reindex.as_ref(),
                        self.reindex_dismissed,
                    ),
                |d| {
                    let msg = st
                        .reindex
                        .as_ref()
                        .map(crate::views::reindex::reindex_prompt_message)
                        .unwrap_or_default();
                    let bar = FluentInfoBar::new(
                        "main-reindex-bar",
                        InfoBarSeverity::Informational,
                        tr("Newer models are installed"),
                        msg,
                    )
                    .closable(false)
                    .available_width(bar_avail_w)
                    .action(
                        tr("Update now"),
                        cx.listener(|this, _, _window, cx| {
                            let agent = this.agent.clone();
                            cx.spawn(async move |weak, cx| {
                                let res = cx
                                    .background_spawn(async move { agent.reindex_start() })
                                    .await;
                                let _ = weak.update(cx, |this, cx| {
                                    if let Err(e) = res {
                                        this.action_bar = Some((InfoBarSeverity::Error, e.message));
                                    }
                                    cx.notify();
                                });
                            })
                            .detach();
                        }),
                    )
                    .secondary_action(
                        tr("Later"),
                        cx.listener(|this, _, _window, cx| {
                            this.reindex_dismissed = true;
                            cx.notify();
                        }),
                    );
                    d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
                },
            )
            .when(
                self.active_page == Page::Home && show_banners && !show_unlock,
                |d| {
                    let entity_dismiss = cx.entity().downgrade();
                    let entity_nav = cx.entity().downgrade();
                    d.children(
                        home_banners(
                            &self.agent,
                            self.home_error.as_deref(),
                            Rc::new(move |_window, cx| {
                                let _ = entity_dismiss.update(cx, |this, cx| {
                                    this.home_error = None;
                                    cx.notify();
                                });
                            }),
                            Rc::new(move |page, group, window, cx| {
                                let _ = entity_nav.update(cx, |this, cx| {
                                    this.navigate(page, group, window, cx);
                                });
                            }),
                            bar_avail_w,
                        )
                        .into_iter()
                        .map(|bar| div().pb(px(9.0)).px(px(24.0)).child(bar)),
                    )
                },
            )
            .when(
                self.bench_offer.is_some() && self.active_page == Page::Home && show_banners && !show_unlock,
                |d| {
                    let bar = FluentInfoBar::new(
                        "home-bench-offer",
                        InfoBarSeverity::Informational,
                        "",
                        tr("Run a test so BetterRecall can pick the fastest settings for this PC."),
                    )
                    .closable(true)
                    .available_width(bar_avail_w)
                    .on_close(cx.listener(|this, _, _window, cx| this.hide_bench_offer(cx)))
                    .action(
                        tr("Run the test"),
                        cx.listener(|this, _, window, cx| {
                            this.hide_bench_offer(cx);
                            this.navigate(Page::Bench, None, window, cx);
                            if this.agent.status().locked {
                                this.bench_after_unlock = true;
                            } else {
                                this.bench_view.update(cx, |v, cx| v.run_benchmark(cx));
                            }
                        }),
                    );
                    d.child(div().pb(px(9.0)).px(px(24.0)).child(bar))
                },
            )
            .when(show_storage_bar, |d| {
                d.child(
                    div().pb(px(9.0)).px(px(24.0)).child(
                        FluentInfoBar::new(
                            "main-storage-bar",
                            InfoBarSeverity::Warning,
                            storage_title,
                            storage_text,
                        )
                        .closable(true)
                        .available_width(bar_avail_w)
                        .action(
                            tr("Storage settings"),
                            cx.listener(|this, _, window, cx| {
                                this.navigate(
                                    Page::Settings,
                                    Some("storage".to_string()),
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .on_close(cx.listener(|this, _, _window, cx| {
                            this.storage_bar_closed = true;
                            cx.notify();
                        })),
                    ),
                )
            })
            .when_some(action_bar, |d, (sev, msg)| {
                d.child(
                    div().pb(px(9.0)).px(px(24.0)).child(
                        FluentInfoBar::new("main-action-bar", sev, "", msg)
                            .closable(true)
                            .available_width(bar_avail_w)
                            .on_close(cx.listener(|this, _, _window, cx| {
                                this.action_bar = None;
                                cx.notify();
                            })),
                    ),
                )
            });
        let bench_question = bench_question_shown(
            self.bench_view.read(cx).asks_to_download(),
            st.locked || show_unlock,
            self.recovery_open || self.reset_confirm_open || self.border_dialog.is_some(),
        )
        .then(|| self.bench_view.update(cx, |v, cx| v.render_prep_dialog(&t, cx)))
        .flatten();
        let donate = self.donate_open
            && bench_question.is_none()
            && !self.show_intro_wizard
            && !show_unlock
            && !self.recovery_open
            && !self.reset_confirm_open
            && self.border_dialog.is_none();
        let shell_settings = self.agent.settings();
        let dev_mode_active = br_contracts::developer::active_with(
            shell_settings.developer.mode,
            self.dev_machine_flag.is_present(),
        );
        let dev_banner = dev_mode_banner_state(dev_mode_active, st.developer_mode_used);
        let fake_banner = fake_inference_banner_visible(
            dev_mode_active,
            shell_settings.inference.fake,
            br_core::install_integrity::is_release_build(),
        );
        let bypass_banner = if is_offline {
            None
        } else {
            crate::views::bypass::banner_message(&st.bypass, &st.bypass_programs, self.agent.now())
        };
        let folded = self.banners_folded;
        let page_area = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .relative()
            .child(
                div()
                    .size_full()
                    .when(dim_data_page, |d| d.opacity(0.5))
                    .child(page_body),
            )
            .when(donate, |d| {
                if !self.donate_focus.contains(window) {
                    window.focus(&self.donate_focus.buttons.1, cx);
                }
                d.child(self.render_donate(&t, cx))
            })
            .when_some(bench_question, |d, q| d.child(q))
            .child({
                let shell = cx.entity().downgrade();
                gpui::canvas(
                    move |bounds, window, cx| {
                        let dialog = crate::fluent::controls::question_shown(window);
                        let fold = fold_banners(dialog, folded, f32::from(bounds.size.height));
                        if fold != folded {
                            window.defer(cx, move |_, cx| {
                                let _ = shell.update(cx, |this, cx| {
                                    this.banners_folded = fold;
                                    cx.notify();
                                });
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
            });
        let content_host = v_flex()
            .id("content-host")
            .size_full()
            .min_w_0()
            .min_h_0()
            .when(dev_banner != DevModeBanner::None, |d| {
                let bar = match dev_banner {
                    DevModeBanner::Active => FluentInfoBar::new(
                        "main-dev-mode-bar",
                        InfoBarSeverity::Error,
                        "",
                        tr("Developer Mode is on. Unlock password and Windows Hello are off. Security, privacy and integrity are not guaranteed."),
                    ),
                    DevModeBanner::Tainted => FluentInfoBar::new(
                        "main-dev-mode-used-bar",
                        InfoBarSeverity::Warning,
                        "",
                        tr("Developer Mode was used on this PC. Security, privacy and integrity are not guaranteed until you delete all data and reinstall."),
                    ),
                    DevModeBanner::None => unreachable!(),
                };
                d.child(
                    div()
                        .pt(px(9.0))
                        .px(px(24.0))
                        .flex_shrink_0()
                        .when(folded, |d| d.pt(px(0.0)).h_0().overflow_hidden())
                        .child(bar.closable(false).available_width(bar_avail_w)),
                )
            })
            .when_some(bypass_banner, |d, text| {
                d.child(
                    div()
                        .pt(px(9.0))
                        .px(px(24.0))
                        .flex_shrink_0()
                        .when(folded, |d| d.pt(px(0.0)).h_0().overflow_hidden())
                        .child(
                            FluentInfoBar::new(
                                "main-bypass-bar",
                                InfoBarSeverity::Error,
                                tr("BetterRecall runs without asking"),
                                text,
                            )
                            .closable(false)
                            .available_width(bar_avail_w)
                            .action(
                                tr("Ask again now"),
                                cx.listener(|this, _, _, cx| this.end_bypass(cx)),
                            )
                            .secondary_action(
                                tr("Open settings"),
                                cx.listener(|this, _, window, cx| {
                                    this.navigate(Page::Settings, Some("security.bypass".to_string()), window, cx);
                                }),
                            ),
                        ),
                )
            })
            .when(fake_banner, |d| {
                d.child(
                    div()
                        .pt(px(9.0))
                        .px(px(24.0))
                        .flex_shrink_0()
                        .when(folded, |d| d.pt(px(0.0)).h_0().overflow_hidden())
                        .child(
                            FluentInfoBar::new(
                                "main-fake-inference-bar",
                                InfoBarSeverity::Warning,
                                "",
                                tr("Fake inference is on. New captures get placeholder results."),
                            )
                            .closable(false)
                            .available_width(bar_avail_w),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col_reverse()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .child(
                        v_flex()
                            .relative()
                            .w_full()
                            .flex_shrink_0()
                            .max_h(px(banner_stack_max_h(f32::from(window.viewport_size().height))))
                            .when(folded, |d| d.max_h(px(0.0)).overflow_hidden())
                            .tab_group()
                            .child(banner_stack),
                    )
                    .child(page_area),
            )
            .when(show_status_bar, |d| {
                d.child(
                    div()
                        .relative()
                        .w_full()
                        .flex_shrink_0()
                        .child(self.render_status_bar(content_width, &t, cx)),
                )
            });

        let entity_select = cx.entity().downgrade();
        let entity_toggle = cx.entity().downgrade();

        let nav_view = FluentNavigationView::new(
            display_mode,
            pane_visible,
            self.pane_open,
            nav_items,
            footer_item,
            content_host,
        )
        .toggle_focus(self.nav_toggle_focus.clone(), false)
        .on_select(move |id, window, cx| {
            if let Some(page) = Page::from_nav_id(id) {
                let _ = entity_select.update(cx, |this, cx| {
                    this.navigate(page, None, window, cx);
                });
            }
        })
        .on_toggle_pane(move |_, _window, cx| {
            let _ = entity_toggle.update(cx, |this, cx| {
                this.pane_open = !this.pane_open;
                cx.notify();
            });
        });

        if (self.reset_confirm_open || self.border_dialog.is_some())
            && !self.recovery_open
            && !self.modal_buttons.0.is_focused(window)
            && !self.modal_buttons.1.is_focused(window)
        {
            window.focus(&self.modal_buttons.0, cx);
        }

        v_flex()
            .id("shell-root")
            .font(crate::i18n::ui_font())
            .relative()
            .track_focus(&self.focus_handle)
            .on_mouse_move(|_, _, cx| crate::presence::input(cx))
            .on_scroll_wheel(|_, _, cx| crate::presence::input(cx))
            .capture_any_mouse_down(|_, _, cx| crate::presence::input(cx))
            .size_full()
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .child(FluentTitleBar::new("BetterRecall"))
            .child(nav_view)
            .child(self.modal_exit_layer(&t, crate::motion::is_reduced(cx)))
            .when(self.recovery_open, |d| {
                d.child(self.render_recovery_dialog(&t, window, cx))
            })
            .when_some(self.border_dialog.clone(), |d, b| {
                d.child(self.render_border_dialog(&t, b, win_build, cx))
            })
            .when_some(
                self.home_presence.render(
                    "home-presence-dlg",
                    "home-presence-box",
                    |v: &mut Self| &mut v.home_presence,
                    self.agent.clone(),
                    Self::home_presence_done,
                    &t,
                    window,
                    cx,
                ),
                |d, dlg| d.child(dlg),
            )
            .when_some(
                self.caller_presence.render(
                    "gate-caller-presence-dlg",
                    "gate-caller-presence-box",
                    |v: &mut Self| &mut v.caller_presence,
                    self.agent.clone(),
                    Self::caller_presence_done,
                    &t,
                    window,
                    cx,
                ),
                |d, dlg| d.child(dlg),
            )
            .children(self.bypass_view.update(cx, |v, cx| v.render_dialogs(&t, window, cx)))
            .children(self.program_access_view.update(cx, |v, cx| v.render_dialogs(&t, window, cx)))
            .when(self.reset_confirm_open, |d| {
                d.child(crate::fluent::controls::over_window(crate::motion::fade_in(
                    self.modal_keys(
                        div().id("shell-reset-backdrop"),
                        true,
                        |this, window, cx| {
                            this.reset_confirm_open = false;
                            this.maybe_show_deferred_donate(window, cx);
                            cx.notify();
                        },
                        cx,
                    )
                        .absolute()
                        .inset_0()
                        .child(crate::fluent::controls::window_smoke(&t))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(crate::motion::rise_in(
                            fluent_card(&t)
                                .bg(t.solid_bg_tertiary)
                                .w(px(420.0))
                                .p(px(20.0))
                                .child(
                                    v_flex()
                                        .w_full()
                                        .gap(px(12.0))
                                        .child(
                                            subtitle(tr("Reset settings"))
                                                .text_color(t.text_primary),
                                        )
                                        .child(
                                            body(tr("Reset all settings to their defaults?"))
                                                .text_color(t.text_secondary),
                                        )
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .justify_end()
                                                .gap(px(8.0))
                                                .child(
                                                    FluentButton::new("reset-cancel-btn")
                                                        .label(tr("Cancel"))
                                                        .focus_handle(self.modal_buttons.0.clone())
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.reset_confirm_open = false;
                                                            this.maybe_show_deferred_donate(window, cx);
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(
                                                    FluentButton::new("reset-confirm-btn")
                                                        .accent()
                                                        .label(tr("Reset"))
                                                        .focus_handle(self.modal_buttons.1.clone())
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.reset_confirm_open = false;
                                                            this.maybe_show_deferred_donate(window, cx);
                                                            let agent = this.agent.clone();
                                                            cx.spawn(async move |weak, cx| {
                                                                let res = cx
                                                                    .background_spawn(async move {
                                                                        agent.reset_settings()
                                                                    })
                                                                    .await;
                                                                let _ = weak.update(cx, |this, cx| {
                                                                    if let Err(e) = res {
                                                                        this.action_bar = Some((
                                                                            InfoBarSeverity::Warning,
                                                                            e.message,
                                                                        ));
                                                                    }
                                                                    cx.notify();
                                                                });
                                                            })
                                                            .detach();
                                                        })),
                                                ),
                                        ),
                                ),
                            "shell-reset-card-enter",
                            crate::motion::DIALOG_ENTER_DY,
                            crate::motion::NORMAL,
                            0.0,
                        )),
                    "shell-reset-enter",
                    crate::motion::NORMAL,
                )))
            })
    }
}

impl MainShell {
    fn modal_keys(
        &self,
        el: gpui::Stateful<gpui::Div>,
        two_buttons: bool,
        on_escape: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let el = el.on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                on_escape(this, window, cx);
                cx.stop_propagation();
            }
        }));
        let tab = cx.entity().downgrade();
        crate::fluent::controls::trap_tab(el, cx, move |_back, window, cx| {
            let _ = tab.update(cx, |this, cx| {
                let next = if two_buttons && this.modal_buttons.0.is_focused(window) {
                    this.modal_buttons.1.clone()
                } else {
                    this.modal_buttons.0.clone()
                };
                window.focus(&next, cx);
            });
        })
    }

    fn render_border_dialog(
        &self,
        t: &FluentTheme,
        b: WarningBanner,
        build: u32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let open = border_actions(&b.code, build).open_settings;
        let mut buttons = h_flex().w_full().justify_end().gap(px(8.0)).child(
            FluentButton::new("border-not-now-btn")
                .label(tr("Not now"))
                .focus_handle(self.modal_buttons.0.clone())
                .on_click(cx.listener(|this, _, window, cx| this.close_border_dialog(window, cx))),
        );
        if let Some(uri) = open {
            buttons = buttons.child(
                FluentButton::new("border-open-settings-btn")
                    .accent()
                    .label(tr("Open Windows settings"))
                    .focus_handle(self.modal_buttons.1.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_windows_settings(uri, cx);
                        this.close_border_dialog(window, cx);
                    })),
            );
        }
        crate::fluent::controls::over_window(crate::motion::fade_in(
            self.modal_keys(
                div().id("shell-border-backdrop"),
                open.is_some(),
                |this, window, cx| this.close_border_dialog(window, cx),
                cx,
            )
                .absolute()
                .inset_0()
                .child(crate::fluent::controls::window_smoke(t))
                .flex()
                .items_center()
                .justify_center()
                .child(crate::motion::rise_in(
                    fluent_card(t).bg(t.solid_bg_tertiary).w(px(480.0)).p(px(20.0)).child(
                        v_flex()
                            .w_full()
                            .gap(px(12.0))
                            .child(subtitle(b.title).text_color(t.text_primary))
                            .child(body(b.message).text_color(t.text_secondary))
                            .child(buttons),
                    ),
                    "shell-border-card-enter",
                    crate::motion::DIALOG_ENTER_DY,
                    crate::motion::NORMAL,
                    0.0,
                )),
            "shell-border-enter",
            crate::motion::NORMAL,
        ))
    }

    fn render_recovery_dialog(
        &self,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let backdrop = div()
            .id("shell-recovery-backdrop")
            .absolute()
            .inset_0()
            .child(crate::fluent::controls::window_smoke(t))
            .flex()
            .items_center()
            .justify_center()
            .child(crate::motion::rise_in(
                fluent_card(t).bg(t.solid_bg_tertiary).w(px(460.0)).p(px(20.0)).child(
                    v_flex()
                        .w_full()
                        .gap(px(12.0))
                        .child(subtitle(tr("Use a recovery code")).text_color(t.text_primary))
                        .child(
                            body(tr("Type the recovery code you saved. BetterRecall opens your history with it and protects the key again on this PC."))
                                .text_color(t.text_secondary),
                        )
                        .child(render_fluent_text_box(
                            "shell-recovery-box",
                            &self.recovery_input,
                            self.agent_call_busy,
                            false,
                            None,
                            window,
                            cx,
                        ))
                        .when_some(self.recovery_error.clone(), |col, e| {
                            col.child(caption(e).text_color(t.system_critical))
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    FluentButton::new("recovery-cancel-btn")
                                        .label(tr("Cancel"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.recovery_input.update(cx, |i, cx| {
                                                i.set_value(String::new(), window, cx)
                                            });
                                            this.recovery_open = false;
                                            this.maybe_show_deferred_donate(window, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    FluentButton::new("recovery-unlock-btn")
                                        .accent()
                                        .label(tr("Open history"))
                                        .disabled(self.agent_call_busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let code = this.recovery_input.read(cx).value().to_string();
                                            if code.trim().is_empty() || this.agent_call_busy {
                                                return;
                                            }
                                            this.agent_call_busy = true;
                                            let agent = this.agent.clone();
                                            cx.spawn_in(window, async move |weak, cx| {
                                                let res = cx
                                                    .background_spawn(async move {
                                                        agent.recovery_unlock(&code)
                                                    })
                                                    .await;
                                                let _ = weak.update_in(cx, |this, window, cx| {
                                                    this.agent_call_busy = false;
                                                    match res {
                                                        Ok(()) => {
                                                            this.recovery_input.update(cx, |i, cx| {
                                                                i.set_value(String::new(), window, cx)
                                                            });
                                                            this.recovery_open = false;
                                                            this.recovery_set = None;
                                                            this.action_bar = Some((
                                                                InfoBarSeverity::Success,
                                                                tr("Your history is open again.").to_string(),
                                                            ));
                                                            this.maybe_show_deferred_donate(window, cx);
                                                        }
                                                        Err(e) => {
                                                            this.recovery_error = Some(e.message);
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            })
                                            .detach();
                                        })),
                                ),
                        ),
                ),
                "shell-recovery-card-enter",
                crate::motion::DIALOG_ENTER_DY,
                crate::motion::NORMAL,
                0.0,
            ));
        let backdrop = crate::fluent::controls::dialog_focus_trap(backdrop, "shell-recovery-backdrop");
        crate::fluent::controls::over_window(crate::motion::fade_in(backdrop, "shell-recovery-enter", crate::motion::NORMAL))
    }
}

fn newer_history_texts(detail: Option<&str>) -> (String, String) {
    if detail == Some(br_contracts::HISTORY_UNREADABLE) {
        return (
            tr("The version of this history can't be read").to_string(),
            tr("The history is damaged. Capture is paused, and nothing in the history is changed or deleted. An update does not help. Restore a backup, or delete everything to start over.").to_string(),
        );
    }
    (
        tr("This history was made by a newer version of BetterRecall").to_string(),
        tr("Capture is paused, and nothing in the history is changed or deleted. Update BetterRecall to use it again, or delete everything to start over.").to_string(),
    )
}

fn key_lost_texts(
    lost: bool,
    wrong_account: bool,
    detail: Option<&str>,
    recovery_set: Option<bool>,
) -> (String, String) {
    if !lost {
        if let Some(mb) = detail.and_then(|d| d.strip_prefix("no-space:")) {
            return (
                tr("Storage could not be opened").to_string(),
                trf("There is not enough free disk space. Capture is paused. Free up at least {0} MB; BetterRecall tries again every 30 seconds.", &[&mb]),
            );
        }
        return (
            tr("Storage could not be opened").to_string(),
            tr("Capture is paused. BetterRecall tries again every 30 seconds. If this stays, check the log in the logs folder.").to_string(),
        );
    }
    if wrong_account {
        return (
            tr("This history belongs to another Windows account").to_string(),
            tr("This BetterRecall data belongs to another Windows account. Sign in to that account to open it.").to_string(),
        );
    }
    let mut msg = detail
        .filter(|d| !d.trim().is_empty())
        .map(|d| format!("{} ", d.trim()))
        .unwrap_or_default();
    msg.push_str(match recovery_set {
        Some(true) => tr("Use your recovery code to open it, or delete everything in Danger zone to start over."),
        Some(false) => tr("Without its key the saved history cannot be read. To start over with an empty history, delete everything in Danger zone."),
        None => "",
    });
    (
        tr("Your history cannot be opened: the data key is missing or damaged").to_string(),
        msg,
    )
}

pub fn is_text_recognition_warning(code: &str) -> bool {
    matches!(
        code,
        "replay-text-unchecked" | "ocr-failing" | "ocr-failing-dropping"
    )
}

pub fn is_informational_warning(code: &str) -> bool {
    matches!(code, "replay-text-behind" | "replay-text-starting")
}

pub fn is_diagnostics_only_warning(code: &str) -> bool {
    matches!(code, br_contracts::SEARCH_MODEL_MISSING | br_contracts::SEARCH_MODEL_UNFIT)
}

fn border_switch(code: &str) -> Option<&'static str> {
    match code.strip_prefix("capture-border-off:")? {
        "device" => Some("Screenshot border settings access (an administrator can change it)"),
        "apps" => Some("Let apps turn off the screenshot border"),
        _ => Some("Let desktop apps turn off the screenshot border"),
    }
}

pub const SCREENSHOT_BORDERS_URI: &str = "ms-settings:privacy-graphicscapturewithoutborder";
pub const SCREENSHOT_BORDERS_MIN_BUILD: u32 = 22621;
fn needs_first_password(message: &str) -> bool {
    use crate::mock::AgentErrors;
    crate::views::bypass::error_is_one_of(
        message,
        &[
            AgentErrors::NO_PASSWORD,
            AgentErrors::HELLO_NOT_CONFIGURED,
            AgentErrors::HELLO_DISABLED_BY_POLICY,
        ],
    )
}

pub const NOTICE_CAPTURE_BORDER: &str = "captureBorder";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BorderActions {
    pub open_settings: Option<&'static str>,
    pub check_again: bool,
}

pub fn border_actions(code: &str, build: u32) -> BorderActions {
    if border_switch(code).is_none() {
        return BorderActions::default();
    }
    BorderActions {
        open_settings: (build >= SCREENSHOT_BORDERS_MIN_BUILD).then_some(SCREENSHOT_BORDERS_URI),
        check_again: true,
    }
}

pub fn border_dialog_due(codes: &[String], notices_hidden: &str) -> bool {
    codes.iter().any(|c| border_switch(c).is_some()) && !notice_is_hidden(notices_hidden, NOTICE_CAPTURE_BORDER)
}

pub fn gate_caller_answers(p: &GateCallerPrompt) -> Vec<GateCallerAnswer> {
    if p.can_pin {
        vec![
            GateCallerAnswer::Allow,
            GateCallerAnswer::AllowOnce,
            GateCallerAnswer::Deny,
            GateCallerAnswer::Never,
        ]
    } else {
        vec![GateCallerAnswer::AllowOnce, GateCallerAnswer::Deny]
    }
}

pub fn gate_caller_answer_label(answer: GateCallerAnswer) -> &'static str {
    match answer {
        GateCallerAnswer::Allow => tr("Allow"),
        GateCallerAnswer::AllowOnce => tr("Allow once"),
        GateCallerAnswer::Deny => tr("Don't allow"),
        GateCallerAnswer::Never => tr("Don't allow and never show again"),
    }
}

pub fn gate_caller_banner_text(p: &GateCallerPrompt) -> (String, String) {
    let mut message = trf(
        "{0} tried to use Recall Gate and was refused. Allow it to run your rules and read their status?",
        &[&p.display],
    );
    if p.script_host && p.can_pin {
        message.push(' ');
        message.push_str(tr("This is a script host: Allow trusts this script, and any program on your account that can start it. Allow once is safer."));
    } else if !p.can_pin
        && p.script_host
        && (p.display.contains(" running inline:") || p.display.contains(" running cmd:"))
    {
        message.push(' ');
        message.push_str(tr("This program runs code typed on its command line, so it can only be allowed once."));
    } else if !p.can_pin && p.script_host {
        message.push(' ');
        message.push_str(tr("BetterRecall cannot tell which script is running, so it can only be allowed once. To allow it for good, start the script with its full path, such as python C:\\Scripts\\my_script.py."));
    } else if !p.can_pin {
        message.push(' ');
        message.push_str(tr("BetterRecall cannot tell which script is running, so it can only be allowed once."));
    }
    (tr("A program wants to use Recall Gate").to_string(), message)
}

pub fn border_recheck_message(r: &br_contracts::CaptureRecheck) -> (InfoBarSeverity, String) {
    match r.borderless.as_str() {
        "allowed" => (
            InfoBarSeverity::Success,
            tr("Windows now lets BetterRecall capture without the border. Capture starts again in a few seconds.").to_string(),
        ),
        "off-policy" => (
            InfoBarSeverity::Warning,
            tr("Your organization's policy still keeps the screenshot border on.").to_string(),
        ),
        _ => (
            InfoBarSeverity::Warning,
            tr("The screenshot border setting is still off in Windows Settings.").to_string(),
        ),
    }
}

pub fn ocr_retry_message(r: &br_contracts::OcrRetry) -> (InfoBarSeverity, String) {
    let missing = |id: &str| r.models_missing.iter().any(|m| m == id);
    if !r.retried || missing("ocr") {
        return (
            InfoBarSeverity::Warning,
            tr("Text recognition cannot run: its model (OCR) is not installed. Download it in Settings > Inference & Performance > Models.").to_string(),
        );
    }
    if missing("ner") {
        return (
            InfoBarSeverity::Warning,
            tr("Text recognition is tried again, but the personal data detector (BetterRecall NER 1.0) is not installed. Download it in Settings > Inference & Performance > Models.").to_string(),
        );
    }
    (
        InfoBarSeverity::Informational,
        tr("Text recognition is tried again now. If it still fails, the warning comes back.").to_string(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarningBanner {
    pub code: String,
    pub title: String,
    pub message: String,
    pub severity: InfoBarSeverity,
    pub can_reset: bool,
    pub closable: bool,
}

const BYPASS_REPLACED: &str = "bypass-replaced";
const CLOSED_WARNING_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

fn update_closed_warnings(
    closed: &mut Vec<(String, std::time::Instant)>,
    reported: &[String],
    now: std::time::Instant,
) {
    for (code, seen) in closed.iter_mut() {
        if reported.contains(code) {
            *seen = now;
        }
    }
    closed.retain(|(_, seen)| now.saturating_duration_since(*seen) < CLOSED_WARNING_GRACE);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevModeBanner {
    None,
    Active,
    Tainted,
}

pub fn dev_mode_banner_state(dev_mode_on: bool, developer_mode_used: bool) -> DevModeBanner {
    if dev_mode_on {
        DevModeBanner::Active
    } else if developer_mode_used {
        DevModeBanner::Tainted
    } else {
        DevModeBanner::None
    }
}

pub fn fake_inference_banner_visible(
    dev_mode_active: bool,
    inference_fake: bool,
    release_build: bool,
) -> bool {
    let mut s = br_contracts::Settings::default();
    s.developer.mode = dev_mode_active;
    s.inference.fake = inference_fake;
    br_contracts::developer::effective_fake_inference_with(&s, release_build, dev_mode_active)
}

fn update_bar_texts(offer: &br_contracts::UpdateOffer) -> (InfoBarSeverity, &'static str, String) {
    if offer.put_back {
        return (
            InfoBarSeverity::Warning,
            tr("Update failed"),
            trf(
                "BetterRecall {0} did not start, so the previous version was put back. The new version is not installed again by itself.",
                &[&offer.version],
            ),
        );
    }
    let Some(urgent) = &offer.urgent else {
        return (
            InfoBarSeverity::Informational,
            tr("Update available"),
            trf("BetterRecall {0} is available.", &[&offer.version]),
        );
    };
    let text = match &urgent.error {
        None => trf(
            "BetterRecall {0} repairs a critical problem and is installed by itself. Reason: {1}",
            &[&offer.version, &urgent.reason],
        ),
        Some(e) => trf(
            "BetterRecall {0} repairs a critical problem but is not installed yet. BetterRecall tries again. {1}",
            &[&offer.version, &crate::agent_text::agent_text(e)],
        ),
    };
    (InfoBarSeverity::Warning, tr("Urgent update"), text)
}

fn backup_notices(active: &[br_contracts::ActiveFallback]) -> [bool; 5] {
    ["backup-failed", "restore-unread", "restored-rules", "recovery-code", "no-unlock-password"]
        .map(|id| active.iter().any(|f| f.component == id))
}

fn fallback_model_name(model: &str) -> &'static str {
    match model {
        "embedder" => tr("Search"),
        "ocr" => tr("Text recognition"),
        "nsfw" => tr("The NSFW filter"),
        "ner" => tr("Name and address detection"),
        "whisper" => tr("Speech to text"),
        _ => tr("An AI model"),
    }
}

pub(crate) fn shortage_title() -> &'static str {
    tr("The AI models need more than this PC may give them")
}

pub(crate) fn shortage_text(what: &str) -> &'static str {
    match what {
        "speech" => tr("Speech to text has been slower than the recording for a day of use. A smaller speech model needs less. BetterRecall does not change it by itself."),
        "memory" => tr("The AI models do not fit into the memory limit. Raise the limit, choose a higher preset, or use Lite text recognition. BetterRecall does not change this by itself."),
        _ => tr("Text recognition and search have been too slow for a day of use. Lite text recognition needs less. BetterRecall does not change it by itself."),
    }
}

pub fn fallback_banners(active: &[br_contracts::ActiveFallback]) -> Vec<WarningBanner> {
    active
        .iter()
        .map(|f| {
            let message = match f.component.as_str() {
                "ocr-windows" => tr("BetterRecall OCR keeps failing on the NPU, so Windows OCR reads the screen instead. Text search may be less accurate until BetterRecall OCR works again.").to_string(),
                "whisper-off" => tr("The speech model keeps failing to load, so audio is not turned into text. BetterRecall keeps trying.").to_string(),
                "integration-webhook" => tr("A Recall Gate webhook keeps failing, so its events are not delivered. This goes away by itself when a webhook is delivered again.").to_string(),
                "integration-home-assistant" => tr("Calls to Home Assistant keep failing, so Recall Gate rules cannot control it. This goes away by itself when a call works again.").to_string(),
                "backup-failed" => tr("Settings > Backup shows why. This goes away by itself when a backup works again.").to_string(),
                "no-unlock-password" if f.fallback == "asked" => tr("This PC has no unlock password. The one from the backup was not taken over. The backup asked for a password to unlock BetterRecall; this PC does not.").to_string(),
                "no-unlock-password" => tr("This PC has no unlock password. The one from the backup was not taken over.").to_string(),
                "recovery-code" if f.fallback == "gone" => tr("The recovery code from before the restore no longer works, and the backup had none. Create a new one.").to_string(),
                "recovery-code" => tr("The recovery code from before the restore no longer works, only the one of the backup does. Create a new one if you do not have it.").to_string(),
                "restore-unread" => tr("BetterRecall could not read its notes about a restore, so it started with the history that is complete. Nothing is recorded until you close this message.").to_string(),
                "restored-rules" => tr("Restored rules are off until you review them in Recall Gate.").to_string(),
                "shell-surface-stuck" => tr("Alt+Tab, Task View or a taskbar preview has been open for over 30 seconds. It can show an excluded or private window, so the replay is black and no screens are saved. This goes away by itself when it closes. If you don't see one, restart Windows Explorer in Task Manager.").to_string(),
                "local-ai" => tr("Your local AI server keeps failing, so AI Ask and AI Rule Assist cannot get answers. Check that the server is running and the model is loaded. This goes away by itself when a request works again.").to_string(),
                "integration-home-assistant-link" => tr("BetterRecall cannot connect to Home Assistant, so Home Assistant triggers do not fire. It keeps trying, and this goes away by itself once it connects.").to_string(),
                "amd-off" => match f.fallback.as_str() {
                    "wrong" => tr("A model gave wrong results on the AMD graphics, so BetterRecall uses the processor. It tries again after a driver update."),
                    "crash" => tr("A model crashed on the AMD graphics, so BetterRecall uses the processor. It tries again after a driver update."),
                    "reset" => tr("The AMD graphics stopped responding while a model ran, so BetterRecall uses the processor. It tries again after a driver update."),
                    _ => tr("Several models do not work on the AMD graphics, so BetterRecall uses the processor. It tries again after a driver update."),
                }
                .to_string(),
                "amd-model" => {
                    let names: Vec<&str> = f.fallback.split(',').map(fallback_model_name).collect();
                    trf(
                        "Not working on the AMD graphics: {0}. The processor is used instead. BetterRecall tries again after a driver update.",
                        &[&names.join(", ")],
                    )
                }
                "shortage" => shortage_text(&f.fallback).to_string(),
                "hardware-moved" => tr("BetterRecall now chooses where each AI model runs. Your earlier device choices were set to Automatic. You can choose devices again in Settings > Inference & Performance > Performance and hardware.").to_string(),
                c if c.starts_with("device-") => {
                    let what = fallback_model_name(&c["device-".len()..]);
                    trf(
                        "{0} kept failing on a graphics device and now runs on another device, which can be slower. BetterRecall tries the first device again later.",
                        &[&what],
                    )
                }
                "isolation-process-dacl" => tr("BetterRecall could not lock down its process memory, so other programs running as you on this PC may be able to read captured screens from memory. The log has details.").to_string(),
                "isolation-wer" => tr("BetterRecall could not opt out of Windows crash reporting, so a Windows crash report could include captured screen data. The log has details.").to_string(),
                "isolation-replay-lock" => tr("BetterRecall could not keep recent replay video in memory only, so recent replay video could be written to the page file on disk. The log has details.").to_string(),
                _ => tr("Part of BetterRecall keeps failing and runs on a fallback. The log has details.").to_string(),
            };
            let title = match f.component.as_str() {
                c if c.starts_with("isolation-") => tr("A protection could not be turned on"),
                "backup-failed" => tr("The automatic backup was not made"),
                "restored-rules" => tr("A backup was restored"),
                "recovery-code" => tr("Recovery code changed"),
                "restore-unread" => tr("Check your history"),
                "no-unlock-password" => tr("No unlock password"),
                "amd-off" => tr("AMD graphics turned off"),
                "amd-model" => tr("Fault on the AMD graphics"),
                "shortage" => shortage_title(),
                "hardware-moved" => tr("Device choices are automatic now"),
                _ => tr("Running on a fallback"),
            }
            .to_string();
            let dated = f.id.starts_with("amd-");
            let by_user = dated || matches!(f.id.as_str(), "shortage" | "hardware-moved");
            WarningBanner {
                code: if dated { ["fallback", &f.id, &f.since_unix_ms.to_string()].join(":") } else { format!("fallback:{}", f.id) },
                title,
                message,
                severity: InfoBarSeverity::Warning,
                can_reset: false,
                closable: by_user,
            }
        })
        .collect()
}

// PRIVACY: Ignore hides only this banner; the list of protections still leaves out names and addresses.
fn names_model_installed(list: &crate::mock::ModelsList) -> bool {
    list.components.iter().any(|c| c.id == "ner" && c.state == "complete")
}

fn names_banner(mut w: WarningBanner, codes: &[String], s: &crate::mock::Settings) -> Option<WarningBanner> {
    if w.code != "ner-unavailable" {
        return Some(w);
    }
    let (names, addresses) = (s.privacy.redact_names, s.privacy.redact_addresses);
    if !(names || addresses) || codes.iter().any(|c| c.starts_with("ocr-")) || notice_is_hidden(&s.ui.notices_hidden, NAMES_READABLE) {
        return None;
    }
    let (title, what) = match (names, addresses) {
        (true, false) => (tr("Names are saved readable"), tr("Names stay readable in saved screens and text, because the model that finds them is not installed or does not load.")),
        (false, true) => (tr("Addresses are saved readable"), tr("Addresses stay readable in saved screens and text, because the model that finds them is not installed or does not load.")),
        _ => (tr("Names and addresses are saved readable"), tr("Names and addresses stay readable in saved screens and text, because the model that finds them is not installed or does not load.")),
    };
    let still: Vec<&str> = [
        (s.privacy.redact_emails, tr("email addresses")),
        (s.privacy.redact_phones, tr("phone numbers")),
        (s.privacy.redact_cards, tr("card numbers")),
        (s.privacy.redact_ids, tr("IBANs and ID numbers")),
        (s.privacy.redact_birth_dates, tr("birth dates")),
        (s.privacy.redact_passwords, tr("passwords next to a label such as \"Password:\"")),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    w.title = title.to_string();
    w.message = if still.is_empty() {
        what.to_string()
    } else {
        format!("{what} {}", trf("BetterRecall still hides what it finds without that model: {0}.", &[&still.join(", ")]))
    };
    Some(w)
}

fn without_replays(mut w: WarningBanner) -> WarningBanner {
    if w.code == "ocr-missing" {
        w.message = tr("Text recognition cannot run: its model (OCR) is not installed. Download it in Settings > Inference & Performance > Models.").to_string();
    }
    if matches!(w.code.as_str(), "ocr-missing-saving" | "ocr-windows-language-saving") {
        let windows = w.code == "ocr-windows-language-saving";
        w.message = crate::views::protections::no_reader_text(windows, true, false).to_string();
    }
    w
}

pub fn warning_banners(codes: &[String], build: u32) -> Vec<WarningBanner> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for c in codes.iter().map(String::as_str) {
        if c.is_empty() || is_diagnostics_only_warning(c) || seen.contains(&c) {
            continue;
        }
        seen.push(c);
        let (title, message, error, can_reset) = match c {
            "settings-unreadable" => (
                tr("Settings could not be read").to_string(),
                trf(
                    "settings.json has an error, so BetterRecall runs on default settings and the choices in the file are not in effect. Nothing can be saved until you reset the settings, or fix the file and restart BetterRecall. File: {0}",
                    &[&br_contracts::DataPaths::settings_file(&br_contracts::DataPaths::home()).display()],
                ),
                true,
                true,
            ),
            br_contracts::FILTER_MODEL_MISSING => (
                tr("The picture filter model is not installed").to_string(),
                tr("\"Filter explicit images\" is on, so new screens do not show in Timeline and Search until its model is installed. Download it in Settings > Inference & Performance > Models.").to_string(),
                false,
                false,
            ),
            "ner-unavailable" => (
                tr("Names and addresses are saved readable").to_string(),
                tr("Names and addresses stay readable in saved screens and text, because the model that finds them is not installed or does not load.").to_string(),
                false,
                false,
            ),
            "files-damaged" => (
                tr("BetterRecall's files were changed or are damaged").to_string(),
                tr("A program file failed its integrity check, so that part of BetterRecall will not start. Reinstall BetterRecall to repair it.").to_string(),
                true,
                false,
            ),
            "files-damaged-dev-mode" => (
                tr("Program files are damaged or changed (Developer Mode: not enforced)").to_string(),
                tr("A program file failed its integrity check, but Developer Mode did not stop it. Reinstall BetterRecall to restore integrity.").to_string(),
                true,
                false,
            ),
            "release-key-revoked" => (
                tr("Signing key withdrawn").to_string(),
                tr("BetterRecall's installed files are signed with a key that has been withdrawn. Update BetterRecall.").to_string(),
                true,
                false,
            ),
            "ocr-failing-dropping" => (
                tr("New screens are not being saved").to_string(),
                tr("Text recognition keeps failing, so new screens are dropped to protect your privacy. Retry, or open the log for details.").to_string(),
                true,
                false,
            ),
            "ocr-missing" => (
                tr("New screens are not being saved").to_string(),
                crate::views::protections::no_reader_text(false, false, true).to_string(),
                true,
                false,
            ),
            "ocr-windows-language" => (
                tr("New screens are not being saved").to_string(),
                crate::views::protections::no_reader_text(true, false, true).to_string(),
                true,
                false,
            ),
            "ocr-off" => (
                tr("Private text is saved readable").to_string(),
                tr("Text recognition is off, so BetterRecall cannot find card numbers and other private text on screen. They stay readable in what it saves. Only password boxes in the active window can still be hidden. Turn it on in Settings > Capture & Search > Text recognition.").to_string(),
                false,
                false,
            ),
            "ocr-missing-saving" => (
                tr("Screens are saved without text redaction").to_string(),
                crate::views::protections::no_reader_text(false, true, true).to_string(),
                true,
                false,
            ),
            "ocr-windows-language-saving" => (
                tr("Screens are saved without text redaction").to_string(),
                crate::views::protections::no_reader_text(true, true, true).to_string(),
                true,
                false,
            ),
            "ocr-failing" => (
                tr("Text recognition is failing").to_string(),
                tr("Screens are saved without their text, so text search and on-screen redaction miss them. Retry, or open the log for details.").to_string(),
                false,
                false,
            ),
            "capture-stalled" => (
                tr("Screen capture gets no images").to_string(),
                tr("Windows keeps refusing the screen to BetterRecall, so nothing new is stored. BetterRecall keeps trying. If this lasts, restart the PC. The log has details.").to_string(),
                false,
                false,
            ),
            "capture-stalled-hybrid" => (
                tr("Screen capture cannot start on this laptop").to_string(),
                tr("BetterRecall runs on one graphics card and the screen is on the other, and Windows refuses screen capture across them. In Windows Settings > System > Display > Graphics, add BetterRecall.Agent.exe and set it to Power saving, then restart BetterRecall.").to_string(),
                false,
                false,
            ),
            "capture-stalled-gone" => (
                tr("Screen capture gets no images").to_string(),
                tr("The screen layout changed and BetterRecall is looking for your screens again. If this lasts more than a minute, restart BetterRecall.").to_string(),
                false,
                false,
            ),
            "capture-output-stalled" => (
                tr("A screen gets no images").to_string(),
                tr("Windows keeps refusing one of your screens to BetterRecall, so nothing new is stored from it. BetterRecall keeps trying. The log names the screen.").to_string(),
                false,
                false,
            ),
            "capture-border-policy" => (
                tr("Screen capture is blocked by a policy").to_string(),
                tr("Your organization's policy keeps the screenshot border on, so BetterRecall does not capture this laptop's screen through Windows screen capture. Set BetterRecall.Agent.exe to Power saving in Windows Settings > System > Display > Graphics and restart BetterRecall, or ask your administrator.").to_string(),
                false,
                false,
            ),
            other if border_switch(other).is_some() && build < SCREENSHOT_BORDERS_MIN_BUILD => (
                tr("Screen capture needs a Windows setting").to_string(),
                tr("On this laptop BetterRecall can capture the screen only through Windows screen capture, which would draw a yellow border around the screen. Set BetterRecall.Agent.exe to Power saving in Windows Settings > System > Display > Graphics and restart BetterRecall.").to_string(),
                false,
                false,
            ),
            other if border_switch(other).is_some() => (
                tr("Screen capture needs a Windows setting").to_string(),
                trf(
                    "On this laptop BetterRecall can capture the screen only through Windows screen capture. Windows would draw a yellow border around the screen, so BetterRecall does not capture until you turn on {0} in Windows Settings > Privacy & security > Screenshot borders. Or set BetterRecall.Agent.exe to Power saving in Windows Settings > System > Display > Graphics and restart BetterRecall.",
                    &[&tr(border_switch(other).unwrap_or_default())],
                ),
                false,
                false,
            ),
            "audio-dropping" => (
                tr("Most of your audio is being dropped").to_string(),
                tr("This PC transcribes too slowly, so most speech gets no transcript. Use the smaller speech model, or turn audio transcription off.").to_string(),
                false,
                false,
            ),
            "vc-runtime-missing" => (
                tr("Visual C++ runtime missing").to_string(),
                tr("Search and text recognition need the Microsoft Visual C++ 2015-2022 x64 runtime. Install it, then restart BetterRecall.").to_string(),
                false,
                false,
            ),
            "os-integrity" => (
                tr(crate::views::os_integrity_page::CRITICAL_TITLE).to_string(),
                tr("OS Integrity found a sign of a backdoor on this PC. Open OS Integrity to see what was found and what you can do, or ignore it if you made this change yourself.").to_string(),
                true,
                false,
            ),
            "tpm-key-at-risk" => (
                tr("The TPM can no longer unlock your data key").to_string(),
                tr("The key is still in memory, so nothing is lost yet. Protect it with a passphrase now; after a restart the history may not open otherwise.").to_string(),
                true,
                false,
            ),
            BYPASS_REPLACED => (
                tr("The old Bypass switch is gone").to_string(),
                tr("It was on in an earlier version. Bypass permissions in Settings > Privacy & Security > Security replaces it. It is off, so BetterRecall asks again. There you choose what may run without asking and for how long.").to_string(),
                false,
                false,
            ),
            "key-protection-dpapi" => (
                tr("No TPM: no security guarantee").to_string(),
                tr("The TPM could not be used, so Windows (DPAPI) protects the key: anyone signed in to your Windows account could open the history. A passphrase (Settings > Privacy & Security > Security) closes that gap. The key cannot be opened on another PC or after Windows is reinstalled; a passphrase or a recovery code can.").to_string(),
                false,
                false,
            ),
            "replay-text-unchecked" => (
                tr("Replay cannot check screen text right now").to_string(),
                tr("Text recognition is not working, so the replay cannot find what to hide. Every screen it cannot read is hidden completely in the replay until it works again.").to_string(),
                true,
                false,
            ),
            "replay-text-behind" => (
                tr("Replay is catching up on screen text").to_string(),
                tr("Text recognition is behind because the PC is busy. Until it catches up, every screen it could not read in time is hidden completely in the replay.").to_string(),
                false,
                false,
            ),
            "replay-text-starting" => (
                tr("Text recognition is starting").to_string(),
                tr("Until it is ready, every screen it has not read yet is hidden completely in the replay.").to_string(),
                false,
                false,
            ),
            "privacy-tampered" => (
                tr("Privacy record changed outside BetterRecall").to_string(),
                tr("BetterRecall's privacy record was changed outside the app.").to_string(),
                true,
                false,
            ),
            other if other.starts_with("privacy-tampered:") => {
                let keys = other.strip_prefix("privacy-tampered:").unwrap_or_default();
                (
                    tr("Privacy record changed outside BetterRecall").to_string(),
                    trf(
                        "BetterRecall's privacy record was changed outside the app. Restored: {0}",
                        &[&setting_names(keys)],
                    ),
                    true,
                    false,
                )
            }
            other if other.starts_with("privacy-restored:") => {
                let keys = other.strip_prefix("privacy-restored:").unwrap_or_default();
                (
                    tr("Privacy settings were restored").to_string(),
                    trf(
                        "Privacy settings were changed outside BetterRecall and were restored: {0}",
                        &[&setting_names(keys)],
                    ),
                    true,
                    false,
                )
            }
            other => (
                tr("BetterRecall reported a problem").to_string(),
                trf("Warning code: {0}. The log has details.", &[&other]),
                false,
                false,
            ),
        };
        let closable = !matches!(
            c,
            "ner-unavailable"
                | "ocr-failing-dropping"
                | "ocr-missing"
                | "ocr-missing-saving"
                | "ocr-windows-language"
                | "ocr-windows-language-saving"
        );
        let severity = if is_informational_warning(c) {
            InfoBarSeverity::Informational
        } else if error {
            InfoBarSeverity::Error
        } else {
            InfoBarSeverity::Warning
        };
        out.push(WarningBanner { code: c.to_string(), title, message, severity, can_reset, closable });
    }
    out
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DonateGate {
    onboarding: bool,
    locked: bool,
    unlock_shown: bool,
    recovery_open: bool,
    reset_confirm_open: bool,
    border_dialog_open: bool,
    bench_running: bool,
}

fn donate_prompt_allowed(g: DonateGate) -> bool {
    g == DonateGate::default()
}

fn setting_names(keys: &str) -> String {
    let mut names: Vec<&str> = Vec::new();
    for key in keys.split(", ") {
        let name = match key {
            "inference.edition" => tr("Edition"),
            _ => br_contracts::guarded_key_label(key).map_or(key, tr),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

fn bench_question_shown(asks: bool, locked: bool, other_dialog: bool) -> bool {
    asks && !locked && !other_dialog
}

#[cfg(test)]
mod warning_banner_tests {
    use super::*;

    #[test]
    fn a_banner_does_not_say_its_title_again_in_the_text() {
        let _why = br_testwhy::why!("Optiplex 5 of 0.8.0: the banners of a restore and of a failed backup said the same sentence as title and as text");
        for id in ["backup-failed", "restored-rules", "recovery-code", "restore-unread", "no-unlock-password"] {
            let f = br_contracts::ActiveFallback { id: id.to_string(), component: id.to_string(), fallback: String::new(), device: None, failures: 1, since_unix_ms: 0 };
            let b = fallback_banners(&[f]).remove(0);
            assert!(!b.message.starts_with(b.title.trim_end_matches('.')), "{id}: {} / {}", b.title, b.message);
        }
    }

    #[test]
    fn a_backup_or_restore_notice_that_goes_reloads_the_open_page_r6() {
        let _why = br_testwhy::why!("Restore card (0.8.0): the open Backup page said 'Nothing is recorded until you close this message' after Dismiss, because only the notice about a failed backup reloaded it");
        let on = |id: &str| br_contracts::ActiveFallback { id: id.to_string(), component: id.to_string(), fallback: String::new(), device: None, failures: 1, since_unix_ms: 0 };
        for id in ["backup-failed", "restored-rules", "recovery-code", "restore-unread", "no-unlock-password"] {
            assert_ne!(backup_notices(&[on("ocr-windows"), on(id)]), backup_notices(&[on("ocr-windows")]), "{id}");
        }
        assert_eq!(backup_notices(&[on("ocr-windows")]), backup_notices(&[]));
    }

    #[test]
    fn text_recognition_off_has_its_own_banner_m7() {
        let _why = br_testwhy::why!("M7: with text recognition switched off no page said that card numbers are saved readable; the banner says it, can be closed because off is a choice, and offers no retry");
        let b = banners(&["ocr-off".to_string()]);
        assert_eq!(1, b.len());
        assert_eq!("Private text is saved readable", b[0].title);
        assert!(b[0].message.contains("card numbers") && b[0].message.contains("password boxes"));
        assert!(b[0].severity == InfoBarSeverity::Warning && b[0].closable && !b[0].can_reset);
        assert!(!is_text_recognition_warning("ocr-off"));
    }

    #[test]
    fn restored_settings_are_named_as_in_settings() {
        let _why = br_testwhy::why!("Optiplex 0.7.1: the banner 'Privacy settings were restored' listed ai.enabled, ai.endpoint, ai.provider while the notification had the names of Settings; both use guarded_key_label");
        for (code, end) in [
            ("privacy-restored:ai.enabled, ai.endpoint, ai.provider", ": AI Features, Endpoint, Provider"),
            ("privacy-tampered:ai.fullImages, mcp.fullImages, some.key", ": Full-size images, some.key"),
        ] {
            let shown = banners(&[code.to_string()]);
            assert!(shown[0].message.ends_with(end), "{}", shown[0].message);
        }
    }

    #[test]
    fn banners_make_room_for_a_dialog_in_a_small_page() {
        let _why = br_testwhy::why!("0.7.1 Optiplex: at 516x488 with a banner above and 'Newer models are installed' below, Change password had only its two buttons left; the banners fold while a dialog is open and come back when it closes");
        assert!(fold_banners(true, false, 112.0), "room between two banners");
        assert!(fold_banners(true, true, 900.0), "stays folded while the dialog is open");
        assert!(!fold_banners(false, true, 400.0), "comes back when the dialog closes");
        assert!(!fold_banners(true, false, 700.0), "a tall page keeps its banners");
    }

    #[test]
    fn a_small_window_leaves_room_for_a_whole_banner_u3() {
        let _why = br_testwhy::why!("U3: at 480 px height the banner stack was capped at a quarter of the window (108 px), so the last lines of nearly every banner were hidden behind the status bar; the cap is up to 216 px and at most half of a small window");
        assert!(banner_stack_max_h(480.0) >= 205.0, "a German banner with five lines and a button");
        assert!(banner_stack_max_h(480.0) <= (480.0 - 48.0) / 2.0);
        assert_eq!(216.0, banner_stack_max_h(800.0));
        assert_eq!(300.0, banner_stack_max_h(1248.0));
    }

    const BUILD_24H2: u32 = 26100;

    fn banners(codes: &[String]) -> Vec<WarningBanner> {
        warning_banners(codes, BUILD_24H2)
    }

    #[test]
    fn hidden_main_window_loads_no_history_s21_g4() {
        let _why = br_testwhy::why!("s21 G4: every unlock or large purge loaded the whole day again into a main window hidden in the tray; reload_now skips history pages until the window is shown");
        for page in [Page::Timeline, Page::Chat, Page::Replays, Page::Audit] {
            assert!(!reload_now(false, page));
            assert!(reload_now(true, page));
        }
        assert!(reload_now(false, Page::Bench));
        assert!(reload_now(false, Page::Settings));
    }

    #[test]
    fn bench_question_shows_over_any_page_b1() {
        let _why = br_testwhy::why!("B1: Run the test in the first-start guide did nothing when a model version was missing, because the question was drawn only on the Bench page; the shell draws it, and waits while locked or behind another dialog");
        assert!(bench_question_shown(true, false, false));
        assert!(!bench_question_shown(false, false, false));
        assert!(!bench_question_shown(true, true, false));
        assert!(!bench_question_shown(true, false, true));
    }

    #[test]
    fn settings_rail_item_covers_every_settings_page_v36() {
        let _why = br_testwhy::why!("V36 (e3feca7): Settings rail item lost selection on embedded Settings pages; in_settings must cover Settings, Help, About, Shortcuts and Audit");
        for page in [
            Page::Settings,
            Page::Help,
            Page::About,
            Page::Shortcuts,
            Page::Audit,
        ] {
            assert!(in_settings(page), "{page:?}");
        }
        assert!(!in_settings(Page::Home));
        assert!(!in_settings(Page::Mcp));
    }

    #[test]
    fn a_missing_index_model_never_shows_a_bare_code() {
        let _why = br_testwhy::why!("0.8.0 r5 review 1: the main window showed 'Warning code: search-model-missing' beside the bar that Home already has, and a missing picture filter model was called a search model; the first has no banner here, the second its own text");
        let shown = |c: &str| warning_banners(&[c.to_string()], 26100);
        assert!(shown(br_contracts::SEARCH_MODEL_MISSING).is_empty());
        let b = shown(br_contracts::FILTER_MODEL_MISSING);
        assert_eq!("The picture filter model is not installed", b[0].title);
        assert!(!b[0].message.contains("Warning code"));
    }

    #[test]
    fn readable_names_banner_says_what_is_on_and_can_be_ignored_d36() {
        let _why = br_testwhy::why!("D-36 (0.8.0) verified 2026-12-25: with the name detector missing, the banner names only the kinds that are switched on, waits while text recognition itself has a warning, and Ignore hides the banner but leaves the warning for the list of protections");
        let codes = |c: &[&str]| c.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let only = codes(&["ner-unavailable"]);
        let banner = |codes: &[String], s: &crate::mock::Settings| {
            warning_banners(codes, 26100).into_iter().find(|w| w.code == "ner-unavailable").and_then(|w| names_banner(w, codes, s))
        };
        let mut s = crate::mock::Settings::default();
        (s.privacy.redact_names, s.privacy.redact_addresses) = (true, false);
        (s.privacy.redact_emails, s.privacy.redact_phones, s.privacy.redact_cards, s.privacy.redact_passwords) = (true, false, true, false);
        let b = banner(&only, &s).unwrap();
        assert!(!b.closable && b.title == "Names are saved readable");
        assert!(b.message.ends_with("without that model: email addresses, card numbers, IBANs and ID numbers, birth dates."), "{}", b.message);
        assert!(!b.message.to_lowercase().contains("addresses stay"), "{}", b.message);
        assert!(banner(&codes(&["ocr-failing", "ner-unavailable"]), &s).is_none());
        s.ui.notices_hidden = format!("captureBorder,{NAMES_READABLE}");
        assert!(banner(&only, &s).is_none() && crate::views::protections::names_missing(&only));
        s.ui.notices_hidden.clear();
        s.privacy.redact_names = false;
        assert!(banner(&only, &s).is_none(), "nothing asked for");
    }

    #[test]
    fn closed_warning_survives_a_status_without_it_and_expires_after_grace() {
        let _why = br_testwhy::why!("86e9aac: closed warning banners reappeared on page changes; closed warnings must survive brief status gaps and expire only after grace");
        let t0 = std::time::Instant::now();
        let mut closed = vec![("ocr-failing".to_string(), t0)];
        update_closed_warnings(&mut closed, &[], t0 + std::time::Duration::from_secs(2));
        assert_eq!(closed.len(), 1);
        let t1 = t0 + std::time::Duration::from_secs(50);
        update_closed_warnings(&mut closed, &["ocr-failing".to_string()], t1);
        update_closed_warnings(&mut closed, &[], t1 + std::time::Duration::from_secs(30));
        assert_eq!(closed.len(), 1);
        update_closed_warnings(&mut closed, &[], t1 + CLOSED_WARNING_GRACE);
        assert!(closed.is_empty());
    }

    #[test]
    fn nav_menu_reaches_mcp_and_settings_reaches_help_and_about() {
        let _why = br_testwhy::why!("U2 (c3a2202): MCP, Bench, Help and About were unreachable from navigation; MCP stays in nav while embedded pages route through Settings");
        let item = NAV_MENU
            .iter()
            .find(|(p, ..)| *p == Page::Mcp)
            .expect("in nav menu");
        assert_eq!(Page::from_nav_id(item.1), Some(Page::Mcp));
        for (page, id) in [
            (Page::Shortcuts, "shortcuts"),
            (Page::Audit, "audit"),
            (Page::Help, "help"),
            (Page::About, "about"),
        ] {
            assert!(
                NAV_MENU.iter().all(|(p, ..)| *p != page),
                "{id} left the main nav"
            );
            assert_eq!(crate::views::settings_schema::group_of_page(page), Some(id));
            assert_eq!(crate::views::settings_schema::page_of_group(id), Some(page));
            assert!(
                crate::views::settings_schema::SETTINGS_NAV_GROUPS
                    .iter()
                    .any(|g| g.id == id),
                "{id} in the Settings group list"
            );
            assert!(in_settings(page));
            assert_eq!(Page::from_nav_id(id), Some(page));
        }
    }

    #[test]
    fn text_recognition_codes_get_retry_and_retry_results_read_right() {
        let _why = br_testwhy::why!("documented: text-recognition warning codes offer OCR retry and report missing OCR/NER models with Settings path (agents.md 3.12)");
        for c in ["replay-text-unchecked", "ocr-failing", "ocr-failing-dropping"] {
            assert!(is_text_recognition_warning(c), "{c}");
        }
        for c in ["settings-unreadable", "tpm-key-at-risk", "os-integrity", "ner-unavailable", ""] {
            assert!(!is_text_recognition_warning(c), "{c}");
        }
        let ok = br_contracts::OcrRetry { retried: true, models_missing: Vec::new() };
        assert_eq!(InfoBarSeverity::Informational, ocr_retry_message(&ok).0);
        let no_ocr = br_contracts::OcrRetry { retried: false, models_missing: vec!["ocr".into()] };
        let (sev, msg) = ocr_retry_message(&no_ocr);
        assert_eq!(InfoBarSeverity::Warning, sev);
        assert!(msg.contains("Settings > Inference & Performance > Models") && msg.contains("OCR"));
        let no_ner = br_contracts::OcrRetry { retried: true, models_missing: vec!["ner".into()] };
        assert!(ocr_retry_message(&no_ner).1.contains("NER"));
    }

    #[test]
    fn codes_map_to_winui_banners_in_order_without_duplicates() {
        let _why = br_testwhy::why!("documented: warning codes map to deduplicated banners with non-closable Error for ocr-failing-dropping privacy drops and reset for settings-unreadable (agents.md 3.12)");
        let codes: Vec<String> = ["ocr-failing", "", "settings-unreadable", "ocr-failing", "new-thing"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let b = banners(&codes);
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].title, "Text recognition is failing");
        assert_eq!(InfoBarSeverity::Warning, b[0].severity);
        assert!(b[0].closable);
        assert!(b[1].severity == InfoBarSeverity::Error && b[1].can_reset);
        assert!(b[1].message.contains("settings.json"));
        assert_eq!(b[2].message, "Warning code: new-thing. The log has details.");

        let drop_b = banners(&["ocr-failing-dropping".to_string()]);
        assert_eq!(drop_b.len(), 1);
        assert_eq!(drop_b[0].title, "New screens are not being saved");
        assert_eq!(InfoBarSeverity::Error, drop_b[0].severity);
        assert!(!drop_b[0].closable);
        assert!(drop_b[0].message.contains("To protect your privacy, new screens are not kept"));
    }

    #[test]
    fn a_missing_text_recognition_model_is_named_as_a_privacy_problem() {
        let _why = br_testwhy::why!("B17: with 'models later' screens were stored with readable passwords and card numbers while the Redaction page said On, and only the log knew; since 2026-12-23 they are dropped, and the banner says it on every page");
        let b = banners(&["ocr-missing".to_string()]);
        assert_eq!(1, b.len());
        assert_eq!("New screens are not being saved", b[0].title);
        assert_eq!(InfoBarSeverity::Error, b[0].severity);
        assert!(b[0].message.contains("Settings > Inference & Performance > Models"));
        assert!(!is_text_recognition_warning("ocr-missing"), "a retry cannot help");
        assert!(!b[0].closable, "V3: the banner could be closed while screens were still saved unredacted");
    }

    #[test]
    fn a_missing_text_recognition_model_says_nothing_of_replays_in_lite() {
        let _why = br_testwhy::why!("0.7.1: in Lite, which has no replays, the banner about missing text recognition said that replays stay black; it uses a text without them");
        let b = banners(&["ocr-missing".to_string(), "ocr-failing".to_string()]);
        let failing = b[1].message.clone();
        let b: Vec<_> = b.into_iter().map(without_replays).collect();
        assert_eq!("New screens are not being saved", b[0].title);
        assert!(!b[0].message.contains("replay") && b[0].message.contains("Settings > Inference & Performance > Models"));
        assert_eq!(failing, b[1].message);
    }

    #[test]
    fn the_banner_names_readable_replays_only_where_they_exist() {
        let _why = br_testwhy::why!("0.8.0: with 'Save only with text recognition' off and no text recognition the red banner named only saved pictures, but saved replays are readable too; Lite has no replays and keeps the text without them");
        for code in ["ocr-missing-saving", "ocr-windows-language-saving"] {
            let b = banners(&[code.to_string()]).remove(0);
            assert!(b.message.contains("saved pictures and saved replays"), "{}", b.message);
            let lite = without_replays(b);
            assert!(lite.message.contains("saved pictures") && !lite.message.contains("replays"), "{}", lite.message);
        }
    }

    #[test]
    fn a_missing_windows_text_language_gets_advice_that_helps() {
        let _why = br_testwhy::why!("V4 (B17): with Windows OCR and no usable language the banner said 'download the model', which did not help and then dropped every screen; it names the language and BetterRecall OCR instead");
        let b = banners(&["ocr-windows-language".to_string()]);
        assert_eq!("New screens are not being saved", b[0].title);
        assert_eq!(InfoBarSeverity::Error, b[0].severity);
        assert!(b[0].message.contains("Language & region") && b[0].message.contains("BetterRecall OCR"));
        assert!(!b[0].closable && !is_text_recognition_warning("ocr-windows-language"));
    }

    #[test]
    fn replay_text_banners_have_reasoned_severity() {
        let _why = br_testwhy::why!("documented: replay-text-behind/starting are closable informational banners while replay-text-unchecked is an Error text-recognition warning (agents.md 3.12)");
        let codes: Vec<String> = ["replay-text-behind", "replay-text-starting", "replay-text-unchecked"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let b = banners(&codes);
        assert_eq!(3, b.len());
        assert_eq!("Replay is catching up on screen text", b[0].title);
        assert_eq!("Text recognition is starting", b[1].title);
        for w in &b[..2] {
            assert_eq!(InfoBarSeverity::Informational, w.severity);
            assert!(w.closable);
            assert!(!is_text_recognition_warning(&w.code));
        }
        assert_eq!(InfoBarSeverity::Error, b[2].severity);
        assert!(is_text_recognition_warning(&b[2].code));
        assert!(b[2].message.starts_with("Text recognition is not working, so"));
        assert!(!b[2].message.contains("yet"));
    }

    #[test]
    fn border_banners_have_their_own_copy() {
        let _why = br_testwhy::why!("01faf27: screenshot border warnings fell back to generic banner copy; each capture-border-* code must have dedicated copy");
        let codes: Vec<String> = [
            "capture-border-off:device",
            "capture-border-off:apps",
            "capture-border-off:desktop",
            "capture-border-off:unknown",
            "capture-border-policy",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let b = banners(&codes);
        assert_eq!(5, b.len());
        assert!(b.iter().all(|w| w.title != "BetterRecall reported a problem"));
        assert!(b[0].message.contains("an administrator can change it"));
        assert!(b[1].message.contains("Let apps turn off the screenshot border"));
        assert!(b[2].message.contains("Let desktop apps turn off the screenshot border"));
        assert!(b[3].message.contains("Let desktop apps turn off the screenshot border"));
        for w in &b {
            assert_eq!(InfoBarSeverity::Warning, w.severity);
            assert!(w.closable);
        }
        assert_eq!("Screen capture is blocked by a policy", b[4].title);
    }

    #[test]
    fn border_banner_names_the_switch_per_code() {
        let _why = br_testwhy::why!("documented: capture-border-off:* banners name the exact Windows 24H2 border switch per code and fall back on older builds (agents.md 3.12)");
        for (code, switch) in [
            ("capture-border-off:device", "Screenshot border settings access (an administrator can change it)"),
            ("capture-border-off:apps", "Let apps turn off the screenshot border"),
            ("capture-border-off:desktop", "Let desktop apps turn off the screenshot border"),
            ("capture-border-off:unknown", "Let desktop apps turn off the screenshot border"),
        ] {
            let b = banners(&[code.to_string()]);
            assert_eq!(1, b.len());
            assert!(b[0].message.contains(switch), "{code}");
            assert!(b[0].message.contains("Privacy & security > Screenshot borders"), "{code}");
            let older = warning_banners(&[code.to_string()], SCREENSHOT_BORDERS_MIN_BUILD - 1);
            assert!(!older[0].message.contains(switch), "{code}");
            assert!(older[0].message.contains("Power saving"), "{code}");
        }
    }

    #[test]
    fn recall_gate_shows_the_unlock_page_while_locked_r2_1() {
        let _why = br_testwhy::why!("hand check r2 1: Recall Gate said 0 rules and No rules yet while BetterRecall was locked; it shows the unlock page like Timeline");
        assert!(is_data_page(Page::Gate));
        assert!(!is_data_page(Page::Settings));
    }

    #[test]
    fn unlock_opens_the_password_form_when_nothing_is_set_f6() {
        let _why = br_testwhy::why!("0.7.0 sandbox F6 and Lite review L2: Unlock on Home showed no form on a PC without Hello and without a password; judging by the cached status showed the form on PCs with Hello while the agent was still looking for it, so the agent's answer decides");
        use crate::mock::AgentErrors;
        for none in [AgentErrors::NO_PASSWORD, AgentErrors::HELLO_NOT_CONFIGURED, AgentErrors::HELLO_DISABLED_BY_POLICY] {
            assert!(needs_first_password(none), "{none}");
            assert!(needs_first_password(&crate::mock::friendly_server_error(Some(none))), "{none}");
        }
        for other in [AgentErrors::UNLOCK_CANCELLED, AgentErrors::HELLO_MISSING, AgentErrors::WRONG_PASSWORD] {
            assert!(!needs_first_password(other), "{other}");
        }
    }

    #[test]
    fn border_banner_opens_screenshot_borders_page() {
        let _why = br_testwhy::why!("documented: capture-border-off banners open ms-settings:privacy-graphicscapturewithoutborder only on builds >= SCREENSHOT_BORDERS_MIN_BUILD (agents.md 3.12)");
        let a = border_actions("capture-border-off:desktop", BUILD_24H2);
        assert_eq!(Some("ms-settings:privacy-graphicscapturewithoutborder"), a.open_settings);
        assert!(a.check_again);
        assert!(crate::links::open_url(a.open_settings.unwrap(), true).is_ok());
        let old = border_actions("capture-border-off:apps", SCREENSHOT_BORDERS_MIN_BUILD - 1);
        assert_eq!(None, old.open_settings);
        assert!(old.check_again);
        assert_eq!(
            Some(SCREENSHOT_BORDERS_URI),
            border_actions("capture-border-off:apps", SCREENSHOT_BORDERS_MIN_BUILD).open_settings
        );
    }

    #[test]
    fn border_banner_replaces_stalled_hybrid_actions() {
        let _why = br_testwhy::why!("documented: screenshot-border Settings and Check again actions attach only to capture-border-off:* banners, not other capture warnings (agents.md 3.12)");
        for code in ["capture-stalled-hybrid", "capture-wgc", "capture-stalled", "os-integrity"] {
            assert_eq!(BorderActions::default(), border_actions(code, BUILD_24H2), "{code}");
        }
    }

    #[test]
    fn policy_banner_has_no_settings_button() {
        let _why = br_testwhy::why!("documented: capture-border-policy banner offers no Windows Settings or recheck button and directs user to administrator (agents.md 3.12)");
        let a = border_actions("capture-border-policy", BUILD_24H2);
        assert_eq!(None, a.open_settings);
        assert!(!a.check_again);
        let b = banners(&["capture-border-policy".to_string()]);
        assert!(b[0].message.contains("ask your administrator"));
    }

    #[test]
    fn border_dialog_shown_once() {
        let _why = br_testwhy::why!("documented: capture-border dialog records captureBorder in ui.noticesHidden so it shows once and never opens for policy blocks (agents.md 3.10, 3.12)");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let agent = MockAgent::new(MockOptions {
            capture_border: Some("off-desktop".into()),
            ..Default::default()
        });
        let codes = agent.status().warnings;
        assert!(codes.contains(&"capture-border-off:desktop".to_string()), "{codes:?}");
        assert!(!border_dialog_due(&["capture-border-policy".to_string()], ""));
        assert!(border_dialog_due(&codes, &agent.settings().ui.notices_hidden));
        hide_notice(&agent, NOTICE_CAPTURE_BORDER).unwrap();
        assert!(!border_dialog_due(&codes, &agent.settings().ui.notices_hidden));
        assert!(border_dialog_due(&codes, "embPrecision"));
    }

    #[test]
    fn border_recheck_reports_the_new_state() {
        let _why = br_testwhy::why!("documented: capture recheck borderless states map to Success/Warning messages for allowed, off-desktop and off-policy (agents.md 3.12)");
        let msg = |s: &str| border_recheck_message(&br_contracts::CaptureRecheck { borderless: s.to_string() });
        assert_eq!(InfoBarSeverity::Success, msg("allowed").0);
        assert_eq!(InfoBarSeverity::Warning, msg("off-desktop").0);
        assert!(msg("off-policy").1.contains("policy"));
        let agent = crate::mock::MockAgent::new(crate::mock::MockOptions {
            capture_border: Some("off-user".into()),
            ..Default::default()
        });
        use crate::mock::AgentApi;
        assert_eq!("off-user", agent.capture_recheck().unwrap().borderless);
    }

    #[test]
    fn capture_stalled_hybrid_banner_names_the_graphics_setting() {
        let _why = br_testwhy::why!("C1 (943c8fb): hybrid-GPU capture stalls showed generic errors; capture-stalled-hybrid banner must name System > Display > Graphics Power saving");
        let b = banners(&["capture-stalled-hybrid".to_string()]);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].title, "Screen capture cannot start on this laptop");
        assert!(b[0].message.contains("System > Display > Graphics"));
        assert!(b[0].message.contains("BetterRecall.Agent.exe"));
        assert!(b[0].message.contains("Power saving"));
        assert!(b[0].closable);
    }

    #[test]
    fn audio_dropping_banner_has_its_own_copy_and_closes() {
        let _why = br_testwhy::why!("documented: audio-dropping warning renders a closable top banner explaining slow transcription instead of raw warning code (agents.md 3.12)");
        let b = banners(&["audio-dropping".to_string()]);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].title, "Most of your audio is being dropped");
        assert!(b[0].message.contains("can't keep up with the speech"));
        assert!(!b[0].message.starts_with("Warning code:"));
        assert!(b[0].closable);
    }

    #[test]
    fn capture_stalled_codes_each_get_their_own_banner() {
        let _why = br_testwhy::why!("C1 (943c8fb): typed capture stall reasons lacked distinct user guidance; each capture-stalled* code must map to its own banner");
        let codes: Vec<String> = [
            "capture-stalled",
            "capture-stalled-hybrid",
            "capture-stalled-gone",
            "capture-output-stalled",
            "capture-stalled-unknown-reason",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let b = banners(&codes);
        assert_eq!(b.len(), 5);
        assert_eq!(b[0].title, "Screen capture gets no images");
        assert!(b[0].message.contains("Windows keeps saying no when BetterRecall asks for the screen"));
        assert_eq!(b[1].title, "Screen capture cannot start on this laptop");
        assert_eq!(b[2].title, "Screen capture gets no images");
        assert!(b[2].message.contains("The screen layout changed"));
        assert_eq!(b[3].title, "A screen gets no images");
        assert_eq!(
            b[4].message,
            "Warning code: capture-stalled-unknown-reason. The log has details."
        );
    }

    #[test]
    fn donate_prompt_waits_for_unlock_and_shell_dialogs() {
        let _why = br_testwhy::why!("34a9d96: auto donate prompt opened over unlock screen, dialogs or running bench; DonateGate must hold prompt until all blockers clear");
        let clear = DonateGate::default();
        assert!(donate_prompt_allowed(clear));
        let each: [fn(&mut DonateGate); 7] = [
            |g| g.onboarding = true,
            |g| g.locked = true,
            |g| g.unlock_shown = true,
            |g| g.recovery_open = true,
            |g| g.reset_confirm_open = true,
            |g| g.border_dialog_open = true,
            |g| g.bench_running = true,
        ];
        for set in each {
            let mut g = clear;
            set(&mut g);
            assert!(!donate_prompt_allowed(g), "{g:?}");
        }
        let mut after_onboarding = DonateGate { bench_running: true, ..clear };
        assert!(!donate_prompt_allowed(after_onboarding), "a running bench holds the prompt");
        after_onboarding.bench_running = false;
        assert!(donate_prompt_allowed(after_onboarding), "the prompt opens once the bench ends");
    }

    #[test]
    fn dev_mode_banners_follow_active_and_tainted_mock_state() {
        let _why = br_testwhy::why!("documented: Developer Mode requires presence, marks store tainted until purge_all, and drives Active/Tainted and files-damaged-dev-mode banners (agents.md 3.10)");
        use crate::mock::{MockAgent, MockOptions};

        let agent = MockAgent::new(MockOptions::default());
        assert_eq!(
            dev_mode_banner_state(
                agent.settings().developer.mode,
                agent.status().developer_mode_used
            ),
            DevModeBanner::None
        );

        assert!(agent.set_bool_setting("developer.mode", true).is_err());
        agent.confirm_presence(None).unwrap();
        agent.set_bool_setting("developer.mode", true).unwrap();
        assert!(agent.settings().developer.mode);
        assert!(agent.status().developer_mode_used);
        assert_eq!(
            dev_mode_banner_state(
                br_contracts::developer::active_with(agent.settings().developer.mode, false),
                agent.status().developer_mode_used
            ),
            DevModeBanner::Tainted
        );
        assert_eq!(
            dev_mode_banner_state(
                br_contracts::developer::active_with(agent.settings().developer.mode, true),
                agent.status().developer_mode_used
            ),
            DevModeBanner::Active
        );

        agent.set_bool_setting("developer.mode", false).unwrap();
        assert!(!agent.settings().developer.mode);
        assert!(agent.status().developer_mode_used);
        assert_eq!(
            dev_mode_banner_state(
                agent.settings().developer.mode,
                agent.status().developer_mode_used
            ),
            DevModeBanner::Tainted
        );

        agent.purge_all(None, true).unwrap();
        assert!(!agent.status().developer_mode_used);
        assert_eq!(
            dev_mode_banner_state(
                agent.settings().developer.mode,
                agent.status().developer_mode_used
            ),
            DevModeBanner::None
        );

        let b = banners(&["files-damaged-dev-mode".to_string()]);
        assert_eq!(b.len(), 1);
        assert_eq!(InfoBarSeverity::Error, b[0].severity);

        assert_eq!(
            b[0].title,
            "Program files are damaged or changed (Developer Mode: not enforced)"
        );
    }

    #[test]
    fn a_store_without_disk_space_says_how_much_to_free_r3() {
        let _why = br_testwhy::why!("0.8.0 review R3: a store that could not be updated for lack of disk space showed the general storage error; the amount to free up was only in the log");
        assert!(key_lost_texts(false, false, Some("no-space:35"), Some(false)).1.contains("35 MB"));
        assert!(!key_lost_texts(false, false, None, Some(false)).1.contains("MB"));
    }

    #[test]
    fn fake_inference_banner_follows_effective_fake_inference() {
        let _why = br_testwhy::why!("documented: fake inference banner shows in release builds only when both Developer Mode and inference.fake are active (agents.md 3.10, 5)");
        assert!(!fake_inference_banner_visible(false, false, false));
        assert!(!fake_inference_banner_visible(false, false, true));
        assert!(fake_inference_banner_visible(false, true, false));
        assert!(!fake_inference_banner_visible(false, true, true));
        assert!(!fake_inference_banner_visible(true, false, false));
        assert!(!fake_inference_banner_visible(true, false, true));
        assert!(fake_inference_banner_visible(true, true, false));
        assert!(fake_inference_banner_visible(true, true, true));
        let active = br_contracts::developer::active_with(true, false);
        assert!(!fake_inference_banner_visible(active, true, true));
    }

    #[test]
    fn dev_mode_banner_names_unlock_password() {
        let _why = br_testwhy::why!("S1 (e5dd349): Developer Mode banner had stale copy; banner and keys.json must warn that unlock password and Windows Hello are off");
        let key = "Developer Mode is on. Unlock password and Windows Hello are off. Security, privacy and integrity are not guaranteed.";
        assert!(include_str!("shell.rs").contains(&format!("tr(\"{key}\")")));
        assert!(include_str!("../../locales/keys.json").contains(key));
    }
}
