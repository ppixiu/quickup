//! Windows Named Pipe 异步 IPC 服务端（支持跨权限访问与单实例检测）
//!
//! 提权运行的 `index_service` 通过自定义 SDDL 安全描述符放行本机已认证用户，
//! 确保普通权限 `launcher_app` 不会触发 `ERROR_ACCESS_DENIED (os error 5)`。

use anyhow::{Context, Result};
use file_index::{MultiVolumeIndex, UsnWatcherManager, build_volumes_streaming};
use launcher_protocol::{
    DEFAULT_PIPE_NAME, IpcRequest, IpcResponse, MAX_FRAME_BYTES, decode_payload, encode_frame,
};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

/// 创建带有跨权限 DACL 的 Named Pipe 实例（放行本机 Authenticated Users 与 Administrators）
#[cfg(windows)]
fn create_pipe_instance(pipe_name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::core::w;

    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first).reject_remote_clients(true);

    // 优先使用带低完整性标签(ML=LW)的 SDDL，确保高权限(UAC)服务创建的管道可被普通权限 UI 读写
    for sddl in [
        w!("D:(A;;GRGW;;;AU)(A;;GRGW;;;BA)S:(ML;;NW;;;LW)"),
        w!("D:(A;;GRGW;;;AU)(A;;GRGW;;;BA)"),
    ] {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        };
        if converted.is_ok() && !sd.0.is_null() {
            let mut sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let res = unsafe {
                opts.create_with_security_attributes_raw(pipe_name, &mut sa as *mut _ as *mut c_void)
            };
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
            if res.is_ok() {
                return res;
            }
        }
    }

    opts.create(pipe_name)
}

/// 启动 Named Pipe 服务端主循环，持续接受来自 `launcher_app` 的并发连接
pub async fn serve_named_pipe(
    index: Arc<RwLock<MultiVolumeIndex>>,
    watcher_mgr: Arc<UsnWatcherManager>,
    snapshot_path: Option<PathBuf>,
    allow_ipc_shutdown: bool,
) -> Result<()> {
    serve_named_pipe_on(
        DEFAULT_PIPE_NAME,
        index,
        watcher_mgr,
        snapshot_path,
        allow_ipc_shutdown,
    )
    .await
}

pub async fn serve_named_pipe_on(
    pipe_name: &str,
    index: Arc<RwLock<MultiVolumeIndex>>,
    watcher_mgr: Arc<UsnWatcherManager>,
    snapshot_path: Option<PathBuf>,
    allow_ipc_shutdown: bool,
) -> Result<()> {
    #[cfg(windows)]
    {
        // 单实例探活：若已有服务在监听则正常退出，避免重复启动打印 os error 5
        if std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name)
            .is_ok()
        {
            tracing::info!(pipe = pipe_name, "检测到索引服务已在运行，退出重复实例");
            return Ok(());
        }

        let mut server = create_pipe_instance(pipe_name, true).with_context(|| {
            format!(
                "创建 Named Pipe 失败: {pipe_name}（若已有管理员版索引服务在运行，请先关闭旧实例）"
            )
        })?;

        tracing::info!(pipe = pipe_name, "Named Pipe IPC 服务端已就绪（跨权限 DACL 已启用）");

        loop {
            server.connect().await.context("等待管道客户端连接失败")?;
            let connected = server;
            server = create_pipe_instance(pipe_name, false).context("预创建下一管道实例失败")?;

            let index_ref = index.clone();
            let watchers_ref = watcher_mgr.clone();
            let snap_ref = snapshot_path.clone();
            tokio::spawn(async move {
                if let Err(err) =
                    handle_client(connected, index_ref, watchers_ref, snap_ref, allow_ipc_shutdown)
                        .await
                {
                    tracing::debug!(error = %err, "管道客户端连接结束");
                }
            });
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (pipe_name, index);
        anyhow::bail!("Named Pipe 服务端仅支持 Windows 平台")
    }
}

#[cfg(windows)]
async fn handle_client(
    mut pipe: NamedPipeServer,
    index: Arc<RwLock<MultiVolumeIndex>>,
    watcher_mgr: Arc<UsnWatcherManager>,
    snapshot_path: Option<PathBuf>,
    allow_ipc_shutdown: bool,
) -> Result<()> {
    let mut len_buf = [0u8; 4];
    loop {
        if pipe.read_exact(&mut len_buf).await.is_err() {
            break;
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len == 0 || len > MAX_FRAME_BYTES {
            let err_frame = encode_frame(&IpcResponse::Error("非法帧长度".to_string()))?;
            pipe.write_all(&err_frame).await?;
            break;
        }

        let mut payload = vec![0u8; len];
        pipe.read_exact(&mut payload).await?;

        let response = match decode_payload::<IpcRequest>(&payload) {
            Ok(IpcRequest::Shutdown) => {
                let out_frame = encode_frame(&IpcResponse::Ack)?;
                let _ = pipe.write_all(&out_frame).await;
                let _ = pipe.flush().await;
                if allow_ipc_shutdown {
                    tracing::info!("收到 Shutdown 指令，独立索引进程即将优雅退出");
                    watcher_mgr.stop_all();
                    std::process::exit(0);
                } else {
                    tracing::debug!("Windows Service 模式忽略用户端 Shutdown 指令，保持常驻");
                    continue;
                }
            }
            Ok(req) => dispatch_request(req, &index, &watcher_mgr, &snapshot_path).await,
            Err(err) => IpcResponse::Error(format!("解码请求失败: {err}")),
        };

        let out_frame = encode_frame(&response)?;
        pipe.write_all(&out_frame).await?;
        pipe.flush().await?;
    }
    Ok(())
}

async fn dispatch_request(
    req: IpcRequest,
    index: &Arc<RwLock<MultiVolumeIndex>>,
    watcher_mgr: &Arc<UsnWatcherManager>,
    snapshot_path: &Option<PathBuf>,
) -> IpcResponse {
    match req {
        IpcRequest::Search(search_req) => {
            // 离 Tokio 异步工作线程执行 CPU 密集型多卷并行检索，避免阻塞 I/O 事件循环
            let idx = index.clone();
            match tokio::task::spawn_blocking(move || {
                idx.read().expect("索引读锁异常").search(&search_req)
            })
            .await
            {
                Ok(resp) => IpcResponse::SearchResult(resp),
                Err(err) => IpcResponse::Error(format!("后台检索任务异常: {err}")),
            }
        }
        IpcRequest::Cancel { .. } => IpcResponse::Ack,
        IpcRequest::GetStats => {
            let stats = index.read().expect("索引读锁异常").stats();
            IpcResponse::Stats(stats)
        }
        IpcRequest::UpdateExcludes(rules) => {
            index.write().expect("索引写锁异常").update_excludes(&rules);
            IpcResponse::Ack
        }
        IpcRequest::RebuildIndex { scope, excludes } => {
            let compiled = {
                let mut guard = index.write().expect("索引写锁异常");
                guard.update_excludes(&excludes);
                guard.compiled_excludes()
            };
            // 串行化后台逐卷重建、安全替换 USN 监听线程并落盘快照
            let bg_index = index.clone();
            let bg_watchers = watcher_mgr.clone();
            let snap = snapshot_path.clone();
            tokio::task::spawn_blocking(move || {
                let _rebuild_guard = bg_watchers.lock_rebuild();
                let (used_ntfs, drives) = build_volumes_streaming(&scope, &compiled, &bg_index);
                if used_ntfs {
                    bg_watchers.replace_watchers(drives, bg_index.clone());
                } else {
                    bg_watchers.stop_all();
                }
                if let Some(path) = snap
                    && let Err(err) = bg_index.read().expect("索引读锁异常").save_to_snapshot(&path)
                {
                    tracing::warn!(error = %err, "重建后落盘索引快照失败");
                }
            });
            IpcResponse::Ack
        }
        IpcRequest::Shutdown => IpcResponse::Ack,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use file_index::VolumeIndex;
    use std::io::{Read, Write};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn named_pipe_dacl_server_and_client_roundtrip() {
        let pipe_name = format!(r"\\.\pipe\quickup-unit-test-{}", std::process::id());
        let mut vol = VolumeIndex::new("D:", 5);
        vol.upsert_entry(10, 5, "QuickUpDemo.rs", false);
        let index = Arc::new(RwLock::new(MultiVolumeIndex::default()));
        index.write().unwrap().set_volumes(vec![vol], true);

        let srv_pipe = pipe_name.clone();
        let srv_idx = index.clone();
        let srv_watchers = Arc::new(UsnWatcherManager::default());
        let server_task = tokio::spawn(async move {
            let _ = serve_named_pipe_on(&srv_pipe, srv_idx, srv_watchers, None, true).await;
        });

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let mut client = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe_name)
            .expect("应能连接带跨权限 DACL 的 Named Pipe");

        let frame = encode_frame(&IpcRequest::GetStats).unwrap();
        client.write_all(&frame).unwrap();
        client.flush().unwrap();

        let mut len_buf = [0u8; 4];
        client.read_exact(&mut len_buf).unwrap();
        let mut payload = vec![0u8; u32::from_le_bytes(len_buf) as usize];
        client.read_exact(&mut payload).unwrap();

        let resp: IpcResponse = decode_payload(&payload).unwrap();
        match resp {
            IpcResponse::Stats(st) => {
                assert!(st.ready);
                assert!(st.used_ntfs);
                assert_eq!(st.total_entries, 1);
            }
            other => panic!("非预期响应: {other:?}"),
        }
        server_task.abort();
    }
}
