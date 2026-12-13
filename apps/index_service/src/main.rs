#![cfg_attr(windows, windows_subsystem = "windows")]
//! QuickUp 独立文件索引服务入口（同时支持 Windows Service 常驻模式与普通独立进程模式）
//!
//! - `--service`：由 Windows 服务管理器（SCM）以 `LocalSystem` 权限拉起，开机常驻提供 NTFS USN 实时索引
//! - 默认/开发模式：普通或 UAC 提权独立进程运行，支持 `--replace` 平滑替换旧实例

mod pipe_server;
mod win_service;

use anyhow::Result;
use directories::ProjectDirs;
use file_index::{
    CompiledExcludeRules, MultiVolumeIndex, UsnWatcherManager, build_volumes_streaming,
    load_snapshot,
};
use launcher_protocol::{ExcludeRules, IndexScopeSpec};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

fn main() -> Result<()> {
    let as_service = std::env::args().any(|a| a == "--service");
    let replace = std::env::args().any(|a| a == "--replace");

    let data_root = resolve_data_root(as_service);
    let logs_dir = data_root.join("logs");
    let _ = fs::create_dir_all(&logs_dir);
    let file_appender = tracing_appender::rolling::daily(&logs_dir, "index_service.log");
    let (non_blocking, _log_guard) = tracing_appender::non_blocking(file_appender);
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(non_blocking),
        )
        .init();

    if as_service {
        tracing::info!(service = win_service::SERVICE_NAME, "以 Windows Service 模式启动索引服务");
        return win_service::run_dispatcher(move |stop_rx| {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("创建服务 Tokio 运行时失败");
            if let Err(err) = rt.block_on(run_daemon(data_root, true, false, Some(stop_rx))) {
                tracing::error!(error = %err, "Windows Service 运行异常退出");
            }
        });
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_daemon(data_root, false, replace, None))
}

async fn run_daemon(
    data_root: PathBuf,
    as_service: bool,
    replace: bool,
    stop_rx: Option<oneshot::Receiver<()>>,
) -> Result<()> {
    if is_existing_instance_alive(launcher_protocol::DEFAULT_PIPE_NAME) {
        if replace {
            let _ = request_existing_shutdown(launcher_protocol::DEFAULT_PIPE_NAME);
            std::thread::sleep(std::time::Duration::from_millis(250));
        } else {
            tracing::info!("检测到索引服务已在运行，退出重复实例");
            return Ok(());
        }
    }

    let snapshot_path = data_root.join("index_cache").join("volumes_v1.bin");
    let index = Arc::new(RwLock::new(MultiVolumeIndex::default()));
    let watcher_mgr = Arc::new(UsnWatcherManager::default());

    if let Some((vols, used_ntfs)) = load_snapshot(&snapshot_path) {
        let count: usize = vols.iter().map(|v| v.nodes.len()).sum();
        index.write().expect("索引写锁异常").set_volumes(vols, used_ntfs);
        tracing::info!(entries = count, "已从磁盘快照秒级恢复索引");
    }

    let bg_index = index.clone();
    let bg_watchers = watcher_mgr.clone();
    let snap_for_bg = snapshot_path.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = bg_watchers.lock_rebuild();
        let started = std::time::Instant::now();
        let default_scope = IndexScopeSpec::default();
        let default_excludes = ExcludeRules::default();
        {
            bg_index.write().expect("索引写锁异常").update_excludes(&default_excludes);
        }
        let compiled = CompiledExcludeRules::compile(&default_excludes);
        let (used_ntfs, drives) = build_volumes_streaming(&default_scope, &compiled, &bg_index);
        let stats = {
            let guard = bg_index.read().expect("索引读锁异常");
            if let Err(err) = guard.save_to_snapshot(&snap_for_bg) {
                tracing::warn!(error = %err, "落盘索引快照失败");
            }
            guard.stats()
        };
        tracing::info!(
            used_ntfs,
            volumes = stats.indexed_volumes,
            total_entries = stats.total_entries,
            elapsed_ms = started.elapsed().as_millis(),
            "QuickUp 独立索引服务建库完成"
        );
        if used_ntfs {
            bg_watchers.replace_watchers(drives, bg_index);
        }
    });

    // 服务模式下由 SCM 控制停机，不响应普通用户的 IPC Shutdown 退出指令
    let allow_ipc_shutdown = !as_service;
    if let Some(stop_rx) = stop_rx {
        tokio::select! {
            res = pipe_server::serve_named_pipe(index.clone(), watcher_mgr.clone(), Some(snapshot_path.clone()), allow_ipc_shutdown) => res,
            _ = stop_rx => {
                tracing::info!("收到 Windows SCM 停止信号，停止增量监听、保存快照并优雅退出");
                watcher_mgr.stop_all();
                let _ = index.read().expect("索引读锁异常").save_to_snapshot(&snapshot_path);
                Ok(())
            }
        }
    } else {
        pipe_server::serve_named_pipe(index, watcher_mgr, Some(snapshot_path), allow_ipc_shutdown).await
    }
}

fn resolve_data_root(as_service: bool) -> PathBuf {
    if as_service
        && let Ok(pd) = std::env::var("ProgramData")
    {
        return PathBuf::from(pd).join("nookloom").join("quickup");
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && dir.join("portable.flag").exists()
    {
        return dir.join("data");
    }
    ProjectDirs::from("io", "nookloom", "quickup")
        .map(|p| p.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn is_existing_instance_alive(pipe_name: &str) -> bool {
    std::fs::OpenOptions::new().read(true).write(true).open(pipe_name).is_ok()
}

fn request_existing_shutdown(pipe_name: &str) -> Result<()> {
    use std::io::Write;
    let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(pipe_name)?;
    let frame = launcher_protocol::encode_frame(&launcher_protocol::IpcRequest::Shutdown)?;
    pipe.write_all(&frame)?;
    pipe.flush()?;
    Ok(())
}
