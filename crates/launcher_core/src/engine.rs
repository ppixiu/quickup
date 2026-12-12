//! 聚合检索调度器与动作执行引擎（`LauncherEngine`）

use crate::app_provider::AppSearchProvider;
use crate::config::{AppConfig, AppPaths, FileSearchBackendMode};
use crate::ipc_client::IndexServiceClient;
use crate::storage::Storage;
use crate::{ItemKind, SearchAction, SearchItem, SearchProvider};
use anyhow::Result;
use launcher_protocol::{FileHit, IndexStats, SearchRequest, SearchResponse, SearchScope};
use platform_win::EverythingStatus;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// 双文件搜索后端综合健康状态（供设置页与大窗口展示）
#[derive(Debug, Clone)]
pub struct FileBackendStatus {
    pub mode: FileSearchBackendMode,
    pub active_name: &'static str,
    pub everything: EverythingStatus,
    pub builtin: Option<IndexStats>,
}

/// 执行动作后反馈给 UI 层的控制指令
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionEffect {
    /// 隐藏快搜框（例如已成功打开应用/文件）
    HideQuickBar,
    /// 打开设置窗口
    OpenSettings,
    /// 保持当前状态
    None,
}

/// 内置命令提供者（支持快速打开设置与刷新应用索引）
struct BuiltinCommandProvider;

impl SearchProvider for BuiltinCommandProvider {
    fn id(&self) -> &'static str {
        "builtin"
    }

    fn search(&self, query: &str, _limit: usize) -> Result<Vec<SearchItem>> {
        let q = query.trim().to_ascii_lowercase();
        let commands = [
            ("cmd:settings", "QuickUp 设置", "打开偏好设置、快捷键与存储配置", "open-settings", "settings shezhi sz 设置"),
            ("cmd:refresh-apps", "刷新应用索引", "重新扫描开始菜单与注册表程序", "refresh-apps", "refresh shuaxin 刷新"),
        ];

        let mut items = Vec::new();
        for (id, title, subtitle, cmd, keywords) in commands {
            if !q.is_empty() && (keywords.contains(&q) || title.to_ascii_lowercase().contains(&q)) {
                items.push(SearchItem {
                    id: id.to_string(),
                    title: title.to_string(),
                    subtitle: subtitle.to_string(),
                    kind: ItemKind::BuiltinCommand,
                    score: 140,
                    primary_action: SearchAction::RunCommand(cmd.to_string()),
                    secondary_actions: Vec::new(),
                });
            }
        }
        Ok(items)
    }
}

/// 全盘文件检索提供者（支持 Everything 优先 + 内置 `index_service` 自动兜底）
struct FileSearchProvider {
    config: Arc<RwLock<AppConfig>>,
    client: Arc<IndexServiceClient>,
    next_req_id: Arc<AtomicU64>,
}

impl SearchProvider for FileSearchProvider {
    fn id(&self) -> &'static str {
        "files"
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchItem>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mode = self
            .config
            .read()
            .expect("配置读锁异常")
            .search
            .file_search_backend;
        let resp = match query_files_routed(
            mode,
            &self.client,
            &self.next_req_id,
            query,
            0,
            limit,
            SearchScope::default(),
        ) {
            Ok(r) => r,
            Err(err) => {
                tracing::debug!(error = %err, query, "文件检索后端暂不可用，降级仅返回应用结果");
                return Ok(Vec::new());
            }
        };
        Ok(resp
            .items
            .into_iter()
            .map(|hit| {
                let path = PathBuf::from(&hit.full_path);
                let id = format!("file:{}", hit.full_path.to_ascii_lowercase());
                SearchItem {
                    id,
                    title: hit.name,
                    subtitle: hit.full_path,
                    kind: if hit.is_dir {
                        ItemKind::Directory
                    } else {
                        ItemKind::File
                    },
                    score: hit.score,
                    primary_action: SearchAction::OpenPath(path.clone()),
                    secondary_actions: vec![SearchAction::RevealInExplorer(path)],
                }
            })
            .collect())
    }
}

/// 统一双后端文件检索路由：Auto 模式下优先直连 Everything，不在线时自动无缝回落内置索引
fn query_files_routed(
    mode: FileSearchBackendMode,
    client: &IndexServiceClient,
    next_req_id: &AtomicU64,
    query: &str,
    offset: usize,
    limit: usize,
    scope: SearchScope,
) -> Result<SearchResponse> {
    let req_id = next_req_id.fetch_add(1, Ordering::Relaxed);
    let try_everything = matches!(
        mode,
        FileSearchBackendMode::Auto | FileSearchBackendMode::EverythingOnly
    );

    if try_everything {
        let ev_status = platform_win::query_everything_status();
        if ev_status.running && ev_status.db_loaded {
            match platform_win::query_everything(query, offset, limit, scope.dirs_only) {
                Ok(ev) => {
                    let items = ev
                        .items
                        .into_iter()
                        .enumerate()
                        .map(|(i, h)| FileHit {
                            name: h.name,
                            full_path: h.full_path,
                            is_dir: h.is_dir,
                            // Everything 返回顺序本身即为高相关排序，按位次递减给分方便与应用混排
                            score: 90 - (i.min(60) as i64),
                        })
                        .collect();
                    return Ok(SearchResponse {
                        req_id,
                        total_hits: ev.total_hits,
                        items,
                        has_more: ev.has_more,
                    });
                }
                Err(err) if mode == FileSearchBackendMode::EverythingOnly => return Err(err),
                Err(err) => {
                    tracing::debug!(error = %err, "Everything IPC 查询失败，自动回落至内置索引服务");
                }
            }
        } else if mode == FileSearchBackendMode::EverythingOnly {
            anyhow::bail!("本机 Everything 未运行或数据库尚未就绪");
        }
    }

    client.search(SearchRequest {
        req_id,
        query: query.to_string(),
        limit,
        offset,
        scope,
    })
}

/// QuickUp 核心协调引擎，供 `launcher_app` 各窗口共享调用
pub struct LauncherEngine {
    paths: AppPaths,
    config: Arc<RwLock<AppConfig>>,
    storage: Arc<Storage>,
    app_provider: Arc<AppSearchProvider>,
    index_client: Arc<IndexServiceClient>,
    next_req_id: Arc<AtomicU64>,
    providers: Vec<Arc<dyn SearchProvider>>,
}

impl LauncherEngine {
    /// 根据运行目录初始化配置、SQLite 数据库、应用索引与双后端文件检索
    pub fn bootstrap(paths: AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let config_val = AppConfig::load_or_create(&paths.config_file())?;
        let storage = Arc::new(Storage::open(&paths.database_file())?);
        let app_provider = Arc::new(AppSearchProvider::scan_system(config_val.search.enable_pinyin));
        let index_client = Arc::new(IndexServiceClient::default());
        let next_req_id = Arc::new(AtomicU64::new(1));
        let _ = index_client.update_excludes(
            config_val.search.exclude_dirs.clone(),
            config_val.search.exclude_extensions.clone(),
        );
        let config = Arc::new(RwLock::new(config_val));

        let providers: Vec<Arc<dyn SearchProvider>> = vec![
            app_provider.clone(),
            Arc::new(FileSearchProvider {
                config: config.clone(),
                client: index_client.clone(),
                next_req_id: next_req_id.clone(),
            }),
            Arc::new(BuiltinCommandProvider),
        ];

        Ok(Self {
            paths,
            config,
            storage,
            app_provider,
            index_client,
            next_req_id,
            providers,
        })
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().expect("配置读锁异常").clone()
    }

    /// 原子保存新配置，更新内存快照并热推送扫描目录与排除规则到索引服务
    pub fn update_config(&self, next: AppConfig) -> Result<()> {
        next.save_atomic(&self.paths.config_file())?;
        let _ = self.index_client.rebuild_index(
            next.search.index_dirs.clone(),
            next.search.exclude_dirs.clone(),
            next.search.exclude_extensions.clone(),
        );
        *self.config.write().expect("配置写锁异常") = next;
        Ok(())
    }

    /// 手动触发索引服务按当前配置重建索引
    pub fn trigger_index_rebuild(&self) -> Result<()> {
        let cfg = self.config_snapshot();
        self.index_client.rebuild_index(
            cfg.search.index_dirs,
            cfg.search.exclude_dirs,
            cfg.search.exclude_extensions,
        )
    }

    /// 专供大结果窗口调用的分页文件检索接口（自动路由 Everything 或内置索引）
    pub fn search_files_paged(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
        scope: SearchScope,
    ) -> Result<SearchResponse> {
        let mode = self.config_snapshot().search.file_search_backend;
        query_files_routed(
            mode,
            &self.index_client,
            &self.next_req_id,
            query,
            offset,
            limit,
            scope,
        )
    }

    /// 汇总 Everything 与内置索引双后端实时状态
    pub fn backend_status(&self) -> FileBackendStatus {
        let mode = self.config_snapshot().search.file_search_backend;
        let everything = platform_win::query_everything_status();
        let builtin = self.index_client.get_stats().ok();
        let active_name = match mode {
            FileSearchBackendMode::Auto => {
                if everything.running && everything.db_loaded {
                    "Everything"
                } else if builtin.is_some() {
                    "内置索引服务"
                } else {
                    "未就绪"
                }
            }
            FileSearchBackendMode::EverythingOnly => {
                if everything.running && everything.db_loaded {
                    "Everything"
                } else {
                    "Everything 未运行"
                }
            }
            FileSearchBackendMode::BuiltinOnly => {
                if builtin.is_some() {
                    "内置索引服务"
                } else {
                    "内置索引未启动"
                }
            }
        };
        FileBackendStatus {
            mode,
            active_name,
            everything,
            builtin,
        }
    }

    /// 尝试静默拉起本机 `Everything.exe`（后台托盘运行）
    pub fn try_launch_everything(&self) -> Result<()> {
        let configured = self.config_snapshot().search.everything_exe_path;
        let exe = platform_win::detect_everything_exe(&configured)
            .ok_or_else(|| anyhow::anyhow!("未自动找到 Everything.exe，请在设置中填写路径或先安装 Everything"))?;
        std::process::Command::new(exe).arg("-startup").spawn()?;
        Ok(())
    }

    /// 查找同目录下的 `index_service.exe`
    fn resolve_index_service_exe() -> Result<PathBuf> {
        let exe = std::env::current_exe()?
            .parent()
            .map(|p| p.join("index_service.exe"))
            .unwrap_or_else(|| PathBuf::from("index_service.exe"));
        anyhow::ensure!(
            exe.exists(),
            "未找到索引服务程序: {}（请先构建 index_service）",
            exe.display()
        );
        Ok(exe)
    }

    /// 普通权限无黑框拉起（或替换重启）`index_service.exe`，自动清理旧残留进程
    pub fn try_launch_index_service(&self) -> Result<()> {
        let exe = Self::resolve_index_service_exe()?;
        let _ = self.index_client.shutdown();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--replace");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.spawn()?;
        Ok(())
    }

    /// 通过 UAC 以管理员身份静默无黑框拉起 `index_service.exe`（先通知旧进程退出再启用全盘 NTFS）
    pub fn try_launch_index_service_elevated(&self) -> Result<()> {
        let exe = Self::resolve_index_service_exe()?;
        let _ = self.index_client.shutdown();
        std::thread::sleep(std::time::Duration::from_millis(120));
        platform_win::launch_elevated(&exe, Some("--replace"))
    }

    /// 优雅通知内置 `index_service` 退出（在 `launcher_app` 退出时调用，防止后台残留）
    pub fn shutdown_index_service(&self) {
        if let Err(err) = self.index_client.shutdown() {
            tracing::debug!(error = %err, "退出时未检测到在线的内置索引服务（忽略）");
        } else {
            tracing::info!("已向内置索引服务发送优雅退出指令");
        }
    }

    /// 仅执行进程内应用与内置命令的瞬时检索（<0.2ms，不阻塞 UI 主线程）
    pub fn search_local_only(&self, query: &str, limit_override: Option<usize>) -> Result<Vec<SearchItem>> {
        let limit = limit_override.unwrap_or_else(|| self.config_snapshot().search.quick_limit);
        let frecency = self.storage.load_frecency_scores(query).unwrap_or_default();
        let mut results = Vec::new();
        for provider in &self.providers {
            if provider.id() == "files" {
                continue;
            }
            if let Some(prefix) = provider.trigger_prefix() {
                if let Some(rest) = query.strip_prefix(prefix) {
                    results.extend(provider.search(rest, limit)?);
                }
            } else {
                results.extend(provider.search(query, limit * 2)?);
            }
        }
        for item in &mut results {
            if let Some(bonus) = frecency.get(&item.id) {
                item.score += *bonus;
            }
        }
        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        results.truncate(limit);
        Ok(results)
    }

    /// 聚合召回并结合 SQLite Frecency 权重统一排序
    pub fn search(&self, query: &str, limit_override: Option<usize>) -> Result<Vec<SearchItem>> {
        let limit = limit_override.unwrap_or_else(|| self.config_snapshot().search.quick_limit);
        let frecency = self.storage.load_frecency_scores(query).unwrap_or_default();
        let mut results = Vec::new();

        for provider in &self.providers {
            if let Some(prefix) = provider.trigger_prefix() {
                if let Some(rest) = query.strip_prefix(prefix) {
                    results.extend(provider.search(rest, limit)?);
                }
            } else {
                results.extend(provider.search(query, limit * 2)?);
            }
        }

        for item in &mut results {
            if let Some(bonus) = frecency.get(&item.id) {
                item.score += *bonus;
            }
        }

        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        results.truncate(limit);
        Ok(results)
    }

    /// 执行条目的默认或次级动作，并写入 Frecency 学习记录
    pub fn execute_action(
        &self,
        item: &SearchItem,
        action: &SearchAction,
        query: &str,
    ) -> Result<ExecutionEffect> {
        let effect = match action {
            SearchAction::OpenPath(path) => {
                platform_win::open_with_default_app(path)?;
                ExecutionEffect::HideQuickBar
            }
            SearchAction::RevealInExplorer(path) => {
                platform_win::reveal_in_explorer(path)?;
                ExecutionEffect::HideQuickBar
            }
            SearchAction::PasteClipboard { .. } => ExecutionEffect::HideQuickBar,
            SearchAction::RunCommand(cmd) => match cmd.as_str() {
                "open-settings" => ExecutionEffect::OpenSettings,
                "refresh-apps" => {
                    let count = self.app_provider.refresh();
                    tracing::info!(count, "已刷新本机应用索引");
                    ExecutionEffect::HideQuickBar
                }
                _ => ExecutionEffect::None,
            },
        };

        let _ = self.storage.record_launch(&item.id, query);
        Ok(effect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use platform_win::DiscoveredApp;
    use std::path::PathBuf;

    #[test]
    fn frecency_ranks_deep_app_to_top_on_empty_query() {
        let apps: Vec<DiscoveredApp> = (0..100)
            .map(|i| DiscoveredApp {
                name: format!("App {i:03}"),
                launch_path: PathBuf::from(format!(r"C:\Apps\app_{i:03}.lnk")),
                source: "开始菜单",
            })
            .collect();
        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let app_provider = Arc::new(AppSearchProvider::from_discovered(apps, true));
        let engine = LauncherEngine {
            paths: AppPaths {
                is_portable: true,
                config_dir: PathBuf::from("."),
                data_dir: PathBuf::from("."),
            },
            config: Arc::new(RwLock::new(AppConfig::default())),
            storage: storage.clone(),
            app_provider: app_provider.clone(),
            index_client: Arc::new(IndexServiceClient::default()),
            next_req_id: Arc::new(AtomicU64::new(1)),
            providers: vec![app_provider],
        };

        // 模拟连续打开靠后的第 85 个应用
        let target_id = r"app:c:\apps\app_085.lnk";
        storage.record_launch(target_id, "085").unwrap();
        storage.record_launch(target_id, "085").unwrap();

        let top = engine.search("", Some(12)).unwrap();
        assert_eq!(top.first().map(|item| item.title.as_str()), Some("App 085"));
    }
}
