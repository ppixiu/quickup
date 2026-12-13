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

/// 记录当前系统前台窗口句柄（供 Phase 3 剪贴板自动粘贴在隐藏快搜框后精准恢复原焦点）
pub fn current_foreground_window() -> Option<NativeHwnd> {
    #[cfg(windows)]
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            None
        } else {
            Some(NativeHwnd(hwnd.0 as isize))
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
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

#[derive(Clone, Copy)]
struct WorkArea {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// 计算托盘弹出菜单在目标显示器工作区内的原生贴边坐标 `(x, y)`
///
/// 遵循 Windows 托盘菜单定位习惯：
/// - 水平优先右边缘或左边缘对齐光标（右下角任务栏点击时紧贴光标左上方展开）；
/// - 垂直方向点击任务栏时菜单底边紧贴任务栏上缘，点击溢出托盘小窗时底边紧贴光标上方。
fn calc_popup_origin(cursor: (i32, i32), popup_size: (i32, i32), work: WorkArea) -> (i32, i32) {
    const MARGIN: i32 = 8;
    let (cursor_x, cursor_y) = cursor;
    let (width, height) = popup_size;

    let max_x = (work.right - width - MARGIN).max(work.left + MARGIN);
    let preferred_x = if cursor_x + width <= work.right - MARGIN {
        cursor_x
    } else {
        cursor_x - width
    };
    let x = preferred_x.clamp(work.left + MARGIN, max_x);

    let max_y = (work.bottom - height - MARGIN).max(work.top + MARGIN);
    let preferred_y = if cursor_y >= (work.top + work.bottom) / 2 {
        // 下半区（底部任务栏或托盘溢出区）：底边贴紧任务栏上缘或光标上方 6px
        let anchor_bottom = if cursor_y >= work.bottom {
            work.bottom - MARGIN
        } else {
            cursor_y - 6
        };
        anchor_bottom - height
    } else {
        // 上半区（顶部任务栏）：顶边贴紧任务栏下缘或光标下方 6px
        cursor_y.max(work.top) + 6
    };
    let y = preferred_y.clamp(work.top + MARGIN, max_y);
    (x, y)
}

/// 在指定屏幕坐标附近展示置顶弹窗（按真实物理像素尺寸 + 所在显示器工作区精准定位，并二次校准跨屏 DPI 缩放）
pub fn show_popup_at(
    handle: NativeHwnd,
    cursor_x: i32,
    cursor_y: i32,
    fallback_w: i32,
    fallback_h: i32,
) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, SPI_GETWORKAREA, SWP_NOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
            SystemParametersInfoW,
        };

        let hwnd = as_hwnd(handle);
        let read_size = || {
            let mut win_rc = RECT::default();
            if GetWindowRect(hwnd, &mut win_rc).is_ok()
                && win_rc.right > win_rc.left
                && win_rc.bottom > win_rc.top
            {
                (win_rc.right - win_rc.left, win_rc.bottom - win_rc.top)
            } else {
                (fallback_w, fallback_h)
            }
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
        let area = WorkArea {
            left: work.left,
            top: work.top,
            right: work.right,
            bottom: work.bottom,
        };

        let size1 = read_size();
        let (x1, y1) = calc_popup_origin((cursor_x, cursor_y), size1, area);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x1,
            y1,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );

        // 若窗口跨不同 DPI 显示器移动导致 WM_DPICHANGED 更新了真实尺寸，立即按新尺寸复算贴边
        let size2 = read_size();
        if size2 != size1 {
            let (x2, y2) = calc_popup_origin((cursor_x, cursor_y), size2, area);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x2,
                y2,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    #[cfg(not(windows))]
    let _ = (cursor_x, cursor_y, fallback_w, fallback_h);
    force_foreground(handle)
}

#[cfg(test)]
mod tests {
    use super::{WorkArea, calc_popup_origin};

    #[test]
    fn popup_aligns_above_bottom_taskbar_and_inside_right_edge() {
        let area = WorkArea { left: 0, top: 0, right: 1920, bottom: 1040 };
        // 1920x1080 屏幕，底部任务栏高 40px（work.bottom = 1040），点击右下角托盘 (1820, 1060)
        let (x, y) = calc_popup_origin((1820, 1060), (276, 304), area);
        assert_eq!(x, 1544);
        assert_eq!(y, 728);
    }

    #[test]
    fn popup_aligns_above_cursor_when_clicked_in_overflow_tray() {
        let area = WorkArea { left: 0, top: 0, right: 1920, bottom: 1040 };
        let (x, y) = calc_popup_origin((1700, 960), (276, 304), area);
        assert_eq!(x, 1424);
        assert_eq!(y, 650);
    }

    #[test]
    fn popup_aligns_below_top_taskbar() {
        let area = WorkArea { left: 0, top: 40, right: 1920, bottom: 1080 };
        let (x, y) = calc_popup_origin((100, 20), (276, 304), area);
        assert_eq!(x, 100);
        // 光标位于顶部任务栏内，顶边对齐 work.top + MARGIN (40 + 8 = 48)
        assert_eq!(y, 48);
    }
}
