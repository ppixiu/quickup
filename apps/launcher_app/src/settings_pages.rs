//! 设置窗口右侧各分页可视化配置控件
//!
//! 提供步进器、可视化开关、冲突告警横幅、本机盘符检测勾选、五模式排除规则芯片与右键菜单配置。

use crate::icons::render_keycap;
use crate::settings_window::SettingsView;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use launcher_core::config::{AccentPreset, ThemePreference};
use gpui_kit::*;

fn setting_card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(cx.theme().secondary.opacity(0.22))
        .border_1()
        .border_color(cx.theme().border)
}

fn render_toggle_row(
    id: impl Into<ElementId>,
    title: &'static str,
    desc: &'static str,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsView, &mut Context<SettingsView>) + 'static,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .gap_3()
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
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().font_medium().child(title))
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(desc)),
        )
        .child(
            h_flex()
                .flex_shrink_0()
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

/// 分页 1：常规、快捷键与右键菜单操作项配置
pub(crate) fn render_general_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let limit = view.quick_limit;
    let is_recording = view.recording;
    let conflict_msg = view.hotkey_conflict.message(&view.recorded_hotkey);
    let action_defs = view.engine.all_context_action_defs();

    v_flex()
        .gap_4()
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
                                .child(div().w(px(48.)).py_1().rounded_md().bg(cx.theme().background).border_1().border_color(cx.theme().border).text_sm().font_semibold().text_center().child(limit.to_string()))
                                .child(Button::new("limit-inc").small().label("+").on_click(cx.listener(|this, _, _, cx| {
                                    this.quick_limit = (this.quick_limit + 1).min(50);
                                    cx.notify();
                                }))),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("预设："))
                                .children([8usize, 12, 16, 20, 30].into_iter().map(|n| {
                                    let btn = Button::new(("limit-preset", n)).small().label(format!("{n}")).on_click(cx.listener(move |this, _, _, cx| {
                                        this.quick_limit = n;
                                        cx.notify();
                                    }));
                                    if limit == n { btn.primary() } else { btn }
                                })),
                        ),
                ),
        )
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("启动与检索行为"))
                .child(render_toggle_row("toggle-auto-start", "开机自动启动 QuickUp", "登录 Windows 时自动在后台启动（写入当前用户启动项，无需管理员权限）", view.auto_start, |this, _| this.auto_start = !this.auto_start, cx))
                .child(render_toggle_row("toggle-silent-tray", "启动时静默驻留托盘", "开启后启动不自动弹出快搜框，仅按快捷键唤起", view.silent_tray_start, |this, _| this.silent_tray_start = !this.silent_tray_start, cx))
                .child(render_toggle_row("toggle-enable-pinyin", "启用中文拼音与首字母检索", "支持应用与全盘中文文件的全拼/首字母检索（如 wx → 微信）", view.enable_pinyin, |this, _| this.enable_pinyin = !this.enable_pinyin, cx)),
        )
        .child(render_hotkey_card(view, is_recording, conflict_msg, cx))
        // 解耦右键菜单可配置开关卡片
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("右键快捷菜单项（支持按需启停）"))
                .children(action_defs.into_iter().enumerate().map(|(i, def)| {
                    let enabled = !view.disabled_actions.iter().any(|d| d == def.id);
                    let id_str = def.id;
                    render_toggle_row(
                        ("ctx-act", i),
                        def.label,
                        def.description,
                        enabled,
                        move |this, cx| this.toggle_context_action(id_str, cx),
                        cx,
                    )
                })),
        )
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
                .child("录制时自动暂停自身热键并拦截系统/第三方全局快捷键防止误触，录制完成即时检测冲突。"),
        )
        .child(
            h_flex()
                .id("hotkey-recorder")
                .w_full()
                .min_w_0()
                .gap_2()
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
                    div().flex_1().min_w_0().text_sm().font_medium().text_color(cx.theme().primary).truncate().child("正在监听按键（支持组合键或双击 Ctrl/Alt/Shift）...").into_any_element()
                } else {
                    render_keycap(&current_hk, cx)
                })
                .child(div().flex_shrink_0().text_xs().text_color(cx.theme().muted_foreground).child(
                    if is_recording { "按 Esc 或再次点击取消" } else { "点击开始录制" },
                )),
        )
        .children(view.recorder_hint.clone().map(|hint| div().text_xs().text_color(cx.theme().primary).child(hint)))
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
        .child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .items_center()
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("推荐预设："))
                .children(["Ctrl+Ctrl", "Alt+Space", "Ctrl+Shift+A", "Alt+Alt"].into_iter().enumerate().map(|(i, preset)| {
                    let active = current_hk.eq_ignore_ascii_case(preset);
                    let btn = Button::new(("hk-preset", i)).small().label(preset).on_click(cx.listener(move |this, _, _, cx| this.select_preset_hotkey(preset, cx)));
                    if active { btn.primary() } else { btn }
                })),
        )
        .into_any_element()
}

/// 分页 2：自研索引盘符勾选、C 盘策略、自定义目录与独立 NTFS 服务运维
pub(crate) fn render_index_scope_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let status_detail = if let Some(s) = &view.backend_status.service_builtin {
        if s.used_ntfs {
            format!("独立 NTFS 实时服务运行中（已索引 {} 项 / {} 卷，UI 进程零索引内存占用）", s.total_entries, s.indexed_volumes)
        } else {
            format!("独立索引服务运行中（已索引 {} 项 / {} 卷）", s.total_entries, s.indexed_volumes)
        }
    } else if let Some(s) = &view.backend_status.local_builtin {
        format!("进程内自研索引就绪（已索引 {} 项 / {} 卷，已启用原生中文拼音）", s.total_entries, s.indexed_volumes)
    } else {
        "自研索引初始化中，请稍候片刻...".to_string()
    };

    let c_checked = view
        .index_scope
        .indexed_drives
        .iter()
        .any(|d| d.eq_ignore_ascii_case("C:"));

    v_flex()
        .gap_4()
        // 1. 自研索引服务状态与运维卡片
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
                                .child(div().size(px(8.)).rounded_full().bg(rgb(0x10b981)))
                                .child(div().text_sm().font_semibold().child(format!("自研引擎：{}", view.backend_status.active_name))),
                        )
                        .child(Button::new("refresh-index-status").small().label("刷新状态").on_click(cx.listener(|this, _, _, cx| this.refresh_index_stats(cx)))),
                )
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(status_detail))
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(Button::new("launch-ntfs-admin").small().primary().label("管理员启动 NTFS 实时服务").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在请求 UAC 启动 NTFS 实时索引服务...", "已启动独立 NTFS 实时服务（毫秒级增量同步）", |eng| eng.try_launch_index_service_elevated(), cx);
                        })))
                        .child(Button::new("launch-index-normal").small().label("重启独立索引服务").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在静默重启独立索引服务...", "已静默启动独立索引服务", |eng| eng.try_launch_index_service(), cx);
                        })))
                        .child(Button::new("rebuild-index-now").small().label("立即重建索引").on_click(cx.listener(|this, _, _, cx| {
                            this.run_backend_action("正在触发逐卷重建索引...", "已触发后台逐卷重建索引", |eng| eng.trigger_index_rebuild(), cx);
                        }))),
                ),
        )
        // 2. 本机逻辑盘符检测与勾选卡片
        .child(
            setting_card(cx)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_sm().font_semibold().child("本地磁盘索引范围（勾选即启用）"))
                        .child(Button::new("redetect-drives").small().label("重新检测盘符").on_click(cx.listener(|this, _, _, cx| this.redetect_drives(cx)))),
                )
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("默认仅开启 C 盘常规高价值目录（低内存秒开），需要检索其他盘文件请直接勾选对应盘符并保存。"))
                .children(view.detected_drives.iter().enumerate().map(|(i, info)| {
                    let enabled = view.index_scope.indexed_drives.iter().any(|d| d.eq_ignore_ascii_case(&info.drive));
                    let drive_key = info.drive.clone();
                    let title = if info.volume_label.is_empty() {
                        format!("本地磁盘 ({})", info.drive)
                    } else {
                        format!("{} ({})", info.volume_label, info.drive)
                    };
                    let meta = format!(
                        "{} · {}{}",
                        if info.fs_name.is_empty() { "未知文件系统" } else { info.fs_name.as_str() },
                        info.capacity_summary(),
                        if info.is_system_drive { " · 系统盘" } else { "" }
                    );
                    h_flex()
                        .id(("drive-row", i))
                        .w_full()
                        .min_w_0()
                        .gap_3()
                        .px_3()
                        .py_2p5()
                        .rounded_md()
                        .bg(if enabled { cx.theme().accent } else { cx.theme().background })
                        .border_1()
                        .border_color(if enabled { cx.theme().primary } else { cx.theme().border })
                        .justify_between()
                        .items_center()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_drive(&drive_key, cx)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().text_sm().font_medium().truncate().child(title))
                                .child(div().text_xs().text_color(cx.theme().muted_foreground).truncate().child(meta)),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .w(px(38.))
                                .h(px(22.))
                                .p(px(2.))
                                .rounded_full()
                                .items_center()
                                .justify_end()
                                .when(!enabled, |d| d.justify_start())
                                .bg(if enabled { cx.theme().primary } else { cx.theme().border })
                                .child(div().size(px(16.)).rounded_full().bg(rgb(0xffffff))),
                        )
                }))
                .children(c_checked.then(|| {
                    render_toggle_row(
                        "toggle-c-common",
                        "C 盘仅索引常用与程序目录（推荐）",
                        "开启时索引桌面/文档/下载及程序目录（Program Files / 开始菜单 / Local Programs），跳过 C:\\Windows",
                        view.index_scope.c_drive_common_only,
                        |this, _| this.index_scope.c_drive_common_only = !this.index_scope.c_drive_common_only,
                        cx,
                    )
                })),
        )
        // 3. 额外自定义扫描目录卡片
        .child(
            setting_card(cx)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_sm().font_semibold().child("额外自定义索引目录"))
                        .child(Button::new("add-custom-dir").small().primary().label("添加目录...").on_click(cx.listener(|this, _, _, cx| this.browse_add_custom_dir(cx)))),
                )
                .child(if view.index_scope.custom_dirs.is_empty() {
                    div().text_xs().text_color(cx.theme().muted_foreground).child("未添加额外目录；如需单独索引某未勾选磁盘内的项目文件夹，可点右上角添加。").into_any_element()
                } else {
                    v_flex().gap_1p5().children(view.index_scope.custom_dirs.iter().enumerate().map(|(i, dir)| {
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().border)
                            .justify_between()
                            .items_center()
                            .child(h_flex().flex_1().min_w_0().gap_2().items_center().child(Icon::new(IconName::Folder).size(px(14.)).text_color(rgb(0xf59e0b))).child(div().flex_1().min_w_0().text_xs().truncate().child(dir.clone())))
                            .child(Button::new(("rm-cdir", i)).small().label("移除").on_click(cx.listener(move |this, _, _, cx| {
                                if i < this.index_scope.custom_dirs.len() { this.index_scope.custom_dirs.remove(i); cx.notify(); }
                            })))
                    })).into_any_element()
                }),
        )
        .into_any_element()
}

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

/// 分页 3：五模式索引排除规则（隐藏/系统开关、精确路径、目录名、后缀、通配符 Glob）
pub(crate) fn render_rules_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let dir_sugs = ["node_modules", ".git", "target", "dist", ".venv", "__pycache__", ".idea"];
    let ext_sugs = ["tmp", "log", "bak", "cache", "pdb"];
    let glob_sugs = ["~$*", "*.min.js", "*.cache", "*.pyc", "thumbs.db"];

    v_flex()
        .gap_4()
        // 1. 隐藏/系统文件开关 + 快捷开发排除预设
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("智能基础过滤"))
                .child(render_toggle_row(
                    "toggle-hidden-sys",
                    "忽略隐藏文件与系统保护目录",
                    "建库时自动剪枝隐藏属性项、$Recycle.Bin、WinSxS 等底层系统目录，大幅降内存",
                    view.excludes.ignore_hidden_and_system,
                    |this, _| this.excludes.ignore_hidden_and_system = !this.excludes.ignore_hidden_and_system,
                    cx,
                )),
        )
        // 2. 精确排除目录路径（原生文件夹选择）
        .child(
            setting_card(cx)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_sm().font_semibold().child("精确排除目录路径"))
                        .child(Button::new("add-ex-path").small().primary().label("选择排除目录...").on_click(cx.listener(|this, _, _, cx| this.browse_add_exclude_path(cx)))),
                )
                .child(if view.excludes.paths.is_empty() {
                    div().text_xs().text_color(cx.theme().muted_foreground).child("尚未添加精确排除路径（如 D:\\Temp 或某大型缓存文件夹）。").into_any_element()
                } else {
                    v_flex().gap_1p5().children(view.excludes.paths.iter().enumerate().map(|(i, p)| {
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().border)
                            .justify_between()
                            .items_center()
                            .child(div().flex_1().min_w_0().text_xs().truncate().child(p.clone()))
                            .child(Button::new(("rm-ex-path", i)).small().label("移除").on_click(cx.listener(move |this, _, _, cx| {
                                if i < this.excludes.paths.len() { this.excludes.paths.remove(i); cx.notify(); }
                            })))
                    })).into_any_element()
                }),
        )
        // 3. 按目录名排除
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("排除目录名称（命中整棵子树剪枝）"))
                .child(h_flex().gap_1p5().flex_wrap().children(view.excludes.dir_names.iter().enumerate().map(|(i, tag)| {
                    render_removable_chip(("ex-dir", i), tag.clone(), move |this, _| { if i < this.excludes.dir_names.len() { this.excludes.dir_names.remove(i); } }, cx)
                })))
                .child(h_flex().gap_1p5().child(div().flex_1().child(Input::new(&view.new_exclude_dir_input).small())).child(Button::new("btn-add-ex-dir").small().label("添加").on_click(cx.listener(|this, _, window, cx| this.add_exclude_dir_from_input(window, cx)))))
                .child(h_flex().gap_1().flex_wrap().items_center().child(div().text_xs().text_color(cx.theme().muted_foreground).child("常用：")).children(dir_sugs.into_iter().enumerate().filter(|(_, s)| !view.excludes.dir_names.iter().any(|d| d.eq_ignore_ascii_case(s))).map(|(i, s)| {
                    Button::new(("sug-dir", i)).small().label(format!("+ {s}")).on_click(cx.listener(move |this, _, _, cx| this.add_exclude_dir_tag(s, cx)))
                }))),
        )
        // 4. 按文件后缀排除
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("排除文件后缀"))
                .child(h_flex().gap_1p5().flex_wrap().children(view.excludes.extensions.iter().enumerate().map(|(i, tag)| {
                    render_removable_chip(("ex-ext", i), format!(".{tag}"), move |this, _| { if i < this.excludes.extensions.len() { this.excludes.extensions.remove(i); } }, cx)
                })))
                .child(h_flex().gap_1p5().child(div().flex_1().child(Input::new(&view.new_exclude_ext_input).small())).child(Button::new("btn-add-ex-ext").small().label("添加").on_click(cx.listener(|this, _, window, cx| this.add_exclude_ext_from_input(window, cx)))))
                .child(h_flex().gap_1().flex_wrap().items_center().child(div().text_xs().text_color(cx.theme().muted_foreground).child("常用：")).children(ext_sugs.into_iter().enumerate().filter(|(_, s)| !view.excludes.extensions.iter().any(|e| e == s)).map(|(i, s)| {
                    Button::new(("sug-ext", i)).small().label(format!("+ .{s}")).on_click(cx.listener(move |this, _, _, cx| this.add_exclude_ext_tag(s, cx)))
                }))),
        )
        // 5. 按通配符模式（Glob）排除
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("通配符模式排除（支持 * 任意字符 / ? 单字符）"))
                .child(h_flex().gap_1p5().flex_wrap().children(view.excludes.glob_patterns.iter().enumerate().map(|(i, tag)| {
                    render_removable_chip(("ex-glob", i), tag.clone(), move |this, _| { if i < this.excludes.glob_patterns.len() { this.excludes.glob_patterns.remove(i); } }, cx)
                })))
                .child(h_flex().gap_1p5().child(div().flex_1().child(Input::new(&view.new_exclude_glob_input).small())).child(Button::new("btn-add-ex-glob").small().label("添加").on_click(cx.listener(|this, _, window, cx| this.add_exclude_glob_from_input(window, cx)))))
                .child(h_flex().gap_1().flex_wrap().items_center().child(div().text_xs().text_color(cx.theme().muted_foreground).child("示例：")).children(glob_sugs.into_iter().enumerate().filter(|(_, s)| !view.excludes.glob_patterns.iter().any(|g| g.eq_ignore_ascii_case(s))).map(|(i, s)| {
                    Button::new(("sug-glob", i)).small().label(format!("+ {s}")).on_click(cx.listener(move |this, _, _, cx| this.add_exclude_glob_tag(s, cx)))
                }))),
        )
        .into_any_element()
}

/// 分页 4：运行模式与本地存储路径（支持一键打开各目录）
pub(crate) fn render_storage_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let paths = view.engine.paths();
    let mode_label = if paths.is_portable { "便携模式 (Portable)" } else { "标准安装模式 (Standard)" };

    let path_row = |id: &'static str, label: &'static str, display: String, open_dir: std::path::PathBuf, cx: &mut Context<SettingsView>| {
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
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).truncate().child(display)),
            )
            .child(Button::new(id).small().label("打开目录").on_click(move |_, _, cx| {
                let target = open_dir.clone();
                cx.background_executor().spawn(async move { let _ = platform_win::open_with_default_app(&target); }).detach();
            }))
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
                        .child(h_flex().gap_2().items_center().child(Icon::new(IconName::Folder).size(px(15.)).text_color(cx.theme().primary)).child(div().text_sm().font_semibold().child("数据与日志存储位置")))
                        .child(div().px_2().py_0p5().rounded_full().bg(cx.theme().background).border_1().border_color(cx.theme().border).text_xs().text_color(cx.theme().muted_foreground).child(mode_label)),
                )
                .child(path_row("open-cfg-row", "配置文件 (config.toml)", paths.config_file().display().to_string(), cfg_dir, cx))
                .child(path_row("open-db-row", "业务数据库 (quickup.db)", paths.database_file().display().to_string(), data_dir, cx))
                .child(path_row("open-log-row", "运行日志目录 (logs/)", logs_dir.display().to_string(), logs_dir, cx)),
        )
        .into_any_element()
}

/// 分页 2：外观与主题配置（跟随系统/浅色/深色、五色强调色板、紧凑行距与托盘自适应）
pub(crate) fn render_appearance_page(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let current_mode = view.appearance.theme_mode;
    let current_accent = view.appearance.accent_color;

    let mode_cards = [
        (ThemePreference::System, "跟随系统", "自动匹配 Windows 深浅色设置", rgb(0x64748b), rgb(0x0f172a)),
        (ThemePreference::Light, "浅色模式", "清爽明亮，适合日间办公环境", rgb(0xf8fafc), rgb(0xe2e8f0)),
        (ThemePreference::Dark, "深色模式", "沉浸护眼，夜间与高对比度首选", rgb(0x18181b), rgb(0x27272a)),
    ];

    v_flex()
        .gap_4()
        // 1. 主题模式可视化卡片
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("外观主题模式（点击即时预览）"))
                .child(
                    h_flex().w_full().min_w_0().gap_2p5().children(mode_cards.into_iter().map(|(mode, title, desc, c1, c2)| {
                        let active = mode == current_mode;
                        v_flex()
                            .id(("theme-card", mode as usize))
                            .flex_1()
                            .min_w_0()
                            .p_3()
                            .gap_2()
                            .rounded_lg()
                            .cursor_pointer()
                            .bg(if active { cx.theme().accent } else { cx.theme().background })
                            .border_1()
                            .border_color(if active { cx.theme().primary } else { cx.theme().border })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.appearance.theme_mode = mode;
                                this.preview_appearance(cx);
                                cx.notify();
                            }))
                            // 迷你窗口明暗示意色块
                            .child(
                                h_flex()
                                    .h(px(28.))
                                    .w_full()
                                    .rounded_md()
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .child(div().flex_1().h_full().bg(c1))
                                    .child(div().flex_1().h_full().bg(c2)),
                            )
                            .child(div().text_sm().font_medium().child(title))
                            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(desc))
                    })),
                ),
        )
        // 2. 品牌强调色色卡
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("主题强调色"))
                .child(
                    h_flex().gap_2().flex_wrap().children(AccentPreset::ALL.into_iter().map(|preset| {
                        let active = preset == current_accent;
                        let (primary_hex, _) = preset.rgb_pair();
                        h_flex()
                            .id(("accent-swatch", preset as usize))
                            .px_3()
                            .py_2()
                            .gap_2()
                            .rounded_md()
                            .items_center()
                            .cursor_pointer()
                            .bg(if active { cx.theme().accent } else { cx.theme().background })
                            .border_1()
                            .border_color(if active { cx.theme().primary } else { cx.theme().border })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.appearance.accent_color = preset;
                                this.preview_appearance(cx);
                                cx.notify();
                            }))
                            .child(div().size(px(14.)).rounded_full().bg(rgb(primary_hex)))
                            .child(div().text_xs().font_medium().child(preset.label()))
                    })),
                ),
        )
        // 3. 密度与系统托盘主题自适应开关
        .child(
            setting_card(cx)
                .child(div().text_sm().font_semibold().child("界面密度与系统托盘适配"))
                .child(render_toggle_row(
                    "toggle-compact-rows",
                    "紧凑搜索列表行距",
                    "略微收紧快搜结果行高，使同一窗口展示更多命中条目",
                    view.appearance.compact_rows,
                    |this, _| this.appearance.compact_rows = !this.appearance.compact_rows,
                    cx,
                ))
                .child(render_toggle_row(
                    "toggle-tray-adapt",
                    "系统托盘图标与右键菜单跟随外观主题自适应",
                    "右键托盘弹出主题化现代菜单，图标随当前强调色与 Windows 任务栏明暗自动调整",
                    view.appearance.adapt_tray_theme,
                    |this, cx| {
                        this.appearance.adapt_tray_theme = !this.appearance.adapt_tray_theme;
                        this.preview_appearance(cx);
                    },
                    cx,
                )),
        )
        .into_any_element()
}
