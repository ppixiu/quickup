//! 大结果浏览窗口（`FullWindow`）
//!
//! 承载 Everything 级全盘文件分页浏览、目录过滤、索引状态展示与一键定位所在目录。

use crate::quick_bar::extract_native_hwnd;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use launcher_protocol::{FileHit, SearchScope};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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
    input: Entity<InputState>,
    hits: Vec<FileHit>,
    total_hits: u64,
    has_more: bool,
    dirs_only: bool,
    selected_index: usize,
    scroll_handle: UniformListScrollHandle,
    search_gen: u64,
    searching: bool,
    _search_task: Option<Task<()>>,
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
                .placeholder("全盘搜索文件（支持 ext:rs、dir: 语法过滤）...");
            state.set_value(initial_query.clone(), window, cx);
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
            input,
            hits: Vec::new(),
            total_hits: 0,
            has_more: false,
            dirs_only: false,
            selected_index: 0,
            scroll_handle: UniformListScrollHandle::new(),
            search_gen: 0,
            searching: false,
            _search_task: None,
            backend_status,
            notice: None,
            open_settings_cb,
            _subscriptions: vec![input_sub],
        };
        view.run_fresh_query(&initial_query, true, cx);
        view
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
        SearchScope {
            extensions: Vec::new(),
            dirs_only: self.dirs_only,
        }
    }

    /// 离主线程异步检索（键入时带 60ms 防抖，切换过滤或首次打开时立即执行）
    fn run_fresh_query(&mut self, query: &str, immediate: bool, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let epoch = self.search_gen;
        self.searching = true;
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();

        let query_owned = query.to_string();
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
                    let res = engine.search_files_paged(&query_owned, 0, PAGE_SIZE, scope);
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
                    }
                    Err(err) => {
                        view.hits.clear();
                        view.total_hits = 0;
                        view.has_more = false;
                        view.notice = Some(
                            format!("文件检索后端未就绪（{err}），请前往「设置」启动 Everything 或内置索引服务").into(),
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

    fn open_selected(&self, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(self.selected_index) {
            let _ = platform_win::open_with_default_app(&PathBuf::from(&hit.full_path));
        }
    }

    fn reveal_selected(&self, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(self.selected_index) {
            let _ = platform_win::reveal_in_explorer(&PathBuf::from(&hit.full_path));
        }
    }
}

impl Render for FullWindowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loaded = self.hits.len();
        let total = self.total_hits;
        let has_more = self.has_more;
        let dirs_only = self.dirs_only;
        let stats_text = if self.backend_status.active_name == "Everything" {
            "当前引擎：Everything（实时全盘）".to_string()
        } else if let Some(s) = &self.backend_status.builtin {
            if s.ready && s.used_ntfs {
                format!("当前引擎：内置 NTFS（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
            } else if s.ready {
                format!("当前引擎：内置全盘目录（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
            } else {
                "当前引擎：内置索引构建中...".to_string()
            }
        } else {
            format!("当前引擎：{}", self.backend_status.active_name)
        };
        let is_offline = self.backend_status.active_name.contains("未");

        v_flex()
            .id("full-window-root")
            .key_context("FullWindow")
            .on_action(cx.listener(|this, _: &FullPrev, _, cx| {
                if !this.hits.is_empty() {
                    this.selected_index = if this.selected_index == 0 {
                        this.hits.len() - 1
                    } else {
                        this.selected_index - 1
                    };
                    this.scroll_handle
                        .scroll_to_item(this.selected_index, ScrollStrategy::Nearest);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FullNext, _, cx| {
                if !this.hits.is_empty() {
                    this.selected_index = (this.selected_index + 1) % this.hits.len();
                    this.scroll_handle
                        .scroll_to_item(this.selected_index, ScrollStrategy::Nearest);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FullOpenSelected, window, cx| {
                this.open_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FullRevealSelected, window, cx| {
                this.reveal_selected(window, cx);
            }))
            .on_action(cx.listener(|_, _: &FullHide, window, _| {
                if let Some(h) = extract_native_hwnd(window) {
                    let _ = platform_win::hide_window(h);
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // 顶部搜索与过滤工具栏
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.input).cleanable(true)))
                    .child(
                        Button::new("toggle-dirs-only")
                            .small()
                            .label(if dirs_only { "仅目录 ✓" } else { "仅目录" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dirs_only = !this.dirs_only;
                                let q = this.input.read(cx).value().to_string();
                                this.run_fresh_query(&q, true, cx);
                            })),
                    )
                    .children(is_offline.then(|| {
                        Button::new("goto-index-settings")
                            .small()
                            .primary()
                            .label("前往设置配置索引")
                            .on_click(cx.listener(|this, _, _, cx| {
                                (this.open_settings_cb)(cx);
                            }))
                    }))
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
            // 中部虚拟化文件列表
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .child(if let Some(msg) = &self.notice {
                        div()
                            .p_6()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(msg.clone())
                            .into_any_element()
                    } else if loaded == 0 {
                        div()
                            .p_6()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("未匹配到任何文件或目录")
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
            // 底部状态与分页加载栏
            .child(
                h_flex()
                    .px_3()
                    .py_2()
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
                            .gap_2()
                            .items_center()
                            .children(has_more.then(|| {
                                Button::new("load-more-hits")
                                    .small()
                                    .label(format!("加载更多 (+{PAGE_SIZE})"))
                                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx)))
                            }))
                            .child("Enter 打开 · Ctrl+O 定位目录 · Esc 隐藏"),
                    ),
            )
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

    div()
        .py_0p5()
        .child(
            h_flex()
                .id(("full-hit", idx))
                .px_3()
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
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_index = idx;
                    let _ = platform_win::open_with_default_app(&path_for_open);
                    cx.notify();
                }))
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
                                .on_click(move |_, _, _| {
                                    let _ = platform_win::reveal_in_explorer(&path_for_reveal);
                                }),
                        ),
                ),
        )
        .into_any_element()
}
