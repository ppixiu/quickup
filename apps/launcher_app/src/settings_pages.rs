//! 设置窗口右侧各分页可视化配置控件
//!
//! 用步进器、可视化开关、冲突告警横幅、选择卡片、原生目录/文件选择器和标签芯片替代原始纯文本输入。

use crate::icons::render_keycap;
use crate::settings_window::SettingsView;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use launcher_core::config::FileSearchBackendMode;
use std::path::Path;

/// 统一卡片容器样式
fn setting_card(cx: &App) -> Div {
    v_flex()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(cx.theme().secondary.opacity(0.22))
        .border_1()
        .border_color(cx.theme().border)
}

/// 渲染现代桌面风格开关行
fn render_toggle_row(
    id: &'static str,
    title: &'static str,
    desc: &'static str,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    h_flex()
        .id(id)
        .px_3()
        .py_2p5()
        .rounded_md()
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .justify_between()
        .items_center()
        .cursor_pointer()
        .hover(|s| s.bg(cx.theme().secondary.opacity(0.35)))
        .on_click(cx.listener(move |this, _, _, cx| {
            on_toggle(this, cx);
            cx.notify();
        }))
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_sm().font_medium().child(title))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(desc)),
        )
        // 胶囊开关轨道与圆点
        .child(
            h_flex()
                .w(px(38.))
                .h(px(22.))
                .p(px(2.))
                .rounded_full()
                .items_center()
                .justify_end()
                .when(!checked, |d| d.justify_start())
                .bg(if checked { cx.theme().primary } else { cx.theme().border })
                .child(div().size(px(16.)).rounded_full().bg(rgb(0xffffff))),
        )
        .into_any_element()
}

/// 分页 1：常规与全局唤醒快捷键
pub(crate) fn render_general_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let limit = view.quick_limit;
    let is_recording = view.recording;
    let conflict_msg = view.hotkey_conflict.message(&view.recorded_hotkey);

    v_flex()
        .gap_4()
        // 1. 快搜条数步进器 + 快捷预设
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("快搜框结果展示条数"))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .flex_wrap()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(Button::new("limit-dec").small().label("−").on_click(cx.listener(|this, _, _, cx| {
                                    this.quick_limit = this.quick_limit.saturating_sub(1).max(1);
                                    cx.notify();
                                })))
                                .child(
                                    div()
                                        .w(px(48.))
                                        .py_1()
                                        .rounded_md()
                                        .bg(cx.theme().background)
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .text_sm()
                                        .font_semibold()
                                        .text_center()
                                        .child(limit.to_string()),
                                )
                                .child(Button::new("limit-inc").small().label("+").on_click(cx.listener(|this, _, _, cx| {
                                    this.quick_limit = (this.quick_limit + 1).min(50);
                                    cx.notify();
                                }))),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("快捷预设："))
                                .children([8usize, 12, 16, 20, 30].into_iter().map(|n| {
                                    let btn = Button::new(("limit-preset", n))
                                        .small()
                                        .label(format!("{n} 条"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.quick_limit = n;
                                            cx.notify();
                                        }));
                                    if limit == n { btn.primary() } else { btn }
                                })),
                        ),
                ),
        )
        // 2. 启动与检索行为开关
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("启动与检索行为"))
                .child(render_toggle_row(
                    "toggle-silent-tray",
                    "启动时静默驻留托盘",
                    "开启后启动软件不自动弹出快搜框，仅在按下唤醒快捷键时显示",
                    view.silent_tray_start,
                    |this, _| this.silent_tray_start = !this.silent_tray_start,
                    cx,
                ))
                .child(render_toggle_row(
                    "toggle-enable-pinyin",
                    "启用中文拼音与首字母检索",
                    "支持输入 wx / weixin 匹配「微信」以及全盘中文文件名拼音搜索",
                    view.enable_pinyin,
                    |this, _| this.enable_pinyin = !this.enable_pinyin,
                    cx,
                )),
        )
        // 3. 全局唤醒快捷键防误触录制器 + 冲突告警 + 常用预设
        .child(render_hotkey_card(view, is_recording, conflict_msg, cx))
        .into_any_element()
}

/// 全局唤醒快捷键防误触录制卡片（内置系统全局冲突告警与常用预设一键探测）
fn render_hotkey_card(
    view: &SettingsView,
    is_recording: bool,
    conflict_msg: Option<String>,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let has_conflict = conflict_msg.is_some();
    let current_hk = view.recorded_hotkey.clone();
    let border_col: Hsla = if is_recording {
        cx.theme().primary
    } else if has_conflict {
        rgb(0xef4444).into()
    } else {
        cx.theme().border
    };

    setting_card(cx)
        .child(div().text_sm().font_semibold().child("全局唤醒快捷键"))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("录制时会自动暂停当前热键并拦截系统/第三方全局快捷键避免误触发，录制后即时检测冲突。"),
        )
        .child(
            h_flex()
                .id("hotkey-recorder")
                .on_click(cx.listener(|this, _, _, cx| this.start_recording(cx)))
                .px_3p5()
                .py_2p5()
                .rounded_md()
                .border_1()
                .border_color(border_col)
                .bg(if is_recording { cx.theme().accent } else { cx.theme().background })
                .justify_between()
                .items_center()
                .cursor_pointer()
                .child(if is_recording {
                    div()
                        .text_sm()
                        .font_medium()
                        .text_color(cx.theme().primary)
                        .child("正在监听按键（支持组合键或双击 Ctrl/Alt/Shift）...")
                        .into_any_element()
                } else {
                    render_keycap(&current_hk, cx)
                })
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(
                    if is_recording { "按 Esc 或再次点击取消" } else { "点击开始录制" },
                )),
        )
        .children(view.recorder_hint.clone().map(|hint| {
            div().text_xs().text_color(cx.theme().primary).child(hint)
        }))
        // 冲突警示横幅（红/琥珀色）或可用确认（绿色）
        .children(conflict_msg.map(|msg| {
            h_flex()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(hsla(0.0, 0.84, 0.60, 0.12))
                .border_1()
                .border_color(hsla(0.0, 0.84, 0.60, 0.4))
                .text_xs()
                .text_color(rgb(0xef4444))
                .child(format!("⚠ {msg}"))
        }))
        .children((!has_conflict && !is_recording && view.hotkey_verified_clean).then(|| {
            h_flex()
                .px_3()
                .py_1p5()
                .rounded_md()
                .bg(hsla(0.42, 0.72, 0.45, 0.12))
                .border_1()
                .border_color(hsla(0.42, 0.72, 0.45, 0.35))
                .text_xs()
                .text_color(rgb(0x10b981))
                .child(format!("✓ 快捷键 {current_hk} 已通过系统全局冲突检测，可正常使用"))
        }))
        // 常用推荐快捷键一键选择（自动探测冲突）
        .child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .items_center()
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("推荐预设："))
                .children(["Ctrl+Ctrl", "Alt+Space", "Ctrl+Shift+A", "Alt+Alt"].into_iter().enumerate().map(|(i, preset)| {
                    let active = current_hk.eq_ignore_ascii_case(preset);
                    let btn = Button::new(("hk-preset", i))
                        .small()
                        .label(preset)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_preset_hotkey(preset, cx);
                        }));
                    if active { btn.primary() } else { btn }
                })),
        )
        .into_any_element()
}

/// 分页 2：文件搜索引擎（状态监测、可视化路由卡片、启停运维与原生路径浏览）
pub(crate) fn render_engine_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let current_mode = view.backend_mode;
    let ev_online = view.backend_status.everything.running && view.backend_status.everything.db_loaded;
    let ev_label = if ev_online {
        "Everything：在线就绪"
    } else if view.backend_status.everything.running {
        "Everything：数据库加载中"
    } else {
        "Everything：未运行"
    };
    let builtin_label = if let Some(s) = &view.backend_status.service_builtin {
        if s.used_ntfs {
            format!("独立 NTFS 服务（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
        } else {
            format!("独立索引服务（{} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
        }
    } else if let Some(s) = &view.backend_status.local_builtin {
        format!("进程内快照索引（{} 项 / {} 卷，每 10 分钟静默刷新）", s.total_entries, s.indexed_volumes)
    } else {
        "内置索引：已让位于外置引擎或初始化中".to_string()
    };
    let is_offline = view.backend_status.active_name.contains("未");
    let ev_path_val = view.everything_path_input.read(cx).value().trim().to_string();
    let (ev_path_badge, ev_path_color): (&str, Hsla) = if ev_path_val.is_empty() {
        ("自动探测模式", cx.theme().muted_foreground)
    } else if Path::new(&ev_path_val).exists() {
        ("路径有效", rgb(0x10b981).into())
    } else {
        ("文件不存在", rgb(0xf59e0b).into())
    };

    let mode_cards = [
        (FileSearchBackendMode::Auto, "自动路由（推荐）", "Everything 在线时优先直连，未运行自动无缝回落内置全盘索引"),
        (FileSearchBackendMode::EverythingOnly, "仅 Everything", "始终通过 Everything 检索，释放全部内置索引内存"),
        (FileSearchBackendMode::BuiltinOnly, "仅内置索引", "不依赖第三方软件，开箱秒载快照并支持中文文件拼音"),
    ];

    v_flex()
        .gap_4()
        .child(
            setting_card(cx)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(div().size(px(8.)).rounded_full().bg(if is_offline { rgb(0xf59e0b) } else { rgb(0x10b981) }))
                                .child(div().text_sm().font_semibold().child(format!("当前生效：{}", view.backend_status.active_name))),
                        )
                        .child(Button::new("refresh-index-status").small().label("刷新状态").on_click(cx.listener(|this, _, _, cx| this.refresh_index_stats(cx)))),
                )
                .child(v_flex().gap_1().text_xs().text_color(cx.theme().muted_foreground).child(ev_label).child(builtin_label)),
        )
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("文件搜索路由策略"))
                .child(
                    v_flex().gap_2().children(mode_cards.into_iter().map(|(mode, title, desc)| {
                        let active = mode == current_mode;
                        h_flex()
                            .id(("mode-card", mode as usize))
                            .px_3()
                            .py_2p5()
                            .gap_2p5()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .bg(if active { cx.theme().accent } else { cx.theme().background })
                            .border_1()
                            .border_color(if active { cx.theme().primary } else { cx.theme().border })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.backend_mode = mode;
                                cx.notify();
                            }))
                            .child(div().size(px(10.)).rounded_full().border_2().border_color(if active { cx.theme().primary } else { cx.theme().muted_foreground }).bg(if active { cx.theme().primary } else { cx.theme().transparent }))
                            .child(v_flex().gap_0p5().child(div().text_sm().font_medium().child(title)).child(div().text_xs().text_color(cx.theme().muted_foreground).child(desc)))
                    })),
                ),
        )
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("服务控制与 Everything 路径"))
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(Button::new("launch-everything-btn").small().primary().label("启动 Everything").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在后台启动 Everything...", "已启动 Everything 并刷新状态", |eng| eng.try_launch_everything(), cx);
                        })))
                        .child(Button::new("launch-index-normal").small().label("重启内置服务").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在静默重启内置全盘索引服务...", "已静默启动内置索引服务", |eng| eng.try_launch_index_service(), cx);
                        })))
                        .child(Button::new("launch-ntfs-admin").small().label("管理员启动 NTFS").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在请求 UAC 管理员权限...", "已静默启动全盘 NTFS 索引服务", |eng| eng.try_launch_index_service_elevated(), cx);
                        })))
                        .child(Button::new("rebuild-index-now").small().label("重建内置索引").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在触发内置索引重建...", "已触发后台流式重建索引", |eng| eng.trigger_index_rebuild(), cx);
                        }))),
                )
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("Everything.exe 路径"))
                                .child(div().text_xs().text_color(ev_path_color).child(ev_path_badge)),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(div().flex_1().child(Input::new(&view.everything_path_input).small()))
                                .child(Button::new("browse-ev").small().label("浏览...").on_click(cx.listener(|this, _, window, cx| this.browse_everything_exe(window, cx))))
                                .child(Button::new("detect-ev").small().label("自动探测").on_click(cx.listener(|this, _, window, cx| this.auto_detect_everything(window, cx)))),
                        ),
                ),
        )
        .into_any_element()
}

/// 渲染可点击 × 删除的标签芯片
fn render_removable_chip(
    id: (&'static str, usize),
    label: String,
    on_remove: impl Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    h_flex()
        .id(id)
        .px_2p5()
        .py_1()
        .gap_1p5()
        .rounded_full()
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .items_center()
        .text_xs()
        .child(div().text_color(cx.theme().foreground).child(label))
        .child(
            div()
                .cursor_pointer()
                .text_color(cx.theme().muted_foreground)
                .hover(|s| s.text_color(rgb(0xef4444)))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    on_remove(this, cx);
                    cx.notify();
                }))
                .child("×"),
        )
        .into_any_element()
}

/// 分页 3：索引扫描范围与排除规则（原生文件夹选择器 + 可视化标签芯片）
pub(crate) fn render_rules_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let dir_suggestions = ["node_modules", ".git", "target", "dist", ".venv", ".idea"];
    let ext_suggestions = ["tmp", "log", "bak", "cache", "pdb"];

    v_flex()
        .gap_4()
        // 1. 自定义扫描目录列表 + 原生目录选择按钮
        .child(
            setting_card(cx)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_sm().font_semibold().child("自定义扫描目录"))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(Button::new("add-index-dir").small().primary().label("添加目录...").on_click(cx.listener(|this, _, _, cx| this.browse_add_index_dir(cx))))
                                .children((!view.index_dirs.is_empty()).then(|| {
                                    Button::new("clear-index-dirs").small().label("恢复全盘自动扫描").on_click(cx.listener(|this, _, _, cx| {
                                        this.index_dirs.clear();
                                        cx.notify();
                                    }))
                                })),
                        ),
                )
                .child(if view.index_dirs.is_empty() {
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(cx.theme().background)
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("当前未限制目录，内置索引会自动扫描本机全部固定磁盘（C: / D: / E: ...）。")
                        .into_any_element()
                } else {
                    v_flex()
                        .gap_1p5()
                        .children(view.index_dirs.iter().enumerate().map(|(i, dir)| {
                            h_flex()
                                .px_3()
                                .py_1p5()
                                .rounded_md()
                                .bg(cx.theme().background)
                                .border_1()
                                .border_color(cx.theme().border)
                                .justify_between()
                                .items_center()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .min_w_0()
                                        .child(Icon::new(IconName::Folder).size(px(14.)).text_color(rgb(0xf59e0b)))
                                        .child(div().text_xs().truncate().child(dir.clone())),
                                )
                                .child(Button::new(("rm-dir", i)).small().label("移除").on_click(cx.listener(move |this, _, _, cx| {
                                    if i < this.index_dirs.len() {
                                        this.index_dirs.remove(i);
                                        cx.notify();
                                    }
                                })))
                        }))
                        .into_any_element()
                }),
        )
        // 2. 排除目录关键词标签芯片
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("排除目录关键词"))
                .child(
                    h_flex().gap_1p5().flex_wrap().children(view.exclude_dirs.iter().enumerate().map(|(i, tag)| {
                        render_removable_chip(("ex-dir", i), tag.clone(), move |this, _| {
                            if i < this.exclude_dirs.len() { this.exclude_dirs.remove(i); }
                        }, cx)
                    })),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(div().flex_1().child(Input::new(&view.new_exclude_dir_input).small()))
                        .child(Button::new("btn-add-ex-dir").small().label("添加").on_click(cx.listener(|this, _, window, cx| this.add_exclude_dir_from_input(window, cx)))),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .items_center()
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child("快速添加："))
                        .children(dir_suggestions.into_iter().enumerate().filter(|(_, s)| !view.exclude_dirs.iter().any(|d| d.eq_ignore_ascii_case(s))).map(|(i, s)| {
                            Button::new(("sug-dir", i)).small().label(format!("+ {s}")).on_click(cx.listener(move |this, _, _, cx| this.add_exclude_dir_tag(s, cx)))
                        })),
                ),
        )
        // 3. 排除文件后缀标签芯片
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("排除文件后缀"))
                .child(
                    h_flex().gap_1p5().flex_wrap().children(view.exclude_exts.iter().enumerate().map(|(i, tag)| {
                        render_removable_chip(("ex-ext", i), format!(".{tag}"), move |this, _| {
                            if i < this.exclude_exts.len() { this.exclude_exts.remove(i); }
                        }, cx)
                    })),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(div().flex_1().child(Input::new(&view.new_exclude_ext_input).small()))
                        .child(Button::new("btn-add-ex-ext").small().label("添加").on_click(cx.listener(|this, _, window, cx| this.add_exclude_ext_from_input(window, cx)))),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .items_center()
                        .child(div().text_xs().text_color(cx.theme().muted_foreground).child("快速添加："))
                        .children(ext_suggestions.into_iter().enumerate().filter(|(_, s)| !view.exclude_exts.iter().any(|e| e == s)).map(|(i, s)| {
                            Button::new(("sug-ext", i)).small().label(format!("+ .{s}")).on_click(cx.listener(move |this, _, _, cx| this.add_exclude_ext_tag(s, cx)))
                        })),
                ),
        )
        .into_any_element()
}

/// 分页 4：运行模式与本地存储路径（支持一键打开各目录）
pub(crate) fn render_storage_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let paths = view.engine.paths();
    let mode_label = if paths.is_portable {
        "便携模式 (Portable)"
    } else {
        "标准安装模式 (Standard)"
    };

    let path_row = |id: &'static str,
                    label: &'static str,
                    display_path: String,
                    open_target: std::path::PathBuf,
                    cx: &mut Context<SettingsView>| {
        h_flex()
            .px_3()
            .py_2p5()
            .gap_3()
            .rounded_md()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .justify_between()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_xs().font_medium().child(label))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(display_path),
                    ),
            )
            .child(
                Button::new(id)
                    .small()
                    .label("打开目录")
                    .on_click(move |_, _, cx| {
                        let target = open_target.clone();
                        cx.background_executor()
                            .spawn(async move {
                                let _ = platform_win::open_with_default_app(&target);
                            })
                            .detach();
                    }),
            )
    };

    let cfg_dir = paths.config_dir.clone();
    let data_dir = paths.data_dir.clone();
    let logs_dir = paths.logs_dir();

    v_flex()
        .gap_4()
        .child(
            setting_card(cx)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(px(15.))
                                        .text_color(cx.theme().primary),
                                )
                                .child(div().text_sm().font_semibold().child("数据与日志存储位置")),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(cx.theme().background)
                                .border_1()
                                .border_color(cx.theme().border)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(mode_label),
                        ),
                )
                .child(path_row("open-cfg-row", "配置文件 (config.toml)", paths.config_file().display().to_string(), cfg_dir, cx))
                .child(path_row("open-db-row", "业务数据库 (quickup.db)", paths.database_file().display().to_string(), data_dir, cx))
                .child(path_row("open-log-row", "运行日志目录 (logs/)", logs_dir.display().to_string(), logs_dir, cx)),
        )
        .into_any_element()
}
