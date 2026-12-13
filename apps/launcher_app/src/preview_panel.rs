//! 大结果窗右侧文件详情与内容预览模块
//!
//! 在后台线程异步读取选中条目的元信息、图片缩略图（自动转 BGRA）或纯文本/代码前 4KB 片段，
//! 零阻塞渲染至可折叠右侧详情栏。

use gpui_kit::*;
use image::{Frame, RgbaImage};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// 右侧详情栏异步加载结果
#[derive(Clone)]
pub struct FilePreviewData {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size_text: String,
    pub modified_text: String,
    pub kind_label: String,
    pub content: PreviewContent,
}

#[derive(Clone)]
pub enum PreviewContent {
    None,
    Image(Arc<RenderImage>),
    Text(String),
}

/// 在后台线程安全读取文件元信息及缩略图/文本预览（绝不在 UI 主线程执行磁盘 I/O）
pub fn load_file_preview(path: &Path, name: &str, is_dir: bool) -> FilePreviewData {
    let meta = std::fs::metadata(path).ok();
    let size_text = if is_dir {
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
        .map(|d| format_utc_approx(d.as_secs()))
        .unwrap_or_else(|| "未知".to_string());

    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let kind_label = if is_dir {
        "目录".to_string()
    } else if ext.is_empty() {
        "文件".to_string()
    } else {
        format!("{} 文件", ext.to_ascii_uppercase())
    };

    let content = if is_dir {
        PreviewContent::None
    } else if is_previewable_image(&ext) && meta.as_ref().is_some_and(|m| m.len() <= 20 * 1024 * 1024) {
        decode_bgra_thumbnail(path).map_or(PreviewContent::None, PreviewContent::Image)
    } else if is_previewable_text(&ext) {
        read_text_snippet(path, 4096).map_or(PreviewContent::None, PreviewContent::Text)
    } else {
        PreviewContent::None
    };

    FilePreviewData {
        path: path.to_path_buf(),
        name: name.to_string(),
        is_dir,
        size_text,
        modified_text,
        kind_label,
        content,
    }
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

fn decode_bgra_thumbnail(path: &Path) -> Option<Arc<RenderImage>> {
    let img = image::open(path).ok()?;
    let thumb = img.thumbnail(360, 240).to_rgba8();
    let (w, h) = thumb.dimensions();
    let mut bgra = thumb.into_raw();
    // GPUI RenderImage 使用 BGRA 像素布局，交换 R 与 B 通道确保色彩准确
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let buf = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buf)])))
}

fn read_text_snippet(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    // 跳过含 NUL 字节的二进制文件
    if buf.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&buf).replace("\r\n", "\n");
    Some(text)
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

/// 查询系统当前本地时区相对 UTC 的偏移秒数（兼容全球时区与夏令时，失败时回退 0）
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
        // Windows FILETIME 纪元为 1601-01-01，与 Unix 纪元相差 11_644_473_600 秒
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

/// 将 Unix 秒数转为本机时区的 `YYYY-MM-DD HH:MM`（零额外日期依赖）
fn format_utc_approx(unix_secs: u64) -> String {
    let offset = local_utc_offset_secs(unix_secs);
    let local = (unix_secs as i64 + offset).max(0) as u64;
    let days = (local / 86_400) as i64;
    let rem = local % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    // Civil-from-days 算法（Howard Hinnant）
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

use crate::icons::render_item_icon;
use gpui_kit::component::button::Button;
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use launcher_core::ItemKind;
use launcher_core::actions::ContextAction;

/// 渲染大窗口右侧可折叠文件详情与内容预览栏
pub fn render_preview_panel(
    preview: Option<&FilePreviewData>,
    native_icon: Option<Arc<RenderImage>>,
    on_action: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let Some(data) = preview else {
        return v_flex()
            .size_full()
            .p_4()
            .items_center()
            .justify_center()
            .bg(cx.theme().secondary.opacity(0.18))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child("单击任意结果查看文件信息与预览")
            .into_any_element();
    };

    let kind = if data.is_dir {
        ItemKind::Directory
    } else {
        ItemKind::File
    };
    let open_cb = on_action.clone();
    let reveal_cb = on_action.clone();
    let copy_cb = on_action;

    v_flex()
        .size_full()
        .p_3p5()
        .gap_3()
        .bg(cx.theme().secondary.opacity(0.18))
        // 顶部图标 + 名称 + 类型
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(render_item_icon(kind, &data.name, native_icon, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .truncate()
                                .child(data.name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(data.kind_label.clone()),
                        ),
                ),
        )
        // 快捷操作按钮组（避免与主窗口决策区竞争 primary，使用标准/outline 层级）
        .child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .child(
                    Button::new("pv-open")
                        .small()
                        .label("打开")
                        .on_click(move |_, window, cx| open_cb("core.open", window, cx)),
                )
                .child(
                    Button::new("pv-reveal")
                        .small()
                        .outline()
                        .label("定位")
                        .on_click(move |_, window, cx| reveal_cb("core.reveal", window, cx)),
                )
                .child(
                    Button::new("pv-copy")
                        .small()
                        .outline()
                        .label("复制路径")
                        .on_click(move |_, window, cx| copy_cb("core.copy_path", window, cx)),
                ),
        )
        // 中部缩略图或文本代码预览区
        .child(match &data.content {
            PreviewContent::Image(render_img) => h_flex()
                .h(rems(11.))
                .w_full()
                .p_2()
                .rounded_md()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .items_center()
                .justify_center()
                .child(
                    img(render_img.clone())
                        .max_w_full()
                        .max_h(rems(10.))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            PreviewContent::Text(snippet) => div()
                .id("preview-text-scroll")
                .flex_1()
                .min_h(rems(7.5))
                .p_2p5()
                .rounded_md()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().foreground)
                .overflow_y_scrollbar()
                .child(snippet.clone())
                .into_any_element(),
            PreviewContent::None => div()
                .px_3()
                .py_4()
                .rounded_md()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(if data.is_dir {
                    "文件夹支持直接打开或定位到资源管理器"
                } else {
                    "该文件类型暂不支持内联预览"
                })
                .into_any_element(),
        })
        // 底部元信息：采用 gpui-kit 标准 DescriptionList 保持对齐与主题一致
        .child(
            DescriptionList::vertical()
                .small()
                .bordered(true)
                .item("大小", data.size_text.clone(), 1)
                .item("修改时间", data.modified_text.clone(), 1)
                .item("完整路径", data.path.display().to_string(), 1),
        )
        .into_any_element()
}

/// 使用 gpui-kit 标准 `PopupMenu` 填充解耦式右键上下文菜单（自动分组分割线、键盘导航与无障碍角色）
pub fn build_context_popup_menu(
    mut menu: PopupMenu,
    actions: Vec<ContextAction>,
    on_pick: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu {
    let mut prev_group: Option<u8> = None;
    for act in actions {
        if let Some(pg) = prev_group
            && pg != act.group
        {
            menu = menu.separator();
        }
        prev_group = Some(act.group);
        let id = act.id.clone();
        let cb = on_pick.clone();
        let label = match act.shortcut {
            Some(sc) => format!("{} ({sc})", act.label),
            None => act.label.clone(),
        };
        menu = menu.item(
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                cb(id.clone(), window, cx);
            }),
        );
    }
    menu
}

/// 在视图根层以窗口内 `deferred + anchored` 渲染标准 `PopupMenu`（自动贴边防溢出，避免跨窗原生 Popup 滞留与行点击冒泡冲突）
pub fn render_popup_menu_layer(
    menu: &Entity<PopupMenu>,
    position: Point<Pixels>,
    on_backdrop_dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let dismiss_right = on_backdrop_dismiss.clone();
    // 遮罩层与 anchored 菜单作为兄弟节点：菜单带 occlude() 吃掉内部命中，点击外部命中遮罩立即关闭
    deferred(
        div()
            .id("context-menu-layer-root")
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("context-menu-backdrop")
                    .occlude()
                    .absolute()
                    .inset_0()
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_backdrop_dismiss(window, cx);
                    })
                    .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                        cx.stop_propagation();
                        dismiss_right(window, cx);
                    }),
            )
            .child(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.))
                    .child(menu.clone()),
            ),
    )
    .with_priority(gpui_kit::base::POPUP_PRIORITY)
    .into_any_element()
}
