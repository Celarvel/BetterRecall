// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

#![windows_subsystem = "windows"]

mod agent;
mod approval_prompt;
mod args;
mod fluent;
mod integrity_gate;
mod i18n;
mod links;
mod mock;
mod motion;
mod platform;
mod presence;
mod theme;
mod views;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, Entity, QuitMode, WindowBounds, WindowDecorations, WindowHandle,
    WindowOptions, WindowsWindowBackground, px, size,
};
use gpui_component::{Root, TitleBar};

use crate::agent::{PipeAgent, PipeUiEvent, UiExitPolicy};
use crate::args::{LaunchArgs, Page, resolve_demo_assets_dir};
use crate::mock::{AgentApi, MockAgent};
use crate::platform::events::{AppSignal, EventListener, EventNames, acquire_single_instance};
use crate::views::launcher::{LauncherView, ShowMainCallback};
use crate::views::shell::MainShell;

fn main() {
    integrity_gate::enforce();
    if !std::env::args().any(|a| a == "--mock") {
        let _ = std::env::set_current_dir(br_contracts::DataPaths::ensure_run_dir(
            &br_contracts::DataPaths::home(),
        ));
    }
    // Sweep 12 V27: the agent's MCP approval prompt runs on its own, before the single-instance
    // check, so it shows while the app is open too.
    if std::env::args().nth(1).as_deref() == Some(approval_prompt::FLAG) {
        approval_prompt::run();
    }
    let args = LaunchArgs::parse_from_env();
    if let Some(build) = args.mock_build {
        views::edition::set_build_override(build);
    }
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let event_names = EventNames::for_current_home(args.mock);

    let _instance_guard = match acquire_single_instance(&event_names, &raw_args) {
        Some(guard) => guard,
        None => std::process::exit(0),
    };

    if !args.mock {
        let home = br_contracts::DataPaths::home();
        br_core::Log::init(br_contracts::DataPaths::logs_dir(&home), "ui");
        spawn_usage_thread();
    }

    let (sig_tx, sig_rx) = async_channel::bounded::<AppSignal>(16);
    let _event_listener = match EventListener::start(&event_names, sig_tx) {
        Ok(listener) => Some(listener),
        Err(err) => {
            eprintln!("br-ui: named-event listener failed to start: {err}");
            None
        }
    };
    let has_event_listener = _event_listener.is_some();

    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            theme::apply_system_theme(cx);
            i18n::set_current(i18n::resolve("auto"));
            theme::start_theme_watcher(cx);
            motion::init(args.motion.into(), cx);

            let (pipe_tx, pipe_rx) = async_channel::unbounded::<PipeUiEvent>();
            let (agent, pipe_agent): (Arc<dyn AgentApi>, Option<Arc<PipeAgent>>) = if args.mock {
                let m: Arc<dyn AgentApi> = match args.mock_now {
                    Some(now) => Arc::new(MockAgent::with_now(args.mock_options(), now)),
                    None => Arc::new(MockAgent::new(args.mock_options())),
                };
                if args.mock_theme.is_some() || args.mock_accent.is_some() || args.mock_lang.is_some() {
                    let mut s = m.settings();
                    if let Some(t) = &args.mock_theme {
                        s.ui.theme = t.clone();
                    }
                    if let Some(a) = &args.mock_accent {
                        s.ui.catppuccin_accent = a.clone();
                    }
                    if let Some(l) = &args.mock_lang {
                        s.ui.language = l.clone();
                    }
                    match m.apply_settings(s) {
                        Ok(saved) => {
                            theme::apply_theme_setting(&saved.ui.theme, &saved.ui.catppuccin_accent, cx);
                            crate::i18n::apply_language_setting(&saved.ui.language, cx);
                        }
                        Err(e) => eprintln!("br-ui: --mock-theme rejected: {}", e.message),
                    }
                }
                (m, None)
            } else {
                let pipe = PipeAgent::new(platform::current_exe_dir(), pipe_tx);
                pipe.start();
                let a: Arc<dyn AgentApi> = pipe.clone();
                (a, Some(pipe))
            };

            // 0.4.3: report window focus and input for the UI relock timers.
            presence::init(agent.clone(), cx);

            let cursor_display = platform::display_for_cursor(cx);
            let assets_dir = resolve_demo_assets_dir(args.assets_dir.as_ref());
            let is_mock = args.mock;
            // `--mock-capture-flip` turns the exclusion off at run time, like the real setting.
            let mock_capturable = Rc::new(std::cell::Cell::new(args.mock_capturable));
            let capturable_now = {
                let agent = agent.clone();
                let mock_capturable = mock_capturable.clone();
                Rc::new(move || {
                    if is_mock {
                        mock_capturable.get()
                    } else {
                        !agent.settings().security.exclude_own_windows
                    }
                })
            };

            let launcher_handle_slot: Rc<RefCell<Option<WindowHandle<Root>>>> =
                Rc::new(RefCell::new(None));
            let launcher_view_slot: Rc<RefCell<Option<Entity<LauncherView>>>> =
                Rc::new(RefCell::new(None));
            let main_handle_slot: Rc<RefCell<Option<WindowHandle<Root>>>> =
                Rc::new(RefCell::new(None));
            let main_shell_slot: Rc<RefCell<Option<Entity<MainShell>>>> =
                Rc::new(RefCell::new(None));

            let launcher_visible = Rc::new(Cell::new(false));
            let main_visible = Rc::new(Cell::new(false));

            let show_main_cb: ShowMainCallback = {
                let handle_slot = main_handle_slot.clone();
                let shell_slot = main_shell_slot.clone();
                let main_vis = main_visible.clone();
                let cap_fn = capturable_now.clone();
                Rc::new(move |page, group, _window, cx| {
                    if let Some(handle) = *handle_slot.borrow() {
                        let shell_opt = shell_slot.borrow().clone();
                        let cap = cap_fn();
                        main_vis.set(true);
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            if let Some(hwnd) = platform::hwnd_from_window(window) {
                                platform::apply_display_affinity(hwnd, cap);
                                platform::show_hwnd(hwnd);
                            }
                            window.activate();
                            if let Some(shell) = shell_opt {
                                shell.update(cx, |s, cx| s.navigate(page, group, window, cx));
                            }
                        });
                    }
                })
            };

            let show_launcher = if is_mock {
                args.mock_query.is_some()
            } else {
                !args.hidden && !args.page_explicit && args.replay_link.is_none()
            };
            let show_main = if is_mock {
                !args.hidden && args.mock_query.is_none()
            } else {
                !args.hidden && (args.page_explicit || args.replay_link.is_some())
            };

            const MAIN_MIN_WIDTH: f32 = 500.0;
            let launcher_bounds =
                Bounds::centered(cursor_display, size(px(1204.0), px(732.0)), cx);
            let launcher_opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(launcher_bounds)),
                window_min_size: Some(size(px(720.0), px(480.0))),
                titlebar: None,
                window_decorations: Some(WindowDecorations::Client),
                windows_window_background: WindowsWindowBackground::MicaBackdrop,
                display_id: cursor_display,
                is_resizable: true,
                show: false,
                focus: false,
                ..Default::default()
            };

            let initial_query = args.mock_query.clone();
            let open_menu_on_start = args.mock_menu;
            let assets_dir_for_launcher = assets_dir.clone();
            let agent_for_launcher = agent.clone();
            let launcher_view_slot_init = launcher_view_slot.clone();
            let launcher_vis_init = launcher_visible.clone();
            let main_vis_for_launcher = main_visible.clone();
            let initial_capturable = capturable_now();

            let launcher_window = cx
                .open_window(launcher_opts, move |window, cx| {
                    window.set_window_title("BetterRecall");
                    if let Some(hwnd) = platform::hwnd_from_window(window) {
                        platform::configure_launcher_hwnd(hwnd);
                        platform::apply_display_affinity(hwnd, initial_capturable);
                    }
                    // 0.4.3: Windows' show/hide window animations follow the motion setting.
                    motion::apply_to_window(window, cx);
                    theme::follow_app_theme(window, cx);
                    let view = cx.new(|cx| {
                        LauncherView::new(
                            agent_for_launcher.clone(),
                            initial_query,
                            open_menu_on_start,
                            assets_dir_for_launcher,
                            initial_capturable,
                            show_main_cb,
                            window,
                            cx,
                        )
                    });
                    let agent_for_vis = agent_for_launcher.clone();
                    let lv = launcher_vis_init.clone();
                    let mv = main_vis_for_launcher.clone();
                    let mv_probe = main_vis_for_launcher.clone();
                    view.update(cx, |v, _cx| {
                        v.set_main_visible_probe(mv_probe);
                        v.set_on_visibility_changed(Rc::new(move |shown, cx| {
                            lv.set(shown);
                            if !shown
                                && !is_mock
                                && UiExitPolicy::should_exit(
                                    agent_for_vis.is_agent_dead(),
                                    false,
                                    mv.get(),
                                )
                            {
                                cx.quit();
                            }
                        }));
                    });

                    let view_close = view.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        view_close.update(cx, |v, cx| v.hide_launcher(window, cx));
                        false
                    });
                    if show_launcher {
                        launcher_vis_init.set(true);
                        let always_on_top = agent_for_launcher.settings().ui.search_always_on_top;
                        if let Some(hwnd) = platform::hwnd_from_window(window) {
                            platform::center_launcher_on_cursor_monitor(
                                hwnd,
                                1204.0,
                                732.0,
                                window.scale_factor(),
                            );
                            platform::set_launcher_topmost(hwnd, always_on_top);
                            platform::show_hwnd(hwnd);
                        }
                        window.activate();
                        if !open_menu_on_start {
                            view.update(cx, |v, cx| v.focus_search_and_select_all(window, cx));
                        }
                    }
                    *launcher_view_slot_init.borrow_mut() = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .ok();
            *launcher_handle_slot.borrow_mut() = launcher_window;

            let show_launcher_cb: crate::views::shell::ShowLauncherCallback = {
                let handle_slot = launcher_handle_slot.clone();
                let view_slot = launcher_view_slot.clone();
                let cap_fn = capturable_now.clone();
                Rc::new(move |_window, cx| {
                    if let Some(handle) = *handle_slot.borrow() {
                        let view_opt = view_slot.borrow().clone();
                        let cap = cap_fn();
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            if let Some(view) = view_opt {
                                view.update(cx, |v, cx| {
                                    v.set_capturable(cap);
                                    v.show_launcher(None, false, window, cx);
                                });
                            }
                        });
                    }
                })
            };

            let on_settings_changed_cb: crate::views::update_page::SettingsChangedCallback = {
                let handle_slot = launcher_handle_slot.clone();
                let view_slot = launcher_view_slot.clone();
                let main_h_slot = main_handle_slot.clone();
                let cap_fn = capturable_now.clone();
                let agent_s = agent.clone();
                Rc::new(move |window, cx| {
                    let cap = cap_fn();
                    // The callback runs inside one of the two windows (Settings save), where
                    // `update_window` on that same window fails: apply to it directly too.
                    if let Some(hwnd) = platform::hwnd_from_window(window) {
                        platform::apply_display_affinity(hwnd, cap);
                    }
                    if !is_mock {
                        let settings = agent_s.settings();
                        br_core::Log::set_level(br_core::Log::parse_level(Some(
                            &settings.log.level,
                        )));
                        let ui = settings.ui;
                        theme::apply_theme_setting(&ui.theme, &ui.catppuccin_accent, cx);
                        crate::i18n::apply_language_setting(&ui.language, cx);
                    }
                    if let Some(handle) = *handle_slot.borrow() {
                        let view_opt = view_slot.borrow().clone();
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            if let Some(hwnd) = platform::hwnd_from_window(window) {
                                platform::apply_display_affinity(hwnd, cap);
                            }
                            if let Some(view) = view_opt {
                                view.update(cx, |v, cx| {
                                    v.set_capturable(cap);
                                    v.on_settings_changed(window, cx);
                                });
                            }
                        });
                    }
                    if let Some(handle) = *main_h_slot.borrow() {
                        let _ = cx.update_window(handle.into(), |_, window, _cx| {
                            if let Some(hwnd) = platform::hwnd_from_window(window) {
                                platform::apply_display_affinity(hwnd, cap);
                            }
                        });
                    }
                })
            };

            let main_bounds = Bounds::centered(cursor_display, size(px(1200.0), px(800.0)), cx);
            let mut main_opts = TitleBar::window_options();
            main_opts.window_bounds = Some(WindowBounds::Windowed(main_bounds));
            // U29: below 641 px the nav pane turns Minimal (WinUI `PaneDisplayMode="Auto"`), so the
            // minimum must sit under that; settings rows stack their control under the text there.
            main_opts.window_min_size = Some(size(px(MAIN_MIN_WIDTH), px(480.0)));
            main_opts.windows_window_background = WindowsWindowBackground::MicaBackdrop;
            main_opts.display_id = cursor_display;
            main_opts.show = false;
            main_opts.focus = false;
            if let Some(ref mut tb) = main_opts.titlebar {
                tb.title = Some("BetterRecall".into());
            }

            let args_for_main = args.clone();
            let assets_dir_for_main = assets_dir.clone();
            let agent_for_main = agent.clone();
            let main_shell_slot_init = main_shell_slot.clone();
            let main_vis_init = main_visible.clone();
            let launcher_vis_for_main = launcher_visible.clone();
            let pipe_for_quit = pipe_agent.clone();

            let settings_changed_for_flip = on_settings_changed_cb.clone();
            let main_window = cx
                .open_window(main_opts, move |window, cx| {
                    if let Some(hwnd) = platform::hwnd_from_window(window) {
                        platform::apply_display_affinity(hwnd, initial_capturable);
                    }
                    // 0.4.3: Windows' show/hide window animations follow the motion setting.
                    motion::apply_to_window(window, cx);
                    theme::follow_app_theme(window, cx);
                    let shell = cx.new(|cx| {
                        MainShell::new(
                            agent_for_main.clone(),
                            &args_for_main,
                            show_main,
                            assets_dir_for_main,
                            show_launcher_cb,
                            on_settings_changed_cb,
                            window,
                            cx,
                        )
                    });
                    let shell_close = shell.clone();
                    let agent_close = agent_for_main.clone();
                    let mv = main_vis_init.clone();
                    let lv = launcher_vis_for_main.clone();
                    let pipe_close = pipe_for_quit.clone();
                    // App.HideMain / MainWindow.HideMain: closing the window and Consent "Not now" both land here.
                    let hide_main: crate::views::shell::HideMainFn = Rc::new(move |window, cx| {
                        if is_mock {
                            cx.quit();
                            return;
                        }
                        mv.set(false);
                        if let Some(hwnd) = platform::hwnd_from_window(window) {
                            platform::exclude_before_hide(hwnd);
                        }
                        window.set_visible(false);
                        platform::schedule_hover_check(window, cx);
                        shell_close.update(cx, |s, cx| s.on_hidden(window, cx));
                        if UiExitPolicy::should_exit(agent_close.is_agent_dead(), lv.get(), false) {
                            if let Some(ref pipe) = pipe_close {
                                pipe.shutdown();
                            }
                            cx.quit();
                        }
                    });
                    shell.read(cx).hide_main_hook.borrow_mut().replace(hide_main.clone());
                    window.on_window_should_close(cx, move |window, cx| {
                        hide_main(window, cx);
                        is_mock
                    });
                    if show_main {
                        main_vis_init.set(true);
                        if let Some(hwnd) = platform::hwnd_from_window(window) {
                            platform::show_hwnd(hwnd);
                        }
                        window.activate();
                        shell.update(cx, |s, cx| s.focus_initial(window, cx));
                    }
                    *main_shell_slot_init.borrow_mut() = Some(shell.clone());
                    cx.new(|cx| Root::new(shell, window, cx))
                })
                .ok();
            *main_handle_slot.borrow_mut() = main_window;

            // Repro for the capture ghost (0.4.2-Prerelease): 6 s after start, clear the exclusion
            // through the same callback a real `security.excludeOwnWindows` change runs.
            if args.mock_capture_flip
                && let Some(handle) = main_window
            {
                let flip = mock_capturable.clone();
                let cb = settings_changed_for_flip;
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(6)).await;
                    flip.set(true);
                    let _ = cx.update_window(handle.into(), |_, window, cx| cb(window, cx));
                })
                .detach();
            }

            if show_main || show_launcher {
                cx.activate(true);
            }

            if has_event_listener {
                let lv_slot = launcher_view_slot.clone();
                let ms_slot = main_shell_slot.clone();
                let pipe_sig = pipe_agent.clone();
                let cap_fn = capturable_now.clone();
                let mv_sig = main_visible.clone();
                cx.spawn(async move |cx| {
                    while let Ok(sig) = sig_rx.recv().await {
                        match sig {
                            AppSignal::ShowLauncher => {
                                if let Some(handle) = launcher_window {
                                    let view_opt = lv_slot.borrow().clone();
                                    let cap = cap_fn();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(view) = view_opt {
                                            view.update(cx, |v, cx| {
                                                v.set_capturable(cap);
                                                v.show_launcher(None, false, window, cx);
                                            });
                                        }
                                    });
                                }
                            }
                            AppSignal::Activate(raw) => {
                                let parsed = LaunchArgs::try_parse(raw).unwrap_or_default();
                                if parsed.hidden {
                                    continue;
                                }
                                let cap = cap_fn();
                                if let Some(q) = parsed.mock_query {
                                    if let Some(handle) = launcher_window {
                                        let view_opt = lv_slot.borrow().clone();
                                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                                            if let Some(view) = view_opt {
                                                view.update(cx, |v, cx| {
                                                    v.set_capturable(cap);
                                                    v.show_launcher(
                                                        Some(&q),
                                                        parsed.mock_menu,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        });
                                    }
                                } else if parsed.page_explicit || parsed.replay_link.is_some() {
                                    if let Some(handle) = main_window {
                                        let shell_opt = ms_slot.borrow().clone();
                                        let param =
                                            parsed.settings_group.or(parsed.replay_link);
                                        mv_sig.set(true);
                                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                                            if let Some(hwnd) = platform::hwnd_from_window(window) {
                                                platform::apply_display_affinity(hwnd, cap);
                                                platform::show_hwnd(hwnd);
                                            }
                                            window.activate();
                                            if let Some(shell) = shell_opt {
                                                shell.update(cx, |s, cx| {
                                                    s.navigate(parsed.page, param, window, cx);
                                                });
                                            }
                                        });
                                    }
                                } else if let Some(handle) = launcher_window {
                                    let view_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(view) = view_opt {
                                            view.update(cx, |v, cx| {
                                                v.set_capturable(cap);
                                                v.show_launcher(None, false, window, cx);
                                            });
                                        }
                                    });
                                }
                            }
                            AppSignal::Quit => {
                                if let Some(ref pipe) = pipe_sig {
                                    pipe.shutdown();
                                }
                                cx.update(|cx| cx.quit());
                                break;
                            }
                        }
                    }
                })
                .detach();
            }

            if let Some(pipe) = pipe_agent {
                let lv_slot = launcher_view_slot.clone();
                let ms_slot = main_shell_slot.clone();
                let lv_vis = launcher_visible.clone();
                let mv_vis = main_visible.clone();
                let cap_fn = capturable_now.clone();
                let agent_ev = agent.clone();
                cx.spawn(async move |cx| {
                    while let Ok(ev) = pipe_rx.recv().await {
                        match ev {
                            PipeUiEvent::StatusChanged => {
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| v.on_status_changed(cx));
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| s.on_status_changed(cx));
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::ConnectionChanged => {
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| v.on_connection_changed(cx));
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| s.on_connection_changed(cx));
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::Reconnected => {
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| v.on_reconnected(cx));
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| s.on_reconnected(window, cx));
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::LockedChanged(locked) => {
                                // Sweep 10 M11: a panic or lock can change settings on the agent
                                // side (Bypass off) and an unlock follows MCP/CLI changes; fetch
                                // them off the UI thread (SettingsLoaded then refreshes the pages).
                                {
                                    let a = agent_ev.clone();
                                    let _ = std::thread::Builder::new()
                                        .name("settings-refresh".into())
                                        .spawn(move || {
                                            let _ = a.refresh_settings();
                                        });
                                }
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| {
                                                v.on_locked_changed(locked, window, cx)
                                            });
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| {
                                                s.on_locked_changed(locked, window, cx)
                                            });
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::SettingsLoaded => {
                                let cap = cap_fn();
                                let settings = agent_ev.settings();
                                br_core::Log::set_level(br_core::Log::parse_level(Some(
                                    &settings.log.level,
                                )));
                                let theme_ui = settings.ui;
                                cx.update(|cx| {
                                    theme::apply_theme_setting(&theme_ui.theme, &theme_ui.catppuccin_accent, cx);
                                    crate::i18n::apply_language_setting(&theme_ui.language, cx);
                                });
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(hwnd) = platform::hwnd_from_window(window) {
                                            platform::apply_display_affinity(hwnd, cap);
                                        }
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| {
                                                v.set_capturable(cap);
                                                v.on_settings_changed(window, cx);
                                            });
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(hwnd) = platform::hwnd_from_window(window) {
                                            platform::apply_display_affinity(hwnd, cap);
                                        }
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| s.on_settings_loaded(window, cx));
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::ConsentNeeded => {
                                // App.ShowMain("consent"): a restarted agent reset capture.consented (D2), so the
                                // consent page comes up even when the UI was hidden; the launcher goes away.
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let cap = cap_fn();
                                    mv_vis.set(true);
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(hwnd) = platform::hwnd_from_window(window) {
                                            platform::apply_display_affinity(hwnd, cap);
                                            platform::show_hwnd(hwnd);
                                        }
                                        window.activate();
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| {
                                                s.navigate(Page::Consent, None, window, cx)
                                            });
                                        }
                                    });
                                }
                                // Sweep 12 Dc13: hide the launcher after the main window is shown, as the
                                // footer links do: a show after the hide cancelled its capture-exclusion check.
                                if let Some(handle) = launcher_window
                                    && lv_vis.get()
                                {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| v.hide_launcher(window, cx));
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::Removed(rem) => {
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let rem_l = rem.clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| v.on_removed(&rem_l, cx));
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| s.on_removed(&rem, cx));
                                        }
                                    });
                                }
                            }
                            PipeUiEvent::AgentExited => {
                                if UiExitPolicy::should_exit(true, lv_vis.get(), mv_vis.get()) {
                                    pipe.shutdown();
                                    cx.update(|cx| cx.quit());
                                    break;
                                }
                                if let Some(handle) = launcher_window {
                                    let v_opt = lv_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(v) = v_opt {
                                            v.update(cx, |v, cx| v.on_connection_changed(cx));
                                        }
                                    });
                                }
                                if let Some(handle) = main_window {
                                    let s_opt = ms_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, _w, cx| {
                                        if let Some(s) = s_opt {
                                            s.update(cx, |s, cx| s.on_connection_changed(cx));
                                        }
                                    });
                                }
                            }
                        }
                    }
                })
                .detach();
            }
        });
}

fn spawn_usage_thread() {
    let _ = std::thread::Builder::new()
        .name("br-ui-usage".into())
        .spawn(|| {
            let pid = std::process::id();
            let mut prev = None;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
                if br_core::Log::level() != br_core::LogLevel::Debug {
                    continue;
                }
                let cur = br_contracts::usage::sample_process(pid);
                br_core::Log::debug(&br_contracts::usage::format_process_usage(
                    "ui",
                    &cur,
                    prev.as_ref(),
                ));
                prev = Some(cur);
            }
        });
}
