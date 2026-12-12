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

            // 预创建无边框顶层快搜框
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
                    focus: show_on_boot,
                    show: show_on_boot,
                    is_resizable: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| QuickBarView::new(qb_engine, qb_settings_cb, qb_full_cb, window, cx))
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
    Ok(())
}

/// 创建单实例设置窗口的异步任务（侧边栏双栏布局采用更宽敞的 780x560 默认尺寸）
fn create_settings_window_task(
    engine: Arc<LauncherEngine>,
    sys_handle: platform_win::SystemThreadHandle,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<SettingsView>)>> {
    let bounds = Bounds::centered(None, size(px(780.), px(560.)), cx);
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
