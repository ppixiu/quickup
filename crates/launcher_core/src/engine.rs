//! 聚合检索调度器与动作执行引擎（`LauncherEngine`）

use crate::actions::{
    ActionContext, ActionOutcome, ContextAction, ContextActionDef, ContextActionRegistry,
};
use crate::app_provider::AppSearchProvider;
use crate::config::{AppConfig, AppPaths};
use crate::ipc_client::IndexServiceClient;
use crate::storage::Storage;
use crate::{ItemKind, SearchAction, SearchItem, SearchProvider};
use anyhow::Result;
use file_index::{
    CompiledExcludeRules, MultiVolumeIndex, load_snapshot, scan_normal_drives_streaming,
};
use launcher_protocol::{IndexStats, SearchRequest, SearchResponse, SearchScope};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// 自研文件索引后端实时健康状态（供设置页与大窗口展示）
#[derive(Debug, Clone)]
pub struct FileBackendStatus {
    pub active_name: &'static str,
    pub service_builtin: Option<IndexStats>,
    pub local_builtin: Option<IndexStats>,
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

/// 自研全盘文件检索提供者（独立提权 NTFS 服务在线时优先直连并释放本地内存，否则零 IPC 直查进程内索引）
struct FileSearchProvider {
    client: Arc<IndexServiceClient>,
    local_index: Arc<RwLock<MultiVolumeIndex>>,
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
        let resp = match query_files_routed(
            &self.client,
            &self.local_index,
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
                let normalized = normalize_file_score(hit.score, &path);
                SearchItem {
                    id,
                    title: hit.name,
                    subtitle: hit.full_path,
                    kind: if hit.is_dir {
                        ItemKind::Directory
                    } else {
                        ItemKind::File
                    },
                    score: normalized,
                    primary_action: SearchAction::OpenPath(path.clone()),
                    secondary_actions: vec![SearchAction::RevealInExplorer(path)],
                }
            })
            .collect())
    }
}

/// 统一自研文件检索路由：独立提权服务在线即直连（并立即清理进程内缓存），否则零 IPC 查进程内快照索引
fn query_files_routed(
    client: &IndexServiceClient,
    local_index: &Arc<RwLock<MultiVolumeIndex>>,
    next_req_id: &AtomicU64,
    query: &str,
    offset: usize,
    limit: usize,
    scope: SearchScope,
) -> Result<SearchResponse> {
    let req_id = next_req_id.fetch_add(1, Ordering::Relaxed);
    let req = SearchRequest {
        req_id,
        query: query.to_string(),
        limit,
        offset,
        scope,
    };

    if let Ok(resp) = client.search(req.clone()) {
        // 一旦独立服务接管，立刻清空进程内冗余缓存并裁剪工作集内存
        if local_index.read().expect("进程内索引读锁异常").stats().total_entries > 0 {
            local_index.write().expect("进程内索引写锁异常").clear_and_shrink();
            platform_win::trim_process_working_set();
        }
        return Ok(resp);
    }

    let guard = local_index.read().expect("进程内索引读锁异常");
    if guard.stats().total_entries > 0 {
        return Ok(guard.search(&req));
    }
    anyhow::bail!("自研文件索引正在初始化，请稍候 1~2 秒")
}

/// QuickUp 核心协调引擎，供 `launcher_app` 各窗口共享调用
pub struct LauncherEngine {
    paths: AppPaths,
    config: Arc<RwLock<AppConfig>>,
    storage: Arc<Storage>,
    app_provider: Arc<AppSearchProvider>,
    index_client: Arc<IndexServiceClient>,
    local_index: Arc<RwLock<MultiVolumeIndex>>,
    local_rebuild_tx: std::sync::mpsc::Sender<()>,
    next_req_id: Arc<AtomicU64>,
    providers: Vec<Arc<dyn SearchProvider>>,
    context_registry: ContextActionRegistry,
}

impl LauncherEngine {
    /// 根据运行目录初始化配置、SQLite 数据库、应用索引与无感本地/远端文件检索
    pub fn bootstrap(paths: AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let config_val = AppConfig::load_or_create(&paths.config_file())?;
        let storage = Arc::new(Storage::open(&paths.database_file())?);
        let app_provider = Arc::new(AppSearchProvider::scan_system(config_val.search.enable_pinyin));
        let index_client = Arc::new(IndexServiceClient::default());
        let local_index = Arc::new(RwLock::new(MultiVolumeIndex::default()));
        let next_req_id = Arc::new(AtomicU64::new(1));
        {
            let mut guard = local_index.write().expect("进程内索引写锁异常");
            guard.update_excludes(&config_val.search.excludes);
        }
        let _ = index_client.update_excludes(config_val.search.excludes.clone());
        let config = Arc::new(RwLock::new(config_val));

        let (local_rebuild_tx, local_rebuild_rx) = std::sync::mpsc::channel();
        spawn_local_index_worker(
            paths.index_cache_dir().join("volumes_v1.bin"),
            config.clone(),
            index_client.clone(),
            local_index.clone(),
            local_rebuild_rx,
        );

        let providers: Vec<Arc<dyn SearchProvider>> = vec![
            app_provider.clone(),
            Arc::new(FileSearchProvider {
                client: index_client.clone(),
                local_index: local_index.clone(),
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
            local_index,
            local_rebuild_tx,
            next_req_id,
            providers,
            context_registry: ContextActionRegistry::default(),
        })
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().expect("配置读锁异常").clone()
    }

    /// 获取全部可配置右键菜单动作定义（供设置页展示勾选开关）
    pub fn all_context_action_defs(&self) -> Vec<ContextActionDef> {
        self.context_registry.all_definitions()
    }

    /// 按目标上下文与用户禁用配置生成右键菜单项列表
    pub fn context_actions_for(&self, ctx: &ActionContext) -> Vec<ContextAction> {
        let disabled = self.config_snapshot().search.disabled_context_actions;
        self.context_registry.actions_for(ctx, &disabled)
    }

    /// 执行解耦式右键上下文动作
    pub fn execute_context_action(
        &self,
        action_id: &str,
        ctx: &ActionContext,
    ) -> Result<ActionOutcome> {
        self.context_registry.execute(action_id, ctx)
    }

    /// 原子保存新配置，更新内存快照、同步 Windows 开机自启注册表与索引规则
    pub fn update_config(&self, next: AppConfig) -> Result<()> {
        next.save_atomic(&self.paths.config_file())?;
        if let Ok(exe) = std::env::current_exe()
            && let Err(err) = platform_win::set_auto_start(next.general.auto_start, &exe)
        {
            tracing::warn!(error = %err, "同步 Windows 开机自启动项失败");
        }
        {
            let mut guard = self.local_index.write().expect("进程内索引写锁异常");
            guard.update_excludes(&next.search.excludes);
        }
        let _ = self
            .index_client
            .rebuild_index(next.search.index_scope.clone(), next.search.excludes.clone());
        *self.config.write().expect("配置写锁异常") = next;
        let _ = self.local_rebuild_tx.send(());
        Ok(())
    }

    /// 手动触发索引重建（优先通知在线的独立服务，同时唤醒进程内后台刷新）
    pub fn trigger_index_rebuild(&self) -> Result<()> {
        let cfg = self.config_snapshot();
        if self
            .index_client
            .rebuild_index(cfg.search.index_scope, cfg.search.excludes)
            .is_ok()
        {
            return Ok(());
        }
        let _ = self.local_rebuild_tx.send(());
        Ok(())
    }

    /// 专供大结果窗口调用的分页文件检索接口（自研独立服务 / 进程内索引同源路由）
    pub fn search_files_paged(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
        scope: SearchScope,
    ) -> Result<SearchResponse> {
        query_files_routed(
            &self.index_client,
            &self.local_index,
            &self.next_req_id,
            query,
            offset,
            limit,
            scope,
        )
    }

    /// 专供大结果窗口「应用」分类调用的本机应用检索（复用快搜同源拼音与 Frecency 权重）
    pub fn search_apps_only(&self, query: &str, limit: usize) -> Result<Vec<SearchItem>> {
        let frecency = self.storage.load_frecency_scores(query).unwrap_or_default();
        let mut items = self.app_provider.search(query, limit)?;
        for item in &mut items {
            if let Some(bonus) = frecency.get(&item.id) {
                item.score += *bonus;
            }
        }
        items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        items.truncate(limit);
        Ok(items)
    }

    /// 汇总自研独立服务与进程内索引实时健康状态
    pub fn backend_status(&self) -> FileBackendStatus {
        let service_builtin = self.index_client.get_stats().ok();
        let local_stats = self.local_index.read().expect("进程内索引读锁异常").stats();
        let local_builtin = (local_stats.total_entries > 0).then_some(local_stats);
        let active_name = if let Some(s) = &service_builtin {
            if s.used_ntfs { "独立 NTFS 实时服务" } else { "独立索引服务" }
        } else if local_builtin.is_some() {
            "进程内自研索引"
        } else {
            "索引初始化中..."
        };
        FileBackendStatus {
            active_name,
            service_builtin,
            local_builtin,
        }
    }

    /// 查找同目录下的 `quickup_index_service.exe`
    fn resolve_index_service_exe() -> Result<PathBuf> {
        let exe = std::env::current_exe()?
            .parent()
            .map(|p| p.join("quickup_index_service.exe"))
            .unwrap_or_else(|| PathBuf::from("quickup_index_service.exe"));
        anyhow::ensure!(
            exe.exists(),
            "未找到索引服务程序: {}（请先构建 quickup_index_service）",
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
            // 按类别叠加基础优先级，确保快搜框中「已安装应用 / 内置命令」稳定排在普通磁盘文件之前
            item.score += category_tier_bonus(item.kind);
            if let Some(bonus) = frecency.get(&item.id) {
                item.score += *bonus;
            }
        }

        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        dedupe_by_target_path(&mut results);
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

/// 进程内无感索引后台工作线程：启动秒载快照 + 逐卷扫描防尖峰 + 独立服务上线即秒释内存与工作集
fn spawn_local_index_worker(
    snapshot_path: PathBuf,
    config: Arc<RwLock<AppConfig>>,
    client: Arc<IndexServiceClient>,
    local_index: Arc<RwLock<MultiVolumeIndex>>,
    rebuild_rx: std::sync::mpsc::Receiver<()>,
) {
    let _ = std::thread::Builder::new()
        .name("quickup-local-index".to_string())
        .spawn(move || {
            let mut first_round = true;
            let mut last_scan = Instant::now() - Duration::from_secs(3600);
            let mut force_scan = true;

            loop {
                let cfg = config.read().expect("配置读锁异常").clone();
                let external_svc_active = client.get_stats().is_ok();

                if external_svc_active {
                    // 独立提权服务在线：立刻清空进程内缓存并裁剪工作集，让 UI 主进程稳定保持 ~20MB
                    if local_index.read().unwrap().stats().total_entries > 0 {
                        local_index.write().unwrap().clear_and_shrink();
                        platform_win::trim_process_working_set();
                        tracing::info!("独立索引服务已接管，已立即释放进程内索引缓存并裁剪工作集");
                    }
                } else {
                    if first_round
                        && local_index.read().unwrap().stats().total_entries == 0
                        && let Some((vols, used_ntfs)) = load_snapshot(&snapshot_path)
                    {
                        let count: usize = vols.iter().map(|v| v.nodes.len()).sum();
                        local_index.write().unwrap().set_volumes(vols, used_ntfs);
                        tracing::info!(entries = count, "进程内索引已从旧快照秒级恢复，开箱可搜");
                    }
                    let due_refresh = last_scan.elapsed() >= Duration::from_secs(600);
                    if force_scan || due_refresh {
                        let compiled = CompiledExcludeRules::compile(&cfg.search.excludes);
                        {
                            local_index.write().unwrap().update_excludes(&cfg.search.excludes);
                        }
                        scan_normal_drives_streaming(&cfg.search.index_scope, &compiled, &local_index);
                        if let Err(err) = local_index.read().unwrap().save_to_snapshot(&snapshot_path) {
                            tracing::debug!(error = %err, "进程内索引流式落盘快照失败");
                        }
                        // 扫描与快照流式落盘完毕后立即归还临时工作集页，杜绝内存常驻虚高
                        platform_win::trim_process_working_set();
                        last_scan = Instant::now();
                        force_scan = false;
                    }
                }
                first_round = false;

                // 每 20 秒低开销巡检独立服务状态（10 分钟才触发一次本地重扫），或收到重建信号立即执行
                match rebuild_rx.recv_timeout(Duration::from_secs(20)) {
                    Ok(()) => {
                        force_scan = true;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
}

/// 将多后端文件检索分值归一化到 `1..=360` 区间（`.lnk`/`.exe` 额外微调加分）
fn normalize_file_score(raw_score: i64, path: &std::path::Path) -> i64 {
    let base = (raw_score.clamp(0, 1200) * 300) / 1200;
    let ext_boost = match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("lnk" | "exe") => 40,
        _ => 0,
    };
    base.max(1) + ext_boost
}

/// 快搜框多源结果分层权重，确保已安装应用与内置命令不被海量普通磁盘文件挤出前排
fn category_tier_bonus(kind: ItemKind) -> i64 {
    match kind {
        ItemKind::Application => 2000,
        ItemKind::BuiltinCommand => 1600,
        ItemKind::Clipboard => 800,
        ItemKind::File | ItemKind::Directory => 0,
    }
}

/// 按规范化目标路径去重（如同一 `微信.lnk` 同时被应用索引与文件索引召回，仅保留高优先级项）
fn dedupe_by_target_path(results: &mut Vec<SearchItem>) {
    let mut seen = std::collections::HashSet::with_capacity(results.len());
    results.retain(|item| match &item.primary_action {
        SearchAction::OpenPath(path) | SearchAction::RevealInExplorer(path) => {
            seen.insert(path.to_string_lossy().to_ascii_lowercase())
        }
        _ => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use platform_win::DiscoveredApp;
    use std::path::PathBuf;

    struct FakeFileProvider(Vec<SearchItem>);
    impl SearchProvider for FakeFileProvider {
        fn id(&self) -> &'static str {
            "files"
        }
        fn search(&self, _query: &str, _limit: usize) -> Result<Vec<SearchItem>> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn app_outranks_high_score_files_and_dedupes_shortcut() {
        let lnk = PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\微信.lnk");
        let apps = vec![DiscoveredApp {
            name: "微信".to_string(),
            launch_path: lnk.clone(),
            source: "开始菜单",
        }];
        let mut fake_files: Vec<SearchItem> = (0..20)
            .map(|i| {
                let p = PathBuf::from(format!(r"D:\Cache\weixin_{i:02}.dat"));
                SearchItem {
                    id: format!("file:{}", p.to_string_lossy().to_ascii_lowercase()),
                    title: format!("weixin_{i:02}.dat"),
                    subtitle: p.to_string_lossy().to_string(),
                    kind: ItemKind::File,
                    score: normalize_file_score(1100, &p),
                    primary_action: SearchAction::OpenPath(p),
                    secondary_actions: Vec::new(),
                }
            })
            .collect();
        // 同时模拟文件后端也搜到了同一路径的 微信.lnk
        fake_files.push(SearchItem {
            id: format!("file:{}", lnk.to_string_lossy().to_ascii_lowercase()),
            title: "微信.lnk".to_string(),
            subtitle: lnk.to_string_lossy().to_string(),
            kind: ItemKind::File,
            score: normalize_file_score(1200, &lnk),
            primary_action: SearchAction::OpenPath(lnk),
            secondary_actions: Vec::new(),
        });

        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let app_provider = Arc::new(AppSearchProvider::from_discovered(apps, true));
        let (tx, _rx) = std::sync::mpsc::channel();
        let engine = LauncherEngine {
            paths: AppPaths {
                is_portable: true,
                config_dir: PathBuf::from("."),
                data_dir: PathBuf::from("."),
            },
            config: Arc::new(RwLock::new(AppConfig::default())),
            storage,
            app_provider: app_provider.clone(),
            index_client: Arc::new(IndexServiceClient::default()),
            local_index: Arc::new(RwLock::new(MultiVolumeIndex::default())),
            local_rebuild_tx: tx,
            next_req_id: Arc::new(AtomicU64::new(1)),
            providers: vec![app_provider, Arc::new(FakeFileProvider(fake_files))],
            context_registry: ContextActionRegistry::default(),
        };

        let top = engine.search("weixin", Some(12)).unwrap();
        assert_eq!(top.first().map(|item| item.title.as_str()), Some("微信"));
        assert_eq!(top.first().map(|item| item.kind), Some(ItemKind::Application));
        // 确认同路径的 微信.lnk 已被去重，只出现一次
        assert_eq!(
            top.iter().filter(|i| i.title.contains("微信")).count(),
            1
        );
    }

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
        let (tx, _rx) = std::sync::mpsc::channel();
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
            local_index: Arc::new(RwLock::new(MultiVolumeIndex::default())),
            local_rebuild_tx: tx,
            next_req_id: Arc::new(AtomicU64::new(1)),
            providers: vec![app_provider],
            context_registry: ContextActionRegistry::default(),
        };

        // 模拟连续打开靠后的第 85 个应用
        let target_id = r"app:c:\apps\app_085.lnk";
        storage.record_launch(target_id, "085").unwrap();
        storage.record_launch(target_id, "085").unwrap();

        let top = engine.search("", Some(12)).unwrap();
        assert_eq!(top.first().map(|item| item.title.as_str()), Some("App 085"));
    }
}
