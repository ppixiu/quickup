//! 大结果窗右侧详情与内容预览渲染模块
//!
//! 领域层解析统一委托给 `launcher_core::PreviewRegistry`（避免 UI 层重复实现文件元信息与文本读取），
//! 本模块仅负责后台 BGRA 图片缩略图解码与 GPUI 面板渲染。

use gpui_kit::*;
use image::{Frame, RgbaImage};
use launcher_core::{ItemKind, PreviewBody, PreviewPayload};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 右侧详情栏异步加载结果（可直接渲染至 GPUI 面板）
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

/// 将微内核解析出的平台无关 `PreviewPayload` 转为可渲染的 `FilePreviewData`（含后台 BGRA 缩略图解码）
pub fn load_preview_from_payload(
    path: PathBuf,
    is_dir: bool,
    payload: PreviewPayload,
) -> FilePreviewData {
    let field = |key: &str, fallback: &str| {
        payload
            .fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| fallback.to_string())
    };
    let content = match payload.body {
        PreviewBody::None => PreviewContent::None,
        PreviewBody::Text(snippet) => PreviewContent::Text(snippet),
        PreviewBody::ImageFile(img_path) => {
            decode_bgra_thumbnail(&img_path).map_or(PreviewContent::None, PreviewContent::Image)
        }
    };
    FilePreviewData {
        path,
        name: payload.title,
        is_dir,
        size_text: field("大小", "未知"),
        modified_text: field("修改时间", "未知"),
        kind_label: payload.kind_label,
        content,
    }
}

/// 便捷封装：直接经由默认 `PreviewRegistry` 解析本地文件预览（供测试与独立预览场景调用）
#[cfg(test)]
pub fn load_file_preview(path: &Path, name: &str, is_dir: bool) -> FilePreviewData {
    use launcher_core::{PreviewRegistry, PreviewTarget};
    let target = PreviewTarget {
        id: path.display().to_string(),
        title: name.to_string(),
        kind: if is_dir { ItemKind::Directory } else { ItemKind::File },
        path: Some(path.to_path_buf()),
        is_dir,
    };
    let payload = PreviewRegistry::default()
        .resolve(&target)
        .unwrap_or(PreviewPayload {
            title: name.to_string(),
            kind_label: "文件".to_string(),
            fields: Vec::new(),
            body: PreviewBody::None,
        });
    load_preview_from_payload(path.to_path_buf(), is_dir, payload)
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

use crate::icons::render_item_icon;
use gpui_kit::component::button::Button;
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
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
