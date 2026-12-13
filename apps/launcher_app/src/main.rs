#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! QuickUp 主界面应用入口（普通权限常驻进程，Release 模式静默无终端黑框）
//!
//! 职责保持纯粹的应用壳层：初始化单实例锁、路径与日志、核心引擎、Win32 系统线程，
//! 然后启动 GPUI 主循环并将窗口编排委托给 `window_coordinator`。

mod full_window;
mod icon_cache;
mod icons;
mod preview_panel;
mod quick_bar;
mod settings_pages;
mod settings_window;
mod theme_mgr;
mod tray_menu;
#[cfg(test)]
mod ui_tests;
mod window_coordinator;

use anyhow::Result;
use full_window::bind_full_window_keys;
use gpui_kit::*;
use launcher_core::config::AppPaths;
use launcher_core::engine::LauncherEngine;
use quick_bar::bind_quick_bar_keys;
use settings_window::bind_settings_keys;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;
use tray_menu::bind_tray_menu_keys;

fn main() -> Result<()> {
    // 0. 全局单实例互斥锁：若已有 QuickUp 运行，自动唤起原实例快搜框并静默退出，杜绝双开
    let Some(single_guard) = launcher_platform::SingleInstanceGuard::acquire_or_wake_existing() else {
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
    let (sys_handle, sys_rx) = launcher_platform::spawn_system_thread(cfg.hotkeys.quick_bar.clone())?;
    let sys_handle_for_shutdown = sys_handle.clone();

    // 4. 启动 GPUI 主渲染循环（显式退出模式确保隐藏/关闭窗口后仍常驻托盘）
    let engine_for_shutdown = engine.clone();
    gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            theme_mgr::apply_appearance(&cfg.appearance, &sys_handle, cx);
            bind_quick_bar_keys(cx);
            bind_full_window_keys(cx);
            bind_settings_keys(cx);
            bind_tray_menu_keys(cx);

            let show_on_boot = !cfg.general.silent_tray_start;
            window_coordinator::bootstrap_windows(
                engine,
                sys_handle,
                sys_rx,
                wake_rx,
                show_on_boot,
                cx,
            );
        });

    // 主循环退出后再次兜底通知内置索引服务与 Win32 系统线程优雅退出，杜绝钩子/进程残留
    sys_handle_for_shutdown.shutdown();
    engine_for_shutdown.shutdown_index_service();
    drop(single_guard);
    Ok(())
}
