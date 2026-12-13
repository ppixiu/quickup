//! 顶层无边框快速搜索框（`QuickBar`）
//!
//! 常驻隐藏复用、全局热键秒唤、支持拼音/模糊实时检索、键盘上下导航与回车默认打开。

use crate::icon_cache::{NativeIconCache, global_icon_cache};
use crate::icons::{render_item_icon, render_keycap};
use crate::preview_panel::{build_context_popup_menu, render_popup_menu_layer};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use launcher_core::actions::ActionContext;
use launcher_core::engine::LauncherEngine;
use launcher_core::{
    AppCommand, CommandBus, ExecutionMode, ItemKind, SearchAction, SearchItem, UiEffect,
};
use launcher_platform::NativeWindowHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

gpui_kit::actions!(
    quick_bar,
    [SelectPrev, SelectNext, ConfirmSelected, DismissQuickBar]
);

/// 注册快搜框作用域的键盘导航快捷键（Ctrl+Enter 统一在捕获阶段单点处理防重复触发）
pub fn bind_quick_bar_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, Some("QuickBar")),
        KeyBinding::new("down", SelectNext, Some("QuickBar")),
        KeyBinding::new("enter", ConfirmSelected, Some("QuickBar")),
        KeyBinding::new("escape", DismissQuickBar, Some("QuickBar")),
    ]);
}

pub struct QuickBarView {
    engine: Arc<LauncherEngine>,
    icon_cache: Arc<NativeIconCache>,
    input: Entity<InputState>,
    items: Vec<SearchItem>,
    selected_index: usize,
    scroll_handle: UniformListScrollHandle,
    /// 递增检索代际号 + 异步防抖任务槽：新输入到来自动取消上一次未完成的文件检索，彻底杜绝主线程卡顿
    search_gen: u64,
    _search_task: Option<Task<()>>,
    /// 窗口重新唤起且保留上次搜索词时置位：首按 Backspace/Delete 直接整串清空，输入其他键则解除并正常输入
    armed_clear_on_delete: bool,
    /// 当前打开的标准 `PopupMenu` 右键菜单 `(实体, 锚点坐标, 销毁订阅)`
    context_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    /// 最近一次启动记录 `(目标 ID, 时间戳)`，350ms 内防键盘/事件重入导致重复打开
    last_launch: Option<(String, Instant)>,
    hwnd: Option<NativeWindowHandle>,
    on_hide_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    cmd_bus: CommandBus,
    _subscriptions: Vec<Subscription>,
}

impl QuickBarView {
    pub fn new(
        engine: Arc<LauncherEngine>,
        cmd_bus: CommandBus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = launcher_platform::extract_native_window_handle(window);

        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索应用或输入命令（支持拼音首字母）…")
        });
        let initial_items = engine.search_local_only("", None).unwrap_or_default();

        // 订阅输入框文本变更与回车提交事件
        let input_sub = cx.subscribe_in(&input, window, |this, input, event, window, cx| match event
        {
            InputEvent::Change => {
                // 包括中文输入法上屏在内的任何文本变化，均解除首按清空标记
                this.armed_clear_on_delete = false;
                let query = input.read(cx).value().to_string();
                this.refresh_results(&query, false, cx);
            }
            InputEvent::PressEnter { secondary, .. } => {
                // 仅处理普通 Enter；Ctrl+Enter 已由 capture_key_down 单点拦截处理
                if !*secondary {
                    this.confirm_selected(window, cx);
                }
            }
            _ => {}
        });

        // 窗口失焦时自动隐藏，保持桌面清爽与零冷启动闪烁
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.hide_bar(cx);
            }
        });

        // 拦截关闭按钮改为隐藏，由托盘退出统一结束进程
        window.on_window_should_close(cx, move |window, _| {
            if let Some(h) = launcher_platform::extract_native_window_handle(window) {
                let _ = launcher_platform::hide_window(h);
            }
            false
        });

        let view = Self {
            engine,
            icon_cache: global_icon_cache(),
            input,
            items: initial_items,
            selected_index: 0,
            scroll_handle: UniformListScrollHandle::new(),
            search_gen: 0,
            _search_task: None,
            armed_clear_on_delete: false,
            context_menu: None,
            last_launch: None,
            hwnd,
            on_hide_cb: None,
            cmd_bus,
            _subscriptions: vec![input_sub, activation_sub],
        };
        view.prefetch_item_icons(cx);
        view
    }

    fn prefetch_item_icons(&self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .items
            .iter()
            .filter_map(|item| match &item.primary_action {
                SearchAction::OpenPath(p) | SearchAction::RevealInExplorer(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        self.icon_cache.prefetch_paths(paths, cx);
    }

    pub fn hwnd(&self) -> Option<NativeWindowHandle> {
        self.hwnd
    }

    /// 注入窗口隐藏回调（用于通知系统线程按需卸载 `WH_MOUSE_LL` 钩子）
    pub fn set_on_hide(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.on_hide_cb = Some(cb);
    }

    /// 唤醒快搜框时保留上次搜索词、按最新 Frecency 重排结果并聚焦输入框
    pub fn on_show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        self.armed_clear_on_delete = !query.is_empty();
        self.refresh_results(&query, true, cx);
        self.input.update(cx, |input, cx| {
            input.focus_handle(cx).focus(window, cx);
        });
    }

    /// 单阶段防抖异步刷新：保持当前列表平滑不闪烁，聚合应用+文件结果后一次性原子更新 UI
    fn refresh_results(&mut self, query: &str, immediate: bool, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let epoch = self.search_gen;
        let query_owned = query.to_string();

        // 空查询仅展示进程内 Frecency 常用应用（<0.2ms），无需异步防抖
        if query_owned.trim().is_empty() {
            self._search_task = None;
            self.items = self.engine.search_local_only("", None).unwrap_or_default();
            self.selected_index = 0;
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
            self.prefetch_item_icons(cx);
            cx.notify();
            return;
        }

        // 非空查询不在 0ms 用纯应用列表覆写界面，避免「先闪应用 -> 20ms 后再跳文件」的列表闪烁
        let engine = self.engine.clone();
        self._search_task = Some(cx.spawn(async move |this, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(Duration::from_millis(30))
                    .await;
            }
            let merged = cx
                .background_executor()
                .spawn(async move { engine.search(&query_owned, None).unwrap_or_default() })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.search_gen != epoch {
                    return;
                }
                view.items = merged;
                view.selected_index = 0;
                view.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
                view.prefetch_item_icons(cx);
                cx.notify();
            });
        }));
    }

    /// 临时隐藏快搜框（保留当前搜索文本，待下次唤醒可继续编辑或首按删除键一键清空）
    fn hide_bar(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        if let Some(h) = self.hwnd {
            let _ = launcher_platform::hide_window(h);
        }
        if let Some(cb) = &self.on_hide_cb {
            cb();
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn has_open_context_menu(&self) -> bool {
        self.context_menu.is_some()
    }

    fn dismiss_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            self.input.update(cx, |input, cx| {
                input.focus_handle(cx).focus(window, cx);
            });
            cx.notify();
        }
    }

    /// 在指定结果项弹出标准 `PopupMenu`（渲染于视图根层，点击任意项或外部保证立即消失）
    pub(crate) fn open_context_menu(
        &mut self,
        idx: usize,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.items.get(idx) else {
            return;
        };
        let path = match &item.primary_action {
            SearchAction::OpenPath(p) | SearchAction::RevealInExplorer(p) => p.clone(),
            _ => return,
        };
        let ctx = ActionContext::from_path(
            item.title.clone(),
            item.kind,
            path,
            item.kind == ItemKind::Directory,
        );
        let actions = self.engine.context_actions_for(&ctx);
        if actions.is_empty() {
            return;
        }
        self.selected_index = idx;
        let view_weak = cx.weak_entity();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let actions = actions.clone();
            let ctx = ctx.clone();
            let view_weak = view_weak.clone();
            build_context_popup_menu(menu, actions, move |action_id, _, cx| {
                let _ = view_weak.update(cx, |view, cx| {
                    view.execute_context_action(action_id, ctx.clone(), cx);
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

    fn execute_context_action(&mut self, action_id: String, ctx: ActionContext, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.hide_bar(cx);
        let engine = self.engine.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = engine.execute_context_action(&action_id, &ctx) {
                    tracing::error!(error = %err, action_id, "执行右键快捷动作失败");
                }
            })
            .detach();
    }

    fn confirm_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.execute_index(self.selected_index, window, cx);
    }

    fn execute_index(&mut self, idx: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(idx).cloned() else {
            return;
        };
        let now = Instant::now();
        if let Some((prev_id, prev_at)) = &self.last_launch
            && prev_id == &item.id
            && now.duration_since(*prev_at) < Duration::from_millis(350)
        {
            return;
        }
        self.last_launch = Some((item.id.clone(), now));
        let query = self.input.read(cx).value().to_string();

        // 按条目自身声明的执行模式分流：耗时 I/O 动作先隐藏窗口再投递后台线程，零 UI 阻塞且无需硬编码判断动作变体
        if item.execution_mode == ExecutionMode::Background {
            self.hide_bar(cx);
            let engine = self.engine.clone();
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = engine.execute_action(&item, &item.primary_action, &query) {
                        tracing::error!(error = %err, target = %item.title, "后台执行快搜动作失败");
                    }
                })
                .detach();
            return;
        }

        match self
            .engine
            .execute_action(&item, &item.primary_action, &query)
        {
            Ok(UiEffect::HideQuickBar) => self.hide_bar(cx),
            Ok(UiEffect::Dispatch(cmd)) => {
                self.hide_bar(cx);
                self.cmd_bus.dispatch(cmd);
            }
            Ok(UiEffect::Notify { message, is_error }) => {
                let note = if is_error {
                    Notification::error(message)
                } else {
                    Notification::info(message)
                };
                _window.push_notification(note, cx);
            }
            Ok(UiEffect::None) => {}
            Err(err) => {
                tracing::error!(error = %err, target = %item.title, "执行快搜条目动作失败");
                _window.push_notification(
                    Notification::error(format!("无法执行“{}”：{err}", item.title)),
                    cx,
                );
            }
        }
    }
}

impl Render for QuickBarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.items.len();
        // 单次读取配置快照，避免在 uniform_list 每行渲染中重复加锁和深拷贝 AppConfig
        let compact_rows = self.engine.config_snapshot().appearance.compact_rows;

        v_flex()
            .id("quick-bar-root")
            .key_context("QuickBar")
            // 捕获阶段统一处理 Ctrl+Enter 展开大窗（阻断冒泡防重入双弹窗）及首按删除清空
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if key == "enter" && ev.keystroke.modifiers.control {
                    let query = this.input.read(cx).value().to_string();
                    this.hide_bar(cx);
                    this.cmd_bus.dispatch(AppCommand::OpenFullWindow { query });
                    cx.stop_propagation();
                    return;
                }
                if !this.armed_clear_on_delete {
                    return;
                }
                if matches!(key, "backspace" | "delete") && ev.keystroke.modifiers == Modifiers::none()
                {
                    this.armed_clear_on_delete = false;
                    this.input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                    this.refresh_results("", true, cx);
                    cx.stop_propagation();
                } else if !matches!(key, "up" | "down" | "enter" | "escape") {
                    this.armed_clear_on_delete = false;
                }
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                if !this.items.is_empty() {
                    this.selected_index = if this.selected_index == 0 {
                        this.items.len() - 1
                    } else {
                        this.selected_index - 1
                    };
                    this.scroll_handle
                        .scroll_to_item(this.selected_index, ScrollStrategy::Nearest);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                if !this.items.is_empty() {
                    this.selected_index = (this.selected_index + 1) % this.items.len();
                    this.scroll_handle
                        .scroll_to_item(this.selected_index, ScrollStrategy::Nearest);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ConfirmSelected, window, cx| {
                // 输入框聚焦时已由 InputEvent::PressEnter 单点提交（兼容中文 IME 上屏），此处跳过防双开
                if this.input.read(cx).focus_handle(cx).is_focused(window) {
                    return;
                }
                this.confirm_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DismissQuickBar, window, cx| {
                if this.context_menu.is_some() {
                    this.dismiss_context_menu(window, cx);
                } else {
                    this.hide_bar(cx);
                }
            }))
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            // 顶部搜索输入区域（使用 Input::prefix 内置前置图标，统一框体与焦点边界）
            .child(
                div()
                    .px_3p5()
                    .py_2p5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Input::new(&self.input)
                            .large()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).small().text_color(cx.theme().primary)),
                    ),
            )
            // 中部可滚动虚拟结果列表（滚动宿主紧贴面板边缘，内容内边距置于列表行内）
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(if total == 0 {
                        v_flex()
                            .size_full()
                            .p_4()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                Icon::new(IconName::Search)
                                    .size_7()
                                    .text_color(cx.theme().muted_foreground.opacity(0.45)),
                            )
                            .child(div().text_sm().child("未找到匹配的应用、文件或命令"))
                            .child(div().text_xs().child("按 Ctrl+Enter 可打开全盘大窗口按分类筛选"))
                            .into_any_element()
                    } else {
                        uniform_list(
                            "quick-results",
                            total,
                            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                range
                                    .map(|idx| render_result_row(this, idx, compact_rows, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll_handle)
                        .into_any_element()
                    })
                    .vertical_scrollbar(&self.scroll_handle),
            )
            // 底部按键帽快捷键引导栏
            .child(
                h_flex()
                    .px_3p5()
                    .py_2()
                    .bg(cx.theme().secondary.opacity(0.35))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_between()
                    .items_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("共 {total} 项结果"))
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(render_keycap(
                                        if self.armed_clear_on_delete { "Backspace" } else { "↑↓" },
                                        cx,
                                    ))
                                    .child(if self.armed_clear_on_delete { "清空" } else { "选择" }),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(render_keycap("Ctrl+↵", cx))
                                    .child("大窗口"),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(render_keycap("↵", cx))
                                    .child("打开"),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(render_keycap("Esc", cx))
                                    .child("隐藏"),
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

/// 渲染单行等高搜索结果项（纯声明式无副作用，供 `uniform_list` 虚拟化复用）
fn render_result_row(
    this: &QuickBarView,
    idx: usize,
    compact: bool,
    cx: &mut Context<QuickBarView>,
) -> AnyElement {
    let item = &this.items[idx];
    let is_selected = idx == this.selected_index;
    let badge: SharedString = if item.badge.is_empty() {
        item.kind.default_badge().into()
    } else {
        item.badge.clone().into()
    };

    let item_path = match &item.primary_action {
        SearchAction::OpenPath(path) | SearchAction::RevealInExplorer(path) => Some(path.clone()),
        _ => None,
    };
    let native_icon = item_path.as_deref().and_then(|p| this.icon_cache.get(p));

    // 使用领域稳定 ID，避免列表重排后身份漂移
    let row_id = SharedString::from(format!("quick-item-{}", item.id));
    let base_row = h_flex()
        .id(row_id)
        .px_2p5()
        .when(compact, |d| d.py_1())
        .when(!compact, |d| d.py_1p5())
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
        .on_click(cx.listener(move |this, _, window, cx| {
            this.execute_index(idx, window, cx);
        }))
        .child(render_item_icon(item.kind, &item.title, native_icon, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .when(is_selected, |d| d.font_semibold())
                        .when(!is_selected, |d| d.font_medium())
                        .text_color(cx.theme().foreground)
                        .truncate()
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(item.subtitle.clone()),
                ),
        )
        .child(
            h_flex()
                .ml_2()
                .gap_1p5()
                .items_center()
                .child(Tag::secondary().small().child(badge))
                .children(is_selected.then(|| render_keycap("↵", cx))),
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
