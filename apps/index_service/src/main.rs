#![cfg_attr(windows, windows_subsystem = "windows")]
//! QuickUp 独立文件索引服务入口（专职提权 NTFS USN 实时索引与 Windows Service 演进底座）
//!
//! 复用 `file_index` 共享索引引擎，静默无黑框后台运行，日志按日轮转写入 `logs/index_service.log`。

mod pipe_server;

use anyhow::Result;
use directories::ProjectDirs;
use file_index::{MultiVolumeIndex, build_volumes_streaming, load_snapshot, save_snapshot, spawn_usn_watchers};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let logs_dir = resolve_data_root().join("logs");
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

    let replace = std::env::args().any(|a| a == "--replace");
    if is_existing_instance_alive(launcher_protocol::DEFAULT_PIPE_NAME) {
        if replace {
            let _ = request_existing_shutdown(launcher_protocol::DEFAULT_PIPE_NAME);
            std::thread::sleep(std::time::Duration::from_millis(250));
        } else {
            tracing::info!("检测到索引服务已在运行，退出重复实例");
            return Ok(());
        }
    }

    let snapshot_path = resolve_data_root().join("index_cache").join("volumes_v1.bin");
    let index = Arc::new(RwLock::new(MultiVolumeIndex::default()));

    if let Some((vols, used_ntfs)) = load_snapshot(&snapshot_path) {
        let count: usize = vols.iter().map(|v| v.nodes.len()).sum();
        index.write().expect("索引写锁异常").set_volumes(vols, used_ntfs);
        tracing::info!(entries = count, "已从磁盘快照秒级恢复索引");
    }

    let bg_index = index.clone();
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let (used_ntfs, watchers) = build_volumes_streaming(&[], &bg_index);
        let (snapshot, stats) = {
            let guard = bg_index.read().expect("索引读锁异常");
            (guard.snapshot_volumes(), guard.stats())
        };
        if let Err(err) = save_snapshot(&snapshot_path, &snapshot, used_ntfs) {
            tracing::warn!(error = %err, "落盘索引快照失败");
        }
        tracing::info!(
            used_ntfs,
            volumes = stats.indexed_volumes,
            total_entries = stats.total_entries,
            elapsed_ms = started.elapsed().as_millis(),
            "QuickUp 独立索引服务建库完成"
        );
        if used_ntfs {
            spawn_usn_watchers(watchers, bg_index);
        }
    });

    pipe_server::serve_named_pipe(index).await
}

fn resolve_data_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("portable.flag").exists() {
                return dir.join("data");
            }
        }
    }
    ProjectDirs::from("io", "quickup", "QuickUp")
        .map(|p| p.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn is_existing_instance_alive(pipe_name: &str) -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)
        .is_ok()
}

fn request_existing_shutdown(pipe_name: &str) -> Result<()> {
    use std::io::Write;
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)?;
    let frame = launcher_protocol::encode_frame(&launcher_protocol::IpcRequest::Shutdown)?;
    pipe.write_all(&frame)?;
    pipe.flush()?;
    Ok(())
}
