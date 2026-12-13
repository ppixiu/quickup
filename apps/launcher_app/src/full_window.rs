//! 大结果浏览窗口（`FullWindow`）
//!
//! 承载 Everything 级全盘文件分页浏览、目录过滤、索引状态展示与一键定位所在目录。

use crate::icon_cache::{NativeIconCache, global_icon_cache};
use crate::icons::{FileCategory, render_item_icon, render_keycap};
use crate::preview_panel::{
    FilePreviewData, load_file_preview, render_context_menu_overlay, render_preview_panel,
};
use crate::quick_bar::extract_native_hwnd;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use launcher_core::actions::{ActionContext, ContextAction};
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use launcher_core::{ItemKind, SearchAction};
use launcher_protocol::{FileHit, SearchResponse, SearchScope, SortMode};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PAGE_SIZE: usize = 100;

gpui_kit::actions!(
    full_window,
    [FullPrev, FullNext, FullOpenSelected, FullRevealSelected, FullHide]
);

/// 注册大结果浏览窗作用域快捷键
pub fn bind_full_window_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", FullPrev, Some("FullWindow")),
        KeyBinding::new("down", FullNext, Some("FullWindow")),
        KeyBinding::new("enter", FullOpenSelected, Some("FullWindow")),
        KeyBinding::new("ctrl-o", FullRevealSelected, Some("FullWindow")),
        KeyBinding::new("escape", FullHide, Some("FullWindow")),
    ]);
}

pub struct FullWindowView {
    engine: Arc<LauncherEngine>,
    icon_cache: Arc<NativeIconCache>,
    input: Entity<InputState>,
    hits: Vec<FileHit>,
    total_hits: u64,
    has_more: bool,
    category: FileCategory,
    sort_mode: SortMode,
    selected_index: usize,
    scroll_handle: UniformListScrollHandle,
    search_gen: u64,
    searching: bool,
    _search_task: Option<Task<()>>,
    show_preview: bool,
    preview_data: Option<FilePreviewData>,
    preview_gen: u64,
    _preview_task: Option<Task<()>>,
    context_menu: Option<(ActionContext, Point<Pixels>, Vec<ContextAction>)>,
    /// 最近一次打开路径防重入节流记录，避免双事件导致连续打开两次
    last_launch: Option<(String, Instant)>,
    backend_status: FileBackendStatus,
    notice: Option<SharedString>,
    open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
    _subscriptions: Vec<Subscription>,
}

impl FullWindowView {
    pub fn new(
        engine: Arc<LauncherEngine>,
        initial_query: String,
        open_settings_cb: Arc<dyn Fn(&mut App) + Send + Sync>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("全盘搜索文件（支持中文拼音、ext:rs、dir: 语法过滤）...");
            state.set_value(initial_query.clone(), window, cx);
            state.focus_handle(cx).focus(window, cx);
            state
        });

        let input_sub = cx.subscribe_in(&input, window, |this, input, event, window, cx| match event
        {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                this.run_fresh_query(&q, false, cx);
            }
            InputEvent::PressEnter { .. } => {
                this.open_selected(window, cx);
            }
            _ => {}
        });

        // 窗口激活时自动刷新自研索引状态，确保大窗口状态指示始终实时同步
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_backend_status_async(cx);
            }
        });

        // 拦截关闭按钮改为异步隐藏复用，保持单实例
        window.on_window_should_close(cx, |window, _| {
            if let Some(h) = extract_native_hwnd(window) {
                let _ = platform_win::hide_window(h);
            }
            false
        });

        let backend_status = engine.backend_status();
        let mut view = Self {
            engine,
            icon_cache: global_icon_cache(),
            input,
            hits: Vec::new(),
            total_hits: 0,
            has_more: false,
            category: FileCategory::All,
            sort_mode: SortMode::Relevance,
            selected_index: 0,
            scroll_handle: UniformListScrollHandle::new(),
            search_gen: 0,
            searching: false,
            _search_task: None,
            show_preview: true,
            preview_data: None,
            preview_gen: 0,
            _preview_task: None,
            context_menu: None,
            last_launch: None,
            backend_status,
            notice: None,
            open_settings_cb,
            _subscriptions: vec![input_sub, activation_sub],
        };
        view.run_fresh_query(&initial_query, true, cx);
        view
    }

    /// 显式聚焦大窗口搜索输入框（首次创建与二次唤醒均调用）
    pub fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.focus_handle(cx).focus(window, cx);
        });
    }

    /// 从快搜框切换至大窗口时同步带入查询词并立即异步刷新首页结果
    pub fn set_query_and_focus(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.update(cx, |input, cx| {
            input.set_value(query.clone(), window, cx);
            input.focus_handle(cx).focus(window, cx);
        });
        self.run_fresh_query(&query, true, cx);
    }

    fn current_scope(&self) -> SearchScope {
        self.category.to_scope(self.sort_mode)
    }

    fn refresh_backend_status_async(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let status = cx.background_executor().spawn(async move { engine.backend_status() }).await;
            let _ = this.update(cx, |view, cx| {
                view.backend_status = status;
                cx.notify();
            });
        })
        .detach();
    }

    /// 离主线程异步检索（兼容「应用程序」与各类全盘文件分类，加载完成后自动刷新右侧预览栏）
    fn run_fresh_query(&mut self, query: &str, immediate: bool, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let epoch = self.search_gen;
        self.searching = true;
        self.context_menu = None;
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();

        let query_owned = query.to_string();
        let category = self.category;
        let scope = self.current_scope();
        let engine = self.engine.clone();
        self._search_task = Some(cx.spawn(async move |this, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            }
            let (status, result) = cx
                .background_executor()
                .spawn(async move {
                    let status = engine.backend_status();
                    let res = if category == FileCategory::App {
                        engine.search_apps_only(&query_owned, 200).map(|apps| {
                            let items: Vec<FileHit> = apps
                                .into_iter()
                                .filter_map(|a| {
                                    let path = match a.primary_action {
                                        SearchAction::OpenPath(p) => p.display().to_string(),
                                        _ => return None,
                                    };
                                    Some(FileHit {
                                        name: a.title,
                                        full_path: path,
                                        is_dir: false,
                                        score: a.score,
                                    })
                                })
                                .collect();
                            let total = items.len() as u64;
                            SearchResponse { req_id: 0, total_hits: total, items, has_more: false }
                        })
                    } else {
                        engine.search_files_paged(&query_owned, 0, PAGE_SIZE, scope)
                    };
                    (status, res)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.search_gen != epoch {
                    return;
                }
                view.searching = false;
                view.backend_status = status;
                match result {
                    Ok(resp) => {
                        view.hits = resp.items;
                        view.total_hits = resp.total_hits;
                        view.has_more = resp.has_more;
                        view.notice = None;
                        view.load_preview_for_selected(cx);
                    }
                    Err(err) => {
                        view.hits.clear();
                        view.total_hits = 0;
                        view.has_more = false;
                        view.preview_data = None;
                        view.notice = Some(
                            format!("自研索引暂未就绪（{err}），请前往「设置」检查索引盘符或触发重建").into(),
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 异步命中服务端分页缓存追加下一页结果（主线程零阻塞）
    fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.has_more || self.searching {
            return;
        }
        let epoch = self.search_gen;
        let query = self.input.read(cx).value().to_string();
        let offset = self.hits.len();
        let scope = self.current_scope();
        let engine = self.engine.clone();
        self.searching = true;
        cx.notify();

        self._search_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { engine.search_files_paged(&query, offset, PAGE_SIZE, scope) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.search_gen != epoch {
                    return;
                }
                view.searching = false;
                if let Ok(resp) = result {
                    view.hits.extend(resp.items);
                    view.total_hits = resp.total_hits;
                    view.has_more = resp.has_more;
                }
                cx.notify();
            });
        }));
    }

    fn open_selected(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(self.selected_index) {
            let now = Instant::now();
            if let Some((prev_path, prev_at)) = &self.last_launch
                && prev_path == &hit.full_path
                && now.duration_since(*prev_at) < Duration::from_millis(350)
            {
                return;
            }
            self.last_launch = Some((hit.full_path.clone(), now));
            let path = PathBuf::from(&hit.full_path);
            cx.background_executor()
                .spawn(async move {
                    let _ = platform_win::open_with_default_app(&path);
                })
                .detach();
        }
    }

    fn reveal_selected(&self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(self.selected_index) {
            let path = PathBuf::from(&hit.full_path);
            cx.background_executor()
                .spawn(async move {
                    let _ = platform_win::reveal_in_explorer(&path);
                })
                .detach();
        }
    }

    /// 渲染大结果窗左侧分类导航侧边栏
    fn render_category_sidebar(
        &self,
        current_cat: FileCategory,
        is_offline: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w(px(188.))
            .h_full()
            .flex_shrink_0()
            .p_3()
            .gap_1()
            .bg(cx.theme().secondary.opacity(0.28))
            .border_r_1()
            .border_color(cx.theme().border)
            .justify_between()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .px_2()
                            .pb_2()
                            .mb_1()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(
                                Icon::new(IconName::Search)
                                    .size(px(15.))
                                    .text_color(cx.theme().primary),
                            )
                            .child(div().text_sm().font_semibold().child("文件分类")),
                    )
                    .children(FileCategory::ALL.into_iter().map(|cat| {
                        let active = cat == current_cat;
                        let (icon, color) = cat.icon_and_color(cx);
                        h_flex()
                            .id(("sidebar-cat", cat as usize))
                            .px_2p5()
                            .py_2()
                            .gap_2p5()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .bg(if active {
                                cx.theme().accent
                            } else {
                                cx.theme().transparent
                            })
                            .hover(|s| {
                                if active {
                                    s
                                } else {
                                    s.bg(cx.theme().secondary.opacity(0.65))
                                }
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.category != cat {
                                    this.category = cat;
                                    let q = this.input.read(cx).value().to_string();
                                    this.run_fresh_query(&q, true, cx);
                                }
                            }))
                            .child(
                                div()
                                    .w(px(3.))
                                    .h(px(16.))
                                    .rounded_full()
                                    .bg(if active {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().transparent
                                    }),
                            )
                            .child(Icon::new(icon).size(px(15.)).text_color(color))
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .text_color(if active {
                                        cx.theme().foreground
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(cat.label()),
                            )
                    })),
            )
            // 侧边栏底部：搜索引擎状态卡与快速进入设置入口
            .child(
                v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded_md()
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(if is_offline { rgb(0xf59e0b) } else { rgb(0x10b981) }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .truncate()
                                    .child(self.backend_status.active_name),
                            ),
                    )
                    .child(
                        Button::new("sidebar-open-settings")
                            .small()
                            .label("引擎与索引设置")
                            .on_click(cx.listener(|this, _, _, cx| {
                                (this.open_settings_cb)(cx);
                            })),
                    ),
            )
    }

    /// 选中指定行并异步加载右侧详情/预览数据
    fn select_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.selected_index = idx;
        self.scroll_handle.scroll_to_item(idx, ScrollStrategy::Nearest);
        self.load_preview_for_selected(cx);
        cx.notify();
    }

    fn load_preview_for_selected(&mut self, cx: &mut Context<Self>) {
        if !self.show_preview {
            return;
        }
        let Some(hit) = self.hits.get(self.selected_index).cloned() else {
            self.preview_data = None;
            return;
        };
        self.preview_gen = self.preview_gen.wrapping_add(1);
        let epoch = self.preview_gen;
        self._preview_task = Some(cx.spawn(async move |this, cx| {
            let path = PathBuf::from(&hit.full_path);
            let data = cx
                .background_executor()
                .spawn(async move { load_file_preview(&path, &hit.name, hit.is_dir) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.preview_gen != epoch {
                    return;
                }
                view.preview_data = Some(data);
                cx.notify();
            });
        }));
    }

    fn build_hit_action_ctx(&self, idx: usize) -> Option<ActionContext> {
        let hit = self.hits.get(idx)?;
        let kind = if self.category == FileCategory::App {
            ItemKind::Application
        } else if hit.is_dir {
            ItemKind::Directory
        } else {
            ItemKind::File
        };
        Some(ActionContext::from_path(
            hit.name.clone(),
            kind,
            PathBuf::from(&hit.full_path),
            hit.is_dir,
        ))
    }

    fn open_context_menu(&mut self, idx: usize, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.select_index(idx, cx);
        let Some(ctx) = self.build_hit_action_ctx(idx) else {
            return;
        };
        let actions = self.engine.context_actions_for(&ctx);
        if !actions.is_empty() {
            self.context_menu = Some((ctx, pos, actions));
            cx.notify();
        }
    }

    fn run_context_action(&mut self, action_id: String, ctx: ActionContext, cx: &mut Context<Self>) {
        self.context_menu = None;
        let engine = self.engine.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = engine.execute_context_action(&action_id, &ctx) {
                    tracing::error!(error = %err, action_id, "执行大窗口右键动作失败");
                }
            })
            .detach();
        cx.notify();
    }
}

impl Render for FullWindowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loaded = self.hits.len();
        let total = self.total_hits;
        let has_more = self.has_more;
        let current_cat = self.category;
        let current_sort = self.sort_mode;
        let show_preview = self.show_preview;
        let stats_text = if let Some(s) = &self.backend_status.service_builtin {
            if s.used_ntfs {
                format!("自研独立 NTFS 实时服务（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
            } else {
                format!("自研独立索引服务（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
            }
        } else if let Some(s) = &self.backend_status.local_builtin {
            format!("自研进程内索引（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
        } else {
            format!("当前状态：{}", self.backend_status.active_name)
        };
        let is_offline = self.backend_status.active_name.contains("初始化");
        let preview_native_icon = self
            .preview_data
            .as_ref()
            .filter(|d| !d.is_dir)
            .and_then(|d| self.icon_cache.get_or_request(&d.path, cx));
        let preview_ctx_for_bar = self.build_hit_action_ctx(self.selected_index);
        let engine_for_pv = self.engine.clone();

        v_flex()
            .id("full-window-root")
            .relative()
            .key_context("FullWindow")
            .on_action(cx.listener(|this, _: &FullPrev, _, cx| {
                if !this.hits.is_empty() {
                    let next = if this.selected_index == 0 {
                        this.hits.len() - 1
                    } else {
                        this.selected_index - 1
                    };
                    this.select_index(next, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FullNext, _, cx| {
                if !this.hits.is_empty() {
                    let next = (this.selected_index + 1) % this.hits.len();
                    this.select_index(next, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FullOpenSelected, window, cx| {
                // 输入框聚焦时已由 InputEvent::PressEnter 触发，跳过重复执行防连开两次
                if this.input.read(cx).focus_handle(cx).is_focused(window) {
                    return;
                }
                this.open_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FullRevealSelected, window, cx| {
                this.reveal_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FullHide, window, cx| {
                if this.context_menu.is_some() {
                    this.context_menu = None;
                    cx.notify();
                } else if let Some(h) = extract_native_hwnd(window) {
                    let _ = platform_win::hide_window(h);
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // 主体双栏布局：左侧分类侧边栏 + 右侧搜索与结果列表
            .child(
                h_flex()
                    .size_full()
                    .min_h_0()
                    .child(self.render_category_sidebar(current_cat, is_offline, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            // 右侧顶部搜索栏
                            .child(
                                h_flex()
                                    .px_3p5()
                                    .py_3()
                                    .gap_2()
                                    .items_center()
                                    .bg(cx.theme().secondary.opacity(0.18))
                                    .border_b_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        Icon::new(IconName::Search)
                                            .size(px(17.))
                                            .text_color(cx.theme().primary),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(Input::new(&self.input).cleanable(true)),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .children(
                                                [SortMode::Relevance, SortMode::NameAsc, SortMode::PathShallow]
                                                    .into_iter()
                                                    .map(|mode| {
                                                        let btn = Button::new(("sort-mode", mode as usize))
                                                            .small()
                                                            .label(mode.label())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if this.sort_mode != mode {
                                                                    this.sort_mode = mode;
                                                                    let q = this.input.read(cx).value().to_string();
                                                                    this.run_fresh_query(&q, true, cx);
                                                                }
                                                            }));
                                                        if mode == current_sort { btn.primary() } else { btn }
                                                    }),
                                            ),
                                    )
                                    .child({
                                        let btn = Button::new("toggle-preview-pane")
                                            .small()
                                            .label("预览")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.show_preview = !this.show_preview;
                                                if this.show_preview {
                                                    this.load_preview_for_selected(cx);
                                                }
                                                cx.notify();
                                            }));
                                        if show_preview { btn.primary() } else { btn }
                                    })
                                    .child(
                                        Button::new("refresh-full")
                                            .small()
                                            .label("刷新")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let q = this.input.read(cx).value().to_string();
                                                this.run_fresh_query(&q, true, cx);
                                            })),
                                    ),
                            )
                            // 中部列表 + 右侧可折叠文件信息与内容预览栏
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_h_0()
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .px_2()
                                            .py_1p5()
                                            .child(if let Some(msg) = &self.notice {
                                                v_flex()
                                                    .size_full()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_2()
                                                    .p_6()
                                                    .text_sm()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(msg.clone())
                                                    .into_any_element()
                                            } else if loaded == 0 {
                                                v_flex()
                                                    .size_full()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap_2()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(
                                                        Icon::new(IconName::Folder)
                                                            .size(px(28.))
                                                            .text_color(cx.theme().muted_foreground.opacity(0.4)),
                                                    )
                                                    .child(div().text_sm().child("当前分类下未匹配到条目"))
                                                    .into_any_element()
                                            } else {
                                                uniform_list(
                                                    "full-results",
                                                    loaded,
                                                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                                        range
                                                            .map(|idx| render_hit_row(this, idx, cx))
                                                            .collect::<Vec<_>>()
                                                    }),
                                                )
                                                .size_full()
                                                .track_scroll(&self.scroll_handle)
                                                .into_any_element()
                                            })
                                            .vertical_scrollbar(&self.scroll_handle),
                                    )
                                    .children(show_preview.then(|| {
                                        let ctx_opt = preview_ctx_for_bar.clone();
                                        let eng = engine_for_pv.clone();
                                        render_preview_panel(
                                            self.preview_data.as_ref(),
                                            preview_native_icon,
                                            move |action_id, cx| {
                                                if let Some(ctx) = ctx_opt.clone() {
                                                    let eng = eng.clone();
                                                    cx.background_executor()
                                                        .spawn(async move {
                                                            let _ = eng.execute_context_action(action_id, &ctx);
                                                        })
                                                        .detach();
                                                }
                                            },
                                            cx,
                                        )
                                    })),
                            )
                            // 右侧底部状态与分页加载栏
                            .child(
                                h_flex()
                                    .px_3p5()
                                    .py_2()
                                    .bg(cx.theme().secondary.opacity(0.32))
                                    .border_t_1()
                                    .border_color(cx.theme().border)
                                    .justify_between()
                                    .items_center()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if self.searching {
                                        format!("{stats_text} · 检索中...")
                                    } else {
                                        format!("{stats_text} · 已显示 {loaded} / 共 {total} 项")
                                    })
                                    .child(
                                        h_flex()
                                            .gap_2p5()
                                            .items_center()
                                            .children(has_more.then(|| {
                                                Button::new("load-more-hits")
                                                    .small()
                                                    .label(format!("加载更多 (+{PAGE_SIZE})"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.load_more(cx)
                                                    }))
                                            }))
                                            .child(h_flex().gap_1().items_center().child(render_keycap("↵", cx)).child("打开"))
                                            .child(h_flex().gap_1().items_center().child(render_keycap("Ctrl+O", cx)).child("定位"))
                                            .child(h_flex().gap_1().items_center().child(render_keycap("Esc", cx)).child("隐藏")),
                                    ),
                            ),
                    ),
            )
            // 右键快捷操作浮层菜单
            .children(self.context_menu.as_ref().map(|(ctx, pos, actions)| {
                let ctx_clone = ctx.clone();
                render_context_menu_overlay(
                    actions,
                    *pos,
                    920.,
                    450.,
                    |this: &mut Self, cx| {
                        this.context_menu = None;
                        cx.notify();
                    },
                    move |this: &mut Self, action_id, cx| {
                        this.run_context_action(action_id, ctx_clone.clone(), cx);
                    },
                    cx,
                )
            }))
    }
}

fn render_hit_row(
    this: &FullWindowView,
    idx: usize,
    cx: &mut Context<FullWindowView>,
) -> AnyElement {
    let hit = &this.hits[idx];
    let is_selected = idx == this.selected_index;
    let menu_open = this.context_menu.is_some();
    let path_for_open = PathBuf::from(&hit.full_path);
    let path_for_reveal = path_for_open.clone();
    let native_icon = if hit.is_dir {
        None
    } else {
        this.icon_cache.get_or_request(&path_for_open, cx)
    };

    div()
        .py_0p5()
        .child(
            h_flex()
                .id(("full-hit", idx))
                .pl_1p5()
                .pr_3()
                .py_1p5()
                .rounded_md()
                .justify_between()
                .items_center()
                .cursor_pointer()
                .bg(if is_selected {
                    cx.theme().accent
                } else {
                    cx.theme().transparent
                })
                .hover(|s| {
                    if is_selected || menu_open {
                        s
                    } else {
                        s.bg(cx.theme().secondary.opacity(0.5))
                    }
                })
                // 单击选中并刷新右侧预览栏，双击直接默认程序打开，右键弹出解耦菜单
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.select_index(idx, cx);
                    if ev.click_count >= 2 {
                        let target = path_for_open.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let _ = platform_win::open_with_default_app(&target);
                            })
                            .detach();
                    }
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.open_context_menu(idx, ev.position, cx);
                }))
                .child(
                    div()
                        .w(px(3.))
                        .h(px(22.))
                        .mr_2()
                        .rounded_full()
                        .bg(if is_selected {
                            cx.theme().primary
                        } else {
                            cx.theme().transparent
                        }),
                )
                .child(render_item_icon(
                    if hit.is_dir {
                        ItemKind::Directory
                    } else {
                        ItemKind::File
                    },
                    &hit.name,
                    native_icon,
                    cx,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .truncate()
                                .child(hit.name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(hit.full_path.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .ml_2()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(cx.theme().secondary)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(if hit.is_dir { "目录" } else { "文件" }),
                        )
                        .child(
                            Button::new(("reveal-hit", idx))
                                .small()
                                .label("定位")
                                .on_click(move |_, _, cx| {
                                    let target = path_for_reveal.clone();
                                    cx.background_executor()
                                        .spawn(async move {
                                            let _ = platform_win::reveal_in_explorer(&target);
                                        })
                                        .detach();
                                }),
                        ),
                ),
        )
        .into_any_element()
}
