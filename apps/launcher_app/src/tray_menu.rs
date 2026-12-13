//! 主题自适应美化系统托盘弹窗（`TrayMenuView`）
//!
//! 替代传统灰底 Win32 右键菜单，完全融入 QuickUp 当前浅色/深色主题与强调色，
//! 展示实时索引服务状态、快捷一键切换深浅色、打开大窗口/设置与优雅退出。

use crate::icons::render_keycap;
use crate::theme_mgr::{app_brand_image, apply_appearance};
use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use launcher_core::config::ThemePreference;
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use launcher_core::{AppCommand, CommandBus};
use launcher_platform::{NativeWindowHandle, SystemThreadHandle};
use std::sync::Arc;

pub const TRAY_MENU_W: f32 = 276.;
pub const TRAY_MENU_H: f32 = 304.;

gpui_kit::actions!(tray_menu, [DismissTrayMenu]);

/// 注册托盘弹窗快捷键（Escape 关闭）
pub fn bind_tray_menu_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", DismissTrayMenu, Some("TrayMenu"))]);
}

pub struct TrayMenuView {
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    cmd_bus: CommandBus,
    focus_handle: FocusHandle,
    hwnd: Option<NativeWindowHandle>,
    status: FileBackendStatus,
    last_resized_h: Option<Pixels>,
    last_anchor: Option<(i32, i32)>,
    _sub: Subscription,
}

impl TrayMenuView {
    pub fn new(
        engine: Arc<LauncherEngine>,
        sys_handle: SystemThreadHandle,
        cmd_bus: CommandBus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = launcher_platform::extract_native_window_handle(window);
        let focus_handle = cx.focus_handle();
        let sub = cx.observe_window_activation(window, |this, window, _| {
            if !window.is_window_active() {
                this.hide_self();
            }
        });
        window.on_window_should_close(cx, |window, _| {
            if let Some(h) = launcher_platform::extract_native_window_handle(window) {
                let _ = launcher_platform::hide_window(h);
            }
            false
        });
        let status = FileBackendStatus {
            active_name: "正在检查状态…",
            service_builtin: None,
            local_builtin: None,
        };
        let mut view = Self {
            engine,
            sys_handle,
            cmd_bus,
            focus_handle,
            hwnd,
            status,
            last_resized_h: None,
            last_anchor: None,
            _sub: sub,
        };
        view.refresh_status(cx);
        view
    }

    pub fn hwnd(&self) -> Option<NativeWindowHandle> {
        self.hwnd
    }

    /// 记录最近一次右键弹出屏幕坐标，便于内容高度自校准后重新贴边对齐任务栏
    pub fn set_popup_anchor(&mut self, x: i32, y: i32) {
        self.last_anchor = Some((x, y));
    }

    /// 弹出前聚焦托盘菜单根容器以启用键盘导航与 Escape 关闭
    pub fn focus_menu(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    /// 弹出前后台异步刷新引擎实时状态，零阻塞展示
    pub fn refresh_status(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let st = cx
                .background_executor()
                .spawn(async move { engine.backend_status() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.status = st;
                cx.notify();
            });
        })
        .detach();
    }

    fn hide_self(&self) {
        if let Some(h) = self.hwnd {
            let _ = launcher_platform::hide_window(h);
        }
        self.sys_handle.set_mouse_dismiss_enabled(false);
    }

    /// 一键在浅色 / 深色模式间快速切换并异步写入配置（零阻塞 UI 主线程）
    fn quick_toggle_theme(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.engine.config_snapshot();
        let next = if cx.theme().is_dark() {
            ThemePreference::Light
        } else {
            ThemePreference::Dark
        };
        cfg.appearance.theme_mode = next;
        let appearance = cfg.appearance.clone();
        apply_appearance(&appearance, &self.sys_handle, cx);
        self.hide_self();
        let engine = self.engine.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = engine.update_config(cfg) {
                    tracing::error!(error = %err, "后台保存主题切换配置失败");
                }
            })
            .detach();
    }
}

impl Render for TrayMenuView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = self.engine.config_snapshot();
        let is_dark = cx.theme().is_dark();
        let count_text = if let Some(s) = &self.status.service_builtin {
            format!("{} · {} 项", self.status.active_name, s.total_entries)
        } else if let Some(s) = &self.status.local_builtin {
            format!("{} · {} 项", self.status.active_name, s.total_entries)
        } else {
            self.status.active_name.to_string()
        };

        let menu_btn = |id: &'static str,
                        icon: IconName,
                        label: &'static str,
                        hint: Option<String>,
                        danger: bool,
                        cx: &App| {
            let icon_fg = if danger {
                cx.theme().danger
            } else {
                cx.theme().primary
            };
            let btn = Button::new(id)
                .w_full()
                .justify_between()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(icon).small().text_color(icon_fg))
                                .child(div().text_sm().truncate().child(label)),
                        )
                        .children(hint.map(|h| div().flex_shrink_0().child(render_keycap(&h, cx)))),
                );
            if danger {
                btn.danger().ghost()
            } else {
                btn.ghost()
            }
        };

        let view_weak = cx.weak_entity();
        v_flex()
            .id("tray-menu-root")
            .key_context("TrayMenu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &DismissTrayMenu, _, _| {
                this.hide_self();
            }))
            .w_full()
            .p_2()
            .gap_1()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .shadow_lg()
            // 实测内容高度并自动贴合窗口尺寸，彻底消除不同字体/缩放下的底部空白或裁切
            .on_prepaint(move |bounds, window, cx| {
                let target_h = bounds.size.height;
                let viewport_h = window.viewport_size().height;
                if target_h > px(60.) && (target_h - viewport_h).abs() > px(2.) {
                    let vw = view_weak.clone();
                    window.defer(cx, move |window, cx| {
                        let resize_info = vw
                            .update(cx, |view, _| {
                                if view
                                    .last_resized_h
                                    .is_some_and(|prev| (prev - target_h).abs() <= px(1.))
                                {
                                    return None;
                                }
                                view.last_resized_h = Some(target_h);
                                Some((view.hwnd, view.last_anchor))
                            })
                            .ok()
                            .flatten();
                        if let Some((hwnd_opt, anchor_opt)) = resize_info {
                            window.resize(size(px(TRAY_MENU_W), target_h));
                            if let (Some(h), Some((ax, ay))) = (hwnd_opt, anchor_opt)
                                && launcher_platform::is_window_visible(h)
                            {
                                let _ = launcher_platform::show_popup_at(
                                    h,
                                    ax,
                                    ay,
                                    TRAY_MENU_W as i32,
                                    target_h.as_f32().ceil() as i32,
                                );
                            }
                        }
                    });
                }
            })
            // 顶部品牌与索引引擎实时状态卡片
            .child(
                h_flex()
                    .px_2p5()
                    .py_2()
                    .mb_1()
                    .gap_2p5()
                    .rounded_md()
                    .bg(cx.theme().secondary.opacity(0.45))
                    .items_center()
                    .children(app_brand_image().map(|brand| {
                        img(brand)
                            .size_7()
                            .rounded_md()
                            .object_fit(ObjectFit::Contain)
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child("QuickUp"),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(div().size_1p5().rounded_full().bg(cx.theme().success))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(count_text),
                                    ),
                            ),
                    ),
            )
            .child(
                menu_btn(
                    "tm-toggle",
                    IconName::Search,
                    "显示 / 隐藏快搜框",
                    Some(cfg.hotkeys.quick_bar),
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, _| {
                    this.hide_self();
                    this.cmd_bus.dispatch(AppCommand::ToggleQuickBar);
                })),
            )
            .child(
                menu_btn(
                    "tm-full",
                    IconName::FolderOpen,
                    "全盘浏览窗口…",
                    Some("Ctrl+↵".to_string()),
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, _| {
                    this.hide_self();
                    this.cmd_bus
                        .dispatch(AppCommand::OpenFullWindow { query: String::new() });
                })),
            )
            .child(
                menu_btn("tm-settings", IconName::Settings, "偏好设置…", None, false, cx).on_click(
                    cx.listener(|this, _, _, _| {
                        this.hide_self();
                        this.cmd_bus.dispatch(AppCommand::OpenSettings);
                    }),
                ),
            )
            .child(
                menu_btn(
                    "tm-theme",
                    if is_dark { IconName::Sun } else { IconName::Moon },
                    if is_dark { "切换为浅色模式" } else { "切换为深色模式" },
                    None,
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.quick_toggle_theme(cx);
                })),
            )
            .child(
                menu_btn(
                    "tm-rebuild",
                    IconName::RefreshCw,
                    "重建磁盘索引",
                    None,
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, _| {
                    this.hide_self();
                    this.cmd_bus.dispatch(AppCommand::RebuildFileIndex);
                })),
            )
            .child(div().my_1().h(px(1.)).bg(cx.theme().border))
            .child(
                menu_btn("tm-quit", IconName::LogOut, "退出 QuickUp", None, true, cx).on_click(
                    cx.listener(|this, _, _, _| {
                        this.hide_self();
                        this.cmd_bus.dispatch(AppCommand::QuitApp);
                    }),
                ),
            )
    }
}
