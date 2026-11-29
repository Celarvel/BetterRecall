// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

#![windows_subsystem = "windows"]

mod args;
mod fluent;
mod links;
mod mock;
mod motion;
mod platform;
mod theme;
mod views;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, Entity, QuitMode, WindowBounds, WindowDecorations, WindowHandle,
    WindowOptions, WindowsWindowBackground, px, size,
};
use gpui_component::{Root, TitleBar};

use crate::args::{LaunchArgs, resolve_demo_assets_dir};
use crate::mock::{AgentApi, MockAgent};
use crate::platform::events::{AppSignal, EventListener, acquire_single_instance};
use crate::views::launcher::{LauncherView, ShowMainCallback};
use crate::views::shell::MainShell;

fn main() {
    let args = LaunchArgs::parse_from_env();
    if !args.mock {
        std::process::exit(2);
    }

    let _instance_guard = match acquire_single_instance() {
        Some(guard) => guard,
        None => std::process::exit(0),
    };

    let (sig_tx, sig_rx) = async_channel::bounded::<AppSignal>(8);
    let _event_listener = match EventListener::start(sig_tx) {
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
            theme::start_theme_watcher(cx);
            motion::init(args.motion.into(), cx);

            let agent: Arc<dyn AgentApi> = match args.mock_now {
                Some(now) => Arc::new(MockAgent::with_now(args.mock_options(), now)),
                None => Arc::new(MockAgent::new(args.mock_options())),
            };
            let cursor_display = platform::display_for_cursor(cx);
            let assets_dir = resolve_demo_assets_dir(args.assets_dir.as_ref());
            let capturable = args.mock_capturable;

            // Warm window handles & view slots so Launcher and MainShell can cross-activate.
            let launcher_handle_slot: Rc<RefCell<Option<WindowHandle<Root>>>> =
                Rc::new(RefCell::new(None));
            let launcher_view_slot: Rc<RefCell<Option<Entity<LauncherView>>>> =
                Rc::new(RefCell::new(None));
            let main_handle_slot: Rc<RefCell<Option<WindowHandle<Root>>>> =
                Rc::new(RefCell::new(None));
            let main_shell_slot: Rc<RefCell<Option<Entity<MainShell>>>> =
                Rc::new(RefCell::new(None));

            // Callback allowing LauncherWindow footer links & Replay button to show MainWindow.
            let show_main_cb: ShowMainCallback = {
                let handle_slot = main_handle_slot.clone();
                let shell_slot = main_shell_slot.clone();
                Rc::new(move |page, group, _window, cx| {
                    if let Some(handle) = *handle_slot.borrow() {
                        let shell_opt = shell_slot.borrow().clone();
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            if let Some(hwnd) = platform::hwnd_from_window(window) {
                                platform::apply_display_affinity(hwnd, capturable);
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

            // 1. Launcher window (WinUI LauncherWindow: 1204×732 client / 1220×740 outer,
            // borderless rounded Mica, topmost, hidden unless --mock-query).
            // Always open hidden so WDA_EXCLUDEFROMCAPTURE is applied before the first show.
            let show_launcher = args.mock_query.is_some();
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

            let launcher_window = cx
                .open_window(launcher_opts, move |window, cx| {
                    // Same title as the WinUI launcher (App_Name); also what tools find the window by.
                    window.set_window_title("BetterRecall");
                    if let Some(hwnd) = platform::hwnd_from_window(window) {
                        platform::configure_launcher_hwnd(hwnd);
                        platform::apply_display_affinity(hwnd, capturable);
                    }
                    let view = cx.new(|cx| {
                        LauncherView::new(
                            agent_for_launcher.clone(),
                            initial_query,
                            open_menu_on_start,
                            assets_dir_for_launcher,
                            capturable,
                            show_main_cb,
                            window,
                            cx,
                        )
                    });
                    let view_close = view.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        view_close.update(cx, |v, cx| v.hide_launcher(window, cx));
                        false
                    });
                    if show_launcher {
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

            // Callback allowing MainShell (Home Quick access "Search", StatusBar "Search")
            // to open the warm Launcher window.
            let show_launcher_cb: crate::views::shell::ShowLauncherCallback = {
                let handle_slot = launcher_handle_slot.clone();
                let view_slot = launcher_view_slot.clone();
                Rc::new(move |_window, cx| {
                    if let Some(handle) = *handle_slot.borrow() {
                        let view_opt = view_slot.borrow().clone();
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            if let Some(view) = view_opt {
                                view.update(cx, |v, cx| {
                                    v.show_launcher(None, false, window, cx);
                                });
                            }
                        });
                    }
                })
            };

            // Callback allowing MainShell (Settings Save, Home feature toggles, Shortcuts) to notify
            // LauncherView immediately — even while hidden (S8-5).
            let on_settings_changed_cb: crate::views::update_page::SettingsChangedCallback = {
                let handle_slot = launcher_handle_slot.clone();
                let view_slot = launcher_view_slot.clone();
                Rc::new(move |_window, cx| {
                    if let Some(handle) = *handle_slot.borrow() {
                        let view_opt = view_slot.borrow().clone();
                        let _ = cx.update_window(handle.into(), |_, window, cx| {
                            if let Some(view) = view_opt {
                                view.update(cx, |v, cx| v.on_settings_changed(window, cx));
                            }
                        });
                    }
                })
            };

            // 2. Main window (WinUI MainWindow.xaml.cs: default 1200x800, min 640x480, MicaBackdrop,
            // custom 48px tall transparent title bar).
            // Open hidden first so WDA_EXCLUDEFROMCAPTURE is applied before the first show.
            let show_main = !args.hidden && args.mock_query.is_none();
            let main_bounds = Bounds::centered(cursor_display, size(px(1200.0), px(800.0)), cx);
            let mut main_opts = TitleBar::window_options();
            main_opts.window_bounds = Some(WindowBounds::Windowed(main_bounds));
            main_opts.window_min_size = Some(size(px(640.0), px(480.0)));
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
            let main_window = cx
                .open_window(main_opts, move |window, cx| {
                    if let Some(hwnd) = platform::hwnd_from_window(window) {
                        platform::apply_display_affinity(hwnd, capturable);
                    }
                    window.on_window_should_close(cx, |_window, cx| {
                        cx.quit();
                        true
                    });
                    let shell = cx.new(|cx| {
                        MainShell::new(
                            agent_for_main,
                            &args_for_main,
                            show_main,
                            assets_dir_for_main,
                            show_launcher_cb,
                            on_settings_changed_cb,
                            window,
                            cx,
                        )
                    });
                    if show_main {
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

            if show_main || show_launcher {
                cx.activate(true);
            }

            if has_event_listener {
                cx.spawn(async move |cx| {
                    while let Ok(sig) = sig_rx.recv().await {
                        match sig {
                            AppSignal::ShowLauncher => {
                                if let Some(handle) = launcher_window {
                                    let view_opt = launcher_view_slot.borrow().clone();
                                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                                        if let Some(view) = view_opt {
                                            view.update(cx, |v, cx| {
                                                v.show_launcher(None, false, window, cx);
                                            });
                                        }
                                    });
                                }
                            }
                            AppSignal::Quit => {
                                cx.update(|cx| cx.quit());
                                break;
                            }
                        }
                    }
                })
                .detach();
            }
        });
}
