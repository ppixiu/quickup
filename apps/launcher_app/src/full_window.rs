//! 大结果浏览窗口（`FullWindow`）
//!
//! 承载 Everything 级全盘文件分页浏览、目录过滤、索引状态展示与一键定位所在目录。

use crate::icon_cache::{NativeIconCache, global_icon_cache};
use crate::icons::{FileCategory, render_item_icon, render_keycap};
use crate::preview_panel::{
    FilePreviewData, build_context_popup_menu, load_preview_from_payload, render_popup_menu_layer,
    render_preview_panel,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _, Toggle, ToggleGroup, ToggleVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use launcher_core::actions::ActionContext;
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use launcher_core::{AppCommand, CommandBus, ItemKind, SearchAction};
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
    /// 当前打开的标准 `PopupMenu` 右键菜单 `(实体, 锚点坐标, 销毁订阅)`
    context_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    /// 最近一次打开路径防重入节流记录，避免双事件导致连续打开两次
    last_launch: Option<(String, Instant)>,
    backend_status: FileBackendStatus,
    notice: Option<SharedString>,
    cmd_bus: CommandBus,
    _subscriptions: Vec<Subscription>,
}

impl FullWindowView {
    pub fn new(
        engine: Arc<LauncherEngine>,
        initial_query: String,
        cmd_bus: CommandBus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("全盘搜索文件（支持中文拼音、ext:rs、dir: 语法过滤）…");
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
            if let Some(h) = launcher_platform::extract_native_window_handle(window) {
                let _ = launcher_platform::hide_window(h);
            }
            false
        });

        let backend_status = FileBackendStatus {
            active_name: "正在检查索引状态…",
            service_builtin: None,
            local_builtin: None,
        };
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
            cmd_bus,
            _subscriptions: vec![input_sub, activation_sub],
        };
        view.run_fresh_query(&initial_query, true, cx);
        view
    }

    fn prefetch_hit_icons(&self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .hits
            .iter()
            .filter(|h| !h.is_dir)
            .map(|h| PathBuf::from(&h.full_path))
            .collect();
        self.icon_cache.prefetch_paths(paths, cx);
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
                        view.prefetch_hit_icons(cx);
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

    /// 异步命中服务端分页缓存追加下一页结果（主线程零阻塞，失败时向用户反馈错误）
    fn load_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

        let win_handle = window.window_handle();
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
                match result {
                    Ok(resp) => {
                        let new_paths: Vec<PathBuf> = resp
                            .items
                            .iter()
                            .filter(|h| !h.is_dir)
                            .map(|h| PathBuf::from(&h.full_path))
                            .collect();
                        view.hits.extend(resp.items);
                        view.total_hits = resp.total_hits;
                        view.has_more = resp.has_more;
                        view.icon_cache.prefetch_paths(new_paths, cx);
                    }
                    Err(err) => {
                        let msg = format!("加载更多结果失败：{err}");
                        let _ = win_handle.update(cx, |_, window, cx| {
                            window.push_notification(Notification::error(msg), cx);
                        });
                    }
                }
                cx.notify();
            });
        }));
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            let title = hit.name.clone();
            let win_handle = window.window_handle();
            cx.spawn(async move |_, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { launcher_platform::open_with_default_app(&path) })
                    .await;
                if let Err(err) = res {
                    let msg = format!("无法打开“{title}”：{err}");
                    let _ = win_handle.update(cx, |_, window, cx| {
                        window.push_notification(Notification::error(msg), cx);
                    });
                }
            })
            .detach();
        }
    }

    fn reveal_selected(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(self.selected_index) {
            let path = PathBuf::from(&hit.full_path);
            let win_handle = window.window_handle();
            cx.spawn(async move |_, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { launcher_platform::reveal_in_explorer(&path) })
                    .await;
                if let Err(err) = res {
                    let msg = format!("无法在资源管理器中定位：{err}");
                    let _ = win_handle.update(cx, |_, window, cx| {
                        window.push_notification(Notification::error(msg), cx);
                    });
                }
            })
            .detach();
        }
    }

    /// 渲染大结果窗左侧分类导航侧边栏（基于标准 `Sidebar` + `SidebarMenu`，支持键盘与统一主题表面）
    fn render_category_sidebar(
        &self,
        current_cat: FileCategory,
        is_offline: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let menu = SidebarMenu::new().children(FileCategory::ALL.into_iter().map(|cat| {
            let active = cat == current_cat;
            let (icon, color) = cat.icon_and_color(cx);
            SidebarMenuItem::new(cat.label())
                .id(SharedString::from(format!("sidebar-cat-{cat:?}")))
                .icon(Icon::new(icon).small().text_color(color))
                .active(active)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.category != cat {
                        this.category = cat;
                        let q = this.input.read(cx).value().to_string();
                        this.run_fresh_query(&q, true, cx);
                    }
                }))
        }));

        Sidebar::new("full-cat-sidebar")
            .w_48()
            .flex_shrink_0()
            .header(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(IconName::Search).small().text_color(cx.theme().primary))
                    .child(div().text_sm().font_semibold().child("文件分类")),
            )
            .child(menu)
            .footer(
                v_flex()
                    .w_full()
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
                            .child(div().size_2().rounded_full().bg(if is_offline {
                                cx.theme().warning
                            } else {
                                cx.theme().success
                            }))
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
                            .outline()
                            .label("索引设置…")
                            .on_click(cx.listener(|this, _, _, _| {
                                this.cmd_bus.dispatch(AppCommand::OpenSettings);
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
        let engine = self.engine.clone();
        let kind = if self.category == FileCategory::App {
            ItemKind::Application
        } else if hit.is_dir {
            ItemKind::Directory
        } else {
            ItemKind::File
        };
        self._preview_task = Some(cx.spawn(async move |this, cx| {
            let path = PathBuf::from(&hit.full_path);
            let target = launcher_core::PreviewTarget {
                id: hit.full_path.clone(),
                title: hit.name.clone(),
                kind,
                path: Some(path.clone()),
                is_dir: hit.is_dir,
            };
            let data = cx
                .background_executor()
                .spawn(async move {
                    engine
                        .resolve_preview(&target)
                        .map(|payload| load_preview_from_payload(path, hit.is_dir, payload))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.preview_gen != epoch {
                    return;
                }
                view.preview_data = data;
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

    fn dismiss_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            self.input.update(cx, |input, cx| {
                input.focus_handle(cx).focus(window, cx);
            });
            cx.notify();
        }
    }

    fn open_context_menu(
        &mut self,
        idx: usize,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_index(idx, cx);
        let Some(ctx) = self.build_hit_action_ctx(idx) else {
            return;
        };
        let actions = self.engine.context_actions_for(&ctx);
        if actions.is_empty() {
            return;
        }
        let view_weak = cx.weak_entity();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let actions = actions.clone();
            let ctx = ctx.clone();
            let view_weak = view_weak.clone();
            build_context_popup_menu(menu, actions, move |action_id, window, cx| {
                let _ = view_weak.update(cx, |view, cx| {
                    view.run_context_action(action_id, ctx.clone(), window, cx);
                });
            })
        });
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.dismiss_context_menu(window, cx);
        });
        menu.focus_handle(cx).focus(window, cx);
        self.context_menu = Some((menu, pos, sub));
        cx.notify();
    }

    fn run_context_action(
        &mut self,
        action_id: String,
        ctx: ActionContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        cx.notify();
        let engine = self.engine.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { engine.execute_context_action(&action_id, &ctx) })
                .await;
            if let Err(err) = res {
                let msg = format!("执行操作失败：{err}");
                let _ = win_handle.update(cx, |_, window, cx| {
                    window.push_notification(Notification::error(msg), cx);
                });
            }
        })
        .detach();
    }
}

impl Render for FullWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loaded = self.hits.len();
        let total = self.total_hits;
        let has_more = self.has_more;
        let current_cat = self.category;
        let current_sort = self.sort_mode;
        let show_preview = self.show_preview;
        let rem_size = window.rem_size();
        let stats_text = if let Some(s) = &self.backend_status.service_builtin {
            if s.used_ntfs {
                format!(
                    "自研独立 NTFS 实时服务（{} 项 / {} 卷）",
                    s.total_entries, s.indexed_volumes
                )
            } else {
                format!(
                    "自研独立索引服务（{} 项 / {} 卷）",
                    s.total_entries, s.indexed_volumes
                )
            }
        } else if let Some(s) = &self.backend_status.local_builtin {
            format!(
                "自研进程内索引（{} 项 / {} 卷）",
                s.total_entries, s.indexed_volumes
            )
        } else {
            format!("当前状态：{}", self.backend_status.active_name)
        };
        let is_offline = self.backend_status.active_name.contains("初始化")
            || self.backend_status.active_name.contains("正在检查");
        let preview_native_icon = self
            .preview_data
            .as_ref()
            .filter(|d| !d.is_dir)
            .and_then(|d| self.icon_cache.get(&d.path));
        let preview_ctx_for_bar = self.build_hit_action_ctx(self.selected_index);
        let view_weak_for_pv = cx.weak_entity();
        let sort_modes = [SortMode::Relevance, SortMode::NameAsc, SortMode::PathShallow];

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
                    this.dismiss_context_menu(window, cx);
                } else if let Some(h) = launcher_platform::extract_native_window_handle(window) {
                    let _ = launcher_platform::hide_window(h);
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // 主体双栏布局（全高多列显式 items_stretch 防止高度塌陷）
            .child(
                h_flex()
                    .items_stretch()
                    .size_full()
                    .min_h_0()
                    .child(self.render_category_sidebar(current_cat, is_offline, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            // 右侧顶部搜索与筛选工具栏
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
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.input)
                                                .cleanable(true)
                                                .prefix(
                                                    Icon::new(IconName::Search)
                                                        .small()
                                                        .text_color(cx.theme().primary),
                                                ),
                                        ),
                                    )
                                    .child(
                                        ToggleGroup::new("sort-mode-group")
                                            .small()
                                            .outline()
                                            .segmented()
                                            .single()
                                            .children(sort_modes.into_iter().map(|mode| {
                                                Toggle::new(SharedString::from(format!(
                                                    "sort-mode-{mode:?}"
                                                )))
                                                .label(mode.label())
                                                .checked(mode == current_sort)
                                            }))
                                            .on_click(cx.listener(
                                                move |this, checks: &Vec<bool>, _, cx| {
                                                    if let Some(ix) =
                                                        checks.iter().position(|&c| c)
                                                        && let Some(&mode) = sort_modes.get(ix)
                                                        && this.sort_mode != mode
                                                    {
                                                        this.sort_mode = mode;
                                                        let q =
                                                            this.input.read(cx).value().to_string();
                                                        this.run_fresh_query(&q, true, cx);
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        Toggle::new("toggle-preview-pane")
                                            .small()
                                            .outline()
                                            .icon(IconName::PanelRight)
                                            .label("预览")
                                            .checked(show_preview)
                                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                this.show_preview = *checked;
                                                if this.show_preview {
                                                    this.load_preview_for_selected(cx);
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("refresh-full")
                                            .small()
                                            .outline()
                                            .icon(IconName::RefreshCw)
                                            .label("刷新")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let q = this.input.read(cx).value().to_string();
                                                this.run_fresh_query(&q, true, cx);
                                            })),
                                    ),
                            )
                            // 中部可拖拽分栏：左侧结果列表 + 右侧可折叠文件信息与内容预览栏
                            .child(
                                div().flex_1().min_h_0().w_full().child(
                                    h_resizable("full-main-split")
                                        .child(
                                            resizable_panel().child(
                                                div()
                                                    .relative()
                                                    .size_full()
                                                    .min_w_0()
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
                                                                    .size_7()
                                                                    .text_color(
                                                                        cx.theme()
                                                                            .muted_foreground
                                                                            .opacity(0.4),
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .child("当前分类下未匹配到条目"),
                                                            )
                                                            .into_any_element()
                                                    } else {
                                                        uniform_list(
                                                            "full-results",
                                                            loaded,
                                                            cx.processor(
                                                                |this,
                                                                 range: std::ops::Range<usize>,
                                                                 _,
                                                                 cx| {
                                                                    range
                                                                        .map(|idx| {
                                                                            render_hit_row(
                                                                                this, idx, cx,
                                                                            )
                                                                        })
                                                                        .collect::<Vec<_>>()
                                                                },
                                                            ),
                                                        )
                                                        .size_full()
                                                        .track_scroll(&self.scroll_handle)
                                                        .into_any_element()
                                                    })
                                                    .vertical_scrollbar(&self.scroll_handle),
                                            ),
                                        )
                                        .child(
                                            resizable_panel()
                                                .size(rem_size * 18.)
                                                .size_range((rem_size * 14.)..(rem_size * 30.))
                                                .visible(show_preview)
                                                .child({
                                                    let ctx_opt = preview_ctx_for_bar.clone();
                                                    let vw = view_weak_for_pv.clone();
                                                    render_preview_panel(
                                                        self.preview_data.as_ref(),
                                                        preview_native_icon,
                                                        move |action_id, window, cx| {
                                                            if let Some(ctx) = ctx_opt.clone() {
                                                                let _ = vw.update(cx, |view, cx| {
                                                                    view.run_context_action(
                                                                        action_id.to_string(),
                                                                        ctx,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                });
                                                            }
                                                        },
                                                        cx,
                                                    )
                                                }),
                                        ),
                                ),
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
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(Spinner::new().xsmall())
                                            .child(format!("{stats_text} · 检索中"))
                                            .into_any_element()
                                    } else {
                                        div()
                                            .child(format!(
                                                "{stats_text} · 已显示 {loaded} / 共 {total} 项"
                                            ))
                                            .into_any_element()
                                    })
                                    .child(
                                        h_flex()
                                            .gap_2p5()
                                            .items_center()
                                            .children(has_more.then(|| {
                                                Button::new("load-more-hits")
                                                    .small()
                                                    .outline()
                                                    .label(format!("加载更多 (+{PAGE_SIZE})"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.load_more(window, cx)
                                                    }))
                                            }))
                                            .child(h_flex().gap_1().items_center().child(render_keycap("↵", cx)).child("打开"))
                                            .child(h_flex().gap_1().items_center().child(render_keycap("Ctrl+O", cx)).child("定位"))
                                            .child(h_flex().gap_1().items_center().child(render_keycap("Esc", cx)).child("隐藏")),
                                    ),
                            ),
                    ),
            )
            .children(self.context_menu.as_ref().map(|(menu, pos, _)| {
                let view_weak = cx.weak_entity();
                render_popup_menu_layer(menu, *pos, move |window, cx| {
                    let _ = view_weak.update(cx, |view, cx| {
                        view.dismiss_context_menu(window, cx);
                    });
                })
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
    let path_for_open = PathBuf::from(&hit.full_path);
    let path_for_reveal = path_for_open.clone();
    let native_icon = if hit.is_dir {
        None
    } else {
        this.icon_cache.get(&path_for_open)
    };
    let row_id = SharedString::from(format!("full-hit-{}", hit.full_path));
    let reveal_id = SharedString::from(format!("reveal-hit-{}", hit.full_path));

    let base_row = h_flex()
        .id(row_id)
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .justify_between()
        .items_center()
        .bg(if is_selected {
            cx.theme().list_active
        } else {
            cx.theme().transparent
        })
        .hover(|s| {
            if is_selected {
                s
            } else {
                s.bg(cx.theme().list_hover)
            }
        })
        // 单击选中并刷新右侧预览栏，双击直接默认程序打开
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.select_index(idx, cx);
                if ev.click_count >= 2 {
                    let target = path_for_open.clone();
                    let title = target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();
                    let win_handle = window.window_handle();
                    cx.spawn(async move |_, cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move { launcher_platform::open_with_default_app(&target) })
                            .await;
                        if let Err(err) = res {
                            let msg = format!("无法打开“{title}”：{err}");
                            let _ = win_handle.update(cx, |_, window, cx| {
                                window.push_notification(Notification::error(msg), cx);
                            });
                        }
                    })
                    .detach();
                }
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
                        .when(is_selected, |d| d.font_semibold())
                        .when(!is_selected, |d| d.font_medium())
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
                .child(Tag::secondary().small().child(if hit.is_dir { "目录" } else { "文件" }))
                .child(
                    Button::new(reveal_id)
                        .small()
                        .ghost()
                        .label("定位")
                        .on_click(move |_, window, cx| {
                            let target = path_for_reveal.clone();
                            let win_handle = window.window_handle();
                            cx.spawn(async move |cx| {
                                let res = cx
                                    .background_executor()
                                    .spawn(async move {
                                        launcher_platform::reveal_in_explorer(&target)
                                    })
                                    .await;
                                if let Err(err) = res {
                                    let msg = format!("无法在资源管理器中定位：{err}");
                                    let _ = win_handle.update(cx, |_, window, cx| {
                                        window.push_notification(Notification::error(msg), cx);
                                    });
                                }
                            })
                            .detach();
                        }),
                ),
        );

    let row_elem = base_row
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.open_context_menu(idx, ev.position, window, cx);
            }),
        )
        .into_any_element();

    div().px_2().py_0p5().child(row_elem).into_any_element()
}
