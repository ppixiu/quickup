//! GPUI 异步原生图标缓存模块
//!
//! 在后台线程池提取 `.exe`/`.lnk`/`.ico` 等可执行文件的 Windows 原生 32 位 BGRA 图标，
//! 封装为 `Arc<RenderImage>` 全局复用缓存，确保主渲染线程零阻塞。

use gpui_kit::*;
use image::{Frame, RgbaImage};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// 最大缓存图标数量，防止长时间浏览海量目录时无限增长显存/内存
const MAX_CACHED_ICONS: usize = 512;

/// 全局共享图标缓存，供快搜框与大结果窗共同复用已解码图标
pub fn global_icon_cache() -> Arc<NativeIconCache> {
    static CACHE: OnceLock<Arc<NativeIconCache>> = OnceLock::new();
    CACHE
        .get_or_init(|| Arc::new(NativeIconCache::default()))
        .clone()
}

#[derive(Default)]
pub struct NativeIconCache {
    /// `Some(img)` 表示已成功解码，`None` 表示该路径提取失败（避免重复尝试）
    entries: Mutex<HashMap<PathBuf, Option<Arc<RenderImage>>>>,
    /// 正在后台提取中的路径集合，避免列表重绘时重复派生后台任务
    pending: Mutex<HashSet<PathBuf>>,
}

impl NativeIconCache {
    /// 查询路径对应的原生图标；若尚未缓存则在后台线程异步提取，完成后自动触发视图重绘
    pub fn get_or_request<V: 'static>(
        self: &Arc<Self>,
        path: &Path,
        cx: &mut Context<V>,
    ) -> Option<Arc<RenderImage>> {
        if !platform_win::should_extract_native_icon(path) {
            return None;
        }

        if let Ok(guard) = self.entries.lock()
            && let Some(cached) = guard.get(path)
        {
            return cached.clone();
        }

        let path_buf = path.to_path_buf();
        {
            let Ok(mut pending) = self.pending.lock() else {
                return None;
            };
            if !pending.insert(path_buf.clone()) {
                return None;
            }
        }

        let cache = Arc::clone(self);
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let path_for_bg = path_buf.clone();
            let extracted = bg
                .spawn(async move {
                    let icon = platform_win::extract_file_icon(&path_for_bg)?;
                    let rgba = RgbaImage::from_raw(icon.width, icon.height, icon.bgra_pixels)?;
                    Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
                })
                .await;

            let loaded = extracted.is_some();
            if let Ok(mut entries) = cache.entries.lock() {
                if entries.len() >= MAX_CACHED_ICONS {
                    entries.clear();
                }
                entries.insert(path_buf.clone(), extracted);
            }
            if let Ok(mut pending) = cache.pending.lock() {
                pending.remove(&path_buf);
            }

            if loaded {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();

        None
    }
}
