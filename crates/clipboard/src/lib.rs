//! 剪贴板历史捕获、隐私过滤与冷热分层存储模块
//!
//! SQLite（WAL + FTS5）仅存元数据与中小文本，图片与超长文本按 `blake3` 哈希落盘至 `blobs/`。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 剪贴板记录内容分类
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardKind {
    Text,
    Image,
    Files,
}

/// 剪贴板历史条目模型
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub id: i64,
    /// `blake3` 十六进制内容指纹，用于去重与置顶刷新
    pub content_hash: String,
    pub kind: ClipboardKind,
    /// 列表展示用的截断预览文本
    pub preview: String,
    /// 图片或大文本落盘路径（小文本直接入库时为 `None`）
    pub blob_path: Option<PathBuf>,
    /// 复制来源应用进程名（如 `Code.exe`）
    pub source_app: Option<String>,
    /// 是否置顶（置顶项不参与自动清理）
    pub pinned: bool,
    /// 最近复制 Unix 时间戳（毫秒）
    pub updated_at_ms: i64,
}

/// 计算字节切片的 `blake3` 十六进制内容指纹
pub fn compute_content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// 剪贴板存储仓库抽象（Phase 3 接入 `rusqlite` 实现）
pub trait ClipboardRepository: Send + Sync {
    /// 按关键字或最新顺序查询剪贴板历史
    fn query(&self, keyword: &str, limit: usize) -> Result<Vec<ClipboardItem>>;
}
