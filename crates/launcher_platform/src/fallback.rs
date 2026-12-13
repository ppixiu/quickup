//! 非 Windows 平台默认回退实现桩（为后续接入 macOS / Linux 原生实现保留统一契约）

use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeWindowHandle(pub isize);

#[derive(Debug, Clone)]
pub enum SystemEvent {
    ToggleQuickBar,
    OpenTrayMenu { x: i32, y: i32 },
    StartCapture,
    PinClipboard,
    OpenClipboardHistory,
    OpenSettings,
    QuitApp,
    ClipboardChanged { sequence_number: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    ToggleQuickBar,
    StartCapture,
    PinClipboard,
    OpenClipboardHistory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleTapModifier {
    Ctrl,
    Alt,
    Shift,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyBinding {
    Combo(String),
    DoubleTap(DoubleTapModifier),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyConflict {
    None,
    SystemReserved(String),
    AlreadyRegistered,
}

impl HotkeyConflict {
    pub fn is_conflict(&self) -> bool {
        !matches!(self, Self::None)
    }
    pub fn message(&self, _spec: &str) -> Option<String> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRecordEvent {
    Hint(String),
    Cancelled,
    Captured { spec: String, conflict: HotkeyConflict },
}

#[derive(Debug, Clone)]
pub struct DiscoveredApp {
    pub name: String,
    pub launch_path: PathBuf,
    pub source: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalDriveInfo {
    pub drive: String,
    pub volume_label: String,
    pub fs_name: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub is_fixed: bool,
    pub is_system_drive: bool,
}

impl LogicalDriveInfo {
    pub fn is_ntfs(&self) -> bool {
        false
    }
    pub fn capacity_summary(&self) -> String {
        "未知容量".to_string()
    }
}

#[derive(Debug, Clone)]
pub struct ExtractedIcon {
    pub width: u32,
    pub height: u32,
    pub bgra_pixels: Vec<u8>,
}

pub struct SingleInstanceGuard;
impl SingleInstanceGuard {
    pub fn acquire_or_wake_existing() -> Option<Self> {
        Some(Self)
    }
    pub fn spawn_wake_listener(&self, _on_wake: impl Fn() + Send + 'static) {}
}

#[derive(Clone)]
pub struct SystemThreadHandle;
impl SystemThreadHandle {
    pub fn update_hotkey(&self, _action: HotkeyAction, _spec: &str) -> Result<()> { Ok(()) }
    pub fn set_mouse_dismiss_enabled(&self, _enabled: bool) {}
    pub fn shutdown(&self) {}
    pub fn begin_hotkey_recording(&self) -> flume::Receiver<HotkeyRecordEvent> {
        let (_tx, rx) = flume::unbounded();
        rx
    }
    pub fn end_hotkey_recording(&self) {}
    pub fn set_quick_bar_hwnd(&self, _hwnd: NativeWindowHandle) {}
    pub fn set_tray_menu_hwnd(&self, _hwnd: NativeWindowHandle) {}
    pub fn update_tray_icon(&self, _rgba: Vec<u8>, _w: u32, _h: u32) {}
    pub fn probe_hotkey_conflict(&self, _spec: &str) -> HotkeyConflict { HotkeyConflict::None }
}

pub fn spawn_system_thread(_hotkey: String) -> Result<(SystemThreadHandle, flume::Receiver<SystemEvent>)> {
    let (_tx, rx) = flume::unbounded();
    Ok((SystemThreadHandle, rx))
}

pub fn parse_hotkey_binding(spec: &str) -> Result<HotkeyBinding> { Ok(HotkeyBinding::Combo(spec.to_string())) }
pub fn check_hotkey_conflict(_spec: &str) -> HotkeyConflict { HotkeyConflict::None }
pub fn scan_installed_apps() -> Vec<DiscoveredApp> { Vec::new() }
pub fn is_auto_start_enabled() -> bool { false }
pub fn set_auto_start(_enabled: bool, _exe_path: &Path) -> Result<()> { Ok(()) }
pub fn is_system_dark_mode() -> bool { false }
pub fn is_taskbar_dark_mode() -> bool { true }
pub fn pick_folder_dialog(_title: &str) -> Option<PathBuf> { None }
pub fn pick_exe_file_dialog(_title: &str) -> Option<PathBuf> { None }
pub fn detect_logical_drives() -> Vec<LogicalDriveInfo> { Vec::new() }
pub fn default_c_common_dirs() -> Vec<PathBuf> { Vec::new() }
pub fn should_extract_native_icon(_path: &Path) -> bool { false }
pub fn extract_file_icon(_path: &Path) -> Option<ExtractedIcon> { None }
pub fn copy_text_to_clipboard(_text: &str) -> Result<()> { anyhow::bail!("当前平台暂未实现剪贴板写入") }
pub fn launch_elevated(_exe: &Path, _args: Option<&str>) -> Result<()> { anyhow::bail!("当前平台不支持 UAC 提权") }
pub fn open_with_default_app(_path: &Path) -> Result<()> { anyhow::bail!("当前平台暂未实现默认程序打开") }
pub fn reveal_in_explorer(_path: &Path) -> Result<()> { anyhow::bail!("当前平台暂未实现文件管理器定位") }
pub fn run_as_admin(_path: &Path) -> Result<()> { anyhow::bail!("当前平台不支持管理员运行") }
pub fn show_file_properties(_path: &Path) -> Result<()> { anyhow::bail!("当前平台暂未实现属性弹窗") }
pub fn trim_process_working_set() {}
pub fn configure_quick_bar_window(_h: NativeWindowHandle) -> Result<()> { Ok(()) }
pub fn current_foreground_window() -> Option<NativeWindowHandle> { None }
pub fn force_foreground(_h: NativeWindowHandle) -> Result<()> { Ok(()) }
pub fn hide_window(_h: NativeWindowHandle) -> Result<()> { Ok(()) }
pub fn is_window_visible(_h: NativeWindowHandle) -> bool { false }
pub fn show_and_focus_window(_h: NativeWindowHandle) -> Result<()> { Ok(()) }
pub fn show_normal_and_focus(_h: NativeWindowHandle) -> Result<()> { Ok(()) }
pub fn show_popup_at(_h: NativeWindowHandle, _x: i32, _y: i32, _w: i32, _h2: i32) -> Result<()> { Ok(()) }
