#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! QuickUp 主界面应用入口（普通权限常驻进程，Release 模式静默无终端黑框）
//!
//! 负责初始化日志、核心引擎、独立 Win32 系统线程（热键/托盘），并在 GPUI 主线程
//! 管理无边框快搜框（`QuickBar`）与设置窗口（`SettingsWindow`）。

mod full_window;
mod icon_cache;
mod icons;
mod preview_panel;
mod quick_bar;
mod settings_pages;
mod settings_window;
mod theme_mgr;
mod tray_menu;

use anyhow::Result;
use full_window::{FullWindowView, bind_full_window_keys};
use gpui_kit::*;
use launcher_core::config::AppPaths;
use launcher_core::engine::LauncherEngine;
use platform_win::SystemEvent;
use quick_bar::{QuickBarView, bind_quick_bar_keys};
use settings_window::SettingsView;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

type SettingsSlot = Rc<RefCell<Option<(AnyWindowHandle, Option<platform_win::NativeHwnd>)>>>;
type FullWindowSlot =
    Rc<RefCell<Option<(AnyWindowHandle, Entity<FullWindowView>, Option<platform_win::NativeHwnd>)>>>;

fn main() -> Result<()> {
    // 0. 全局单实例互斥锁：若已有 QuickUp 运行，自动唤起原实例快搜框并静默退出，杜绝双开
    let Some(single_guard) = platform_win::SingleInstanceGuard::acquire_or_wake_existing() else {
        return Ok(());
    };
    let (wake_tx, wake_rx) = flume::unbounded::<()>();
    single_guard.spawn_wake_listener(move || {
        let _ = wake_tx.send(());
    });

    // 1. 解析 Standard / Portable 路径并初始化引擎
    let exe_dir = std::env::current_exe()?
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let paths = AppPaths::resolve(&exe_dir)?;
    paths.ensure_dirs()?;

    // 2. 初始化控制台 + 按日轮转文件日志（保持 Guard 存活至进程退出）
    let file_appender = tracing_appender::rolling::daily(paths.logs_dir(), "quickup.log");
    let (non_blocking, _log_guard) = tracing_appender::non_blocking(file_appender);
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,gpui::fast::text=error")),
        )
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(non_blocking))
        .init();

    let engine = Arc::new(LauncherEngine::bootstrap(paths)?);
    let cfg = engine.config_snapshot();
    tracing::info!(
        hotkey = %cfg.hotkeys.quick_bar,
        quick_limit = cfg.search.quick_limit,
        "QuickUp 引擎初始化完成"
    );

    // 3. 启动独立 Win32 热键与系统托盘线程
    let (sys_handle, sys_rx) = platform_win::spawn_system_thread(cfg.hotkeys.quick_bar.clone())?;

    // 4. 启动 GPUI 主渲染循环（显式退出模式确保隐藏/关闭窗口后仍常驻托盘）
    let engine_for_shutdown = engine.clone();
    gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // 启动即应用用户保存的外观主题（浅色/深色/跟随系统 + 强调色 + 高清托盘图标）
            theme_mgr::apply_appearance(&cfg.appearance, &sys_handle, cx);
            bind_quick_bar_keys(cx);
            bind_full_window_keys(cx);

            let qb_hwnd_shared: Rc<RefCell<Option<platform_win::NativeHwnd>>> =
                Rc::new(RefCell::new(None));

            let settings_handle: SettingsSlot = Rc::new(RefCell::new(None));
            let open_settings_engine = engine.clone();
            let open_settings_sys = sys_handle.clone();
            let open_settings_slot = settings_handle.clone();
            let open_settings_qb = qb_hwnd_shared.clone();
            let open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync> = {
                // 通过 channel 避免跨线程闭包持有 Rc，并确保 Win32 前置激活发生在 App 借用之外
                let (st_tx, st_rx) = flume::unbounded::<()>();
                cx.spawn(async move |cx| {
                    while st_rx.recv_async().await.is_ok() {
                        // 打开设置窗时自动隐藏简洁快搜框
                        if let Some(qb) = *open_settings_qb.borrow() {
                            let _ = platform_win::hide_window(qb);
                        }
                        let existing_hwnd = open_settings_slot
                            .borrow()
                            .as_ref()
                            .and_then(|(_, hwnd)| *hwnd);
                        if let Some(h) = existing_hwnd {
                            let _ = platform_win::show_normal_and_focus(h);
                            continue;
                        }
                        let eng = open_settings_engine.clone();
                        let sys = open_settings_sys.clone();
                        // 串行等待窗口创建完成并写入 slot，彻底杜绝并发重复弹窗
                        let task = cx.update(|cx| create_settings_window_task(eng, sys, cx));
                        if let Ok((handle, _)) = task.await {
                            let hwnd = handle
                                .update(cx, |_, window, _| quick_bar::extract_native_hwnd(window))
                                .ok()
                                .flatten();
                            *open_settings_slot.borrow_mut() = Some((handle, hwnd));
                        }
                    }
                })
                .detach();
                Arc::new(move |_| {
                    let _ = st_tx.send(());
                })
            };

            // 大结果浏览窗单实例调度通道（Ctrl+Enter 从快搜框带入当前查询词无缝展开，并自动隐藏快搜框）
            let full_slot: FullWindowSlot = Rc::new(RefCell::new(None));
            let open_full_engine = engine.clone();
            let open_full_slot = full_slot.clone();
            let open_full_qb = qb_hwnd_shared.clone();
            let open_full_settings_cb = open_settings_cb.clone();
            let open_full_cb: Arc<dyn Fn(String) + Send + Sync> = {
                let (fw_tx, fw_rx) = flume::unbounded::<String>();
                cx.spawn(async move |cx| {
                    while let Ok(query) = fw_rx.recv_async().await {
                        // 大窗口展开前确保简洁快搜框立即隐藏
                        if let Some(qb) = *open_full_qb.borrow() {
                            let _ = platform_win::hide_window(qb);
                        }
                        let existing = open_full_slot.borrow().clone();
                        if let Some((handle, view, hwnd)) = existing {
                            if let Some(h) = hwnd {
                                let _ = platform_win::show_normal_and_focus(h);
                            }
                            let _ = handle.update(cx, |_, window, cx| {
                                view.update(cx, |v, cx| v.set_query_and_focus(query, window, cx));
                            });
                            continue;
                        }
                        let eng = open_full_engine.clone();
                        let st_cb = open_full_settings_cb.clone();
                        // 串行 await 首次窗口创建完成并强制激活聚焦输入框，根治首次双大窗与未聚焦问题
                        let task = cx.update(|cx| create_full_window_task(eng, query, st_cb, cx));
                        if let Ok((handle, view)) = task.await {
                            let hwnd = handle
                                .update(cx, |_, window, cx| {
                                    window.activate_window();
                                    view.update(cx, |v, cx| v.focus_input(window, cx));
                                    quick_bar::extract_native_hwnd(window)
                                })
                                .ok()
                                .flatten();
                            if let Some(h) = hwnd {
                                let _ = platform_win::show_normal_and_focus(h);
                            }
                            *open_full_slot.borrow_mut() = Some((handle, view, hwnd));
                        }
                    }
                })
                .detach();
                Arc::new(move |query| {
                    let _ = fw_tx.send(query);
                })
            };

            // 预创建无边框顶层快搜框（先隐藏初始化，待 Win32 样式与托盘弹窗全部就绪后再统一单次显示，杜绝启动连弹两次）
            let bounds = Bounds::centered(None, size(px(680.), px(460.)), cx);
            let show_on_boot = !cfg.general.silent_tray_start;
            let qb_engine = engine.clone();
            let qb_settings_cb = open_settings_cb.clone();
            let qb_full_cb = open_full_cb.clone();
            let quick_bar_task = gpui_kit::open_window(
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
                    cx.new(|cx| QuickBarView::new(qb_engine, qb_settings_cb, qb_full_cb, window, cx))
                },
            );

            // 预创建主题自适应美化托盘弹窗（常驻隐藏复用，右键托盘瞬间在鼠标上方展开）
            let (tm_toggle_tx, tm_toggle_rx) = flume::unbounded::<()>();
            let tm_toggle_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let _ = tm_toggle_tx.send(());
            });
            let tm_quit_engine = engine.clone();
            let tm_quit_cb: Arc<dyn Fn(&mut App) + Send + Sync> = Arc::new(move |cx| {
                tm_quit_engine.shutdown_index_service();
                cx.quit();
            });
            let tm_bounds = Bounds::centered(
                None,
                size(px(tray_menu::TRAY_MENU_W), px(tray_menu::TRAY_MENU_H)),
                cx,
            );
            let tm_engine = engine.clone();
            let tm_sys = sys_handle.clone();
            let tm_full_cb = open_full_cb.clone();
            let tm_settings_cb = open_settings_cb.clone();
            let tray_menu_task = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(tm_bounds)),
                    titlebar: None,
                    kind: WindowKind::PopUp,
                    focus: false,
                    show: false,
                    is_resizable: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        tray_menu::TrayMenuView::new(
                            tm_engine,
                            tm_sys,
                            tm_toggle_cb,
                            tm_full_cb,
                            tm_settings_cb,
                            tm_quit_cb,
                            window,
                            cx,
                        )
                    })
                },
            );

            // 零轮询异步桥接：消费 Win32 系统线程的 `flume` 事件
            let loop_settings_cb = open_settings_cb.clone();
            let loop_qb_slot = qb_hwnd_shared.clone();
            let loop_engine_quit = engine.clone();
            let loop_sys_handle = sys_handle.clone();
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
                    loop_sys_handle.set_tray_menu_hwnd(h);
                }

                // 缓存原生 HWND，并注册给底层鼠标钩子启用“点击外部区域自动隐藏”
                let qb_hwnd = qb_window
                    .update(cx, |_, _, cx| qb_view.read(cx).hwnd())
                    .ok()
                    .flatten();
                *loop_qb_slot.borrow_mut() = qb_hwnd;
                if let Some(h) = qb_hwnd {
                    let _ = platform_win::configure_quick_bar_window(h);
                    loop_sys_handle.set_quick_bar_hwnd(h);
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

                // 监听二次启动单实例唤醒信号：直接前置弹出快搜框（不切换隐藏）
                let qb_win_for_wake = qb_window;
                let qb_view_for_wake = qb_view.clone();
                cx.spawn(async move |cx| {
                    while wake_rx.recv_async().await.is_ok() {
                        if let Some(h) = qb_hwnd {
                            let _ = platform_win::show_and_focus_window(h);
                            let _ = qb_win_for_wake.update(cx, |_, window, cx| {
                                window.activate_window();
                                qb_view_for_wake.update(cx, |view, cx| view.on_show(window, cx));
                            });
                        }
                    }
                })
                .detach();

                // 监听美化托盘弹窗的“显示/隐藏快搜框”回调
                let qb_win_for_tm = qb_window;
                let qb_view_for_tm = qb_view.clone();
                cx.spawn(async move |cx| {
                    while tm_toggle_rx.recv_async().await.is_ok() {
                        if let Some(h) = qb_hwnd {
                            if platform_win::is_window_visible(h) {
                                let _ = platform_win::hide_window(h);
                            } else {
                                let _ = platform_win::show_and_focus_window(h);
                                let _ = qb_win_for_tm.update(cx, |_, window, cx| {
                                    window.activate_window();
                                    qb_view_for_tm.update(cx, |view, cx| view.on_show(window, cx));
                                });
                            }
                        }
                    }
                })
                .detach();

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
                                    tm_view.update(cx, |view, cx| view.refresh_status(cx));
                                });
                                let _ = platform_win::show_popup_at(
                                    h,
                                    x,
                                    y,
                                    tray_menu::TRAY_MENU_W as i32,
                                    tray_menu::TRAY_MENU_H as i32,
                                );
                                let _ = tm_win.update(cx, |_, window, _| {
                                    window.activate_window();
                                });
                            }
                        }
                        SystemEvent::OpenSettings => {
                            cx.update(|cx| (loop_settings_cb)(cx));
                        }
                        SystemEvent::QuitApp => {
                            loop_engine_quit.shutdown_index_service();
                            cx.update(|cx| cx.quit());
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .detach();
        });

    // 主循环退出后再次兜底通知内置索引服务优雅退出，杜绝后台残留进程
    engine_for_shutdown.shutdown_index_service();
    drop(single_guard);
    Ok(())
}

/// 创建单实例设置窗口的异步任务（侧边栏双栏布局采用宽敞的 860x620 默认尺寸，杜绝卡片溢出）
fn create_settings_window_task(
    engine: Arc<LauncherEngine>,
    sys_handle: platform_win::SystemThreadHandle,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<SettingsView>)>> {
    let bounds = Bounds::centered(None, size(px(860.), px(620.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        cx,
        move |window, cx| cx.new(|cx| SettingsView::new(engine, sys_handle, window, cx)),
    )
}

/// 创建单实例大结果浏览窗口的异步任务（左侧分类侧边栏 + 中部列表 + 右侧可折叠预览栏）
fn create_full_window_task(
    engine: Arc<LauncherEngine>,
    initial_query: String,
    open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<FullWindowView>)>> {
    let bounds = Bounds::centered(None, size(px(1160.), px(680.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        cx,
        move |window, cx| {
            cx.new(|cx| FullWindowView::new(engine, initial_query, open_settings_cb, window, cx))
        },
    )
}
