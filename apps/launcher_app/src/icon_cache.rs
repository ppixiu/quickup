//! GPUI 异步原生图标缓存模块
//!
//! 在后台线程池提取 `.exe`/`.lnk`/`.ico` 等可执行文件的 Windows 原生 32 位 BGRA 图标，
//! 封装为 `Arc<RenderImage>` 全局复用缓存，确保主渲染线程零阻塞。

use gpui_kit::*;
use image::{Frame, RgbaImage};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// 最大缓存图标数量，防止长时间浏览海量目录时无限增长显存/内存
const MAX_CACHED_ICONS: usize = 512;
/// 触发淘汰时保留的最近使用条目数（避免全清造成列表图标集体闪烁）
const EVICT_TARGET_LEN: usize = 384;

/// 全局共享图标缓存，供快搜框与大结果窗共同复用已解码图标
pub fn global_icon_cache() -> Arc<NativeIconCache> {
    static CACHE: OnceLock<Arc<NativeIconCache>> = OnceLock::new();
    CACHE
        .get_or_init(|| Arc::new(NativeIconCache::default()))
        .clone()
}

struct CacheEntry {
    image: Option<Arc<RenderImage>>,
    last_used: u64,
}

#[derive(Default)]
pub struct NativeIconCache {
    /// `Some(img)` 表示已成功解码，`None` 表示该路径提取失败（避免重复尝试）
    entries: Mutex<HashMap<PathBuf, CacheEntry>>,
    /// 正在后台提取中的路径集合，避免重复派生后台任务
    pending: Mutex<HashSet<PathBuf>>,
    clock: AtomicU64,
}

impl NativeIconCache {
    fn next_tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    /// 纯只读查询缓存中的原生图标（零副作用，安全供 `render` 调用）
    pub fn get(&self, path: &Path) -> Option<Arc<RenderImage>> {
        if !launcher_platform::should_extract_native_icon(path) {
            return None;
        }
        let mut guard = self.entries.lock().ok()?;
        let entry = guard.get_mut(path)?;
        entry.last_used = self.next_tick();
        entry.image.clone()
    }

    /// 显式异步预取一组路径的原生图标（从数据加载或选中变更事件调用，不得在 `render` 中调用）
    pub fn prefetch_paths<V: 'static>(
        self: &Arc<Self>,
        paths: impl IntoIterator<Item = PathBuf>,
        cx: &mut Context<V>,
    ) {
        let mut to_load = Vec::new();
        {
            let Ok(entries) = self.entries.lock() else {
                return;
            };
            let Ok(mut pending) = self.pending.lock() else {
                return;
            };
            for path in paths {
                if !launcher_platform::should_extract_native_icon(&path) {
                    continue;
                }
                if entries.contains_key(&path) || !pending.insert(path.clone()) {
                    continue;
                }
                to_load.push(path);
            }
        }
        if to_load.is_empty() {
            return;
        }

        let cache = Arc::clone(self);
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let results = bg
                .spawn(async move {
                    to_load
                        .into_iter()
                        .map(|path| {
                            let img = launcher_platform::extract_file_icon(&path).and_then(|icon| {
                                let rgba = RgbaImage::from_raw(
                                    icon.width,
                                    icon.height,
                                    icon.bgra_pixels,
                                )?;
                                Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
                            });
                            (path, img)
                        })
                        .collect::<Vec<_>>()
                })
                .await;

            let mut any_loaded = false;
            if let Ok(mut entries) = cache.entries.lock() {
                for (path, img) in &results {
                    if img.is_some() {
                        any_loaded = true;
                    }
                    let tick = cache.next_tick();
                    entries.insert(
                        path.clone(),
                        CacheEntry {
                            image: img.clone(),
                            last_used: tick,
                        },
                    );
                }
                if entries.len() > MAX_CACHED_ICONS {
                    let mut by_age: Vec<(u64, PathBuf)> = entries
                        .iter()
                        .map(|(k, v)| (v.last_used, k.clone()))
                        .collect();
                    by_age.sort_unstable_by_key(|(tick, _)| *tick);
                    let remove_count = entries.len().saturating_sub(EVICT_TARGET_LEN);
                    for (_, key) in by_age.into_iter().take(remove_count) {
                        entries.remove(&key);
                    }
                }
            }
            if let Ok(mut pending) = cache.pending.lock() {
                for (path, _) in results {
                    pending.remove(&path);
                }
            }

            if any_loaded {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }
}
