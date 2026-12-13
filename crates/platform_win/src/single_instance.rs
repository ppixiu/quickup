//! Windows 单实例互斥守卫与二次启动跨进程唤醒机制
//!
//! 使用命名 Mutex 保证全局仅存在一个 `quickup.exe` 主进程；当用户再次双击图标或重复启动时，
//! 新进程自动触发命名 Event 通知已有实例唤起快搜框，随后自身静默退出，杜绝双开与托盘双图标。

#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
#[cfg(windows)]
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
};
#[cfg(windows)]
use windows::core::PCWSTR;

const MUTEX_NAME: &str = "Local\\Nookloom.QuickUp.SingleInstance.Mutex";
const WAKE_EVENT_NAME: &str = "Local\\Nookloom.QuickUp.SingleInstance.WakeEvent";

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 单实例生命周期守卫（持有句柄直至主进程退出）
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    mutex_handle: isize,
    #[cfg(windows)]
    event_handle: isize,
}

impl SingleInstanceGuard {
    /// 尝试抢占全局单实例锁：
    /// - 返回 `Some(guard)`：当前为首个主实例，可正常启动并调用 `spawn_wake_listener` 接收二次启动唤醒；
    /// - 返回 `None`：已有实例运行中，已自动发信号唤起其快搜框，调用方应直接静默退出。
    pub fn acquire_or_wake_existing() -> Option<Self> {
        #[cfg(windows)]
        unsafe {
            let m_name = to_wide(MUTEX_NAME);
            let Ok(h_mutex) = CreateMutexW(None, false, PCWSTR(m_name.as_ptr())) else {
                // 极端异常下放行避免阻塞启动
                return Some(Self { mutex_handle: 0, event_handle: 0 });
            };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h_mutex);
                // 通知已有主实例立即唤起快搜框
                let e_name = to_wide(WAKE_EVENT_NAME);
                const EVENT_MODIFY_STATE: u32 = 0x0002;
                if let Ok(h_ev) = OpenEventW(
                    windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_MODIFY_STATE),
                    false,
                    PCWSTR(e_name.as_ptr()),
                ) {
                    let _ = SetEvent(h_ev);
                    let _ = CloseHandle(h_ev);
                }
                return None;
            }

            let e_name = to_wide(WAKE_EVENT_NAME);
            let h_event = CreateEventW(None, false, false, PCWSTR(e_name.as_ptr()))
                .map(|h| h.0 as isize)
                .unwrap_or(0);
            Some(Self {
                mutex_handle: h_mutex.0 as isize,
                event_handle: h_event,
            })
        }
        #[cfg(not(windows))]
        {
            Some(Self {})
        }
    }

    /// 启动零开销阻塞等待线程：收到二次启动唤醒信号时回调 `on_wake`
    pub fn spawn_wake_listener(&self, on_wake: impl Fn() + Send + 'static) {
        #[cfg(windows)]
        {
            let ev_raw = self.event_handle;
            if ev_raw == 0 {
                return;
            }
            let _ = std::thread::Builder::new()
                .name("quickup-single-instance-wake".to_string())
                .spawn(move || unsafe {
                    let handle = HANDLE(ev_raw as *mut std::ffi::c_void);
                    loop {
                        let wait = WaitForSingleObject(handle, INFINITE);
                        if wait.0 == 0 {
                            on_wake();
                        } else {
                            break;
                        }
                    }
                });
        }
        #[cfg(not(windows))]
        let _ = on_wake;
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if self.event_handle != 0 {
                let _ = CloseHandle(HANDLE(self.event_handle as *mut std::ffi::c_void));
            }
            if self.mutex_handle != 0 {
                let _ = CloseHandle(HANDLE(self.mutex_handle as *mut std::ffi::c_void));
            }
        }
    }
}
