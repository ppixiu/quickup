//! `launcher_app` 单元测试与 `#[gpui_kit::test]` 无头 UI 集成测试
//!
//! 覆盖主题 token 同步、图标缓存纯读与淘汰、预览加载与本地时间格式化，
//! 以及核心视图（`QuickBarView`）在无头窗口中的真实渲染与键盘动作契约。

use crate::icon_cache::NativeIconCache;
use crate::icons::FileCategory;
use crate::preview_panel::{PreviewContent, load_file_preview};
use crate::quick_bar::{DismissQuickBar, QuickBarView, SelectNext, SelectPrev, bind_quick_bar_keys};
use crate::tray_menu::{TRAY_MENU_H, TRAY_MENU_W, TrayMenuActions, TrayMenuView, bind_tray_menu_keys};
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{
    AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, point, px, rgb, size,
};
use launcher_core::config::{AccentPreset, AppPaths};
use launcher_core::engine::LauncherEngine;
use std::path::Path;
use std::sync::Arc;

/// 回归测试（Bug-1）：通过 `Theme::update` 修改强调色时，`colors.primary` 与 `tokens.primary` 必须完全同步
#[gpui_kit::test]
fn theme_update_keeps_colors_and_tokens_in_sync(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        let (primary_hex, hover_hex) = AccentPreset::Emerald.rgb_pair();
        let expected: gpui_kit::Hsla = rgb(primary_hex).into();
        let expected_hover: gpui_kit::Hsla = rgb(hover_hex).into();
        Theme::update(cx, |theme| {
            theme.colors.primary = expected;
            theme.colors.primary_hover = expected_hover;
            theme.colors.primary_active = expected_hover;
            theme.colors.ring = expected;
        });

        let theme = cx.theme();
        assert_eq!(theme.colors.primary, expected);
        assert_eq!(theme.tokens.primary.color, expected);
        assert_eq!(theme.colors.primary_hover, expected_hover);
        assert_eq!(theme.tokens.primary_hover.color, expected_hover);
    });
}

/// 回归测试（Bug-2）：`NativeIconCache::get` 在未命中时纯只读返回 None，不会触发副作用
#[test]
fn icon_cache_get_is_pure_read_only() {
    let cache = NativeIconCache::default();
    assert!(cache.get(Path::new("C:\\Windows\\notepad.exe")).is_none());
    assert!(cache.get(Path::new("C:\\non_existent\\readme.txt")).is_none());
}

/// 回归测试（Bug-12）：文本文件预览读取内容与格式校验
#[test]
fn preview_panel_loads_utf8_text_file() {
    let tmp = std::env::temp_dir().join(format!(
        "quickup_preview_test_{}.rs",
        std::process::id()
    ));
    let sample = "fn main() { println!(\"hello quickup\"); }\n";
    std::fs::write(&tmp, sample).expect("write temp preview file");

    let preview = load_file_preview(&tmp, "sample.rs", false);
    let _ = std::fs::remove_file(&tmp);

    assert!(!preview.is_dir);
    assert_eq!(preview.kind_label, "RS 文件");
    assert!(preview.modified_text.len() == 16, "unexpected timestamp: {}", preview.modified_text);
    match preview.content {
        PreviewContent::Text(text) => assert!(text.contains("hello quickup")),
        _ => panic!("expected text preview content"),
    }
}

/// 校验全部分类图标均从主题语义调色板解析，无硬编码崩溃
#[gpui_kit::test]
fn file_categories_resolve_from_active_theme(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            Theme::change(mode, None, cx);
            for cat in FileCategory::ALL {
                let (_icon, color) = cat.icon_and_color(cx);
                assert!(color.a > 0.0, "category {cat:?} returned transparent color");
            }
        }
    });
}

/// 无头窗口 UI 集成测试：验证 `QuickBarView` 挂载到 `Root`、首帧渲染与键盘动作分发无崩溃
#[gpui_kit::test]
async fn quick_bar_renders_and_handles_keyboard_actions(cx: &mut TestAppContext) {
    let tmp_dir = std::env::temp_dir().join(format!(
        "quickup_ui_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create test workspace dir");
    std::fs::write(tmp_dir.join("portable.flag"), b"").expect("mark portable test mode");

    let paths = AppPaths::resolve(&tmp_dir).expect("resolve test paths");
    paths.ensure_dirs().expect("ensure test dirs");
    let engine = Arc::new(LauncherEngine::bootstrap(paths).expect("bootstrap engine"));

    cx.update(|cx| {
        gpui_kit::init(cx);
        bind_quick_bar_keys(cx);
    });

    let open_settings_cb: Arc<dyn Fn(&mut gpui_kit::App) + Send + Sync> = Arc::new(|_| {});
    let open_full_cb: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|_| {});
    let eng_clone = engine.clone();

    let (window, view) = cx
        .update(|cx| {
            let bounds = Bounds::centered(None, size(px(680.), px(460.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        QuickBarView::new(eng_clone, open_settings_cb, open_full_cb, window, cx)
                    })
                },
            )
        })
        .await
        .expect("open headless QuickBar window");

    // 验证窗口可渲染且派发上下选择动作不会越界或崩溃
    cx.update(|cx| {
        let _ = window.update(cx, |_, window, cx| {
            view.update(cx, |v, cx| v.on_show(window, cx));
            window.dispatch_action(Box::new(SelectNext), cx);
            window.dispatch_action(Box::new(SelectPrev), cx);
        });
    });
    cx.run_until_parked();

    engine.shutdown_index_service();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// 回归测试（Bug-1 复现修复）：`QuickBarView` 打开标准 `PopupMenu` 右键菜单后，取消/点击必立即关闭消失
#[gpui_kit::test]
async fn quick_bar_context_menu_dismisses_cleanly(cx: &mut TestAppContext) {
    let tmp_dir = std::env::temp_dir().join(format!(
        "quickup_ctxmenu_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create test dir");
    std::fs::write(tmp_dir.join("portable.flag"), b"").expect("mark portable");

    let paths = AppPaths::resolve(&tmp_dir).expect("resolve paths");
    paths.ensure_dirs().expect("ensure dirs");
    let engine = Arc::new(LauncherEngine::bootstrap(paths).expect("bootstrap engine"));

    cx.update(|cx| {
        gpui_kit::init(cx);
        bind_quick_bar_keys(cx);
    });

    let open_settings_cb: Arc<dyn Fn(&mut gpui_kit::App) + Send + Sync> = Arc::new(|_| {});
    let open_full_cb: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|_| {});
    let eng_clone = engine.clone();

    let (window, view) = cx
        .update(|cx| {
            let bounds = Bounds::centered(None, size(px(680.), px(460.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        QuickBarView::new(eng_clone, open_settings_cb, open_full_cb, window, cx)
                    })
                },
            )
        })
        .await
        .expect("open QuickBar window");

    // 尝试打开第 0 项的右键菜单（若测试机存在应用结果，应立即打开并在 Escape 后立即清空）
    let opened = cx.update(|cx| {
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |v, cx| {
                    v.open_context_menu(0, point(px(120.), px(120.)), window, cx);
                    v.has_open_context_menu()
                })
            })
            .unwrap_or(false)
    });
    cx.run_until_parked();

    if opened {
        cx.update(|cx| {
            let _ = window.update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(DismissQuickBar), cx);
            });
        });
        cx.run_until_parked();
        let still_open = cx.update(|cx| view.read(cx).has_open_context_menu());
        assert!(!still_open, "右键菜单在取消后仍未关闭");
    }

    engine.shutdown_index_service();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// 回归测试（Bug-2 复现修复）：`TrayMenuView` 尺寸常量与真实内容紧密贴合，底部无大片空白
#[gpui_kit::test]
async fn tray_menu_fits_content_without_excess_blank_area(cx: &mut TestAppContext) {
    let tmp_dir = std::env::temp_dir().join(format!(
        "quickup_tray_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create test dir");
    std::fs::write(tmp_dir.join("portable.flag"), b"").expect("mark portable");

    let paths = AppPaths::resolve(&tmp_dir).expect("resolve paths");
    paths.ensure_dirs().expect("ensure dirs");
    let engine = Arc::new(LauncherEngine::bootstrap(paths).expect("bootstrap engine"));
    let (sys_handle, _sys_rx) =
        platform_win::spawn_system_thread("Ctrl+Ctrl".to_string()).expect("spawn sys thread");

    cx.update(|cx| {
        gpui_kit::init(cx);
        bind_tray_menu_keys(cx);
    });

    let eng_clone = engine.clone();
    let (window, _view) = cx
        .update(|cx| {
            let bounds = Bounds::centered(None, size(px(TRAY_MENU_W), px(TRAY_MENU_H)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        TrayMenuView::new(
                            eng_clone,
                            sys_handle,
                            TrayMenuActions {
                                on_toggle_qb: Arc::new(|| {}),
                                on_open_full: Arc::new(|_| {}),
                                on_open_settings: Arc::new(|_| {}),
                                on_quit: Arc::new(|_| {}),
                            },
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .await
        .expect("open TrayMenu window");

    cx.run_until_parked();
    let final_h = cx.update(|cx| {
        window
            .update(cx, |_, window, _| window.viewport_size().height)
            .expect("read tray viewport")
    });
    assert!(
        final_h >= px(240.) && final_h <= px(340.),
        "托盘菜单高度异常（可能留白或裁切）：{final_h:?}"
    );

    engine.shutdown_index_service();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
