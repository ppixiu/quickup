//! QuickUp 偏好设置窗口（`SettingsWindow`）
//!
//! 左侧五分页侧边栏 + 右侧可视化配置控件，支持防误触底层快捷键录制、系统全局冲突探测、
//! 本机逻辑盘符自动检测与勾选、C 盘常规目录开关、五模式排除规则及解耦右键菜单开关。

use crate::settings_pages::{
    render_appearance_page, render_general_page, render_index_scope_page, render_rules_page,
    render_storage_page,
};
use crate::theme_mgr::{app_brand_image, apply_appearance};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::*;
use launcher_core::config::AppearanceConfig;
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use launcher_protocol::{ExcludeRules, IndexScopeSpec};
use launcher_platform::{
    HotkeyAction, HotkeyConflict, HotkeyRecordEvent, LogicalDriveInfo, SystemThreadHandle,
    detect_logical_drives, parse_hotkey_binding,
};
use std::sync::Arc;
use std::time::Duration;

gpui_kit::actions!(settings_window, [SaveSettings, CloseSettings]);

/// 注册偏好设置窗口快捷键（Ctrl+S 保存、Escape 取消录制或关闭）
pub fn bind_settings_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-s", SaveSettings, Some("Settings")),
        KeyBinding::new("escape", CloseSettings, Some("Settings")),
    ]);
}

/// 设置窗口左侧侧边栏导航分页
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    General,
    Appearance,
    IndexScope,
    ExcludeRules,
    Storage,
}

impl SettingsTab {
    pub(crate) const ALL: [Self; 5] = [
        Self::General,
        Self::Appearance,
        Self::IndexScope,
        Self::ExcludeRules,
        Self::Storage,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::General => "常规与快捷键",
            Self::Appearance => "外观与主题",
            Self::IndexScope => "索引盘符与服务",
            Self::ExcludeRules => "排除规则",
            Self::Storage => "存储与运行信息",
        }
    }

    pub(crate) fn subtitle(self) -> &'static str {
        match self {
            Self::General => "配置开机自启、快搜展示条数、中文拼音、唤醒快捷键与右键菜单",
            Self::Appearance => "自定义浅色/深色/跟随系统主题、强调色与系统托盘外观适配",
            Self::IndexScope => "自动检测本机盘符并勾选索引磁盘、配置 C 盘策略与独立 NTFS 服务",
            Self::ExcludeRules => "按精确路径、目录名、后缀名、通配符与隐藏属性精细剪枝排除",
            Self::Storage => "查看运行模式并快速打开配置、数据库与运行日志目录",
        }
    }

    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings,
            Self::Appearance => IconName::Palette,
            Self::IndexScope => IconName::HardDrive,
            Self::ExcludeRules => IconName::SlidersHorizontal,
            Self::Storage => IconName::FolderOpen,
        }
    }
}

pub struct SettingsView {
    pub(crate) engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    focus_handle: FocusHandle,
    active_tab: SettingsTab,
    // 常规、开机自启、外观、快捷键与右键菜单配置
    pub(crate) quick_limit: usize,
    pub(crate) auto_start: bool,
    pub(crate) silent_tray_start: bool,
    pub(crate) enable_pinyin: bool,
    pub(crate) appearance: AppearanceConfig,
    pub(crate) disabled_actions: Vec<String>,
    pub(crate) recorded_hotkey: String,
    pub(crate) recording: bool,
    pub(crate) recorder_hint: Option<SharedString>,
    pub(crate) hotkey_conflict: HotkeyConflict,
    pub(crate) hotkey_verified_clean: bool,
    _record_task: Option<Task<()>>,
    // 自研索引盘符、目录与状态
    pub(crate) detected_drives: Vec<LogicalDriveInfo>,
    pub(crate) index_scope: IndexScopeSpec,
    pub(crate) backend_status: FileBackendStatus,
    // 多模式排除规则与标签输入框
    pub(crate) excludes: ExcludeRules,
    pub(crate) new_exclude_dir_input: Entity<InputState>,
    pub(crate) new_exclude_ext_input: Entity<InputState>,
    pub(crate) new_exclude_glob_input: Entity<InputState>,
    // 底部状态提示与订阅句柄
    status_msg: Option<SharedString>,
    status_is_error: bool,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(
        engine: Arc<LauncherEngine>,
        sys_handle: SystemThreadHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = engine.config_snapshot();
        let new_exclude_dir_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入目录名后回车添加（如 node_modules）")
        });
        let new_exclude_ext_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入后缀后回车添加（如 tmp、bak）")
        });
        let new_exclude_glob_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入通配符后回车添加（如 ~$*、*.min.js）")
        });

        let dir_sub = cx.subscribe_in(&new_exclude_dir_input, window, |this, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.add_exclude_dir_from_input(window, cx);
            }
        });
        let ext_sub = cx.subscribe_in(&new_exclude_ext_input, window, |this, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.add_exclude_ext_from_input(window, cx);
            }
        });
        let glob_sub = cx.subscribe_in(&new_exclude_glob_input, window, |this, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.add_exclude_glob_from_input(window, cx);
            }
        });

        // 窗口失焦时自动结束底层快捷键录制，杜绝键盘捕获状态残留
        let active_sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && this.recording {
                this.cancel_recording(cx);
            }
        });

        let sys_for_close = sys_handle.clone();
        let eng_for_close = engine.clone();
        let view_weak_for_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            sys_for_close.end_hotkey_recording();
            // 若用户仅预览外观但未保存即关闭窗口，自动回滚到磁盘已持久化外观，保证运行态与配置一致
            let saved = eng_for_close.config_snapshot().appearance;
            let _ = view_weak_for_close.update(cx, |view, cx| {
                if view.appearance != saved {
                    view.appearance = saved.clone();
                    apply_appearance(&saved, &sys_for_close, cx);
                    cx.notify();
                }
            });
            if let Some(h) = launcher_platform::extract_native_window_handle(window) {
                let _ = launcher_platform::hide_window(h);
            }
            false
        });

        let focus_handle = cx.focus_handle();
        let backend_status = FileBackendStatus {
            active_name: "正在检查状态…",
            service_builtin: None,
            local_builtin: None,
        };
        let actual_autostart = cfg.general.auto_start || launcher_platform::is_auto_start_enabled();
        let mut view = Self {
            engine,
            sys_handle,
            focus_handle,
            active_tab: SettingsTab::General,
            quick_limit: cfg.search.quick_limit.clamp(1, 50),
            auto_start: actual_autostart,
            silent_tray_start: cfg.general.silent_tray_start,
            enable_pinyin: cfg.search.enable_pinyin,
            appearance: cfg.appearance,
            disabled_actions: cfg.search.disabled_context_actions,
            recorded_hotkey: cfg.hotkeys.quick_bar,
            recording: false,
            recorder_hint: None,
            hotkey_conflict: HotkeyConflict::None,
            hotkey_verified_clean: false,
            _record_task: None,
            detected_drives: Vec::new(),
            index_scope: cfg.search.index_scope,
            backend_status,
            excludes: cfg.search.excludes,
            new_exclude_dir_input,
            new_exclude_ext_input,
            new_exclude_glob_input,
            status_msg: None,
            status_is_error: false,
            _subscriptions: vec![dir_sub, ext_sub, glob_sub, active_sub],
        };
        view.refresh_index_stats(cx);
        view.load_drives_async(false, cx);
        view
    }

    pub(crate) fn start_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording {
            self.cancel_recording(cx);
            return;
        }
        self.recording = true;
        self.hotkey_verified_clean = false;
        self.recorder_hint = Some(
            "正在录制：请直接按下组合键，或连续按两次 Ctrl / Alt / Shift（按 Esc 取消）".into(),
        );
        cx.notify();

        let rx = self.sys_handle.begin_hotkey_recording();
        self._record_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv_async().await {
                let done = matches!(
                    ev,
                    HotkeyRecordEvent::Cancelled | HotkeyRecordEvent::Captured { .. }
                );
                let _ = this.update(cx, |view, cx| match ev {
                    HotkeyRecordEvent::Hint(msg) => {
                        view.recorder_hint = Some(msg.into());
                        cx.notify();
                    }
                    HotkeyRecordEvent::Cancelled => {
                        view.recording = false;
                        view.recorder_hint = None;
                        cx.notify();
                    }
                    HotkeyRecordEvent::Captured { spec, conflict } => {
                        view.recording = false;
                        view.recorder_hint = None;
                        view.apply_candidate_hotkey(spec, conflict, cx);
                    }
                });
                if done {
                    break;
                }
            }
        }));
    }

    pub(crate) fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording {
            self.sys_handle.end_hotkey_recording();
        }
        self.recording = false;
        self.recorder_hint = None;
        self._record_task = None;
        cx.notify();
    }
}

impl SettingsView {
    fn apply_candidate_hotkey(
        &mut self,
        spec: String,
        conflict: HotkeyConflict,
        cx: &mut Context<Self>,
    ) {
        self.recorded_hotkey = spec.clone();
        self.hotkey_conflict = conflict.clone();
        if let Some(warn) = conflict.message(&spec) {
            self.hotkey_verified_clean = false;
            self.status_is_error = true;
            self.status_msg = Some(warn.into());
        } else {
            self.hotkey_verified_clean = true;
            self.status_is_error = false;
            self.status_msg = Some(format!("快捷键 {spec} 可用，点击“保存设置”后立即生效").into());
        }
        cx.notify();
    }

    pub(crate) fn select_preset_hotkey(&mut self, spec: &'static str, cx: &mut Context<Self>) {
        self.cancel_recording(cx);
        let sys = self.sys_handle.clone();
        cx.spawn(async move |this, cx| {
            let conflict = cx
                .background_executor()
                .spawn(async move { sys.probe_hotkey_conflict(spec) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.apply_candidate_hotkey(spec.to_string(), conflict, cx);
            });
        })
        .detach();
    }

    pub(crate) fn toggle_context_action(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(pos) = self.disabled_actions.iter().position(|d| d == id) {
            self.disabled_actions.remove(pos);
        } else {
            self.disabled_actions.push(id.to_string());
        }
        cx.notify();
    }

    pub(crate) fn toggle_drive(&mut self, drive: &str, cx: &mut Context<Self>) {
        if let Some(pos) = self
            .index_scope
            .indexed_drives
            .iter()
            .position(|d| d.eq_ignore_ascii_case(drive))
        {
            self.index_scope.indexed_drives.remove(pos);
        } else {
            self.index_scope.indexed_drives.push(drive.to_ascii_uppercase());
            self.index_scope.indexed_drives.sort();
        }
        cx.notify();
    }

    pub(crate) fn redetect_drives(&mut self, cx: &mut Context<Self>) {
        self.load_drives_async(true, cx);
    }

    fn load_drives_async(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let drives = cx
                .background_executor()
                .spawn(async { detect_logical_drives() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let count = drives.len();
                view.detected_drives = drives;
                if show_toast {
                    view.status_is_error = false;
                    view.status_msg = Some(format!("已检测到 {count} 个本地逻辑磁盘").into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn browse_add_custom_dir(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async { launcher_platform::pick_folder_dialog("选择要加入索引的目录") })
                .await;
            if let Some(path) = picked {
                let dir_str = path.display().to_string();
                let _ = this.update(cx, |view, cx| {
                    if !view.index_scope.custom_dirs.iter().any(|d| d.eq_ignore_ascii_case(&dir_str)) {
                        view.index_scope.custom_dirs.push(dir_str);
                        view.status_is_error = false;
                        view.status_msg = Some("已添加自定义扫描目录，点击“保存设置”后重建生效".into());
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn browse_add_exclude_path(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async { launcher_platform::pick_folder_dialog("选择要精确排除的目录") })
                .await;
            if let Some(path) = picked {
                let dir_str = path.display().to_string();
                let _ = this.update(cx, |view, cx| {
                    if !view.excludes.paths.iter().any(|d| d.eq_ignore_ascii_case(&dir_str)) {
                        view.excludes.paths.push(dir_str);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn add_exclude_dir_tag(&mut self, raw: &str, cx: &mut Context<Self>) {
        let tag = raw.trim().to_string();
        if !tag.is_empty() && !self.excludes.dir_names.iter().any(|d| d.eq_ignore_ascii_case(&tag)) {
            self.excludes.dir_names.push(tag);
            cx.notify();
        }
    }

    pub(crate) fn add_exclude_dir_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let val = self.new_exclude_dir_input.read(cx).value().to_string();
        self.add_exclude_dir_tag(&val, cx);
        self.new_exclude_dir_input.update(cx, |s, cx| s.set_value("", window, cx));
    }

    pub(crate) fn add_exclude_ext_tag(&mut self, raw: &str, cx: &mut Context<Self>) {
        let tag = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        if !tag.is_empty() && !self.excludes.extensions.iter().any(|e| e == &tag) {
            self.excludes.extensions.push(tag);
            cx.notify();
        }
    }

    pub(crate) fn add_exclude_ext_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let val = self.new_exclude_ext_input.read(cx).value().to_string();
        self.add_exclude_ext_tag(&val, cx);
        self.new_exclude_ext_input.update(cx, |s, cx| s.set_value("", window, cx));
    }

    pub(crate) fn add_exclude_glob_tag(&mut self, raw: &str, cx: &mut Context<Self>) {
        let tag = raw.trim().to_string();
        if !tag.is_empty() && !self.excludes.glob_patterns.iter().any(|g| g.eq_ignore_ascii_case(&tag)) {
            self.excludes.glob_patterns.push(tag);
            cx.notify();
        }
    }

    pub(crate) fn add_exclude_glob_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let val = self.new_exclude_glob_input.read(cx).value().to_string();
        self.add_exclude_glob_tag(&val, cx);
        self.new_exclude_glob_input.update(cx, |s, cx| s.set_value("", window, cx));
    }
}

impl SettingsView {
    /// 即时预览外观主题与强调色变更（无需重启，同步刷新所有窗口与系统托盘图标）
    pub(crate) fn preview_appearance(&self, cx: &mut Context<Self>) {
        apply_appearance(&self.appearance, &self.sys_handle, cx);
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        self.cancel_recording(cx);

        if let Err(err) = parse_hotkey_binding(&self.recorded_hotkey) {
            self.status_is_error = true;
            self.status_msg = Some(format!("快捷键格式无效: {err}").into());
            cx.notify();
            return;
        }
        if let Some(conflict_msg) = self.hotkey_conflict.message(&self.recorded_hotkey) {
            self.status_is_error = true;
            self.status_msg = Some(format!("无法保存：{conflict_msg}").into());
            cx.notify();
            return;
        }

        let mut next = self.engine.config_snapshot();
        next.general.auto_start = self.auto_start;
        next.general.silent_tray_start = self.silent_tray_start;
        next.search.enable_pinyin = self.enable_pinyin;
        next.search.quick_limit = self.quick_limit.clamp(1, 50);
        next.search.index_scope = self.index_scope.clone();
        next.search.excludes = self.excludes.clone();
        next.search.disabled_context_actions = self.disabled_actions.clone();
        next.appearance = self.appearance.clone();
        next.hotkeys.quick_bar = self.recorded_hotkey.clone();

        let engine = self.engine.clone();
        let appearance = self.appearance.clone();
        let recorded_hotkey = self.recorded_hotkey.clone();
        self.status_is_error = false;
        self.status_msg = Some("正在保存设置…".into());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let save_res = cx
                .background_executor()
                .spawn(async move { engine.update_config(next) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if let Err(err) = save_res {
                    view.status_is_error = true;
                    view.status_msg = Some(format!("保存配置失败: {err}").into());
                    cx.notify();
                    return;
                }
                apply_appearance(&appearance, &view.sys_handle, cx);
                view.refresh_index_stats(cx);
                if let Err(err) = view
                    .sys_handle
                    .update_hotkey(HotkeyAction::ToggleQuickBar, &recorded_hotkey)
                {
                    view.status_is_error = true;
                    view.status_msg = Some(format!("配置已保存，但热更新快捷键失败: {err}").into());
                } else {
                    view.status_is_error = false;
                    view.status_msg = Some(
                        format!("设置已保存（快捷键 {recorded_hotkey}、盘符与排除规则已生效）")
                            .into(),
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_index_stats(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { engine.backend_status() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.backend_status = status;
                cx.notify();
            });
        })
        .detach();
    }

    /// 异步执行后台服务启停/提权操作，杜绝回调内同步 ShellExecuteW 重入
    pub(crate) fn run_backend_action(
        &mut self,
        pending_msg: &'static str,
        success_msg: &'static str,
        action: impl FnOnce(Arc<LauncherEngine>) -> anyhow::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.status_is_error = false;
        self.status_msg = Some(pending_msg.into());
        cx.notify();
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let (res, status) = cx
                .background_executor()
                .spawn(async move {
                    let res = action(engine.clone());
                    std::thread::sleep(Duration::from_millis(250));
                    let status = engine.backend_status();
                    (res, status)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.backend_status = status;
                match res {
                    Ok(()) => {
                        view.status_is_error = false;
                        view.status_msg = Some(success_msg.into());
                    }
                    Err(err) => {
                        view.status_is_error = true;
                        view.status_msg = Some(format!("{err}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl SettingsView {
    /// 渲染左侧五分页导航侧边栏（基于标准 `Sidebar` + `SidebarMenu`）
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode_badge = if self.engine.paths().is_portable {
            "便携模式"
        } else {
            "标准模式"
        };
        let active_tab = self.active_tab;

        let menu = SidebarMenu::new().children(SettingsTab::ALL.into_iter().map(|tab| {
            let active = tab == active_tab;
            SidebarMenuItem::new(tab.label())
                .id(SharedString::from(format!("settings-tab-{tab:?}")))
                .icon(Icon::new(tab.icon()).small())
                .active(active)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.active_tab != tab {
                        this.cancel_recording(cx);
                        this.active_tab = tab;
                        if tab == SettingsTab::IndexScope {
                            this.refresh_index_stats(cx);
                        }
                        cx.notify();
                    }
                }))
        }));

        Sidebar::new("settings-sidebar")
            .w(rems(13.))
            .flex_shrink_0()
            .header(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .child(if let Some(brand) = app_brand_image() {
                        img(brand)
                            .size_7()
                            .rounded_md()
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        h_flex()
                            .size_7()
                            .rounded_md()
                            .bg(cx.theme().primary.opacity(0.15))
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Settings)
                                    .small()
                                    .text_color(cx.theme().primary),
                            )
                            .into_any_element()
                    })
                    .child(
                        v_flex()
                            .child(div().text_sm().font_semibold().child("QuickUp"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("偏好设置"),
                            ),
                    ),
            )
            .child(menu)
            .footer(
                div()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("运行模式：{mode_badge}")),
            )
    }

    fn revert_unsaved_appearance(&mut self, cx: &mut Context<Self>) {
        let saved = self.engine.config_snapshot().appearance;
        if self.appearance != saved {
            self.appearance = saved.clone();
            apply_appearance(&saved, &self.sys_handle, cx);
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.active_tab;
        let page_content = match tab {
            SettingsTab::General => render_general_page(self, cx),
            SettingsTab::Appearance => render_appearance_page(self, cx),
            SettingsTab::IndexScope => render_index_scope_page(self, cx),
            SettingsTab::ExcludeRules => render_rules_page(self, cx),
            SettingsTab::Storage => render_storage_page(self, cx),
        };
        let status_color = if self.status_is_error {
            cx.theme().danger
        } else {
            cx.theme().primary
        };

        h_flex()
            .id("settings-root")
            .items_stretch()
            .key_context("Settings")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SaveSettings, _, cx| {
                this.save_settings(cx);
            }))
            .on_action(cx.listener(|this, _: &CloseSettings, window, cx| {
                if this.recording {
                    this.cancel_recording(cx);
                } else {
                    this.revert_unsaved_appearance(cx);
                    if let Some(h) = launcher_platform::extract_native_window_handle(window) {
                        let _ = launcher_platform::hide_window(h);
                    }
                    cx.notify();
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_sidebar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .px_5()
                            .py_3p5()
                            .gap_0p5()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(div().text_base().font_semibold().child(tab.label()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tab.subtitle()),
                            ),
                    )
                    .child(
                        // 外层仅约束弹性空间（不加 overflow_hidden 避免裁剪焦点环），由滚动宿主贴边负责纵向滚动
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .w_full()
                            .child(
                                div()
                                    .id("settings-page-scroll")
                                    .size_full()
                                    .overflow_y_scrollbar()
                                    .child(v_flex().w_full().min_w_0().p_5().child(page_content)),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_5()
                            .py_3()
                            .bg(cx.theme().secondary.opacity(0.28))
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(status_color)
                                    .truncate()
                                    .child(self.status_msg.clone().unwrap_or_default()),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new("open-config-dir")
                                            .small()
                                            .outline()
                                            .label("打开配置目录")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let dir = this.engine.paths().config_dir.clone();
                                                let win_handle = window.window_handle();
                                                cx.spawn(async move |_, cx| {
                                                    let res = cx
                                                        .background_executor()
                                                        .spawn(async move {
                                                            launcher_platform::open_with_default_app(&dir)
                                                        })
                                                        .await;
                                                    if let Err(err) = res {
                                                        let msg = format!("无法打开配置目录：{err}");
                                                        let _ = win_handle.update(cx, |_, window, cx| {
                                                            window.push_notification(
                                                                Notification::error(msg),
                                                                cx,
                                                            );
                                                        });
                                                    }
                                                })
                                                .detach();
                                            })),
                                    )
                                    .child(
                                        Button::new("save-settings")
                                            .small()
                                            .primary()
                                            .label("保存设置")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.save_settings(cx)
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}
