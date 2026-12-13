//! 可插拔文件索引后端抽象（`FileIndexBackend`）与 Windows 混合后端策略实现
//!
//! 将「独立提权 Named Pipe NTFS 服务 + 进程内快照降级」下沉为平台策略实现，
//! 核心引擎与 UI 仅依赖 `FileIndexBackend` Trait，方便后续接入 macOS Spotlight/FSEvents 与 Linux inotify。

use crate::config::AppConfig;
use crate::ipc_client::IndexServiceClient;
use crate::{ExecutionMode, ItemKind, QueryContext, SearchAction, SearchItem, SearchProvider};
use anyhow::Result;
use file_index::{
    CompiledExcludeRules, MultiVolumeIndex, load_snapshot, scan_normal_drives_streaming,
};
use launcher_protocol::{
    ExcludeRules, IndexScopeSpec, IndexStats, SearchRequest, SearchResponse, SearchScope,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// 文件索引后端实时健康状态（供设置页、托盘菜单与大结果窗展示）
#[derive(Debug, Clone)]
pub struct FileBackendStatus {
    pub active_name: &'static str,
    pub service_builtin: Option<IndexStats>,
    pub local_builtin: Option<IndexStats>,
}

/// 跨平台文件索引后端抽象（Windows 混合 NTFS 服务 / macOS Spotlight / Linux inotify 均实现此接口）
pub trait FileIndexBackend: Send + Sync {
    fn search(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
        scope: SearchScope,
    ) -> Result<SearchResponse>;
    fn status(&self) -> FileBackendStatus;
    fn update_excludes(&self, rules: &ExcludeRules);
    fn rebuild(&self, scope: &IndexScopeSpec, excludes: &ExcludeRules) -> Result<()>;
    fn launch_service(&self, elevated: bool) -> Result<()>;
    fn shutdown(&self);
}

/// 面向微内核的标准文件检索提供者（仅依赖 `FileIndexBackend` 抽象）
pub struct FileSearchProvider {
    backend: Arc<dyn FileIndexBackend>,
    config: Arc<RwLock<AppConfig>>,
}

impl FileSearchProvider {
    pub fn new(backend: Arc<dyn FileIndexBackend>, config: Arc<RwLock<AppConfig>>) -> Self {
        Self { backend, config }
    }
}

impl SearchProvider for FileSearchProvider {
    fn id(&self) -> &'static str {
        "files"
    }

    fn is_local_fast(&self) -> bool {
        false
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchItem>> {
        let enable_pinyin = self.config.read().expect("配置读锁异常").search.enable_pinyin;
        self.search_with_context(&QueryContext::new(query, limit, enable_pinyin))
    }

    fn search_with_context(&self, ctx: &QueryContext) -> Result<Vec<SearchItem>> {
        if ctx.query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let scope = SearchScope {
            enable_pinyin: ctx.enable_pinyin,
            ..SearchScope::default()
        };
        let resp = match self.backend.search(&ctx.query, 0, ctx.limit, scope) {
            Ok(r) => r,
            Err(err) => {
                tracing::debug!(error = %err, query = %ctx.query, "文件检索后端暂不可用，降级仅返回应用结果");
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
                let kind = if hit.is_dir {
                    ItemKind::Directory
                } else {
                    ItemKind::File
                };
                SearchItem {
                    id,
                    provider_id: "files".to_string(),
                    title: hit.name,
                    subtitle: hit.full_path,
                    kind,
                    badge: kind.default_badge().to_string(),
                    score: normalized,
                    execution_mode: ExecutionMode::Background,
                    primary_action: SearchAction::OpenPath(path.clone()),
                    secondary_actions: vec![SearchAction::RevealInExplorer(path)],
                }
            })
            .collect())
    }
}

/// 默认混合文件索引后端：独立提权服务在线即零内存直连，离线无缝降级至进程内快照索引
pub struct HybridFileIndexBackend {
    client: Arc<IndexServiceClient>,
    local_index: Arc<RwLock<MultiVolumeIndex>>,
    local_rebuild_tx: std::sync::mpsc::Sender<()>,
    next_req_id: AtomicU64,
}

impl HybridFileIndexBackend {
    /// 启动默认混合索引后端（包含后台快照恢复、周期巡检与独立服务接管后自动释内存）
    pub fn start(snapshot_path: PathBuf, config: Arc<RwLock<AppConfig>>) -> Self {
        let client = Arc::new(IndexServiceClient::default());
        let local_index = Arc::new(RwLock::new(MultiVolumeIndex::default()));
        {
            let excludes = config.read().expect("配置读锁异常").search.excludes.clone();
            local_index.write().expect("进程内索引写锁异常").update_excludes(&excludes);
        }
        let (local_rebuild_tx, local_rebuild_rx) = std::sync::mpsc::channel();
        spawn_local_index_worker(
            snapshot_path,
            config,
            client.clone(),
            local_index.clone(),
            local_rebuild_rx,
        );
        Self {
            client,
            local_index,
            local_rebuild_tx,
            next_req_id: AtomicU64::new(1),
        }
    }

    /// 供单元测试构造不拉起后台线程的轻量空实例
    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Self {
        let (tx, _rx) = std::sync::mpsc::channel();
        Self {
            client: Arc::new(IndexServiceClient::default()),
            local_index: Arc::new(RwLock::new(MultiVolumeIndex::default())),
            local_rebuild_tx: tx,
            next_req_id: AtomicU64::new(1),
        }
    }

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
}

impl FileIndexBackend for HybridFileIndexBackend {
    fn search(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
        scope: SearchScope,
    ) -> Result<SearchResponse> {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let req = SearchRequest {
            req_id,
            query: query.to_string(),
            limit,
            offset,
            scope,
        };
        if let Ok(resp) = self.client.search(req.clone()) {
            if self.local_index.read().expect("进程内索引读锁异常").stats().total_entries > 0 {
                self.local_index.write().expect("进程内索引写锁异常").clear_and_shrink();
                launcher_platform::trim_process_working_set();
            }
            return Ok(resp);
        }
        let guard = self.local_index.read().expect("进程内索引读锁异常");
        if guard.stats().total_entries > 0 {
            return Ok(guard.search(&req));
        }
        anyhow::bail!("自研文件索引正在初始化，请稍候 1~2 秒")
    }

    fn status(&self) -> FileBackendStatus {
        let service_builtin = self.client.get_stats().ok();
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

    fn update_excludes(&self, rules: &ExcludeRules) {
        self.local_index.write().expect("进程内索引写锁异常").update_excludes(rules);
    }

    fn rebuild(&self, scope: &IndexScopeSpec, excludes: &ExcludeRules) -> Result<()> {
        let effective = resolve_effective_scope(scope);
        if self.client.rebuild_index(effective, excludes.clone()).is_ok() {
            return Ok(());
        }
        let _ = self.local_rebuild_tx.send(());
        Ok(())
    }

    fn launch_service(&self, elevated: bool) -> Result<()> {
        let exe = Self::resolve_index_service_exe()?;
        let _ = self.client.shutdown();
        std::thread::sleep(Duration::from_millis(120));
        if elevated {
            return launcher_platform::launch_elevated(&exe, Some("--replace"));
        }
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

    fn shutdown(&self) {
        if let Err(err) = self.client.shutdown() {
            tracing::debug!(error = %err, "退出时未检测到在线的内置索引服务（忽略）");
        } else {
            tracing::info!("已向内置索引服务发送优雅退出指令");
        }
    }
}

pub(crate) fn normalize_file_score(raw_score: i64, path: &std::path::Path) -> i64 {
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

fn resolve_effective_scope(scope: &IndexScopeSpec) -> IndexScopeSpec {
    let mut resolved = scope.clone();
    if resolved.c_drive_common_only && resolved.resolved_c_common_dirs.is_empty() {
        resolved.resolved_c_common_dirs = launcher_platform::default_c_common_dirs()
            .into_iter()
            .map(|p| p.display().to_string())
            .collect();
    }
    resolved
}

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
            let mut synced_service = false;
            let mut last_scan = Instant::now() - Duration::from_secs(3600);
            let mut force_scan = true;

            loop {
                let cfg = config.read().expect("配置读锁异常").clone();
                let external_svc_active = client.get_stats().is_ok();

                if external_svc_active {
                    if !synced_service {
                        let effective_scope = resolve_effective_scope(&cfg.search.index_scope);
                        if client
                            .rebuild_index(effective_scope, cfg.search.excludes.clone())
                            .is_ok()
                        {
                            synced_service = true;
                            tracing::info!("已将用户态索引范围与排除规则同步至独立索引服务");
                        }
                    }
                    if local_index.read().unwrap().stats().total_entries > 0 {
                        local_index.write().unwrap().clear_and_shrink();
                        launcher_platform::trim_process_working_set();
                        tracing::info!("独立索引服务已接管，已立即释放进程内索引缓存并裁剪工作集");
                    }
                } else {
                    synced_service = false;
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
                        local_index.write().unwrap().update_excludes(&cfg.search.excludes);
                        let effective_scope = resolve_effective_scope(&cfg.search.index_scope);
                        scan_normal_drives_streaming(&effective_scope, &compiled, &local_index);
                        if let Err(err) = local_index.read().unwrap().save_to_snapshot(&snapshot_path) {
                            tracing::debug!(error = %err, "进程内索引流式落盘快照失败");
                        }
                        launcher_platform::trim_process_working_set();
                        last_scan = Instant::now();
                        force_scan = false;
                    }
                }
                first_round = false;

                match rebuild_rx.recv_timeout(Duration::from_secs(20)) {
                    Ok(()) => force_scan = true,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use launcher_protocol::FileHit;

    struct MockFileBackend;
    impl FileIndexBackend for MockFileBackend {
        fn search(&self, q: &str, _o: usize, _l: usize, _s: SearchScope) -> Result<SearchResponse> {
            Ok(SearchResponse {
                req_id: 1,
                total_hits: 1,
                items: vec![FileHit {
                    name: format!("{q}.md"),
                    full_path: format!("/Users/demo/{q}.md"),
                    is_dir: false,
                    score: 1000,
                }],
                has_more: false,
            })
        }
        fn status(&self) -> FileBackendStatus {
            FileBackendStatus { active_name: "Mock Spotlight", service_builtin: None, local_builtin: None }
        }
        fn update_excludes(&self, _: &ExcludeRules) {}
        fn rebuild(&self, _: &IndexScopeSpec, _: &ExcludeRules) -> Result<()> { Ok(()) }
        fn launch_service(&self, _: bool) -> Result<()> { Ok(()) }
        fn shutdown(&self) {}
    }

    #[test]
    fn file_search_provider_works_with_pluggable_backend() {
        let cfg = Arc::new(RwLock::new(AppConfig::default()));
        let provider = FileSearchProvider::new(Arc::new(MockFileBackend), cfg);
        let hits = provider.search("readme", 5).expect("mock backend 检索应成功");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "readme.md");
        assert_eq!(hits[0].badge, "文件");
    }
}
