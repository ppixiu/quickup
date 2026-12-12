//! Windows 开机自启动（`HKCU\...\Run`）与系统深浅色主题探测模块
//!
//! - 开机自启写入当前用户注册表 `Run` 项，无需管理员权限且同时兼容安装版与便携版
//! - 主题探测读取 `Personalize` 注册表键，供「跟随系统」外观与托盘主题适配实时查询

use anyhow::{Context, Result};
use std::path::Path;

const AUTOSTART_VALUE_NAME: &str = "QuickUp";

/// 启用或禁用当前用户的 Windows 登录开机自启动
#[cfg(windows)]
pub fn set_auto_start(enabled: bool, exe_path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::{PCWSTR, w};

    let subkey = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run");
    let mut hkey = HKEY::default();
    let open_st = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_SET_VALUE, &mut hkey) };
    anyhow::ensure!(
        open_st == ERROR_SUCCESS,
        "打开注册表 Run 自启动项失败: {:?}",
        open_st
    );

    let name_w: Vec<u16> = AUTOSTART_VALUE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let result = if enabled {
        let cmd = format!("\"{}\"", exe_path.display());
        let val_w: Vec<u16> = std::ffi::OsStr::new(&cmd)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(val_w.as_ptr().cast::<u8>(), val_w.len() * 2)
        };
        let st = unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), Some(0), REG_SZ, Some(bytes)) };
        if st == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(anyhow::anyhow!("写入开机自启注册表失败: {:?}", st))
        }
    } else {
        let st = unsafe { RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr())) };
        if st == ERROR_SUCCESS || st == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(anyhow::anyhow!("移除开机自启注册表失败: {:?}", st))
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result.with_context(|| format!("同步开机自启状态失败 (enabled={enabled})"))
}

#[cfg(not(windows))]
pub fn set_auto_start(_enabled: bool, _exe_path: &Path) -> Result<()> {
    Ok(())
}

/// 查询当前用户注册表是否已配置 QuickUp 开机自启动
#[cfg(windows)]
pub fn is_auto_start_enabled() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::{PCWSTR, w};

    let subkey = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run");
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey) } != ERROR_SUCCESS {
        return false;
    }
    let name_w: Vec<u16> = AUTOSTART_VALUE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let exists = unsafe {
        RegQueryValueExW(hkey, PCWSTR(name_w.as_ptr()), None, None, None, None) == ERROR_SUCCESS
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    exists
}

#[cfg(not(windows))]
pub fn is_auto_start_enabled() -> bool {
    false
}

/// 读取 Windows 系统当前「应用默认模式」是否为深色主题（用于“跟随系统”外观）
#[cfg(windows)]
pub fn is_windows_apps_dark_mode() -> bool {
    read_personalize_dword("AppsUseLightTheme").is_some_and(|v| v == 0)
}

/// 读取 Windows 系统「任务栏/系统托盘」是否为深色主题（用于托盘图标自适应）
#[cfg(windows)]
pub fn is_windows_taskbar_dark_mode() -> bool {
    read_personalize_dword("SystemUsesLightTheme").is_some_and(|v| v == 0)
}

#[cfg(not(windows))]
pub fn is_windows_apps_dark_mode() -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_windows_taskbar_dark_mode() -> bool {
    true
}

#[cfg(windows)]
fn read_personalize_dword(value_name: &str) -> Option<u32> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::{PCWSTR, w};

    let subkey = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey) } != ERROR_SUCCESS {
        return None;
    }
    let name_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut val = 0u32;
    let mut val_type = REG_VALUE_TYPE::default();
    let mut byte_len = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some((&mut val as *mut u32).cast::<u8>()),
            Some(&mut byte_len),
        ) == ERROR_SUCCESS
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    (ok && val_type == REG_DWORD).then_some(val)
}
