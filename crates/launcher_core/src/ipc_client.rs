//! Windows Named Pipe 长连接 IPC 客户端（供 `launcher_core` 毫秒级查询 `index_service`）

use anyhow::{Context, Result};
use launcher_protocol::{
    ExcludeRules, IndexScopeSpec, IndexStats, IpcRequest, IpcResponse, MAX_FRAME_BYTES,
    SearchRequest, SearchResponse, decode_payload, default_ipc_endpoint, encode_frame,
};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::Mutex;

/// 读写/控制双通道 Named Pipe 长连接客户端（搜索通道与状态控制通道独立加锁，互不阻塞）
pub struct IndexServiceClient {
    pipe_name: String,
    search_conn: Mutex<Option<File>>,
    control_conn: Mutex<Option<File>>,
}

impl Default for IndexServiceClient {
    fn default() -> Self {
        Self::new(default_ipc_endpoint())
    }
}

impl IndexServiceClient {
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            search_conn: Mutex::new(None),
            control_conn: Mutex::new(None),
        }
    }

    pub fn search(&self, req: SearchRequest) -> Result<SearchResponse> {
        match self.request_on(&self.search_conn, &IpcRequest::Search(req))? {
            IpcResponse::SearchResult(resp) => Ok(resp),
            IpcResponse::Error(msg) => anyhow::bail!("索引服务返回错误: {msg}"),
            other => anyhow::bail!("索引服务返回了非预期响应: {other:?}"),
        }
    }

    pub fn get_stats(&self) -> Result<IndexStats> {
        match self.request_on(&self.control_conn, &IpcRequest::GetStats)? {
            IpcResponse::Stats(stats) => Ok(stats),
            IpcResponse::Error(msg) => anyhow::bail!("索引服务状态错误: {msg}"),
            other => anyhow::bail!("索引服务返回了非预期状态: {other:?}"),
        }
    }

    pub fn update_excludes(&self, rules: ExcludeRules) -> Result<()> {
        match self.request_on(&self.control_conn, &IpcRequest::UpdateExcludes(rules))? {
            IpcResponse::Ack => Ok(()),
            IpcResponse::Error(msg) => anyhow::bail!("更新排除规则失败: {msg}"),
            other => anyhow::bail!("非预期响应: {other:?}"),
        }
    }

    pub fn rebuild_index(&self, scope: IndexScopeSpec, excludes: ExcludeRules) -> Result<()> {
        match self.request_on(&self.control_conn, &IpcRequest::RebuildIndex { scope, excludes })? {
            IpcResponse::Ack => Ok(()),
            IpcResponse::Error(msg) => anyhow::bail!("触发索引重建失败: {msg}"),
            other => anyhow::bail!("非预期响应: {other:?}"),
        }
    }

    pub fn shutdown(&self) -> Result<()> {
        let _ = self.request_on(&self.control_conn, &IpcRequest::Shutdown)?;
        *self.control_conn.lock().expect("IPC 控制通道锁异常") = None;
        *self.search_conn.lock().expect("IPC 检索通道锁异常") = None;
        Ok(())
    }

    /// 在指定长连接通道发送长度前缀帧并读取响应；若长连接已断开则自动重连一次
    fn request_on(&self, channel: &Mutex<Option<File>>, req: &IpcRequest) -> Result<IpcResponse> {
        let frame = encode_frame(req)?;
        let mut guard = channel.lock().expect("IPC 客户端锁异常");

        for attempt in 0..2 {
            if guard.is_none() {
                let mut opened = None;
                let mut last_err = None;
                // 管道并发瞬时繁忙（ERROR_PIPE_BUSY = 231）时短暂退避重试，避免偶发掉单
                for _ in 0..3 {
                    match OpenOptions::new().read(true).write(true).open(&self.pipe_name) {
                        Ok(file) => {
                            opened = Some(file);
                            break;
                        }
                        Err(err) if err.raw_os_error() == Some(231) => {
                            last_err = Some(err);
                            std::thread::sleep(std::time::Duration::from_millis(15));
                        }
                        Err(err) => {
                            last_err = Some(err);
                            break;
                        }
                    }
                }
                match opened {
                    Some(file) => *guard = Some(file),
                    None => {
                        let err = last_err.expect("打开管道失败必有错误");
                        return Err(err).with_context(|| {
                            format!("无法连接索引服务管道 {}", self.pipe_name)
                        });
                    }
                }
            }

            if let Some(file) = guard.as_mut() {
                match send_and_recv(file, &frame) {
                    Ok(resp) => return Ok(resp),
                    Err(err) => {
                        *guard = None;
                        if attempt == 1 {
                            return Err(err);
                        }
                    }
                }
            }
        }
        anyhow::bail!("IPC 请求重试耗尽")
    }
}

fn send_and_recv(file: &mut File, frame: &[u8]) -> Result<IpcResponse> {
    file.write_all(frame).context("写入 Named Pipe 失败")?;
    file.flush().context("刷新 Named Pipe 失败")?;

    let mut len_buf = [0u8; 4];
    file.read_exact(&mut len_buf)
        .context("读取 Named Pipe 响应头失败")?;
    let len = u32::from_le_bytes(len_buf) as usize;
    anyhow::ensure!(len > 0 && len <= MAX_FRAME_BYTES, "非法 IPC 响应长度: {len}");

    let mut payload = vec![0u8; len];
    file.read_exact(&mut payload)
        .context("读取 Named Pipe 响应体失败")?;
    decode_payload(&payload)
}
