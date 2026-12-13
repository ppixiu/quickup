//! 单实例窗口编排器（`WindowCoordinator`）
//!
//! 统一管理快搜框（`QuickBar`）、全盘大窗口（`FullWindow`）、偏好设置窗口（`SettingsWindow`）
//! 及主题自适应托盘弹窗（`TrayMenu`）的生命周期与单实例前激活，保持 `main.rs` 应用壳层职责纯粹。

use crate::full_window::FullWindowView;
use crate::quick_bar::{QuickBarView, extract_native_hwnd};
use crate::settings_window::SettingsView;
use crate::tray_menu::{TRAY_MENU_H, TRAY_MENU_W, TrayMenuActions, TrayMenuView};
use gpui_kit::*;
use launcher_core::engine::LauncherEngine;
use platform_win::{NativeHwnd, SystemEvent, SystemThreadHandle};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

type SettingsSlot = Rc<RefCell<Option<(AnyWindowHandle, Option<NativeHwnd>)>>>;
type FullWindowSlot = Rc<RefCell<Option<(AnyWindowHandle, Entity<FullWindowView>, Option<NativeHwnd>)>>>;

/// 启动并编排 QuickUp 全部应用窗口与 Win32 系统事件桥接
pub fn bootstrap_windows(
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    sys_rx: flume::Receiver<SystemEvent>,
    wake_rx: flume::Receiver<()>,
    show_on_boot: bool,
    cx: &mut App,
) {
    let qb_hwnd_shared: Rc<RefCell<Option<NativeHwnd>>> = Rc::new(RefCell::new(None));
    let open_settings_cb = spawn_settings_dispatcher(
        engine.clone(),
        sys_handle.clone(),
        qb_hwnd_shared.clone(),
        cx,
    );
    let open_full_cb = spawn_full_window_dispatcher(
        engine.clone(),
        qb_hwnd_shared.clone(),
        open_settings_cb.clone(),
        cx,
    );

    let quick_bar_task = open_quick_bar_window(
        engine.clone(),
        open_settings_cb.clone(),
        open_full_cb.clone(),
        cx,
    );

    let (tm_toggle_tx, tm_toggle_rx) = flume::unbounded::<()>();
    let tm_toggle_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = tm_toggle_tx.send(());
    });
    let tm_quit_engine = engine.clone();
    let tm_quit_cb: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |cx| {
        tm_quit_engine.shutdown_index_service();
        cx.quit();
    });
    let tray_menu_task = open_tray_menu_window(
        engine.clone(),
        sys_handle.clone(),
        TrayMenuActions {
            on_toggle_qb: tm_toggle_cb,
            on_open_full: open_full_cb,
            on_open_settings: open_settings_cb.clone(),
            on_quit: tm_quit_cb,
        },
        cx,
    );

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
            let _ = platform_win::configure_quick_bar_window(h);
            sys_handle.set_tray_menu_hwnd(h);
        }

        let qb_hwnd = qb_window
            .update(cx, |_, _, cx| qb_view.read(cx).hwnd())
            .ok()
            .flatten();
        *qb_hwnd_shared.borrow_mut() = qb_hwnd;
        if let Some(h) = qb_hwnd {
            let _ = platform_win::configure_quick_bar_window(h);
            sys_handle.set_quick_bar_hwnd(h);
            if show_on_boot {
                let _ = platform_win::show_and_focus_window(h);
            }
        }
        if show_on_boot {
            let _ = qb_window.update(cx, |_, window, cx| {
                window.activate_window();
                qb_view.update(cx, |view, cx| view.on_show(window, cx));
            });
        }

        spawn_wake_and_toggle_loops(qb_hwnd, qb_window, qb_view.clone(), wake_rx, tm_toggle_rx, cx);
        run_system_event_loop(
            sys_rx,
            qb_hwnd,
            qb_window,
            qb_view,
            tm_hwnd,
            tray_menu_pair,
            open_settings_cb,
            engine,
            cx,
        )
        .await;
    })
    .detach();
}

fn spawn_settings_dispatcher(
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    qb_hwnd: Rc<RefCell<Option<NativeHwnd>>>,
    cx: &mut App,
) -> Arc<dyn Fn(&mut App) + Send + Sync> {
    let slot: SettingsSlot = Rc::new(RefCell::new(None));
    let (tx, rx) = flume::unbounded::<()>();
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            if let Some(qb) = *qb_hwnd.borrow() {
                let _ = platform_win::hide_window(qb);
            }
            if let Some(h) = slot.borrow().as_ref().and_then(|(_, hwnd)| *hwnd) {
                let _ = platform_win::show_normal_and_focus(h);
                continue;
            }
            let eng = engine.clone();
            let sys = sys_handle.clone();
            let task = cx.update(|cx| open_settings_window(eng, sys, cx));
            if let Ok((handle, _)) = task.await {
                let hwnd = handle
                    .update(cx, |_, window, _| extract_native_hwnd(window))
                    .ok()
                    .flatten();
                *slot.borrow_mut() = Some((handle, hwnd));
            }
        }
    })
    .detach();
    Arc::new(move |_| {
        let _ = tx.send(());
    })
}

fn spawn_full_window_dispatcher(
    engine: Arc<LauncherEngine>,
    qb_hwnd: Rc<RefCell<Option<NativeHwnd>>>,
    open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
    cx: &mut App,
) -> Arc<dyn Fn(String) + Send + Sync> {
    let slot: FullWindowSlot = Rc::new(RefCell::new(None));
    let (tx, rx) = flume::unbounded::<String>();
    cx.spawn(async move |cx| {
        while let Ok(query) = rx.recv_async().await {
            if let Some(qb) = *qb_hwnd.borrow() {
                let _ = platform_win::hide_window(qb);
            }
            let existing = slot.borrow().clone();
            if let Some((handle, view, hwnd)) = existing {
                if let Some(h) = hwnd {
                    let _ = platform_win::show_normal_and_focus(h);
                }
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| v.set_query_and_focus(query, window, cx));
                });
                continue;
            }
            let eng = engine.clone();
            let st_cb = open_settings_cb.clone();
            let task = cx.update(|cx| open_full_window(eng, query, st_cb, cx));
            if let Ok((handle, view)) = task.await {
                let hwnd = handle
                    .update(cx, |_, window, cx| {
                        window.activate_window();
                        view.update(cx, |v, cx| v.focus_input(window, cx));
                        extract_native_hwnd(window)
                    })
                    .ok()
                    .flatten();
                if let Some(h) = hwnd {
                    let _ = platform_win::show_normal_and_focus(h);
                }
                *slot.borrow_mut() = Some((handle, view, hwnd));
            }
        }
    })
    .detach();
    Arc::new(move |query| {
        let _ = tx.send(query);
    })
}

fn open_quick_bar_window(
    engine: Arc<LauncherEngine>,
    open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
    open_full_cb: Arc<dyn Fn(String) + Send + Sync>,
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
        move |window, cx| {
            cx.new(|cx| QuickBarView::new(engine, open_settings_cb, open_full_cb, window, cx))
        },
    )
}

fn open_tray_menu_window(
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    actions: TrayMenuActions,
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
        move |window, cx| cx.new(|cx| TrayMenuView::new(engine, sys_handle, actions, window, cx)),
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
    open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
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
        move |window, cx| {
            cx.new(|cx| FullWindowView::new(engine, initial_query, open_settings_cb, window, cx))
        },
    )
}

fn spawn_wake_and_toggle_loops(
    qb_hwnd: Option<NativeHwnd>,
    qb_window: AnyWindowHandle,
    qb_view: Entity<QuickBarView>,
    wake_rx: flume::Receiver<()>,
    tm_toggle_rx: flume::Receiver<()>,
    cx: &mut AsyncApp,
) {
    let qb_view_wake = qb_view.clone();
    cx.spawn(async move |cx| {
        while wake_rx.recv_async().await.is_ok() {
            if let Some(h) = qb_hwnd {
                let _ = platform_win::show_and_focus_window(h);
                let _ = qb_window.update(cx, |_, window, cx| {
                    window.activate_window();
                    qb_view_wake.update(cx, |view, cx| view.on_show(window, cx));
                });
            }
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        while tm_toggle_rx.recv_async().await.is_ok() {
            if let Some(h) = qb_hwnd {
                if platform_win::is_window_visible(h) {
                    let _ = platform_win::hide_window(h);
                } else {
                    let _ = platform_win::show_and_focus_window(h);
                    let _ = qb_window.update(cx, |_, window, cx| {
                        window.activate_window();
                        qb_view.update(cx, |view, cx| view.on_show(window, cx));
                    });
                }
            }
        }
    })
    .detach();
}

#[allow(clippy::too_many_arguments)]
async fn run_system_event_loop(
    sys_rx: flume::Receiver<SystemEvent>,
    qb_hwnd: Option<NativeHwnd>,
    qb_window: AnyWindowHandle,
    qb_view: Entity<QuickBarView>,
    tm_hwnd: Option<NativeHwnd>,
    tray_menu_pair: Option<(AnyWindowHandle, Entity<TrayMenuView>)>,
    open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
    engine: Arc<LauncherEngine>,
    cx: &mut AsyncApp,
) {
    while let Ok(event) = sys_rx.recv_async().await {
        match event {
            SystemEvent::ToggleQuickBar => {
                if let Some(h) = qb_hwnd {
                    if platform_win::is_window_visible(h) {
                        let _ = platform_win::hide_window(h);
                    } else {
                        let _ = platform_win::show_and_focus_window(h);
                        let _ = qb_window.update(cx, |_, window, cx| {
                            window.activate_window();
                            qb_view.update(cx, |view, cx| view.on_show(window, cx));
                        });
                    }
                }
            }
            SystemEvent::OpenTrayMenu { x, y } => {
                if let (Some(h), Some((tm_win, tm_view))) = (tm_hwnd, &tray_menu_pair) {
                    let _ = tm_win.update(cx, |_, _, cx| {
                        tm_view.update(cx, |view, cx| {
                            view.set_popup_anchor(x, y);
                            view.refresh_status(cx);
                        });
                    });
                    let _ = platform_win::show_popup_at(
                        h,
                        x,
                        y,
                        TRAY_MENU_W as i32,
                        TRAY_MENU_H as i32,
                    );
                    // 注意：不要在此调用 window.activate_window()，否则 gpui-fast-windows 首次会消费
                    // initial_placement 将预创建隐藏窗从任务栏瞬移回屏幕中央；前台激活已由 show_popup_at 完成。
                    let _ = tm_win.update(cx, |_, window, cx| {
                        tm_view.update(cx, |view, cx| view.focus_menu(window, cx));
                    });
                }
            }
            SystemEvent::OpenSettings => {
                cx.update(|cx| (open_settings_cb)(cx));
            }
            SystemEvent::QuitApp => {
                engine.shutdown_index_service();
                cx.update(|cx| cx.quit());
                break;
            }
            _ => {}
        }
    }
}
