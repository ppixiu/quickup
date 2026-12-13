//! 聚合检索调度器与动作执行引擎（`LauncherEngine`）

use crate::actions::{
    ActionContext, ActionOutcome, ContextAction, ContextActionDef, ContextActionProvider,
    ContextActionRegistry,
};
use crate::app_provider::AppSearchProvider;
use crate::config::{AppConfig, AppPaths};
use crate::feature::{FeatureModule, FeatureRegistrar};
use crate::file_backend::{FileIndexBackend, FileSearchProvider, HybridFileIndexBackend};
use crate::preview::{PreviewPayload, PreviewProvider, PreviewRegistry, PreviewTarget};
use crate::storage::Storage;
use crate::{
    AppCommand, ExecutionMode, ItemKind, QueryContext, SearchAction, SearchItem, SearchProvider,
    UiEffect,
};
use anyhow::Result;
use launcher_protocol::{SearchResponse, SearchScope};
use std::sync::{Arc, RwLock};

pub use crate::file_backend::FileBackendStatus;

/// 内置命令提供者（支持快速打开设置与刷新应用索引）
struct BuiltinCommandProvider;

impl SearchProvider for BuiltinCommandProvider {
    fn id(&self) -> &'static str {
        "builtin"
    }

    fn tier_bonus(&self) -> i64 {
        1600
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
                    provider_id: "builtin".to_string(),
                    title: title.to_string(),
                    subtitle: subtitle.to_string(),
                    kind: ItemKind::BuiltinCommand,
                    badge: ItemKind::BuiltinCommand.default_badge().to_string(),
                    score: 140,
                    execution_mode: ExecutionMode::Ui,
                    primary_action: SearchAction::RunCommand(cmd.to_string()),
                    secondary_actions: Vec::new(),
                });
            }
        }
        Ok(items)
    }

    fn execute(&self, _item: &SearchItem, action: &SearchAction) -> Result<Option<UiEffect>> {
        let SearchAction::RunCommand(cmd) = action else {
            return Ok(None);
        };
        let effect = match cmd.as_str() {
            "open-settings" => UiEffect::Dispatch(AppCommand::OpenSettings),
            "refresh-apps" => UiEffect::Dispatch(AppCommand::RefreshApps),
            _ => return Ok(None),
        };
        Ok(Some(effect))
    }
}

/// QuickUp 微内核协调引擎，供 `launcher_app` 各窗口共享调用
pub struct LauncherEngine {
    paths: AppPaths,
    config: Arc<RwLock<AppConfig>>,
    storage: Arc<Storage>,
    app_provider: Arc<AppSearchProvider>,
    file_backend: Arc<dyn FileIndexBackend>,
    providers: RwLock<Vec<Arc<dyn SearchProvider>>>,
    context_registry: RwLock<ContextActionRegistry>,
    preview_registry: RwLock<PreviewRegistry>,
}

impl LauncherEngine {
    /// 根据运行目录初始化配置、SQLite 数据库、应用索引与可插拔文件后端
    pub fn bootstrap(paths: AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let config_val = AppConfig::load_or_create(&paths.config_file())?;
        let storage = Arc::new(Storage::open(&paths.database_file())?);
        let app_provider = Arc::new(AppSearchProvider::scan_system(config_val.search.enable_pinyin));
        let config = Arc::new(RwLock::new(config_val));
        let file_backend: Arc<dyn FileIndexBackend> = Arc::new(HybridFileIndexBackend::start(
            paths.index_cache_dir().join("volumes_v1.bin"),
            config.clone(),
        ));

        let providers: Vec<Arc<dyn SearchProvider>> = vec![
            app_provider.clone(),
            Arc::new(FileSearchProvider::new(file_backend.clone(), config.clone())),
            Arc::new(BuiltinCommandProvider),
        ];

        Ok(Self {
            paths,
            config,
            storage,
            app_provider,
            file_backend,
            providers: RwLock::new(providers),
            context_registry: RwLock::new(ContextActionRegistry::default()),
            preview_registry: RwLock::new(PreviewRegistry::default()),
        })
    }

    /// 一次性装配一个垂直功能模块（自动注册其检索源、右键动作与预览解析器）
    pub fn register_feature(&self, module: &dyn FeatureModule) {
        let mut registrar = FeatureRegistrar::default();
        module.register(&mut registrar);
        if !registrar.search_providers.is_empty() {
            self.providers
                .write()
                .expect("提供者列表写锁异常")
                .extend(registrar.search_providers);
        }
        if !registrar.context_providers.is_empty() {
            let mut reg = self.context_registry.write().expect("右键注册表写锁异常");
            for p in registrar.context_providers {
                reg.register(p);
            }
        }
        if !registrar.preview_providers.is_empty() {
            let mut reg = self.preview_registry.write().expect("预览注册表写锁异常");
            for p in registrar.preview_providers {
                reg.register(p);
            }
        }
        tracing::info!(module = module.id(), "已向微内核装配垂直功能模块");
    }

    pub fn register_provider(&self, provider: Arc<dyn SearchProvider>) {
        self.providers
            .write()
            .expect("提供者列表写锁异常")
            .push(provider);
    }

    pub fn register_context_action(&self, provider: Arc<dyn ContextActionProvider>) {
        self.context_registry
            .write()
            .expect("右键注册表写锁异常")
            .register(provider);
    }

    pub fn register_preview_provider(&self, provider: Arc<dyn PreviewProvider>) {
        self.preview_registry
            .write()
            .expect("预览注册表写锁异常")
            .register(provider);
    }

    /// 经由微内核预览注册表解析任意目标的标准化详情负载
    pub fn resolve_preview(&self, target: &PreviewTarget) -> Option<PreviewPayload> {
        self.preview_registry
            .read()
            .expect("预览注册表读锁异常")
            .resolve(target)
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().expect("配置读锁异常").clone()
    }

    /// 获取全部可配置右键菜单动作定义（供设置页展示勾选开关）
    pub fn all_context_action_defs(&self) -> Vec<ContextActionDef> {
        self.context_registry
            .read()
            .expect("右键注册表读锁异常")
            .all_definitions()
    }

    /// 按目标上下文与用户禁用配置生成右键菜单项列表
    pub fn context_actions_for(&self, ctx: &ActionContext) -> Vec<ContextAction> {
        let disabled = self.config_snapshot().search.disabled_context_actions;
        self.context_registry
            .read()
            .expect("右键注册表读锁异常")
            .actions_for(ctx, &disabled)
    }

    /// 执行解耦式右键上下文动作
    pub fn execute_context_action(
        &self,
        action_id: &str,
        ctx: &ActionContext,
    ) -> Result<ActionOutcome> {
        self.context_registry
            .read()
            .expect("右键注册表读锁异常")
            .execute(action_id, ctx)
    }

    /// 原子保存新配置，并按变更差分精准同步开机自启、拼音开关与索引规则（避免改主题/热键误触发全盘重扫）
    pub fn update_config(&self, next: AppConfig) -> Result<()> {
        let prev = self.config_snapshot();
        next.save_atomic(&self.paths.config_file())?;

        if prev.general.auto_start != next.general.auto_start
            && let Ok(exe) = std::env::current_exe()
            && let Err(err) = launcher_platform::set_auto_start(next.general.auto_start, &exe)
        {
            tracing::warn!(error = %err, "同步 Windows 开机自启动项失败");
        }

        if prev.search.enable_pinyin != next.search.enable_pinyin {
            self.app_provider.set_enable_pinyin(next.search.enable_pinyin);
        }

        let scope_changed = prev.search.index_scope != next.search.index_scope;
        let excludes_changed = prev.search.excludes != next.search.excludes;

        *self.config.write().expect("配置写锁异常") = next.clone();

        if excludes_changed {
            self.file_backend.update_excludes(&next.search.excludes);
        }
        if scope_changed || excludes_changed {
            let _ = self
                .file_backend
                .rebuild(&next.search.index_scope, &next.search.excludes);
        }
        Ok(())
    }

    /// 手动触发索引重建（委托给当前平台文件后端策略）
    pub fn trigger_index_rebuild(&self) -> Result<()> {
        let cfg = self.config_snapshot();
        self.file_backend
            .rebuild(&cfg.search.index_scope, &cfg.search.excludes)
    }

    /// 专供大结果窗口调用的分页文件检索接口
    pub fn search_files_paged(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
        mut scope: SearchScope,
    ) -> Result<SearchResponse> {
        scope.enable_pinyin = self.config_snapshot().search.enable_pinyin;
        self.file_backend.search(query, offset, limit, scope)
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

    /// 汇总当前文件索引后端实时健康状态
    pub fn backend_status(&self) -> FileBackendStatus {
        self.file_backend.status()
    }

    /// 普通权限无黑框拉起（或替换重启）后台索引服务
    pub fn try_launch_index_service(&self) -> Result<()> {
        self.file_backend.launch_service(false)
    }

    /// 以管理员权限拉起后台索引服务
    pub fn try_launch_index_service_elevated(&self) -> Result<()> {
        self.file_backend.launch_service(true)
    }

    /// 优雅通知后台索引服务退出
    pub fn shutdown_index_service(&self) {
        self.file_backend.shutdown();
    }

    /// 仅执行极速本地提供者的瞬时检索（<0.2ms，不阻塞 UI 主线程）
    pub fn search_local_only(&self, query: &str, limit_override: Option<usize>) -> Result<Vec<SearchItem>> {
        let cfg = self.config_snapshot();
        let limit = limit_override.unwrap_or(cfg.search.quick_limit);
        let enable_pinyin = cfg.search.enable_pinyin;
        let frecency = self.storage.load_frecency_scores(query).unwrap_or_default();
        let providers = self.providers.read().expect("提供者列表读锁异常").clone();
        let mut results = Vec::new();
        for provider in &providers {
            if !provider.is_local_fast() {
                continue;
            }
            let tier = provider.tier_bonus();
            let items = if let Some(prefix) = provider.trigger_prefix() {
                match query.strip_prefix(prefix) {
                    Some(rest) => {
                        provider.search_with_context(&QueryContext::new(rest, limit, enable_pinyin))?
                    }
                    None => Vec::new(),
                }
            } else {
                provider.search_with_context(&QueryContext::new(query, limit * 2, enable_pinyin))?
            };
            for mut item in items {
                item.score += tier;
                results.push(item);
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

    /// 聚合召回并结合各提供者声明的 `tier_bonus` 与 SQLite Frecency 权重统一排序
    pub fn search(&self, query: &str, limit_override: Option<usize>) -> Result<Vec<SearchItem>> {
        let cfg = self.config_snapshot();
        let limit = limit_override.unwrap_or(cfg.search.quick_limit);
        let enable_pinyin = cfg.search.enable_pinyin;
        let frecency = self.storage.load_frecency_scores(query).unwrap_or_default();
        let providers = self.providers.read().expect("提供者列表读锁异常").clone();
        let mut results = Vec::new();

        for provider in &providers {
            let tier = provider.tier_bonus();
            let items = if let Some(prefix) = provider.trigger_prefix() {
                match query.strip_prefix(prefix) {
                    Some(rest) => {
                        provider.search_with_context(&QueryContext::new(rest, limit, enable_pinyin))?
                    }
                    None => Vec::new(),
                }
            } else {
                provider.search_with_context(&QueryContext::new(query, limit * 2, enable_pinyin))?
            };
            for mut item in items {
                item.score += tier;
                results.push(item);
            }
        }

        for item in &mut results {
            if let Some(bonus) = frecency.get(&item.id) {
                item.score += *bonus;
            }
        }

        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        dedupe_by_target_path(&mut results);
        results.truncate(limit);
        Ok(results)
    }

    /// 重新扫描本机应用列表并热替换内存索引
    pub fn refresh_apps(&self) -> usize {
        self.app_provider.refresh()
    }

    /// 优先将动作委托给所属 `SearchProvider` 自治执行，未处理时回退通用路径/命令兜底，并记录 Frecency
    pub fn execute_action(
        &self,
        item: &SearchItem,
        action: &SearchAction,
        query: &str,
    ) -> Result<UiEffect> {
        let providers = self.providers.read().expect("提供者列表读锁异常").clone();
        let delegated = if !item.provider_id.is_empty() {
            providers
                .iter()
                .find(|p| p.id() == item.provider_id)
                .map(|p| p.execute(item, action))
                .transpose()?
                .flatten()
        } else {
            None
        };

        let effect = if let Some(eff) = delegated {
            eff
        } else {
            match action {
                SearchAction::OpenPath(path) => {
                    launcher_platform::open_with_default_app(path)?;
                    UiEffect::HideQuickBar
                }
                SearchAction::RevealInExplorer(path) => {
                    launcher_platform::reveal_in_explorer(path)?;
                    UiEffect::HideQuickBar
                }
                SearchAction::PasteClipboard { .. } => UiEffect::HideQuickBar,
                SearchAction::RunCommand(_) => UiEffect::None,
            }
        };

        let _ = self.storage.record_launch(&item.id, query);
        Ok(effect)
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
    use crate::file_backend::normalize_file_score;
    use launcher_platform::DiscoveredApp;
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
                    provider_id: "files".to_string(),
                    title: format!("weixin_{i:02}.dat"),
                    subtitle: p.to_string_lossy().to_string(),
                    kind: ItemKind::File,
                    badge: "文件".to_string(),
                    score: normalize_file_score(1100, &p),
                    execution_mode: ExecutionMode::Background,
                    primary_action: SearchAction::OpenPath(p),
                    secondary_actions: Vec::new(),
                }
            })
            .collect();
        // 同时模拟文件后端也搜到了同一路径的 微信.lnk
        fake_files.push(SearchItem {
            id: format!("file:{}", lnk.to_string_lossy().to_ascii_lowercase()),
            provider_id: "files".to_string(),
            title: "微信.lnk".to_string(),
            subtitle: lnk.to_string_lossy().to_string(),
            kind: ItemKind::File,
            badge: "文件".to_string(),
            score: normalize_file_score(1200, &lnk),
            execution_mode: ExecutionMode::Background,
            primary_action: SearchAction::OpenPath(lnk),
            secondary_actions: Vec::new(),
        });

        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let app_provider = Arc::new(AppSearchProvider::from_discovered(apps, true));
        let engine = LauncherEngine {
            paths: AppPaths {
                is_portable: true,
                config_dir: PathBuf::from("."),
                data_dir: PathBuf::from("."),
            },
            config: Arc::new(RwLock::new(AppConfig::default())),
            storage,
            app_provider: app_provider.clone(),
            file_backend: Arc::new(HybridFileIndexBackend::empty_for_test()),
            providers: RwLock::new(vec![app_provider, Arc::new(FakeFileProvider(fake_files))]),
            context_registry: RwLock::new(ContextActionRegistry::default()),
            preview_registry: RwLock::new(PreviewRegistry::default()),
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
        let engine = LauncherEngine {
            paths: AppPaths {
                is_portable: true,
                config_dir: PathBuf::from("."),
                data_dir: PathBuf::from("."),
            },
            config: Arc::new(RwLock::new(AppConfig::default())),
            storage: storage.clone(),
            app_provider: app_provider.clone(),
            file_backend: Arc::new(HybridFileIndexBackend::empty_for_test()),
            providers: RwLock::new(vec![app_provider]),
            context_registry: RwLock::new(ContextActionRegistry::default()),
            preview_registry: RwLock::new(PreviewRegistry::default()),
        };

        // 模拟连续打开靠后的第 85 个应用
        let target_id = r"app:c:\apps\app_085.lnk";
        storage.record_launch(target_id, "085").unwrap();
        storage.record_launch(target_id, "085").unwrap();

        let top = engine.search("", Some(12)).unwrap();
        assert_eq!(top.first().map(|item| item.title.as_str()), Some("App 085"));
    }

    #[test]
    fn custom_feature_module_plugs_in_search_execute_and_preview() {
        struct MockClipProvider;
        impl SearchProvider for MockClipProvider {
            fn id(&self) -> &'static str { "mock_clip" }
            fn trigger_prefix(&self) -> Option<&'static str> { Some("cb ") }
            fn tier_bonus(&self) -> i64 { 800 }
            fn search(&self, query: &str, _limit: usize) -> Result<Vec<SearchItem>> {
                Ok(vec![SearchItem {
                    id: "cb:1".to_string(),
                    provider_id: "mock_clip".to_string(),
                    title: format!("剪贴板: {query}"),
                    subtitle: "来自 Code.exe".to_string(),
                    kind: ItemKind::Clipboard,
                    badge: "剪贴板".to_string(),
                    score: 500,
                    execution_mode: ExecutionMode::Ui,
                    primary_action: SearchAction::PasteClipboard { item_id: 1, plain_text_only: true },
                    secondary_actions: Vec::new(),
                }])
            }
            fn execute(&self, _item: &SearchItem, _action: &SearchAction) -> Result<Option<UiEffect>> {
                Ok(Some(UiEffect::Notify { message: "已粘贴".to_string(), is_error: false }))
            }
        }
        struct MockClipFeature;
        impl FeatureModule for MockClipFeature {
            fn id(&self) -> &'static str { "clipboard" }
            fn register(&self, reg: &mut FeatureRegistrar) {
                reg.add_search_provider(Arc::new(MockClipProvider));
            }
        }

        let storage = Arc::new(Storage::open_in_memory().unwrap());
        let app_provider = Arc::new(AppSearchProvider::from_discovered(Vec::new(), true));
        let engine = LauncherEngine {
            paths: AppPaths { is_portable: true, config_dir: PathBuf::from("."), data_dir: PathBuf::from(".") },
            config: Arc::new(RwLock::new(AppConfig::default())),
            storage,
            app_provider,
            file_backend: Arc::new(HybridFileIndexBackend::empty_for_test()),
            providers: RwLock::new(Vec::new()),
            context_registry: RwLock::new(ContextActionRegistry::default()),
            preview_registry: RwLock::new(PreviewRegistry::default()),
        };

        engine.register_feature(&MockClipFeature);
        let hits = engine.search("cb hello", Some(5)).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].badge, "剪贴板");
        let eff = engine.execute_action(&hits[0], &hits[0].primary_action, "cb hello").unwrap();
        assert_eq!(eff, UiEffect::Notify { message: "已粘贴".to_string(), is_error: false });
    }
}
