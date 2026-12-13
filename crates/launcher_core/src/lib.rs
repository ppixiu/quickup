//! QuickUp 核心领域层：聚合检索、Frecency 排序、动作分发与配置管理

pub mod actions;
pub mod app_provider;
pub mod command;
pub mod config;
pub mod engine;
pub mod feature;
pub mod file_backend;
pub mod ipc_client;
pub mod preview;
pub mod storage;

pub use command::{AppCommand, CommandBus, UiEffect};
pub use feature::{FeatureModule, FeatureRegistrar};
pub use file_backend::{FileBackendStatus, FileIndexBackend, FileSearchProvider, HybridFileIndexBackend};
pub use preview::{PreviewBody, PreviewPayload, PreviewProvider, PreviewRegistry, PreviewTarget};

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

impl ItemKind {
    /// 提供默认展示徽章文案（自定义模块可通过 `SearchItem.badge` 覆盖）
    pub fn default_badge(self) -> &'static str {
        match self {
            Self::Application => "应用",
            Self::BuiltinCommand => "命令",
            Self::File => "文件",
            Self::Directory => "目录",
            Self::Clipboard => "剪贴板",
        }
    }
}

/// 条目主动作的执行线程策略（UI 层按此字段分流，无需硬编码判断动作变体）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionMode {
    /// 轻量或需即时同步反馈给 UI（如派发 `AppCommand`）
    #[default]
    Ui,
    /// 涉及磁盘/Shell/IPC 等阻塞 I/O，应先隐藏浮窗再投递至后台线程执行
    Background,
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
    /// 触发内置或模块自定义命令
    RunCommand(String),
}

/// 渲染给 UI（快搜框 / 大结果窗）的自描述统一检索项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchItem {
    /// 唯一目标标识（用于 Frecency 统计与去重）
    pub id: String,
    /// 所属提供者标识（用于将 `execute` 精准路由回原模块）
    #[serde(default)]
    pub provider_id: String,
    pub title: String,
    pub subtitle: String,
    pub kind: ItemKind,
    /// 展示在右侧的语义标签（自描述，新增功能无需修改 UI 层的硬编码映射）
    #[serde(default)]
    pub badge: String,
    pub score: i64,
    /// 主动作建议执行线程策略
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    /// 回车执行的默认动作
    pub primary_action: SearchAction,
    /// 快捷键展开的次级动作列表
    pub secondary_actions: Vec<SearchAction>,
}

/// 传给各 `SearchProvider` 的标准化检索上下文
#[derive(Debug, Clone)]
pub struct QueryContext {
    pub query: String,
    pub limit: usize,
    pub enable_pinyin: bool,
}

impl QueryContext {
    pub fn new(query: impl Into<String>, limit: usize, enable_pinyin: bool) -> Self {
        Self {
            query: query.into(),
            limit,
            enable_pinyin,
        }
    }
}

/// 各类数据源（应用、全盘文件、剪贴板、内置命令与未来模块）实现的自治提供者接口
pub trait SearchProvider: Send + Sync {
    /// 提供者唯一标识（如 `"apps"`、`"files"`、`"clipboard"`）
    fn id(&self) -> &'static str;

    /// 触发前缀（`None` 表示参与无前缀默认聚合检索；`Some("cb ")` 表示前缀路由）
    fn trigger_prefix(&self) -> Option<&'static str> {
        None
    }

    /// 聚合排序时的类别分层权重（避免引擎集中硬编码 `ItemKind` 分数）
    fn tier_bonus(&self) -> i64 {
        0
    }

    /// 是否属于极速本地源（`true` 表示可参与空查询与同步快搜，无需远程 IPC）
    fn is_local_fast(&self) -> bool {
        true
    }

    /// 简化检索入口（旧实现或轻量模块只需实现此方法）
    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchItem>>;

    /// 带完整上下文的检索入口（默认委托给 `search`）
    fn search_with_context(&self, ctx: &QueryContext) -> Result<Vec<SearchItem>> {
        self.search(&ctx.query, ctx.limit)
    }

    /// 自治执行入口：模块可自行处理所属条目的动作，返回 `Ok(None)` 则交由引擎默认兜底
    fn execute(&self, _item: &SearchItem, _action: &SearchAction) -> Result<Option<UiEffect>> {
        Ok(None)
    }
}
