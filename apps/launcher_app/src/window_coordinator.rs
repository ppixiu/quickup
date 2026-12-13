//! 单实例窗口编排器（`WindowCoordinator` + 统一 `CommandBus` 单点调度）
//!
//! 统一接收来自全局热键、二次启动唤醒、托盘菜单、快搜框与大结果窗的 `AppCommand`，
//! 集中管理所有窗口生命周期与系统线程联动，彻底消除跨窗口回调闭包网。

use crate::full_window::FullWindowView;
use crate::quick_bar::QuickBarView;
use crate::settings_window::SettingsView;
use crate::tray_menu::{TRAY_MENU_H, TRAY_MENU_W, TrayMenuView};
use gpui_kit::*;
use launcher_core::engine::LauncherEngine;
use launcher_core::{AppCommand, CommandBus};
use launcher_platform::{NativeWindowHandle, SystemEvent, SystemThreadHandle};
use std::sync::Arc;

type SettingsSlot = Option<(AnyWindowHandle, Option<NativeWindowHandle>)>;
type FullWindowSlot = Option<(AnyWindowHandle, Entity<FullWindowView>, Option<NativeWindowHandle>)>;

/// 启动并编排 QuickUp 全部应用窗口与统一 `CommandBus` 事件循环
pub fn bootstrap_windows(
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    sys_rx: flume::Receiver<SystemEvent>,
    wake_rx: flume::Receiver<()>,
    show_on_boot: bool,
    cx: &mut App,
) {
    let (cmd_bus, cmd_rx) = CommandBus::new();

    // 1. 将 Win32 系统线程事件与单实例唤醒统一翻译为标准 AppCommand
    bridge_external_events(sys_rx, wake_rx, cmd_bus.clone(), cx);

    // 2. 预创建常驻隐藏的快搜框与主题化托盘菜单窗
    let quick_bar_task = open_quick_bar_window(engine.clone(), cmd_bus.clone(), cx);
    let tray_menu_task = open_tray_menu_window(engine.clone(), sys_handle.clone(), cmd_bus.clone(), cx);

    cx.spawn(async move |cx| {
        let Ok((qb_window, qb_view)) = quick_bar_task.await else {
            tracing::error!("创建 QuickBar 窗口失败");
            return;
        };
        let tray_menu_pair = tray_menu_task.await.ok();
        let tm_hwnd = tray_menu_pair.as_ref().and_then(|(w, v)| {
            w.update(cx, |_, _, cx| v.read(cx).hwnd()).ok().flatten()
        });
        if let Some(h) = tm_hwnd {
            let _ = launcher_platform::configure_quick_bar_window(h);
            sys_handle.set_tray_menu_hwnd(h);
        }

        let qb_hwnd = qb_window
            .update(cx, |_, _, cx| {
                let sys_for_hide = sys_handle.clone();
                qb_view.update(cx, |v, _| {
                    v.set_on_hide(Arc::new(move || {
                        sys_for_hide.set_mouse_dismiss_enabled(false);
                    }));
                });
                qb_view.read(cx).hwnd()
            })
            .ok()
            .flatten();

        if let Some(h) = qb_hwnd {
            let _ = launcher_platform::configure_quick_bar_window(h);
            sys_handle.set_quick_bar_hwnd(h);
            if show_on_boot {
                let _ = launcher_platform::show_and_focus_window(h);
                sys_handle.set_mouse_dismiss_enabled(true);
            }
        }
        if show_on_boot {
            let _ = qb_window.update(cx, |_, window, cx| {
                window.activate_window();
                qb_view.update(cx, |view, cx| view.on_show(window, cx));
            });
        }

        run_command_loop(
            cmd_rx,
            cmd_bus,
            engine,
            sys_handle,
            qb_hwnd,
            qb_window,
            qb_view,
            tm_hwnd,
            tray_menu_pair,
            cx,
        )
        .await;
    })
    .detach();
}

fn bridge_external_events(
    sys_rx: flume::Receiver<SystemEvent>,
    wake_rx: flume::Receiver<()>,
    cmd_bus: CommandBus,
    cx: &mut App,
) {
    let wake_bus = cmd_bus.clone();
    cx.spawn(async move |_| {
        while wake_rx.recv_async().await.is_ok() {
            wake_bus.dispatch(AppCommand::ShowQuickBar);
        }
    })
    .detach();

    cx.spawn(async move |_| {
        while let Ok(ev) = sys_rx.recv_async().await {
            let cmd = match ev {
                SystemEvent::ToggleQuickBar => AppCommand::ToggleQuickBar,
                SystemEvent::OpenTrayMenu { x, y } => AppCommand::OpenTrayMenu { x, y },
                SystemEvent::StartCapture => AppCommand::StartScreenCapture,
                SystemEvent::PinClipboard => AppCommand::PinFromClipboard,
                SystemEvent::OpenClipboardHistory => AppCommand::OpenClipboardHistory,
                SystemEvent::OpenSettings => AppCommand::OpenSettings,
                SystemEvent::QuitApp => AppCommand::QuitApp,
                SystemEvent::ClipboardChanged { .. } => continue,
            };
            cmd_bus.dispatch(cmd);
        }
    })
    .detach();
}

fn open_quick_bar_window(
    engine: Arc<LauncherEngine>,
    cmd_bus: CommandBus,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<QuickBarView>)>> {
    let bounds = Bounds::centered(None, size(px(680.), px(460.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            focus: false,
            show: false,
            is_resizable: false,
            ..Default::default()
        },
        cx,
        move |window, cx| cx.new(|cx| QuickBarView::new(engine, cmd_bus, window, cx)),
    )
}

fn open_tray_menu_window(
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    cmd_bus: CommandBus,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<TrayMenuView>)>> {
    let bounds = Bounds::centered(None, size(px(TRAY_MENU_W), px(TRAY_MENU_H)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            focus: false,
            show: false,
            is_resizable: false,
            ..Default::default()
        },
        cx,
        move |window, cx| cx.new(|cx| TrayMenuView::new(engine, sys_handle, cmd_bus, window, cx)),
    )
}

fn open_settings_window(
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<SettingsView>)>> {
    let bounds = Bounds::centered(None, size(px(860.), px(620.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(720.), px(480.))),
            ..Default::default()
        },
        cx,
        move |window, cx| cx.new(|cx| SettingsView::new(engine, sys_handle, window, cx)),
    )
}

fn open_full_window(
    engine: Arc<LauncherEngine>,
    initial_query: String,
    cmd_bus: CommandBus,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<FullWindowView>)>> {
    let bounds = Bounds::centered(None, size(px(1160.), px(680.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(860.), px(520.))),
            ..Default::default()
        },
        cx,
        move |window, cx| cx.new(|cx| FullWindowView::new(engine, initial_query, cmd_bus, window, cx)),
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_command_loop(
    cmd_rx: flume::Receiver<AppCommand>,
    cmd_bus: CommandBus,
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    qb_hwnd: Option<NativeWindowHandle>,
    qb_window: AnyWindowHandle,
    qb_view: Entity<QuickBarView>,
    tm_hwnd: Option<NativeWindowHandle>,
    tray_menu_pair: Option<(AnyWindowHandle, Entity<TrayMenuView>)>,
    cx: &mut AsyncApp,
) {
    let mut settings_slot: SettingsSlot = None;
    let mut full_slot: FullWindowSlot = None;

    let show_qb = |cx: &mut AsyncApp| {
        if let Some(h) = qb_hwnd {
            let _ = launcher_platform::show_and_focus_window(h);
            sys_handle.set_mouse_dismiss_enabled(true);
            let _ = qb_window.update(cx, |_, window, cx| {
                window.activate_window();
                qb_view.update(cx, |view, cx| view.on_show(window, cx));
            });
        }
    };
    let hide_qb = || {
        if let Some(h) = qb_hwnd {
            let _ = launcher_platform::hide_window(h);
            sys_handle.set_mouse_dismiss_enabled(false);
        }
    };

    while let Ok(cmd) = cmd_rx.recv_async().await {
        match cmd {
            AppCommand::ToggleQuickBar => {
                if qb_hwnd.is_some_and(launcher_platform::is_window_visible) {
                    hide_qb();
                } else {
                    show_qb(cx);
                }
            }
            AppCommand::ShowQuickBar => show_qb(cx),
            AppCommand::HideQuickBar => hide_qb(),
            AppCommand::OpenFullWindow { query } => {
                hide_qb();
                if let Some((handle, view, hwnd)) = &full_slot {
                    if let Some(h) = *hwnd {
                        let _ = launcher_platform::show_normal_and_focus(h);
                    }
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |v, cx| v.set_query_and_focus(query, window, cx));
                    });
                    continue;
                }
                let eng = engine.clone();
                let bus = cmd_bus.clone();
                let task = cx.update(|cx| open_full_window(eng, query, bus, cx));
                if let Ok((handle, view)) = task.await {
                    let hwnd = handle
                        .update(cx, |_, window, cx| {
                            window.activate_window();
                            view.update(cx, |v, cx| v.focus_input(window, cx));
                            launcher_platform::extract_native_window_handle(window)
                        })
                        .ok()
                        .flatten();
                    if let Some(h) = hwnd {
                        let _ = launcher_platform::show_normal_and_focus(h);
                    }
                    full_slot = Some((handle, view, hwnd));
                }
            }
            AppCommand::OpenSettings => {
                hide_qb();
                if let Some((_, Some(h))) = &settings_slot {
                    let _ = launcher_platform::show_normal_and_focus(*h);
                    continue;
                }
                let eng = engine.clone();
                let sys = sys_handle.clone();
                let task = cx.update(|cx| open_settings_window(eng, sys, cx));
                if let Ok((handle, _)) = task.await {
                    let hwnd = handle
                        .update(cx, |_, window, _| {
                            launcher_platform::extract_native_window_handle(window)
                        })
                        .ok()
                        .flatten();
                    settings_slot = Some((handle, hwnd));
                }
            }
            AppCommand::OpenTrayMenu { x, y } => {
                if let (Some(h), Some((tm_win, tm_view))) = (tm_hwnd, &tray_menu_pair) {
                    let _ = tm_win.update(cx, |_, _, cx| {
                        tm_view.update(cx, |view, cx| {
                            view.set_popup_anchor(x, y);
                            view.refresh_status(cx);
                        });
                    });
                    let _ = launcher_platform::show_popup_at(h, x, y, TRAY_MENU_W as i32, TRAY_MENU_H as i32);
                    sys_handle.set_mouse_dismiss_enabled(true);
                    let _ = tm_win.update(cx, |_, window, cx| {
                        tm_view.update(cx, |view, cx| view.focus_menu(window, cx));
                    });
                }
            }
            AppCommand::RefreshApps => {
                let eng = engine.clone();
                cx.background_executor()
                    .spawn(async move {
                        let count = eng.refresh_apps();
                        tracing::info!(count, "命令总线已后台刷新本机应用索引");
                    })
                    .detach();
            }
            AppCommand::RebuildFileIndex => {
                let eng = engine.clone();
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = eng.trigger_index_rebuild() {
                            tracing::error!(error = %err, "命令总线触发重建磁盘索引失败");
                        }
                    })
                    .detach();
            }
            AppCommand::StartScreenCapture
            | AppCommand::PinFromClipboard
            | AppCommand::OpenClipboardHistory => {
                tracing::info!(?cmd, "收到扩展功能命令（待 Phase 3/4 功能模块接入）");
            }
            AppCommand::QuitApp => {
                sys_handle.shutdown();
                engine.shutdown_index_service();
                cx.update(|cx| cx.quit());
                break;
            }
        }
    }
}
