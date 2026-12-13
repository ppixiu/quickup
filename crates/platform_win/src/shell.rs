//! Windows Shell 操作封装：默认关联程序打开与资源管理器定位

use anyhow::{Context, Result};
use std::path::Path;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
#[cfg(windows)]
use windows::core::PCWSTR;

/// 使用系统默认关联程序打开文件、快捷方式或目录
pub fn open_with_default_app(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let verb = to_wide_null("open");
        let target = to_wide_null(path.as_os_str());
        // SAFETY: 传入均是以 NUL 结尾的有效 UTF-16 缓冲区，ShellExecuteW 不会持久化该指针。
        let ret = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecuteW 约定返回值 > 32 表示调用成功
        anyhow::ensure!(
            ret.0 as isize > 32,
            "ShellExecuteW 打开路径失败 (code={}): {}",
            ret.0 as isize,
            path.display()
        );
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("当前仅支持 Windows 平台打开路径")
    }
}

/// 规范化用于 Windows 资源管理器定位的路径字符串（移除 `\\?\` 扩展前缀并统一反斜杠）
fn normalize_explorer_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| raw.into_owned());
    stripped.replace('/', "\\")
}

/// 生成供 `explorer.exe` 直接解析的原始 `/select,"..."` 参数（必须配合 `CommandExt::raw_arg` 使用）
fn format_explorer_select_raw_arg(path: &Path) -> String {
    let clean = normalize_explorer_path(path).replace('"', "");
    format!("/select,\"{clean}\"")
}

/// 在资源管理器中打开并高亮选中目标文件或目录
///
/// 优先使用 Windows 原生 `SHOpenFolderAndSelectItems` API（不受空格/逗号/引号转义影响，
/// 且可直接复用已有资源管理器窗口）；失败时回退至 `explorer.exe` + `CommandExt::raw_arg`。
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

        let normalized = normalize_explorer_path(path);
        let wide = to_wide_null(&normalized);

        let shell_ok = unsafe {
            let co_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let need_uninit = co_hr.is_ok();
            let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            let ok = if !pidl.is_null() {
                // cidl=0 (apidl=None) 且 pidlfolder 指向目标项时，MSDN 约定自动打开父目录并高亮该目标项
                let res = SHOpenFolderAndSelectItems(pidl, None, 0);
                ILFree(Some(pidl));
                res.is_ok()
            } else {
                false
            };
            if need_uninit {
                CoUninitialize();
            }
            ok
        };

        if shell_ok {
            return Ok(());
        }

        // 兜底：必须使用 raw_arg，避免 Rust Command::arg 将内部引号转义为 \" 导致 explorer 退回默认目录
        let raw_arg = format_explorer_select_raw_arg(path);
        std::process::Command::new("explorer.exe")
            .raw_arg(raw_arg)
            .spawn()
            .with_context(|| format!("启动资源管理器定位失败: {}", path.display()))?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("当前仅支持 Windows 平台资源管理器定位")
    }
}

#[cfg(windows)]
fn to_wide_null<S: AsRef<std::ffi::OsStr>>(value: S) -> Vec<u16> {
    value
        .as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 通过 Windows UAC（`runas`）以管理员权限静默启动指定后台程序（不弹终端黑框）
pub fn launch_elevated(exe_path: &Path, args: Option<&str>) -> Result<()> {
    #[cfg(windows)]
    {
        let verb = to_wide_null("runas");
        let target = to_wide_null(exe_path.as_os_str());
        let params_buf = args.map(to_wide_null);
        let params_ptr = params_buf
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
        let ret = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                params_ptr,
                PCWSTR::null(),
                SW_HIDE,
            )
        };
        anyhow::ensure!(
            ret.0 as isize > 32,
            "以管理员身份启动程序失败 (code={}): {}",
            ret.0 as isize,
            exe_path.display()
        );
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = (exe_path, args);
        anyhow::bail!("当前仅支持 Windows 平台提权启动")
    }
}

/// 以管理员身份（UAC）正常前台运行指定可执行程序或脚本
pub fn run_as_admin(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let verb = to_wide_null("runas");
        let target = to_wide_null(path.as_os_str());
        let ret = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        anyhow::ensure!(
            ret.0 as isize > 32,
            "以管理员身份运行失败 (code={}): {}",
            ret.0 as isize,
            path.display()
        );
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("当前仅支持 Windows 平台")
    }
}

/// 弹出 Windows 系统原生文件/目录属性对话框
pub fn show_file_properties(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};
        let target = to_wide_null(path.as_os_str());
        let ok = unsafe {
            SHObjectProperties(None, SHOP_FILEPATH, PCWSTR(target.as_ptr()), PCWSTR::null())
        };
        anyhow::ensure!(ok.as_bool(), "打开文件属性对话框失败: {}", path.display());
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("当前仅支持 Windows 平台")
    }
}

/// 将 UTF-8 文本写入 Windows 系统剪贴板（`CF_UNICODETEXT`）
pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{GlobalFree, HANDLE};
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;

        let wide = to_wide_null(text);
        let byte_len = wide.len() * std::mem::size_of::<u16>();

        unsafe {
            OpenClipboard(None).context("打开系统剪贴板失败")?;
            let _ = EmptyClipboard();
            let hmem = match GlobalAlloc(GMEM_MOVEABLE, byte_len) {
                Ok(h) => h,
                Err(err) => {
                    let _ = CloseClipboard();
                    return Err(err.into());
                }
            };
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                let _ = CloseClipboard();
                anyhow::bail!("锁定剪贴板全局内存失败");
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))).is_err() {
                let _ = GlobalFree(Some(hmem));
                let _ = CloseClipboard();
                anyhow::bail!("写入剪贴板数据失败");
            }
            let _ = CloseClipboard();
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        anyhow::bail!("当前仅支持 Windows 平台")
    }
}

/// 主动裁剪当前进程的工作集内存（释放大块索引缓冲后立即归还闲置物理内存页给操作系统）
pub fn trim_process_working_set() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Memory::{
            SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{format_explorer_select_raw_arg, normalize_explorer_path};
    use std::path::Path;

    #[test]
    fn normalizes_extended_and_forward_slash_paths() {
        assert_eq!(
            normalize_explorer_path(Path::new(r"\\?\D:\My Folder/sub/a,b.txt")),
            r"D:\My Folder\sub\a,b.txt"
        );
        assert_eq!(
            normalize_explorer_path(Path::new(r"\\?\UNC\server\share\doc.pdf")),
            r"\\server\share\doc.pdf"
        );
    }

    #[test]
    fn formats_raw_select_arg_without_backslash_quote_escaping() {
        let raw = format_explorer_select_raw_arg(Path::new(r"C:\Program Files\App\demo.exe"));
        assert_eq!(raw, r#"/select,"C:\Program Files\App\demo.exe""#);
    }
}
