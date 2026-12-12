#![cfg_attr(windows, windows_subsystem = "windows")]
//! QuickUp 全盘文件索引服务入口（静默无黑框后台运行，支持普通权限全盘流式遍历与 NTFS USN）
//!
//! 启动时优先秒级加载上次落盘快照（`index_cache/volumes_v1.bin`），随后后台并行刷新并落盘；
//! 日志按日轮转写入 `logs/index_service.log`。

mod index;
mod pipe_server;
mod scanner;

use anyhow::Result;
use directories::ProjectDirs;
use index::{MultiVolumeIndex, VolumeIndex};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    // 使用按日轮转文件日志（无黑框子系统下不依赖控制台 stdout）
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

    // 在启动扫描之前先做单实例检测：携带 --replace 时主动通知旧实例优雅退出再接管管道
    let replace = std::env::args().any(|a| a == "--replace");
    if is_existing_instance_alive(launcher_protocol::DEFAULT_PIPE_NAME) {
        if replace {
            let _ = request_existing_shutdown(launcher_protocol::DEFAULT_PIPE_NAME);
            std::thread::sleep(std::time::Duration::from_millis(250));
        } else {
            tracing::info!("检测到索引服务已在运行，退出重复实例（传入 --replace 可接管替换）");
            return Ok(());
        }
    }

    let snapshot_path = resolve_snapshot_path();
    let index = Arc::new(RwLock::new(MultiVolumeIndex::default()));

    // 1. 若存在历史快照，先在毫秒级恢复至内存让快搜与大窗口立即可用
    if let Some(ref snap) = snapshot_path {
        if let Some((vols, used_ntfs)) = load_snapshot(snap) {
            let count: usize = vols.iter().map(|v| v.nodes.len()).sum();
            index.write().expect("索引写锁异常").set_volumes(vols, used_ntfs);
            tracing::info!(
                entries = count,
                path = %snap.display(),
                "已从磁盘快照秒级恢复索引"
            );
        }
    }

    // 2. 后台全盘流式构建/刷新索引，每扫完一盘立即可搜，全部完成后原子落盘快照
    let bg_index = index.clone();
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let (used_ntfs, watchers) = scanner::build_volumes_streaming(&[], &bg_index);
        let (snapshot, stats) = {
            let guard = bg_index.read().expect("索引读锁异常");
            (guard.snapshot_volumes(), guard.stats())
        };
        if let Some(ref snap) = snapshot_path {
            if let Err(err) = save_snapshot(snap, &snapshot, used_ntfs) {
                tracing::warn!(error = %err, "落盘索引快照失败");
            }
        }
        tracing::info!(
            used_ntfs,
            volumes = stats.indexed_volumes,
            total_entries = stats.total_entries,
            elapsed_ms = started.elapsed().as_millis(),
            "QuickUp 全部磁盘索引建库完成"
        );
        if used_ntfs {
            scanner::spawn_usn_watchers(watchers, bg_index);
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

fn resolve_snapshot_path() -> Option<PathBuf> {
    Some(resolve_data_root().join("index_cache").join("volumes_v1.bin"))
}

fn load_snapshot(path: &Path) -> Option<(Vec<VolumeIndex>, bool)> {
    let bytes = fs::read(path).ok()?;
    bincode::deserialize::<(bool, Vec<VolumeIndex>)>(&bytes)
        .ok()
        .map(|(used_ntfs, vols)| (vols, used_ntfs))
}

fn save_snapshot(path: &Path, volumes: &[VolumeIndex], used_ntfs: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("bin.tmp");
    let bytes = bincode::serialize(&(used_ntfs, volumes))?;
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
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
