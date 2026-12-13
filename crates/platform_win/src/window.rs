//! Win32 窗口样式定制与可靠前台激活封装
//!
//! 使用 `ShowWindowAsync` 避免在 GPUI 回调栈内同步重入 `WndProc` 引发 `RefCell already borrowed`。

use crate::NativeHwnd;
use anyhow::Result;

#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId,
    HWND_TOPMOST, IsWindowVisible, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, ShowWindowAsync,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

#[cfg(windows)]
fn as_hwnd(handle: NativeHwnd) -> HWND {
    HWND(handle.0 as *mut std::ffi::c_void)
}

/// 为快搜框配置 `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`（不在任务栏占位且始终置顶）
pub fn configure_quick_bar_window(handle: NativeHwnd) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        let hwnd = as_hwnd(handle);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next_style = (ex_style & !(WS_EX_APPWINDOW.0 as isize))
            | (WS_EX_TOOLWINDOW.0 as isize)
            | (WS_EX_TOPMOST.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_style);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
    Ok(())
}

/// 强制将指定窗口拉至前台并获取键盘输入焦点
pub fn force_foreground(handle: NativeHwnd) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        let hwnd = as_hwnd(handle);
        let fg_hwnd = GetForegroundWindow();
        let current_tid = GetCurrentThreadId();
        let fg_tid = if !fg_hwnd.0.is_null() {
            GetWindowThreadProcessId(fg_hwnd, None)
        } else {
            0
        };

        // 临时关联当前前台窗口线程输入队列，绕过 Windows 后台进程抢焦点限制
        let attached = fg_tid != 0
            && fg_tid != current_tid
            && AttachThreadInput(fg_tid, current_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached {
            let _ = AttachThreadInput(fg_tid, current_tid, false);
        }
    }
    Ok(())
}

/// 显示窗口并强制激活前景焦点（调用方需在 GPUI `App` 借用之外调用）
///
/// 使用同步 `ShowWindow(SW_SHOW)` 确保窗口先变为可见再抢占焦点，使后续失焦 `WM_ACTIVATE` 100% 触发。
pub fn show_and_focus_window(handle: NativeHwnd) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        let hwnd = as_hwnd(handle);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE,
        );
    }
    force_foreground(handle)
}

/// 显示普通窗口（如设置窗/大结果窗）并激活前台，不附加 `HWND_TOPMOST`
pub fn show_normal_and_focus(handle: NativeHwnd) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        let hwnd = as_hwnd(handle);
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    force_foreground(handle)
}

/// 异步隐藏指定窗口，避免同步触发 `WM_MOUSELEAVE`/`WM_ACTIVATE` 导致 GPUI 回调重入
pub fn hide_window(handle: NativeHwnd) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        let _ = ShowWindowAsync(as_hwnd(handle), SW_HIDE);
    }
    Ok(())
}

/// 判断窗口当前是否处于可见状态
pub fn is_window_visible(handle: NativeHwnd) -> bool {
    #[cfg(windows)]
    unsafe {
        IsWindowVisible(as_hwnd(handle)).as_bool()
    }
    #[cfg(not(windows))]
    {
        let _ = handle;
        false
    }
}

/// 在指定屏幕坐标附近展示置顶弹窗（按真实物理像素尺寸 + 所在显示器工作区精准定位，杜绝 DPI 溢出）
pub fn show_popup_at(handle: NativeHwnd, cursor_x: i32, cursor_y: i32, fallback_w: i32, fallback_h: i32) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
            SystemParametersInfoW,
        };

        let hwnd = as_hwnd(handle);
        // 优先取窗口真实物理像素矩形，彻底避免高 DPI 下逻辑尺寸与物理尺寸错位导致裁切溢出
        let mut win_rc = RECT::default();
        let (width, height) = if GetWindowRect(hwnd, &mut win_rc).is_ok()
            && win_rc.right > win_rc.left
            && win_rc.bottom > win_rc.top
        {
            (win_rc.right - win_rc.left, win_rc.bottom - win_rc.top)
        } else {
            (fallback_w, fallback_h)
        };

        // 获取光标所在显示器的工作区（自动避开任务栏并原生支持多屏不同 DPI）
        let mut work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let hmon = MonitorFromPoint(POINT { x: cursor_x, y: cursor_y }, MONITOR_DEFAULTTONEAREST);
        let mut minfo = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !hmon.is_invalid() && GetMonitorInfoW(hmon, &mut minfo).as_bool() {
            work = minfo.rcWork;
        } else {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }

        let margin = 10;
        let max_x = (work.right - width - margin).max(work.left + margin);
        let x = (cursor_x - width / 2).clamp(work.left + margin, max_x);
        // 若点击位于屏幕下半区（底部任务栏），弹窗紧贴工作区下缘/光标上方展开
        let preferred_y = if cursor_y > (work.top + work.bottom) / 2 {
            (cursor_y - height - 10).min(work.bottom - height - margin)
        } else {
            (cursor_y + 10).max(work.top + margin)
        };
        let max_y = (work.bottom - height - margin).max(work.top + margin);
        let y = preferred_y.clamp(work.top + margin, max_y);

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    #[cfg(not(windows))]
    let _ = (cursor_x, cursor_y, fallback_w, fallback_h);
    force_foreground(handle)
}
