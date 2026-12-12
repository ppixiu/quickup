//! Windows 原生文件与文件夹选择对话框（基于 COM `IFileOpenDialog`）
//!
//! 建议始终在后台线程调用（自动初始化单线程套间 COM 并通过 RAII 清理），避免阻塞 UI 主线程。

use std::path::PathBuf;

/// 弹出 Windows 原生文件夹选择对话框
#[cfg(windows)]
pub fn pick_folder_dialog(title: &str) -> Option<PathBuf> {
    run_file_open_dialog(title, true, None)
}

/// 弹出 Windows 原生可执行文件（`.exe`）选择对话框
#[cfg(windows)]
pub fn pick_exe_file_dialog(title: &str) -> Option<PathBuf> {
    run_file_open_dialog(title, false, Some(("可执行程序 (*.exe)", "*.exe")))
}

#[cfg(not(windows))]
pub fn pick_folder_dialog(_title: &str) -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
pub fn pick_exe_file_dialog(_title: &str) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
struct ComGuard(bool);

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
fn run_file_open_dialog(
    title: &str,
    folders_only: bool,
    filter: Option<(&str, &str)>,
) -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let _com_guard = ComGuard(hr.is_ok());

    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()? };

    let mut opts = unsafe { dialog.GetOptions().ok()? };
    opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
    if folders_only {
        opts |= FOS_PICKFOLDERS;
    }
    unsafe { dialog.SetOptions(opts).ok()? };

    let title_w: Vec<u16> = OsStr::new(title)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
    }

    if let Some((name, spec)) = filter {
        let name_w: Vec<u16> = OsStr::new(name).encode_wide().chain(std::iter::once(0)).collect();
        let spec_w: Vec<u16> = OsStr::new(spec).encode_wide().chain(std::iter::once(0)).collect();
        let specs = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(name_w.as_ptr()),
            pszSpec: PCWSTR(spec_w.as_ptr()),
        }];
        unsafe {
            let _ = dialog.SetFileTypes(&specs);
        }
    }

    // Show 返回取消错误时直接返回 None
    unsafe { dialog.Show(None).ok()? };
    let item = unsafe { dialog.GetResult().ok()? };
    let raw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).ok()? };
    let path_str = unsafe { raw.to_string().ok() };
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    path_str.map(PathBuf::from)
}
