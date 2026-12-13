//! Windows 平台系统集成封装模块
//!
//! 统一收口 Win32 窗口置顶/强聚焦、Shell 默认打开/定位、本机应用扫描与独立热键/托盘消息线程。

pub mod apps;
pub mod autostart;
pub mod dialog;
pub mod drives;
pub mod hotkey;
pub mod icon_extract;
pub mod shell;
pub mod single_instance;
pub mod system_thread;
pub mod window;

pub use apps::{DiscoveredApp, scan_installed_apps};
pub use autostart::{
    is_auto_start_enabled, is_windows_apps_dark_mode, is_windows_taskbar_dark_mode, set_auto_start,
};
pub use dialog::{pick_exe_file_dialog, pick_folder_dialog};
pub use drives::{LogicalDriveInfo, default_c_common_dirs, detect_logical_drives};
pub use hotkey::{
    DoubleTapModifier, HotkeyBinding, HotkeyConflict, check_hotkey_conflict, parse_hotkey_binding,
};
pub use icon_extract::{ExtractedIcon, extract_file_icon, should_extract_native_icon};
pub use shell::{
    copy_text_to_clipboard, launch_elevated, open_with_default_app, reveal_in_explorer,
    run_as_admin, show_file_properties, trim_process_working_set,
};
pub use single_instance::SingleInstanceGuard;
pub use system_thread::{
    HotkeyAction, HotkeyRecordEvent, SystemThreadHandle, spawn_system_thread,
};
pub use window::{
    configure_quick_bar_window, current_foreground_window, force_foreground, hide_window,
    is_window_visible, show_and_focus_window, show_normal_and_focus, show_popup_at,
};

/// 由独立 Win32 系统线程产生、经 `flume` 通道送往 GPUI 主线程的系统事件
#[derive(Debug, Clone)]
pub enum SystemEvent {
    /// 全局热键或托盘左键触发：切换快搜框显隐
    ToggleQuickBar,
    /// 托盘右键触发：在指定屏幕坐标附近弹出主题自适应 GPUI 托盘菜单
    OpenTrayMenu { x: i32, y: i32 },
    /// 全局热键触发：进入区域截图模式
    StartCapture,
    /// 全局热键触发：从剪贴板创建置顶贴图
    PinClipboard,
    /// 全局热键触发：打开剪贴板历史搜索
    OpenClipboardHistory,
    /// 托盘菜单事件：打开设置窗口
    OpenSettings,
    /// 托盘菜单事件：退出应用
    QuitApp,
    /// 系统剪贴板内容发生变更（序号用于去重与防自触发回环）
    ClipboardChanged { sequence_number: u32 },
}

/// 跨 crate 传递的轻量窗口句柄封装（避免上层直接耦合 `windows::Win32::Foundation::HWND`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeHwnd(pub isize);
