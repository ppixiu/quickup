//! 双进程 IPC 协议定义模块
//!
//! 负责 `launcher_app` 与 `index_service` 之间的消息结构与长度前缀帧编解码。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 默认 Windows Named Pipe 通道名称
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\quickup-index-v1";

/// 单帧最大允许负载字节数（32 MiB），防止畸形帧导致内存溢出
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// 检索范围过滤条件
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchScope {
    /// 限制扩展名（不含点号，如 "rs"、"pdf"）
    pub extensions: Vec<String>,
    /// 仅匹配目录
    pub dirs_only: bool,
}

/// 检索请求参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    /// 客户端递增请求 ID，用于防抖与丢弃过期响应
    pub req_id: u64,
    /// 用户输入查询词
    pub query: String,
    /// 单次返回最大条数（快搜框通常为 10~20，大窗口按页拉取）
    pub limit: usize,
    /// 分页偏移量，复用服务端最近查询缓存
    pub offset: usize,
    /// 过滤范围
    pub scope: SearchScope,
}

/// 单条文件命中结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileHit {
    /// 文件名
    pub name: String,
    /// 完整绝对路径（命中后由索引服务沿 parent_frn 回溯拼出）
    pub full_path: String,
    /// 是否为目录
    pub is_dir: bool,
    /// 匹配得分
    pub score: i64,
}

/// 检索响应数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub req_id: u64,
    pub total_hits: u64,
    pub items: Vec<FileHit>,
    pub has_more: bool,
}

/// 索引服务运行状态快照
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexStats {
    pub indexed_volumes: usize,
    pub total_entries: u64,
    pub ready: bool,
    /// `true` 表示已启用全盘 NTFS USN 索引，`false` 表示目录扫描降级模式
    pub used_ntfs: bool,
}

/// 客户端发往索引服务的 IPC 请求枚举
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    Search(SearchRequest),
    Cancel { req_id: u64 },
    GetStats,
    /// 热更新索引排除目录与后缀规则
    UpdateExcludes { paths: Vec<String>, extensions: Vec<String> },
    /// 更新降级扫描目录与排除规则并触发重建
    RebuildIndex {
        scan_dirs: Vec<String>,
        exclude_paths: Vec<String>,
        exclude_extensions: Vec<String>,
    },
    /// 优雅停止当前索引服务实例（用于重启/升级替换旧进程）
    Shutdown,
}

/// 索引服务返回给客户端的 IPC 响应枚举
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    SearchResult(SearchResponse),
    Stats(IndexStats),
    Ack,
    Error(String),
}

/// 将任意可序列化消息编码为 `[u32 小端长度][bincode 负载]` 帧
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let payload = bincode::serialize(msg).context("IPC 消息 bincode 序列化失败")?;
    anyhow::ensure!(
        payload.len() <= MAX_FRAME_BYTES,
        "IPC 帧超出最大长度限制: {} bytes",
        payload.len()
    );
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(&payload);
    Ok(buf)
}

/// 解码 bincode 负载（调用方需先剥离 4 字节长度前缀）
pub fn decode_payload<T: for<'de> Deserialize<'de>>(payload: &[u8]) -> Result<T> {
    anyhow::ensure!(
        payload.len() <= MAX_FRAME_BYTES,
        "IPC 负载超出最大长度限制: {} bytes",
        payload.len()
    );
    bincode::deserialize(payload).context("IPC 消息 bincode 反序列化失败")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_frame_roundtrip_works() {
        let req = IpcRequest::Search(SearchRequest {
            req_id: 42,
            query: "quickup".to_string(),
            limit: 12,
            offset: 0,
            scope: SearchScope::default(),
        });
        let frame = encode_frame(&req).expect("编码帧应成功");
        let len = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        assert_eq!(len, frame.len() - 4);
        let decoded: IpcRequest = decode_payload(&frame[4..]).expect("解码负载应成功");
        match decoded {
            IpcRequest::Search(inner) => {
                assert_eq!(inner.req_id, 42);
                assert_eq!(inner.query, "quickup");
                assert_eq!(inner.limit, 12);
            }
            other => panic!("意外的解码结果: {other:?}"),
        }
    }
}
