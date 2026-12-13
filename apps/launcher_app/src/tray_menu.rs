//! 主题自适应美化系统托盘弹窗（`TrayMenuView`）
//!
//! 替代传统灰底 Win32 右键菜单，完全融入 QuickUp 当前浅色/深色主题与强调色，
//! 展示实时索引服务状态、快捷一键切换深浅色、打开大窗口/设置与优雅退出。

use crate::icons::render_keycap;
use crate::quick_bar::extract_native_hwnd;
use crate::theme_mgr::{app_brand_image, apply_appearance};
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use launcher_core::config::ThemePreference;
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use platform_win::{NativeHwnd, SystemThreadHandle};
use std::sync::Arc;

pub const TRAY_MENU_W: f32 = 286.;
pub const TRAY_MENU_H: f32 = 368.;

pub struct TrayMenuView {
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    hwnd: Option<NativeHwnd>,
    status: FileBackendStatus,
    on_toggle_qb: Arc<dyn Fn() + Send + Sync>,
    on_open_full: Arc<dyn Fn(String) + Send + Sync>,
    on_open_settings: Arc<dyn Fn(&mut App) + Send + Sync>,
    on_quit: Arc<dyn Fn(&mut App) + Send + Sync>,
    _sub: Subscription,
}

impl TrayMenuView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: Arc<LauncherEngine>,
        sys_handle: SystemThreadHandle,
        on_toggle_qb: Arc<dyn Fn() + Send + Sync>,
        on_open_full: Arc<dyn Fn(String) + Send + Sync>,
        on_open_settings: Arc<dyn Fn(&mut App) + Send + Sync>,
        on_quit: Arc<dyn Fn(&mut App) + Send + Sync>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = extract_native_hwnd(window);
        let sub = cx.observe_window_activation(window, |this, window, _| {
            if !window.is_window_active() {
                this.hide_self();
            }
        });
        window.on_window_should_close(cx, |window, _| {
            if let Some(h) = extract_native_hwnd(window) {
                let _ = platform_win::hide_window(h);
            }
            false
        });
        let status = engine.backend_status();
        Self {
            engine,
            sys_handle,
            hwnd,
            status,
            on_toggle_qb,
            on_open_full,
            on_open_settings,
            on_quit,
            _sub: sub,
        }
    }

    pub fn hwnd(&self) -> Option<NativeHwnd> {
        self.hwnd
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
            let _ = platform_win::hide_window(h);
        }
    }

    /// 一键在浅色 / 深色模式间快速切换并同步写入配置
    fn quick_toggle_theme(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.engine.config_snapshot();
        let next = if cx.theme().is_dark() {
            ThemePreference::Light
        } else {
            ThemePreference::Dark
        };
        cfg.appearance.theme_mode = next;
        let appearance = cfg.appearance.clone();
        let _ = self.engine.update_config(cfg);
        apply_appearance(&appearance, &self.sys_handle, cx);
        self.hide_self();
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

        let menu_row = |id: &'static str,
                        icon: IconName,
                        label: &'static str,
                        hint: Option<String>,
                        danger: bool,
                        cx: &App| {
            let fg: Hsla = if danger { rgb(0xef4444).into() } else { cx.theme().foreground };
            let icon_fg: Hsla = if danger { rgb(0xef4444).into() } else { cx.theme().primary };
            h_flex()
                .id(id)
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .rounded_md()
                .justify_between()
                .items_center()
                .cursor_pointer()
                .hover(move |s| {
                    if danger {
                        s.bg(hsla(0.0, 0.84, 0.60, 0.14))
                    } else {
                        s.bg(cx.theme().accent)
                    }
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(icon).size(px(15.)).text_color(icon_fg))
                        .child(div().text_sm().text_color(fg).truncate().child(label)),
                )
                .children(hint.map(|h| div().flex_shrink_0().child(render_keycap(&h, cx))))
        };

        v_flex()
            .id("tray-menu-root")
            .size_full()
            .overflow_hidden()
            .p_2()
            .gap_1()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .shadow_lg()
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
                        img(brand).size(px(28.)).rounded_md().object_fit(ObjectFit::Contain)
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_semibold().text_color(cx.theme().foreground).child("QuickUp"))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(div().size(px(6.)).rounded_full().bg(rgb(0x10b981)))
                                    .child(div().text_xs().text_color(cx.theme().muted_foreground).truncate().child(count_text)),
                            ),
                    ),
            )
            .child(
                menu_row("tm-toggle", IconName::Search, "显示 / 隐藏快搜框", Some(cfg.hotkeys.quick_bar), false, cx)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| {
                        this.hide_self();
                        (this.on_toggle_qb)();
                    })),
            )
            .child(
                menu_row("tm-full", IconName::Folder, "打开全盘浏览大窗", Some("Ctrl+↵".to_string()), false, cx)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| {
                        this.hide_self();
                        (this.on_open_full)(String::new());
                    })),
            )
            .child(
                menu_row("tm-settings", IconName::Settings, "偏好设置与外观", None, false, cx)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.hide_self();
                        (this.on_open_settings)(cx);
                    })),
            )
            .child(
                menu_row(
                    "tm-theme",
                    IconName::AppWindow,
                    if is_dark { "切换为浅色模式" } else { "切换为深色模式" },
                    None,
                    false,
                    cx,
                )
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.quick_toggle_theme(cx);
                })),
            )
            .child(
                menu_row("tm-rebuild", IconName::Terminal, "立即重建磁盘索引", None, false, cx)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.hide_self();
                        let eng = this.engine.clone();
                        cx.background_executor().spawn(async move {
                            let _ = eng.trigger_index_rebuild();
                        }).detach();
                    })),
            )
            .child(div().my_1().h(px(1.)).bg(cx.theme().border))
            .child(
                menu_row("tm-quit", IconName::Archive, "退出 QuickUp", None, true, cx)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.hide_self();
                        (this.on_quit)(cx);
                    })),
            )
    }
}
