//! QuickUp 跨平台操作系统门面层（Platform Facade）
//!
//! 将上层 `launcher_core` 与 `launcher_app` 同具体 OS 实现解耦：
//! - Windows 下零成本委托给 `platform_win`；
//! - 非 Windows 平台提供能力声明与编译回退桩，便于后续接入 `platform_mac` / `platform_linux`。

pub mod capabilities;
#[cfg(not(windows))]
mod fallback;

pub use capabilities::{
    AppDiscovery, CaptureOcrHost, CapturedBitmap, ClipboardHost, ClipboardPayload,
    DisplayMonitorInfo, InputTrayHost, NativePlatform, ScreenRegion, SystemShell, WindowHost,
};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// 当前运行平台的能力声明（上层 UI 与引擎按能力探测做特性展示与降级，避免硬编码 OS 判断）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformCapabilities {
    pub os_name: &'static str,
    pub supports_ntfs_usn: bool,
    pub supports_global_mouse_dismiss: bool,
    pub supports_elevated_service: bool,
    pub supports_drive_letters: bool,
    pub path_separator: char,
}

/// 获取当前平台的运行时能力矩阵
pub const fn capabilities() -> PlatformCapabilities {
    #[cfg(windows)]
    {
        PlatformCapabilities {
            os_name: "windows",
            supports_ntfs_usn: true,
            supports_global_mouse_dismiss: true,
            supports_elevated_service: true,
            supports_drive_letters: true,
            path_separator: '\\',
        }
    }
    #[cfg(target_os = "macos")]
    {
        PlatformCapabilities {
            os_name: "macos",
            supports_ntfs_usn: false,
            supports_global_mouse_dismiss: false,
            supports_elevated_service: false,
            supports_drive_letters: false,
            path_separator: '/',
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        PlatformCapabilities {
            os_name: "linux",
            supports_ntfs_usn: false,
            supports_global_mouse_dismiss: false,
            supports_elevated_service: false,
            supports_drive_letters: false,
            path_separator: '/',
        }
    }
}

#[cfg(windows)]
pub use platform_win::{
    DiscoveredApp, DoubleTapModifier, ExtractedIcon, HotkeyAction, HotkeyBinding, HotkeyConflict,
    HotkeyRecordEvent, LogicalDriveInfo, NativeHwnd as NativeWindowHandle, SingleInstanceGuard,
    SystemEvent, SystemThreadHandle, check_hotkey_conflict, configure_quick_bar_window,
    copy_text_to_clipboard, current_foreground_window, default_c_common_dirs,
    detect_logical_drives, extract_file_icon, force_foreground, hide_window,
    is_auto_start_enabled, is_window_visible, launch_elevated, open_with_default_app,
    parse_hotkey_binding, pick_exe_file_dialog, pick_folder_dialog, reveal_in_explorer,
    run_as_admin, scan_installed_apps, set_auto_start, should_extract_native_icon,
    show_and_focus_window, show_file_properties, show_normal_and_focus, show_popup_at,
    spawn_system_thread, trim_process_working_set,
};

#[cfg(not(windows))]
pub use fallback::*;

/// 探测操作系统当前应用外观是否为深色模式
pub fn is_system_dark_mode() -> bool {
    #[cfg(windows)]
    {
        platform_win::is_windows_apps_dark_mode()
    }
    #[cfg(not(windows))]
    {
        fallback::is_system_dark_mode()
    }
}

/// 探测操作系统任务栏/状态栏是否为深色模式
pub fn is_taskbar_dark_mode() -> bool {
    #[cfg(windows)]
    {
        platform_win::is_windows_taskbar_dark_mode()
    }
    #[cfg(not(windows))]
    {
        fallback::is_taskbar_dark_mode()
    }
}

/// 获取当前平台的默认零成本能力适配器
pub const fn native_platform() -> NativePlatform {
    NativePlatform
}

/// 从任意实现 `HasWindowHandle` 的窗口对象提取跨平台原生窗口句柄
pub fn extract_native_window_handle<W: HasWindowHandle>(window: &W) -> Option<NativeWindowHandle> {
    let handle = window.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(NativeWindowHandle(win32.hwnd.get())),
        RawWindowHandle::AppKit(mac) => Some(NativeWindowHandle(mac.ns_view.as_ptr() as isize)),
        RawWindowHandle::Xlib(x11) => Some(NativeWindowHandle(x11.window as isize)),
        RawWindowHandle::Wayland(wl) => Some(NativeWindowHandle(wl.surface.as_ptr() as isize)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_valid_platform_capabilities() {
        let caps = capabilities();
        assert!(!caps.os_name.is_empty());
        let plat = native_platform();
        let _ = plat.is_system_dark_mode();
        let _ = plat.is_taskbar_dark_mode();
        #[cfg(windows)]
        {
            assert!(caps.supports_ntfs_usn);
            assert!(caps.supports_drive_letters);
            assert_eq!(caps.path_separator, '\\');
        }
    }
}
