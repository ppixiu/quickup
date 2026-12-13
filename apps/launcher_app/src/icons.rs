//! 搜索结果语义图标与大结果窗分类定义（参考 Listary 文件类型视觉区分）

use gpui_kit::assets::IconName;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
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

    /// 侧边栏分类对应的语义图标与主题色（随浅色/深色主题自动适配对比度）
    pub fn icon_and_color(self, cx: &App) -> (IconName, Hsla) {
        let theme = cx.theme();
        match self {
            Self::All => (IconName::Search, theme.primary),
            Self::App => (IconName::AppWindow, theme.blue),
            Self::Folder => (IconName::Folder, theme.yellow),
            Self::Document => (IconName::FileText, theme.cyan),
            Self::Image => (IconName::Image, theme.magenta),
            Self::Code => (IconName::FileCode, theme.green),
            Self::Archive => (IconName::Archive, theme.warning),
            Self::Media => (IconName::Film, theme.info),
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
                    enable_pinyin: true,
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
            enable_pinyin: true,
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
            .size_8()
            .flex_shrink_0()
            .mr_2p5()
            .rounded_md()
            .bg(cx.theme().secondary.opacity(0.55))
            .items_center()
            .justify_center()
            .child(img(image).size_5().object_fit(ObjectFit::Contain))
            .into_any_element();
    }

    let (icon, color) = resolve_icon_and_color(kind, name_or_path, cx);
    h_flex()
        .size_8()
        .flex_shrink_0()
        .mr_2p5()
        .rounded_md()
        .bg(color.opacity(0.14))
        .border_1()
        .border_color(color.opacity(0.22))
        .items_center()
        .justify_center()
        .child(Icon::new(icon).small().text_color(color))
        .into_any_element()
}

/// 使用 gpui-kit 标准 `Kbd` 渲染键盘按键帽徽标
pub fn render_keycap(label: &str, _cx: &App) -> AnyElement {
    Kbd::label(label.to_string()).into_any_element()
}

fn resolve_icon_and_color(kind: ItemKind, name_or_path: &str, cx: &App) -> (IconName, Hsla) {
    let theme = cx.theme();
    match kind {
        ItemKind::Application => (IconName::AppWindow, theme.blue),
        ItemKind::Directory => (IconName::Folder, theme.yellow),
        ItemKind::BuiltinCommand => (IconName::Terminal, theme.info),
        ItemKind::Clipboard => (IconName::Clipboard, theme.cyan),
        ItemKind::File => {
            let ext = name_or_path
                .rsplit('.')
                .next()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            match ext.as_str() {
                "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "cpp" | "h"
                | "hpp" | "cs" | "toml" | "json" | "yaml" | "yml" | "html" | "css" | "sql"
                | "sh" | "ps1" => (IconName::FileCode, theme.green),
                "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "md" | "txt" | "csv" => {
                    (IconName::FileText, theme.cyan)
                }
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "psd" => {
                    (IconName::Image, theme.magenta)
                }
                "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" => {
                    (IconName::Archive, theme.warning)
                }
                "mp4" | "mkv" | "avi" | "mov" | "webm" | "flv" => (IconName::Film, theme.info),
                "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" => (IconName::Music, theme.magenta),
                "exe" | "lnk" | "msi" | "bat" | "cmd" => (IconName::AppWindow, theme.blue),
                _ => (IconName::File, theme.muted_foreground),
            }
        }
    }
}
