//! 6 大跨平台业务能力域抽象（`AppDiscovery` / `SystemShell` / `WindowHost` / `InputTrayHost` / `ClipboardHost` / `CaptureOcrHost`）
//!
//! 面向未来 macOS / Linux 适配与 Phase 3 剪贴板、Phase 4 截图贴图 OCR 功能定义统一平台无关 Trait。

use crate::{
    DiscoveredApp, ExtractedIcon, HotkeyAction, HotkeyConflict, HotkeyRecordEvent,
    NativeWindowHandle, SystemThreadHandle,
};
use anyhow::Result;
use std::path::{Path, PathBuf};

/// 能力域 1：本机应用程序发现与原生图标提取
pub trait AppDiscovery: Send + Sync {
    fn scan_installed_apps(&self) -> Vec<DiscoveredApp>;
    fn should_extract_native_icon(&self, path: &Path) -> bool;
    fn extract_file_icon(&self, path: &Path) -> Option<ExtractedIcon>;
}

/// 能力域 2：系统 Shell、原生文件对话框、开机自启与深浅色主题探测
pub trait SystemShell: Send + Sync {
    fn open_default(&self, path: &Path) -> Result<()>;
    fn reveal_in_file_manager(&self, path: &Path) -> Result<()>;
    fn show_properties(&self, path: &Path) -> Result<()>;
    fn run_as_admin(&self, path: &Path) -> Result<()>;
    fn copy_text(&self, text: &str) -> Result<()>;
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
    fn pick_executable(&self, title: &str) -> Option<PathBuf>;
    fn is_auto_start_enabled(&self) -> bool;
    fn set_auto_start(&self, enabled: bool, exe_path: &Path) -> Result<()>;
    fn is_system_dark_mode(&self) -> bool;
    fn is_taskbar_dark_mode(&self) -> bool;
    fn trim_memory(&self);
}

/// 能力域 3：桌面悬浮窗口、焦点记忆与贴边弹出控制
pub trait WindowHost: Send + Sync {
    fn configure_popup_window(&self, handle: NativeWindowHandle) -> Result<()>;
    fn show_and_focus(&self, handle: NativeWindowHandle) -> Result<()>;
    fn show_normal_and_focus(&self, handle: NativeWindowHandle) -> Result<()>;
    fn hide(&self, handle: NativeWindowHandle) -> Result<()>;
    fn is_visible(&self, handle: NativeWindowHandle) -> bool;
    fn show_popup_at(
        &self,
        handle: NativeWindowHandle,
        x: i32,
        y: i32,
        fallback_w: i32,
        fallback_h: i32,
    ) -> Result<()>;
    /// 记录当前系统前台窗口（供剪贴板自动粘贴在隐藏快搜框后精准恢复原焦点）
    fn remember_foreground_window(&self) -> Option<NativeWindowHandle>;
    /// 恢复先前记录的前台窗口焦点
    fn restore_foreground_window(&self, handle: NativeWindowHandle) -> Result<()>;
}

/// 能力域 4：全局热键注册表、无冲突录制与系统托盘控制
pub trait InputTrayHost: Send + Sync {
    fn update_hotkey(&self, action: HotkeyAction, spec: &str) -> Result<()>;
    fn set_mouse_dismiss_enabled(&self, enabled: bool);
    fn begin_hotkey_recording(&self) -> flume::Receiver<HotkeyRecordEvent>;
    fn end_hotkey_recording(&self);
    fn probe_hotkey_conflict(&self, spec: &str) -> HotkeyConflict;
    fn update_tray_icon(&self, rgba: Vec<u8>, width: u32, height: u32);
    fn shutdown(&self);
}

/// 剪贴板跨平台载荷（Phase 3 剪贴板功能标准输入/输出模型）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    ImageRgba {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
    Files(Vec<PathBuf>),
}

/// 能力域 5：跨平台剪贴板读写、来源应用识别与自动粘贴（Phase 3 契约）
pub trait ClipboardHost: Send + Sync {
    fn read_current(&self) -> Result<Option<ClipboardPayload>>;
    fn write_payload(&self, payload: &ClipboardPayload) -> Result<()>;
    /// 获取当前前台活跃应用名称（如 `Code.exe` / `Safari`），用于隐私过滤与来源展示
    fn frontmost_app_name(&self) -> Option<String>;
    /// 向当前前台应用发送平台对应粘贴快捷键（Windows/Linux: `Ctrl+V`；macOS: `Cmd+V`）
    fn simulate_paste(&self) -> Result<()>;
}

/// 跨平台物理/逻辑显示器几何信息（Phase 4 截图贴图多屏定位）
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayMonitorInfo {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

/// 屏幕像素选区矩形
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 屏幕捕获出的 32 位 BGRA 位图（与 GPUI `RenderImage` 像素格式一致）
#[derive(Debug, Clone)]
pub struct CapturedBitmap {
    pub width: u32,
    pub height: u32,
    pub bgra_pixels: Vec<u8>,
}

/// 能力域 6：多屏枚举、区域截屏与系统原生 OCR（Phase 4 契约）
pub trait CaptureOcrHost: Send + Sync {
    fn list_monitors(&self) -> Vec<DisplayMonitorInfo>;
    fn capture_region(&self, region: ScreenRegion) -> Result<CapturedBitmap>;
    fn recognize_text(&self, bitmap: &CapturedBitmap) -> Result<Vec<(String, ScreenRegion)>>;
}

/// 当前运行平台的零尺寸默认实现适配器（将 Trait 调用静态分派至当前 OS 后端）
#[derive(Debug, Default, Clone, Copy)]
pub struct NativePlatform;

impl AppDiscovery for NativePlatform {
    fn scan_installed_apps(&self) -> Vec<DiscoveredApp> { crate::scan_installed_apps() }
    fn should_extract_native_icon(&self, path: &Path) -> bool { crate::should_extract_native_icon(path) }
    fn extract_file_icon(&self, path: &Path) -> Option<ExtractedIcon> { crate::extract_file_icon(path) }
}

impl SystemShell for NativePlatform {
    fn open_default(&self, path: &Path) -> Result<()> { crate::open_with_default_app(path) }
    fn reveal_in_file_manager(&self, path: &Path) -> Result<()> { crate::reveal_in_explorer(path) }
    fn show_properties(&self, path: &Path) -> Result<()> { crate::show_file_properties(path) }
    fn run_as_admin(&self, path: &Path) -> Result<()> { crate::run_as_admin(path) }
    fn copy_text(&self, text: &str) -> Result<()> { crate::copy_text_to_clipboard(text) }
    fn pick_folder(&self, title: &str) -> Option<PathBuf> { crate::pick_folder_dialog(title) }
    fn pick_executable(&self, title: &str) -> Option<PathBuf> { crate::pick_exe_file_dialog(title) }
    fn is_auto_start_enabled(&self) -> bool { crate::is_auto_start_enabled() }
    fn set_auto_start(&self, enabled: bool, exe_path: &Path) -> Result<()> { crate::set_auto_start(enabled, exe_path) }
    fn is_system_dark_mode(&self) -> bool { crate::is_system_dark_mode() }
    fn is_taskbar_dark_mode(&self) -> bool { crate::is_taskbar_dark_mode() }
    fn trim_memory(&self) { crate::trim_process_working_set() }
}

impl WindowHost for NativePlatform {
    fn configure_popup_window(&self, handle: NativeWindowHandle) -> Result<()> { crate::configure_quick_bar_window(handle) }
    fn show_and_focus(&self, handle: NativeWindowHandle) -> Result<()> { crate::show_and_focus_window(handle) }
    fn show_normal_and_focus(&self, handle: NativeWindowHandle) -> Result<()> { crate::show_normal_and_focus(handle) }
    fn hide(&self, handle: NativeWindowHandle) -> Result<()> { crate::hide_window(handle) }
    fn is_visible(&self, handle: NativeWindowHandle) -> bool { crate::is_window_visible(handle) }
    fn show_popup_at(&self, handle: NativeWindowHandle, x: i32, y: i32, w: i32, h: i32) -> Result<()> {
        crate::show_popup_at(handle, x, y, w, h)
    }
    fn remember_foreground_window(&self) -> Option<NativeWindowHandle> { crate::current_foreground_window() }
    fn restore_foreground_window(&self, handle: NativeWindowHandle) -> Result<()> { crate::force_foreground(handle) }
}

impl InputTrayHost for SystemThreadHandle {
    fn update_hotkey(&self, action: HotkeyAction, spec: &str) -> Result<()> { self.update_hotkey(action, spec) }
    fn set_mouse_dismiss_enabled(&self, enabled: bool) { self.set_mouse_dismiss_enabled(enabled) }
    fn begin_hotkey_recording(&self) -> flume::Receiver<HotkeyRecordEvent> { self.begin_hotkey_recording() }
    fn end_hotkey_recording(&self) { self.end_hotkey_recording() }
    fn probe_hotkey_conflict(&self, spec: &str) -> HotkeyConflict { self.probe_hotkey_conflict(spec) }
    fn update_tray_icon(&self, rgba: Vec<u8>, width: u32, height: u32) { self.update_tray_icon(rgba, width, height) }
    fn shutdown(&self) { self.shutdown() }
}
