//! QuickUp 核心领域层：聚合检索、Frecency 排序、动作分发与配置管理

pub mod actions;
pub mod app_provider;
pub mod config;
pub mod engine;
pub mod ipc_client;
pub mod storage;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 统一检索条目类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemKind {
    Application,
    File,
    Directory,
    Clipboard,
    BuiltinCommand,
}

/// 条目关联的可执行动作
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SearchAction {
    /// 使用系统默认程序打开文件或启动应用
    OpenPath(PathBuf),
    /// 在资源管理器中定位所在目录
    RevealInExplorer(PathBuf),
    /// 写回剪贴板并触发自动粘贴
    PasteClipboard { item_id: i64, plain_text_only: bool },
    /// 触发内置工具命令（截图、贴图、打开设置等）
    RunCommand(String),
}

/// 渲染给 UI（快搜框 / 大结果窗）的统一检索项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchItem {
    /// 唯一目标标识（用于 Frecency 统计与去重）
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub kind: ItemKind,
    pub score: i64,
    /// 回车执行的默认动作
    pub primary_action: SearchAction,
    /// 快捷键展开的次级动作列表
    pub secondary_actions: Vec<SearchAction>,
}

/// 各类数据源（应用、全盘文件、剪贴板、内置命令）实现的统一提供者接口
pub trait SearchProvider: Send + Sync {
    /// 提供者标识（如 `"apps"`、`"files"`、`"clipboard"`）
    fn id(&self) -> &'static str;

    /// 触发前缀（`None` 表示参与无前缀默认聚合检索；`Some("cb ")` 表示前缀路由）
    fn trigger_prefix(&self) -> Option<&'static str> {
        None
    }

    /// 执行同步/本地召回（异步或远程检索由调度器协调）
    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchItem>>;
}
