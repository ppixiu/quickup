//! 本机应用程序检索提供者（支持英文模糊 + 中文全拼/首字母匹配）

use crate::{ExecutionMode, ItemKind, SearchAction, SearchItem, SearchProvider};
use anyhow::Result;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use pinyin::ToPinyin;
use launcher_platform::{DiscoveredApp, scan_installed_apps};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

/// 预计算好拼音索引的单个应用缓存项
#[derive(Debug, Clone)]
struct IndexedApp {
    id: String,
    name: String,
    subtitle: String,
    launch_path: PathBuf,
    pinyin_full: String,
    pinyin_initials: String,
}

/// 进程内常驻的应用程序检索提供者
pub struct AppSearchProvider {
    apps: RwLock<Vec<IndexedApp>>,
    enable_pinyin: AtomicBool,
}

impl AppSearchProvider {
    /// 扫描当前系统应用并构建内存索引
    pub fn scan_system(enable_pinyin: bool) -> Self {
        Self::from_discovered(scan_installed_apps(), enable_pinyin)
    }

    /// 从给定应用列表构建索引（便于测试与热刷新）
    pub fn from_discovered(discovered: Vec<DiscoveredApp>, enable_pinyin: bool) -> Self {
        let indexed = discovered.into_iter().map(build_indexed_app).collect();
        Self {
            apps: RwLock::new(indexed),
            enable_pinyin: AtomicBool::new(enable_pinyin),
        }
    }

    /// 运行期热切换中文拼音/首字母检索开关
    pub fn set_enable_pinyin(&self, enabled: bool) {
        self.enable_pinyin.store(enabled, Ordering::Relaxed);
    }

    /// 后台重新扫描并热替换应用索引
    pub fn refresh(&self) -> usize {
        let fresh: Vec<IndexedApp> = scan_installed_apps()
            .into_iter()
            .map(build_indexed_app)
            .collect();
        let count = fresh.len();
        *self.apps.write().expect("应用索引写锁异常") = fresh;
        count
    }
}

impl SearchProvider for AppSearchProvider {
    fn id(&self) -> &'static str {
        "apps"
    }

    fn tier_bonus(&self) -> i64 {
        2000
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchItem>> {
        let trimmed = query.trim();
        let apps = self.apps.read().expect("应用索引读锁异常");

        // 空查询返回全部进程内应用（仅数百条），确保上层 Frecency 能将任意常用软件排到最顶
        if trimmed.is_empty() {
            return Ok(apps.iter().map(|a| to_item(a, 10)).collect());
        }

        let trimmed_lower = trimmed.to_ascii_lowercase();
        let mut matcher = Matcher::new(Config::DEFAULT);
        let pattern = Pattern::parse(trimmed, CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored: Vec<(i64, &IndexedApp)> = Vec::new();

        for app in apps.iter() {
            let mut best = score_text(&pattern, &mut matcher, &mut buf, &app.name, 120);
            if app.name.to_ascii_lowercase() == trimmed_lower {
                best = Some(best.unwrap_or(0).max(520));
            }
            if self.enable_pinyin.load(Ordering::Relaxed) {
                if let Some(s) = score_text(&pattern, &mut matcher, &mut buf, &app.pinyin_initials, 90) {
                    let bonus = if app.pinyin_initials == trimmed_lower {
                        260
                    } else if app.pinyin_initials.starts_with(&trimmed_lower) {
                        120
                    } else {
                        0
                    };
                    best = Some(best.map_or(s + bonus, |cur| cur.max(s + bonus)));
                }
                if let Some(s) = score_text(&pattern, &mut matcher, &mut buf, &app.pinyin_full, 70) {
                    let bonus = if app.pinyin_full == trimmed_lower {
                        300
                    } else if app.pinyin_full.starts_with(&trimmed_lower) {
                        140
                    } else {
                        0
                    };
                    best = Some(best.map_or(s + bonus, |cur| cur.max(s + bonus)));
                }
            }
            if let Some(score) = best {
                scored.push((score, app));
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        // 保留足够候选给上层叠加 Frecency，避免常用项在重排前被过早截断
        Ok(scored
            .into_iter()
            .take(limit.max(128))
            .map(|(score, app)| to_item(app, score))
            .collect())
    }
}

fn score_text(
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
    candidate: &str,
    boost: i64,
) -> Option<i64> {
    if candidate.is_empty() {
        return None;
    }
    let hay = Utf32Str::new(candidate, buf);
    pattern.score(hay, matcher).map(|s| s as i64 + boost)
}

fn build_indexed_app(app: DiscoveredApp) -> IndexedApp {
    let mut full = String::new();
    let mut initials = String::new();
    for ch in app.name.chars() {
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
        } else if ch.is_ascii_alphanumeric() {
            let lower = ch.to_ascii_lowercase();
            full.push(lower);
            initials.push(lower);
        }
    }
    let id = format!("app:{}", app.launch_path.to_string_lossy().to_ascii_lowercase());
    let subtitle = format!("{} · {}", app.source, app.launch_path.display());
    IndexedApp {
        id,
        name: app.name,
        subtitle,
        launch_path: app.launch_path,
        pinyin_full: full,
        pinyin_initials: initials,
    }
}

fn to_item(app: &IndexedApp, score: i64) -> SearchItem {
    SearchItem {
        id: app.id.clone(),
        provider_id: "apps".to_string(),
        title: app.name.clone(),
        subtitle: app.subtitle.clone(),
        kind: ItemKind::Application,
        badge: ItemKind::Application.default_badge().to_string(),
        score,
        execution_mode: ExecutionMode::Background,
        primary_action: SearchAction::OpenPath(app.launch_path.clone()),
        secondary_actions: vec![SearchAction::RevealInExplorer(app.launch_path.clone())],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_provider_matches_pinyin_initials_and_fuzzy_english() {
        let provider = AppSearchProvider::from_discovered(
            vec![
                DiscoveredApp {
                    name: "微信".to_string(),
                    launch_path: PathBuf::from(r"C:\Apps\WeChat.lnk"),
                    source: "开始菜单",
                },
                DiscoveredApp {
                    name: "Visual Studio Code".to_string(),
                    launch_path: PathBuf::from(r"C:\Apps\Code.lnk"),
                    source: "开始菜单",
                },
            ],
            true,
        );

        let zh = provider.search("wx", 5).expect("中文首字母检索应成功");
        assert_eq!(zh.first().map(|i| i.title.as_str()), Some("微信"));

        let en = provider.search("vsc", 5).expect("英文模糊检索应成功");
        assert_eq!(en.first().map(|i| i.title.as_str()), Some("Visual Studio Code"));
    }
}
