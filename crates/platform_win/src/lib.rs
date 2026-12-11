//! Windows 平台系统集成封装模块
//!
//! 统一收口 Win32 窗口置顶/强聚焦、多屏 DPI 计算、Shell 默认打开以及系统级事件定义。

use anyhow::Result;
use std::path::Path;

/// 由独立 Win32 系统线程产生、经 `flume` 通道送往 GPUI 主线程的系统事件
#[derive(Debug, Clone)]
pub enum SystemEvent {
    /// 全局热键触发：切换快搜框显隐
    ToggleQuickBar,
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

/// 强制将指定窗口拉至前台并获取输入焦点（Phase 1 实现 `AttachThreadInput` 封装）
pub fn force_foreground(_hwnd: NativeHwnd) -> Result<()> {
    // Phase 1 中补齐 Win32 前台线程挂载与 SetForegroundWindow 调用
    Ok(())
}

/// 使用系统默认关联程序打开指定文件或目录（Phase 1 实现 `ShellExecuteW` 封装）
pub fn open_with_default_app(path: &Path) -> Result<()> {
    tracing::debug!(target = %path.display(), "请求通过系统默认程序打开路径（Phase 0 占位）");
    Ok(())
}
