//! Windows Service Control Manager (SCM) 原生服务托管模块
//!
//! 当以 `index_service.exe --service` 启动时，通过 Win32 `StartServiceCtrlDispatcherW`
//! 接入 Windows 系统服务生命周期，支持开机自动以 `LocalSystem` 权限驻留运行 NTFS 实时索引
//! 并响应 `sc stop` / 系统关机事件优雅退出。

/// 已注册到 Windows SCM 的服务名称
pub const SERVICE_NAME: &str = "QuickUpIndexService";

#[cfg(windows)]
mod imp {
    use super::SERVICE_NAME;
    use anyhow::{Context, Result};
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock};
    use tokio::sync::oneshot;
    use windows::Win32::Foundation::NO_ERROR;
    use windows::Win32::System::Services::{
        RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
        SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE,
        SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
        SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
    };
    use windows::core::{PCWSTR, PWSTR};

    type ServiceWorker = Box<dyn FnOnce(oneshot::Receiver<()>) + Send + 'static>;

    static WORKER_SLOT: OnceLock<Mutex<Option<ServiceWorker>>> = OnceLock::new();
    static STATUS_HANDLE: OnceLock<Mutex<isize>> = OnceLock::new();
    static STOP_TX: OnceLock<Mutex<Option<oneshot::Sender<()>>>> = OnceLock::new();

    /// 启动 Windows 服务调度器并阻塞至服务停止
    pub fn run_dispatcher(worker: impl FnOnce(oneshot::Receiver<()>) + Send + 'static) -> Result<()> {
        let slot = WORKER_SLOT.get_or_init(|| Mutex::new(None));
        *slot.lock().unwrap() = Some(Box::new(worker));

        let mut name_w: Vec<u16> = SERVICE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name_w.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR::null(),
                lpServiceProc: None,
            },
        ];

        unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
            .context("StartServiceCtrlDispatcherW 调用失败（请由 Windows 服务管理器启动 --service）")?;
        Ok(())
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let name_w: Vec<u16> = SERVICE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let Ok(handle) = (unsafe {
            RegisterServiceCtrlHandlerExW(
                PCWSTR(name_w.as_ptr()),
                Some(service_ctrl_handler),
                None,
            )
        }) else {
            return;
        };

        let h_slot = STATUS_HANDLE.get_or_init(|| Mutex::new(0));
        *h_slot.lock().unwrap() = handle.0 as isize;

        report_status(handle, SERVICE_START_PENDING, 0, 1);

        let (stop_tx, stop_rx) = oneshot::channel();
        let tx_slot = STOP_TX.get_or_init(|| Mutex::new(None));
        *tx_slot.lock().unwrap() = Some(stop_tx);

        report_status(handle, SERVICE_RUNNING, SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN, 0);

        if let Some(worker) = WORKER_SLOT.get().and_then(|m| m.lock().unwrap().take()) {
            worker(stop_rx);
        }

        report_status(handle, SERVICE_STOPPED, 0, 0);
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                if let Some(raw) = STATUS_HANDLE.get().map(|m| *m.lock().unwrap())
                    && raw != 0
                {
                    report_status(SERVICE_STATUS_HANDLE(raw as *mut c_void), SERVICE_STOP_PENDING, 0, 1);
                }
                if let Some(tx) = STOP_TX.get().and_then(|m| m.lock().unwrap().take()) {
                    let _ = tx.send(());
                }
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            _ => NO_ERROR.0,
        }
    }

    fn report_status(
        handle: SERVICE_STATUS_HANDLE,
        state: SERVICE_STATUS_CURRENT_STATE,
        controls: u32,
        checkpoint: u32,
    ) {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: checkpoint,
            dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED { 0 } else { 3000 },
        };
        unsafe {
            let _ = SetServiceStatus(handle, &status);
        }
    }
}

#[cfg(windows)]
pub use imp::run_dispatcher;

#[cfg(not(windows))]
pub fn run_dispatcher(_worker: impl FnOnce(tokio::sync::oneshot::Receiver<()>) + Send + 'static) -> anyhow::Result<()> {
    anyhow::bail!("Windows Service 模式仅支持 Windows 平台")
}
