//! 双进程 IPC 协议定义模块
//!
//! 负责 `launcher_app` 与 `index_service` 之间的消息结构与长度前缀帧编解码。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 默认 Windows Named Pipe 通道名称
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\quickup-index-v1";

/// 跨平台默认本地 IPC 端点（Windows 使用 Named Pipe，Unix 使用 Domain Socket）
pub const fn default_ipc_endpoint() -> &'static str {
    #[cfg(windows)]
    {
        DEFAULT_PIPE_NAME
    }
    #[cfg(not(windows))]
    {
        "/tmp/quickup-index-v1.sock"
    }
}

/// 单帧最大允许负载字节数（32 MiB），防止畸形帧导致内存溢出
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// 检索结果排序策略（快搜与大窗口统一使用）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortMode {
    /// 综合相关度（精确/前缀/拼音 + 浅路径加权 + 目录微加权）
    #[default]
    Relevance,
    /// 按名称字母顺序升序
    NameAsc,
    /// 按目录路径由浅到深优先
    PathShallow,
}

impl SortMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "相关度",
            Self::NameAsc => "按名称",
            Self::PathShallow => "路径浅优先",
        }
    }
}

/// 检索范围过滤与排序条件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchScope {
    /// 限制扩展名（不含点号，如 "rs"、"pdf"）
    pub extensions: Vec<String>,
    /// 仅匹配目录
    pub dirs_only: bool,
    /// 排序策略
    pub sort_mode: SortMode,
    /// 是否启用中文拼音与首字母匹配
    #[serde(default = "default_enable_pinyin")]
    pub enable_pinyin: bool,
}

fn default_enable_pinyin() -> bool {
    true
}

impl Default for SearchScope {
    fn default() -> Self {
        Self {
            extensions: Vec::new(),
            dirs_only: false,
            sort_mode: SortMode::default(),
            enable_pinyin: true,
        }
    }
}

/// 多模式索引排除规则（支持精确路径、目录名、文件后缀、通配符及隐藏/系统开关）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExcludeRules {
    /// 精确排除的目录路径前缀（如 `D:\Temp`）
    pub paths: Vec<String>,
    /// 排除的目录名称（如 `node_modules`、`.git`、`target`）
    pub dir_names: Vec<String>,
    /// 排除的文件后缀（不含前导点号，如 `tmp`、`log`）
    pub extensions: Vec<String>,
    /// 排除的文件名通配符模式（支持 `*` 和 `?`，如 `~$*`、`*.min.js`）
    pub glob_patterns: Vec<String>,
    /// 忽略隐藏文件与系统保护目录
    pub ignore_hidden_and_system: bool,
}

impl Default for ExcludeRules {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            dir_names: vec![
                "$Recycle.Bin".to_string(),
                "System Volume Information".to_string(),
                "node_modules".to_string(),
                ".git".to_string(),
            ],
            extensions: vec!["tmp".to_string(), "log".to_string()],
            glob_patterns: vec!["~$*".to_string()],
            ignore_hidden_and_system: true,
        }
    }
}

/// 索引范围配置（默认仅索引 C 盘常规目录，可在设置页勾选扩展其他盘符与自定义目录）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexScopeSpec {
    /// C 盘是否仅扫描常规高价值用户目录（false 时扫描 C 盘全盘）
    pub c_drive_common_only: bool,
    /// 已勾选启用索引的盘符列表（如 `["C:"]`、`["C:", "D:"]`）
    pub indexed_drives: Vec<String>,
    /// 额外添加的自定义扫描目录
    pub custom_dirs: Vec<String>,
    /// 运行期由登录用户态解析的 C 盘常规目录（解决 LocalSystem 服务无法获取真实 USERPROFILE 的问题）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_c_common_dirs: Vec<String>,
}

impl Default for IndexScopeSpec {
    fn default() -> Self {
        Self {
            c_drive_common_only: true,
            indexed_drives: vec!["C:".to_string()],
            custom_dirs: Vec::new(),
            resolved_c_common_dirs: Vec::new(),
        }
    }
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
    /// 热更新多模式索引排除规则
    UpdateExcludes(ExcludeRules),
    /// 更新索引范围（盘符/C盘常规目录/自定义目录）与多模式排除规则并触发重建
    RebuildIndex {
        scope: IndexScopeSpec,
        excludes: ExcludeRules,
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
