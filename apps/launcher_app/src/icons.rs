//! 搜索结果语义图标与大结果窗分类定义（参考 Listary 文件类型视觉区分）

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex};
use gpui_kit::*;
use launcher_core::ItemKind;
use launcher_protocol::SearchScope;
use std::sync::Arc;

/// 大结果窗左侧分类导航标签
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCategory {
    All,
    App,
    Folder,
    Document,
    Image,
    Code,
    Archive,
    Media,
}

impl FileCategory {
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::App,
        Self::Folder,
        Self::Document,
        Self::Image,
        Self::Code,
        Self::Archive,
        Self::Media,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部文件",
            Self::App => "应用程序",
            Self::Folder => "文件夹",
            Self::Document => "文档",
            Self::Image => "图片",
            Self::Code => "代码",
            Self::Archive => "压缩包",
            Self::Media => "音视频",
        }
    }

    /// 侧边栏分类对应的语义图标与强调色
    pub fn icon_and_color(self, cx: &App) -> (IconName, Hsla) {
        match self {
            Self::All => (IconName::Search, cx.theme().primary),
            Self::App => (IconName::AppWindow, rgb(0x3b82f6).into()),
            Self::Folder => (IconName::Folder, rgb(0xf59e0b).into()),
            Self::Document => (IconName::FileText, rgb(0x0ea5e9).into()),
            Self::Image => (IconName::Image, rgb(0xec4899).into()),
            Self::Code => (IconName::FileCode, rgb(0x10b981).into()),
            Self::Archive => (IconName::Archive, rgb(0xf97316).into()),
            Self::Media => (IconName::Film, rgb(0x6366f1).into()),
        }
    }

    /// 转换为通用 `SearchScope`
    pub fn to_scope(self, sort_mode: launcher_protocol::SortMode) -> SearchScope {
        let exts: &[&str] = match self {
            Self::All | Self::App => &[],
            Self::Folder => {
                return SearchScope {
                    extensions: Vec::new(),
                    dirs_only: true,
                    sort_mode,
                };
            }
            Self::Document => &[
                "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "md", "txt", "csv", "rtf",
            ],
            Self::Image => &["png", "jpg", "jpeg", "webp", "gif", "svg", "bmp", "ico", "psd"],
            Self::Code => &[
                "rs", "ts", "tsx", "js", "jsx", "py", "go", "java", "c", "cpp", "h", "hpp", "cs",
                "toml", "json", "yaml", "yml", "xml", "html", "css", "sql", "sh", "ps1",
            ],
            Self::Archive => &["zip", "7z", "rar", "tar", "gz", "bz2", "xz"],
            Self::Media => &[
                "mp4", "mkv", "avi", "mov", "webm", "flv", "mp3", "wav", "flac", "aac", "ogg",
                "m4a",
            ],
        };
        SearchScope {
            extensions: exts.iter().map(|s| (*s).to_string()).collect(),
            dirs_only: false,
            sort_mode,
        }
    }
}

/// 根据条目类型与文件扩展名渲染带色彩区分的图标徽章；若命中 Windows 原生图标则优先展示
pub fn render_item_icon(
    kind: ItemKind,
    name_or_path: &str,
    native_icon: Option<Arc<RenderImage>>,
    cx: &App,
) -> AnyElement {
    if let Some(image) = native_icon {
        return h_flex()
            .size(px(30.))
            .flex_shrink_0()
            .mr_2p5()
            .rounded_md()
            .bg(cx.theme().secondary.opacity(0.55))
            .items_center()
            .justify_center()
            .child(
                img(image)
                    .size(px(22.))
                    .object_fit(ObjectFit::Contain),
            )
            .into_any_element();
    }

    let (icon, color) = resolve_icon_and_color(kind, name_or_path, cx);
    h_flex()
        .size(px(30.))
        .flex_shrink_0()
        .mr_2p5()
        .rounded_md()
        .bg(color.opacity(0.14))
        .border_1()
        .border_color(color.opacity(0.22))
        .items_center()
        .justify_center()
        .child(Icon::new(icon).size(px(16.)).text_color(color))
        .into_any_element()
}

/// 渲染精致的键盘按键帽徽标（用于底部快捷键引导与高亮行提示）
pub fn render_keycap(label: &str, cx: &App) -> AnyElement {
    div()
        .px_1p5()
        .py(px(1.))
        .rounded_sm()
        .bg(cx.theme().secondary)
        .border_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(cx.theme().foreground)
        .child(label.to_string())
        .into_any_element()
}

fn resolve_icon_and_color(kind: ItemKind, name_or_path: &str, cx: &App) -> (IconName, Hsla) {
    match kind {
        ItemKind::Application => (IconName::AppWindow, rgb(0x3b82f6).into()),
        ItemKind::Directory => (IconName::Folder, rgb(0xf59e0b).into()),
        ItemKind::BuiltinCommand => (IconName::Terminal, rgb(0x8b5cf6).into()),
        ItemKind::Clipboard => (IconName::Clipboard, rgb(0x14b8a6).into()),
        ItemKind::File => {
            let ext = name_or_path
                .rsplit('.')
                .next()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            match ext.as_str() {
                "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "cpp" | "h"
                | "hpp" | "cs" | "toml" | "json" | "yaml" | "yml" | "html" | "css" | "sql"
                | "sh" | "ps1" => (IconName::FileCode, rgb(0x10b981).into()),
                "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "md" | "txt" | "csv" => {
                    (IconName::FileText, rgb(0x0ea5e9).into())
                }
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "psd" => {
                    (IconName::Image, rgb(0xec4899).into())
                }
                "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" => {
                    (IconName::Archive, rgb(0xf97316).into())
                }
                "mp4" | "mkv" | "avi" | "mov" | "webm" | "flv" => {
                    (IconName::Film, rgb(0x6366f1).into())
                }
                "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" => {
                    (IconName::Music, rgb(0xa855f7).into())
                }
                "exe" | "lnk" | "msi" | "bat" | "cmd" => {
                    (IconName::AppWindow, rgb(0x3b82f6).into())
                }
                _ => (IconName::File, cx.theme().muted_foreground),
            }
        }
    }
}
