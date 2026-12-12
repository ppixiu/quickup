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

/// 在资源管理器中打开并高亮选中目标文件或目录
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let arg = format!("/select,\"{}\"", path.display());
        std::process::Command::new("explorer.exe")
            .arg(arg)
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
