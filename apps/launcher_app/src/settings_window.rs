//! QuickUp 偏好设置窗口（`SettingsWindow`）
//!
//! 支持交互式快捷键录制（组合键与连续两次 Ctrl/Alt/Shift）、实时热生效与隐藏复用。

use crate::quick_bar::extract_native_hwnd;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use launcher_core::config::FileSearchBackendMode;
use launcher_core::engine::{FileBackendStatus, LauncherEngine};
use platform_win::{DoubleTapModifier, SystemThreadHandle, parse_hotkey_binding};
use std::sync::Arc;
use std::time::{Duration, Instant};

const RECORDER_DOUBLE_TAP_MS: u64 = 450;

pub struct SettingsView {
    engine: Arc<LauncherEngine>,
    sys_handle: SystemThreadHandle,
    limit_input: Entity<InputState>,
    everything_path_input: Entity<InputState>,
    index_dirs_input: Entity<InputState>,
    exclude_dirs_input: Entity<InputState>,
    exclude_exts_input: Entity<InputState>,
    backend_mode: FileSearchBackendMode,
    backend_status: FileBackendStatus,
    recorded_hotkey: String,
    recording: bool,
    recorder_hint: Option<SharedString>,
    recorder_focus: FocusHandle,
    held_modifier: Option<DoubleTapModifier>,
    modifier_interrupted: bool,
    last_modifier_tap: Option<(DoubleTapModifier, Instant)>,
    status_msg: Option<SharedString>,
}

impl SettingsView {
    pub fn new(
        engine: Arc<LauncherEngine>,
        sys_handle: SystemThreadHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cfg = engine.config_snapshot();
        let limit_text = cfg.search.quick_limit.to_string();
        let everything_path_text = cfg.search.everything_exe_path.clone();
        let index_dirs_text = cfg.search.index_dirs.join("; ");
        let exclude_dirs_text = cfg.search.exclude_dirs.join(", ");
        let exclude_exts_text = cfg.search.exclude_extensions.join(", ");

        let limit_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("例如 12");
            state.set_value(limit_text, window, cx);
            state
        });
        let everything_path_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("留空自动探测 Everything.exe，或手动填完整路径");
            state.set_value(everything_path_text, window, cx);
            state
        });
        let index_dirs_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("降级目录模式扫描路径（分号分隔，如 D:\\Dev; E:\\Docs，留空用默认目录）");
            state.set_value(index_dirs_text, window, cx);
            state
        });
        let exclude_dirs_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("如 $Recycle.Bin, node_modules, .git");
            state.set_value(exclude_dirs_text, window, cx);
            state
        });
        let exclude_exts_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("如 tmp, log");
            state.set_value(exclude_exts_text, window, cx);
            state
        });

        // 拦截关闭按钮转为异步隐藏复用，避免重复销毁窗口触发 Win32 OLE 注销警告
        window.on_window_should_close(cx, |window, _| {
            if let Some(h) = extract_native_hwnd(window) {
                let _ = platform_win::hide_window(h);
            }
            false
        });

        let backend_status = engine.backend_status();
        Self {
            engine,
            sys_handle,
            limit_input,
            everything_path_input,
            index_dirs_input,
            exclude_dirs_input,
            exclude_exts_input,
            backend_mode: cfg.search.file_search_backend,
            backend_status,
            recorded_hotkey: cfg.hotkeys.quick_bar,
            recording: false,
            recorder_hint: None,
            recorder_focus: cx.focus_handle(),
            held_modifier: None,
            modifier_interrupted: false,
            last_modifier_tap: None,
            status_msg: None,
        }
    }

    fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = true;
        self.held_modifier = None;
        self.modifier_interrupted = false;
        self.last_modifier_tap = None;
        self.recorder_hint = Some("请按下组合键，或连续按两次 Ctrl / Alt / Shift（Esc 取消）".into());
        self.recorder_focus.focus(window, cx);
        cx.notify();
    }

    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = false;
        self.held_modifier = None;
        self.last_modifier_tap = None;
        self.recorder_hint = None;
        cx.notify();
    }

    /// 录制态消费按键按下事件（处理组合键与 Esc 取消）
    fn handle_record_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.recording || event.is_held {
            return;
        }
        let ks = &event.keystroke;
        if ks.key == "escape" && ks.modifiers == Modifiers::none() {
            self.cancel_recording(cx);
            return;
        }

        // 一旦有主键按下，立即打断“纯双击修饰键”计数
        self.modifier_interrupted = true;
        self.last_modifier_tap = None;

        let Some(key_label) = normalize_recorded_key(&ks.key) else {
            return;
        };
        let is_fn_key = key_label.starts_with('F') && key_label.len() >= 2;
        if !is_fn_key && ks.modifiers == Modifiers::none() {
            self.recorder_hint = Some("请搭配 Ctrl / Alt / Shift / Win，或双击修饰键".into());
            cx.notify();
            return;
        }

        let mut parts = Vec::new();
        if ks.modifiers.control {
            parts.push("Ctrl");
        }
        if ks.modifiers.alt {
            parts.push("Alt");
        }
        if ks.modifiers.shift {
            parts.push("Shift");
        }
        if ks.modifiers.platform {
            parts.push("Win");
        }
        parts.push(key_label.as_str());
        let formatted = parts.join("+");

        if parse_hotkey_binding(&formatted).is_ok() {
            self.recorded_hotkey = formatted;
            self.recording = false;
            self.recorder_hint = None;
            self.status_msg = Some("已录制新快捷键，点击“保存设置”后立即生效".into());
            cx.notify();
        }
    }

    /// 录制态消费修饰键变化事件（识别连续两次 Ctrl / Alt / Shift）
    fn handle_record_modifiers(&mut self, event: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        if !self.recording {
            return;
        }
        let m = event.modifiers;
        let active_count = [m.control, m.alt, m.shift, m.platform]
            .into_iter()
            .filter(|&v| v)
            .count();

        if active_count == 1 && !m.platform {
            let single = if m.control {
                DoubleTapModifier::Ctrl
            } else if m.alt {
                DoubleTapModifier::Alt
            } else {
                DoubleTapModifier::Shift
            };
            self.held_modifier = Some(single);
            self.modifier_interrupted = false;
        } else if active_count == 0 {
            if let Some(released) = self.held_modifier.take() {
                if !self.modifier_interrupted {
                    let now = Instant::now();
                    if let Some((prev, at)) = self.last_modifier_tap {
                        if prev == released
                            && now.duration_since(at) <= Duration::from_millis(RECORDER_DOUBLE_TAP_MS)
                        {
                            self.recorded_hotkey = released.display_name().to_string();
                            self.recording = false;
                            self.last_modifier_tap = None;
                            self.recorder_hint = None;
                            self.status_msg =
                                Some("已录制双击修饰键，点击“保存设置”后立即生效".into());
                            cx.notify();
                            return;
                        }
                    }
                    self.last_modifier_tap = Some((released, now));
                    self.recorder_hint = Some(
                        format!("再按一次 {} 确认 {}", released.display_name().split('+').next().unwrap_or(""), released.display_name()).into(),
                    );
                    cx.notify();
                }
            }
        } else {
            self.held_modifier = None;
        }
    }
}

impl SettingsView {
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let limit_raw = self.limit_input.read(cx).value().trim().to_string();
        let Ok(limit) = limit_raw.parse::<usize>() else {
            self.status_msg = Some("快搜条数上限必须为正整数".into());
            cx.notify();
            return;
        };
        if limit == 0 || limit > 100 {
            self.status_msg = Some("快搜条数上限建议在 1 ~ 100 之间".into());
            cx.notify();
            return;
        }
        if let Err(err) = parse_hotkey_binding(&self.recorded_hotkey) {
            self.status_msg = Some(format!("快捷键格式无效: {err}").into());
            cx.notify();
            return;
        }

        let mut next = self.engine.config_snapshot();
        next.search.file_search_backend = self.backend_mode;
        next.search.everything_exe_path = self.everything_path_input.read(cx).value().trim().to_string();
        next.search.quick_limit = limit;
        next.search.index_dirs = split_list(&self.index_dirs_input.read(cx).value(), &[';', '\n']);
        next.search.exclude_dirs = split_list(&self.exclude_dirs_input.read(cx).value(), &[',', ';']);
        next.search.exclude_extensions =
            split_list(&self.exclude_exts_input.read(cx).value(), &[',', ';']);
        next.hotkeys.quick_bar = self.recorded_hotkey.clone();

        if let Err(err) = self.engine.update_config(next) {
            self.status_msg = Some(format!("保存配置失败: {err}").into());
            cx.notify();
            return;
        }
        self.backend_status = self.engine.backend_status();
        if let Err(err) = self.sys_handle.update_quick_bar_hotkey(&self.recorded_hotkey) {
            self.status_msg = Some(format!("配置已保存，但热更新快捷键失败: {err}").into());
        } else {
            self.status_msg =
                Some(format!("设置已保存（快捷键 {} 与引擎配置已生效）", self.recorded_hotkey).into());
        }
        cx.notify();
    }

    fn refresh_index_stats(&mut self, cx: &mut Context<Self>) {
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

    /// 异步执行后台服务启停/提权操作，杜绝在 `on_click` 同步调用 `ShellExecuteW` 或 `sleep` 触发 GPUI 窗口重入报错
    fn run_backend_action(
        &mut self,
        pending_msg: &'static str,
        success_msg: &'static str,
        action: impl FnOnce(Arc<LauncherEngine>) -> anyhow::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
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
                view.status_msg = Some(match res {
                    Ok(()) => success_msg.into(),
                    Err(err) => format!("{err}").into(),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

fn split_list(raw: &str, seps: &[char]) -> Vec<String> {
    raw.split(seps)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 将 GPUI `Keystroke::key` 规范化为配置展示名称
fn normalize_recorded_key(key: &str) -> Option<String> {
    let lower = key.trim().to_ascii_lowercase();
    let label = match lower.as_str() {
        "space" | " " => "Space".to_string(),
        "tab" => "Tab".to_string(),
        "enter" => "Enter".to_string(),
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => k.to_ascii_uppercase(),
        k if k.starts_with('f') && k[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => {
            k.to_ascii_uppercase()
        }
        _ => return None,
    };
    Some(label)
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paths = self.engine.paths();
        let mode_label = if paths.is_portable {
            "便携模式 (Portable)"
        } else {
            "标准安装模式 (Standard)"
        };
        let is_recording = self.recording;
        let current_mode = self.backend_mode;
        let ev_label = if self.backend_status.everything.running && self.backend_status.everything.db_loaded {
            "Everything：在线就绪"
        } else if self.backend_status.everything.running {
            "Everything：数据库加载中"
        } else {
            "Everything：未运行"
        };
        let builtin_label = match &self.backend_status.builtin {
            Some(s) if s.ready && s.used_ntfs => {
                format!("内置索引：NTFS 全盘（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
            }
            Some(s) if s.ready => {
                format!("内置索引：普通全盘（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
            }
            Some(_) => "内置索引：构建中...".to_string(),
            None => "内置索引：未启动".to_string(),
        };
        let idx_status_label = format!(
            "当前生效：{} | {} | {}",
            self.backend_status.active_name, ev_label, builtin_label
        );

        v_flex()
            .id("settings-scroll-body")
            .size_full()
            .p_5()
            .gap_4()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(div().text_lg().font_semibold().child("QuickUp 偏好设置"))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child("快搜框最大展示条数"))
                    .child(Input::new(&self.limit_input).small()),
            )
            // 交互式快捷键录制器：聚焦容器接收 KeyDown 与 ModifiersChanged
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child("全局唤醒快捷键（支持组合键或连续两次 Ctrl / Alt / Shift）"))
                    .child(
                        h_flex()
                            .id("hotkey-recorder")
                            .track_focus(&self.recorder_focus)
                            .on_key_down(cx.listener(|this, ev, _, cx| {
                                this.handle_record_key_down(ev, cx);
                            }))
                            .on_modifiers_changed(cx.listener(|this, ev, _, cx| {
                                this.handle_record_modifiers(ev, cx);
                            }))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_recording(window, cx);
                            }))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if is_recording {
                                cx.theme().primary
                            } else {
                                cx.theme().border
                            })
                            .bg(if is_recording {
                                cx.theme().accent
                            } else {
                                cx.theme().secondary
                            })
                            .justify_between()
                            .items_center()
                            .cursor_pointer()
                            .child(div().text_sm().font_medium().child(if is_recording {
                                "等待按键输入...".to_string()
                            } else {
                                self.recorded_hotkey.clone()
                            }))
                            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(
                                if is_recording { "Esc 取消" } else { "点击录制" },
                            )),
                    )
                    .children(self.recorder_hint.clone().map(|hint| {
                        div().text_xs().text_color(cx.theme().primary).child(hint)
                    })),
            )
            // 文件索引服务管理与规则配置区
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(div().text_sm().font_semibold().child("文件搜索引擎（Everything 优先 + 内置索引兜底）"))
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(
                                [
                                    FileSearchBackendMode::Auto,
                                    FileSearchBackendMode::EverythingOnly,
                                    FileSearchBackendMode::BuiltinOnly,
                                ]
                                .into_iter()
                                .map(|mode| {
                                    let btn = Button::new(("backend-mode", mode as usize))
                                        .small()
                                        .label(mode.label())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.backend_mode = mode;
                                            cx.notify();
                                        }));
                                    if mode == current_mode {
                                        btn.primary()
                                    } else {
                                        btn
                                    }
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(idx_status_label),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new("launch-everything-btn")
                                    .small()
                                    .primary()
                                    .label("启动 Everything")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_backend_action(
                                            "正在后台启动 Everything...",
                                            "已启动 Everything 并刷新状态",
                                            |eng| eng.try_launch_everything(),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("launch-index-normal")
                                    .small()
                                    .label("启动/重启内置索引")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_backend_action(
                                            "正在静默重启内置全盘索引服务...",
                                            "已无黑框启动内置全盘索引服务（稍候点“刷新状态”查看进度）",
                                            |eng| eng.try_launch_index_service(),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("launch-ntfs-admin")
                                    .small()
                                    .label("管理员启动 NTFS")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_backend_action(
                                            "正在请求 UAC 管理员权限...",
                                            "已无黑框启动全盘 NTFS 索引服务",
                                            |eng| eng.try_launch_index_service_elevated(),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("rebuild-index-now")
                                    .small()
                                    .label("重建内置索引")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_backend_action(
                                            "正在触发内置索引重建...",
                                            "已触发后台流式重建索引",
                                            |eng| eng.trigger_index_rebuild(),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("refresh-index-status")
                                    .small()
                                    .label("刷新状态")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_index_stats(cx);
                                    })),
                            ),
                    )
                    .child(div().text_xs().child("Everything.exe 路径（留空自动探测）"))
                    .child(Input::new(&self.everything_path_input).small())
                    .child(div().text_xs().child("自定义扫描目录（普通权限目录模式生效，分号分隔）"))
                    .child(Input::new(&self.index_dirs_input).small())
                    .child(div().text_xs().child("排除目录关键词（逗号分隔）"))
                    .child(Input::new(&self.exclude_dirs_input).small())
                    .child(div().text_xs().child("排除文件后缀（逗号分隔）"))
                    .child(Input::new(&self.exclude_exts_input).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("运行模式: {mode_label}"))
                    .child(format!("配置文件: {}", paths.config_file().display()))
                    .child(format!("业务数据库: {}", paths.database_file().display()))
                    .child(format!("日志目录: {}", paths.logs_dir().display())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-settings")
                            .primary()
                            .label("保存设置")
                            .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
                    )
                    .child(
                        Button::new("open-config-dir")
                            .label("打开配置目录")
                            .on_click(cx.listener(|this, _, _, _| {
                                let _ = platform_win::open_with_default_app(
                                    &this.engine.paths().config_dir,
                                );
                            })),
                    ),
            )
            .children(self.status_msg.clone().map(|msg| {
                div().text_xs().text_color(cx.theme().primary).child(msg)
            }))
            .overflow_y_scrollbar()
    }
}
