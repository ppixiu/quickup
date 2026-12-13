//! 可插拔详情与内容预览注册表（`PreviewProvider` / `PreviewRegistry`）
//!
//! UI 预览面板只消费平台无关的 `PreviewPayload`，文件、剪贴板、应用等各功能模块可独立注册自己的预览解析逻辑。

use crate::ItemKind;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// 发起预览解析时的统一上下文
#[derive(Debug, Clone)]
pub struct PreviewTarget {
    pub id: String,
    pub title: String,
    pub kind: ItemKind,
    pub path: Option<PathBuf>,
    pub is_dir: bool,
}

/// 平台与渲染框架无关的预览内容体（由 UI 层按需解码为 GPU 纹理或文本组件）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewBody {
    None,
    Text(String),
    ImageFile(PathBuf),
}

/// 渲染给预览面板的标准化领域数据
#[derive(Debug, Clone)]
pub struct PreviewPayload {
    pub title: String,
    pub kind_label: String,
    pub fields: Vec<(String, String)>,
    pub body: PreviewBody,
}

/// 可插拔预览提供者接口
pub trait PreviewProvider: Send + Sync {
    /// 若该提供者可处理当前目标，返回标准化预览负载；否则返回 `None` 交由下一个提供者
    fn resolve(&self, target: &PreviewTarget) -> Option<PreviewPayload>;
}

/// 预览解析器注册表（按注册顺序依次匹配）
pub struct PreviewRegistry {
    providers: Vec<Arc<dyn PreviewProvider>>,
}

impl Default for PreviewRegistry {
    fn default() -> Self {
        Self {
            providers: vec![Arc::new(FileSystemPreviewProvider)],
        }
    }
}

impl PreviewRegistry {
    pub fn register(&mut self, provider: Arc<dyn PreviewProvider>) {
        self.providers.push(provider);
    }

    pub fn resolve(&self, target: &PreviewTarget) -> Option<PreviewPayload> {
        for p in &self.providers {
            if let Some(payload) = p.resolve(target) {
                return Some(payload);
            }
        }
        None
    }
}

/// 内置文件系统预览解析器（支持元信息、20MB 内图片路径标注与 4KB UTF-8 文本片段）
pub struct FileSystemPreviewProvider;

impl PreviewProvider for FileSystemPreviewProvider {
    fn resolve(&self, target: &PreviewTarget) -> Option<PreviewPayload> {
        let path = target.path.as_ref()?;
        let meta = std::fs::metadata(path).ok();
        let size_text = if target.is_dir {
            "文件夹".to_string()
        } else if let Some(m) = &meta {
            format_bytes(m.len())
        } else {
            "无法读取".to_string()
        };

        let modified_text = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| format_local_timestamp(d.as_secs()))
            .unwrap_or_else(|| "未知".to_string());

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let kind_label = if target.is_dir {
            "目录".to_string()
        } else if ext.is_empty() {
            "文件".to_string()
        } else {
            format!("{} 文件", ext.to_ascii_uppercase())
        };

        let body = if target.is_dir {
            PreviewBody::None
        } else if is_previewable_image(&ext) && meta.as_ref().is_some_and(|m| m.len() <= 20 * 1024 * 1024) {
            PreviewBody::ImageFile(path.clone())
        } else if is_previewable_text(&ext) {
            read_text_snippet(path, 4096).map_or(PreviewBody::None, PreviewBody::Text)
        } else {
            PreviewBody::None
        };

        Some(PreviewPayload {
            title: target.title.clone(),
            kind_label,
            fields: vec![
                ("大小".to_string(), size_text),
                ("修改时间".to_string(), modified_text),
                ("完整路径".to_string(), path.display().to_string()),
            ],
            body,
        })
    }
}

fn local_utc_offset_secs(unix_secs: u64) -> i64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        unsafe extern "system" {
            fn FileTimeToLocalFileTime(lp_ft: *const FileTime, lp_local: *mut FileTime) -> i32;
        }
        let ticks = (unix_secs.saturating_add(11_644_473_600)).saturating_mul(10_000_000);
        let utc_ft = FileTime {
            low: (ticks & 0xFFFF_FFFF) as u32,
            high: (ticks >> 32) as u32,
        };
        let mut local_ft = FileTime { low: 0, high: 0 };
        let ok = unsafe { FileTimeToLocalFileTime(&utc_ft, &mut local_ft) };
        if ok != 0 {
            let local_ticks = ((local_ft.high as u64) << 32) | (local_ft.low as u64);
            return (local_ticks as i128 - ticks as i128) as i64 / 10_000_000;
        }
    }
    0
}

fn format_local_timestamp(unix_secs: u64) -> String {
    let offset = local_utc_offset_secs(unix_secs);
    let local = (unix_secs as i64 + offset).max(0) as u64;
    let days = (local / 86_400) as i64;
    let rem = local % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

fn is_previewable_image(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "bmp" | "ico" | "gif")
}

fn is_previewable_text(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "cpp"
            | "h" | "hpp" | "cs" | "toml" | "json" | "yaml" | "yml" | "xml" | "html" | "css"
            | "sql" | "sh" | "ps1" | "bat" | "cmd" | "ini" | "cfg" | "log" | "csv" | "env"
    )
}

fn read_text_snippet(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).replace("\r\n", "\n"))
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if bytes as f64 >= GB {
        format!("{:.2} GB", bytes as f64 / GB)
    } else if bytes as f64 >= MB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}
