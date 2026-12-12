//! 全局外观主题管理与品牌高清图标资产模块
//!
//! 统一驱动 GPUI `Theme`（浅色/深色/跟随系统 + 品牌强调色预设）热切换，
//! 并提供缓存化的品牌 `RenderImage` 与适配浅/深色任务栏的高清系统托盘图标。

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;
use image::{Frame, RgbaImage};
use launcher_core::config::{AccentPreset, AppearanceConfig, ThemePreference};
use platform_win::SystemThreadHandle;
use std::sync::{Arc, OnceLock};

const BRAND_PNG_256: &[u8] = include_bytes!("../../../assets/quickup_icon.png");
const TRAY_PNG_32: &[u8] = include_bytes!("../../../assets/quickup_tray.png");

/// 获取缓存的 256px 品牌高清 `RenderImage`（BGRA 布局，供设置页与托盘弹窗头部展示）
pub fn app_brand_image() -> Option<Arc<RenderImage>> {
    static IMG: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    IMG.get_or_init(|| {
        let decoded = image::load_from_memory(BRAND_PNG_256).ok()?.to_rgba8();
        let (w, h) = decoded.dimensions();
        let mut bgra = decoded.into_raw();
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let buf = RgbaImage::from_raw(w, h, bgra)?;
        Some(Arc::new(RenderImage::new(vec![Frame::new(buf)])))
    })
    .clone()
}

/// 根据外观偏好与 Windows 任务栏明暗生成高清 32x32 托盘 RGBA 图标
pub fn build_tray_icon_rgba(appearance: &AppearanceConfig) -> Option<(Vec<u8>, u32, u32)> {
    let mut img = image::load_from_memory(TRAY_PNG_32).ok()?.to_rgba8();
    let (w, h) = img.dimensions();

    // 当开启托盘主题适配且选用了非默认强调色时，在右下角绘制一颗与任务栏反差清晰的强调色状态点
    if appearance.adapt_tray_theme && appearance.accent_color != AccentPreset::Blue {
        let (hex, _) = appearance.accent_color.rgb_pair();
        let accent_r = ((hex >> 16) & 0xFF) as u8;
        let accent_g = ((hex >> 8) & 0xFF) as u8;
        let accent_b = (hex & 0xFF) as u8;
        let ring = if platform_win::is_windows_taskbar_dark_mode() {
            [24u8, 24, 28, 255]
        } else {
            [255u8, 255, 255, 255]
        };
        let (cx, cy) = (25i32, 25i32);
        for y in 19..32i32 {
            for x in 19..32i32 {
                let d2 = (x - cx) * (x - cx) + (y - cy) * (y - cy);
                if d2 <= 16 {
                    img.put_pixel(x as u32, y as u32, image::Rgba([accent_r, accent_g, accent_b, 255]));
                } else if d2 <= 25 {
                    img.put_pixel(x as u32, y as u32, image::Rgba(ring));
                }
            }
        }
    }

    Some((img.into_raw(), w, h))
}

/// 解析用户主题偏好对应的实际 `ThemeMode`（支持实时探测 Windows 系统深浅色）
pub fn resolve_theme_mode(pref: ThemePreference) -> ThemeMode {
    match pref {
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::Dark => ThemeMode::Dark,
        ThemePreference::System => {
            if platform_win::is_windows_apps_dark_mode() {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        }
    }
}

/// 将 `AppearanceConfig` 实时应用到 GPUI 全局主题与系统托盘图标
pub fn apply_appearance(
    appearance: &AppearanceConfig,
    sys_handle: &SystemThreadHandle,
    cx: &mut App,
) {
    let mode = resolve_theme_mode(appearance.theme_mode);
    Theme::change(mode, None, cx);

    let (primary_hex, hover_hex) = appearance.accent_color.rgb_pair();
    let primary: Hsla = rgb(primary_hex).into();
    let primary_hover: Hsla = rgb(hover_hex).into();
    {
        let theme = Theme::global_mut(cx);
        theme.colors.primary = primary;
        theme.colors.primary_hover = primary_hover;
        theme.colors.primary_active = primary_hover;
        theme.colors.ring = primary;
        theme.colors.primary_foreground = rgb(0xFFFFFF).into();
    }
    Theme::sync_base(cx);
    cx.refresh_windows();

    if let Some((rgba, w, h)) = build_tray_icon_rgba(appearance) {
        sys_handle.update_tray_icon(rgba, w, h);
    }
}
