//! Windows 本机已安装应用程序发现模块
//!
//! 聚合开始菜单快捷方式（用户级 + 系统级）与注册表 `App Paths`，自动过滤卸载程序并去重。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 扫描发现的单个应用程序条目
#[derive(Debug, Clone)]
pub struct DiscoveredApp {
    /// 展示名称（去除 `.lnk` / `.exe` 后缀）
    pub name: String,
    /// 可直接通过 `ShellExecuteW` 启动的路径（`.lnk` 或 `.exe`）
    pub launch_path: PathBuf,
    /// 发现来源标签（如 `"开始菜单"`、`"注册表"`）
    pub source: &'static str,
}

/// 扫描当前 Windows 机器上的常用应用程序列表
pub fn scan_installed_apps() -> Vec<DiscoveredApp> {
    let mut results = Vec::new();
    let mut seen_names = HashSet::new();

    // 1. 优先扫描开始菜单（用户目录 + 公共目录），名称最贴近用户认知
    for dir in start_menu_roots() {
        scan_app_dir(&dir, 0, 6, "开始菜单", true, &mut seen_names, &mut results);
    }

    // 2. 扫描用户与公共桌面快捷方式，覆盖仅放桌面未进开始菜单的绿色/常用软件
    for dir in desktop_roots() {
        scan_app_dir(&dir, 0, 1, "桌面快捷方式", false, &mut seen_names, &mut results);
    }

    // 3. 浅层扫描 %LOCALAPPDATA%\Programs（覆盖 VSCode/Cursor/开发工具等用户级安装程序）
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let dir = PathBuf::from(local_app).join("Programs");
        if dir.is_dir() {
            scan_app_dir(&dir, 0, 2, "用户程序目录", true, &mut seen_names, &mut results);
        }
    }

    // 4. 补充扫描注册表 App Paths，覆盖未建开始菜单项的命令行与工具程序
    #[cfg(windows)]
    scan_registry_app_paths(&mut seen_names, &mut results);

    results
}

fn desktop_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Desktop");
        if p.is_dir() {
            roots.push(p);
        }
    }
    if let Ok(pub_dir) = std::env::var("PUBLIC") {
        let p = PathBuf::from(pub_dir).join("Desktop");
        if p.is_dir() {
            roots.push(p);
        }
    }
    roots
}

fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for env_key in ["APPDATA", "PROGRAMDATA"] {
        if let Ok(base) = std::env::var(env_key) {
            let path = PathBuf::from(base)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            if path.is_dir() {
                roots.push(path);
            }
        }
    }
    roots
}

#[allow(clippy::too_many_arguments)]
fn scan_app_dir(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    source: &'static str,
    allow_exe: bool,
    seen: &mut HashSet<String>,
    out: &mut Vec<DiscoveredApp>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < max_depth {
                scan_app_dir(&path, depth + 1, max_depth, source, allow_exe, seen, out);
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        let accepted = match ext.as_deref() {
            Some("lnk") => true,
            Some("exe") => allow_exe,
            _ => false,
        };
        if !accepted {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let trimmed = stem.trim();
        if trimmed.is_empty() || should_skip_app_name(trimmed) {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(DiscoveredApp {
                name: trimmed.to_string(),
                launch_path: path,
                source,
            });
        }
    }
}

/// 过滤卸载程序、帮助文档等低价值快捷方式
fn should_skip_app_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("uninstall")
        || lower.contains("卸载")
        || lower.contains("readme")
        || lower.contains("帮助")
        || lower.contains("manual")
}

#[cfg(windows)]
fn scan_registry_app_paths(seen: &mut HashSet<String>, out: &mut Vec<DiscoveredApp>) {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_EXPAND_SZ,
        REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    let subkey = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths");
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let mut parent = HKEY::default();
        if unsafe { RegOpenKeyExW(root, subkey, Some(0), KEY_READ, &mut parent) } != ERROR_SUCCESS {
            continue;
        }
        let mut index = 0u32;
        let mut name_buf = [0u16; 260];
        loop {
            let mut name_len = name_buf.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    parent,
                    index,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status != ERROR_SUCCESS {
                break;
            }
            index += 1;

            let mut sub_hkey = HKEY::default();
            let key_w = PCWSTR(name_buf.as_ptr());
            if unsafe { RegOpenKeyExW(parent, key_w, Some(0), KEY_READ, &mut sub_hkey) }
                != ERROR_SUCCESS
            {
                continue;
            }
            if let Some(exe_path) = read_default_reg_path(sub_hkey, REG_SZ, REG_EXPAND_SZ, RegQueryValueExW) {
                let raw_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let display = raw_name
                    .strip_suffix(".exe")
                    .or_else(|| raw_name.strip_suffix(".EXE"))
                    .unwrap_or(&raw_name)
                    .trim();
                if !display.is_empty() && !should_skip_app_name(display) && exe_path.exists() {
                    let dedup = display.to_ascii_lowercase();
                    if seen.insert(dedup) {
                        out.push(DiscoveredApp {
                            name: display.to_string(),
                            launch_path: exe_path,
                            source: "注册表",
                        });
                    }
                }
            }
            unsafe {
                let _ = RegCloseKey(sub_hkey);
            }
        }
        unsafe {
            let _ = RegCloseKey(parent);
        }
    }

    type RegQueryFn = unsafe fn(
        HKEY,
        PCWSTR,
        Option<*const u32>,
        Option<*mut REG_VALUE_TYPE>,
        Option<*mut u8>,
        Option<*mut u32>,
    ) -> windows::Win32::Foundation::WIN32_ERROR;

    fn read_default_reg_path(
        hkey: HKEY,
        reg_sz: REG_VALUE_TYPE,
        reg_expand: REG_VALUE_TYPE,
        query_fn: RegQueryFn,
    ) -> Option<PathBuf> {
        let mut val_type = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;
        if unsafe { query_fn(hkey, PCWSTR::null(), None, Some(&mut val_type), None, Some(&mut byte_len)) }
            != ERROR_SUCCESS
            || byte_len < 2
            || (val_type != reg_sz && val_type != reg_expand)
        {
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        if unsafe {
            query_fn(
                hkey,
                PCWSTR::null(),
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut byte_len),
            )
        } != ERROR_SUCCESS
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let raw = String::from_utf16_lossy(&buf[..end]);
        let expanded = if val_type == reg_expand {
            expand_env_vars(&raw)
        } else {
            raw
        };
        let cleaned = expanded.trim().trim_matches('"');
        (!cleaned.is_empty()).then(|| PathBuf::from(cleaned))
    }

    /// 展开 Windows 注册表 `REG_EXPAND_SZ` 中的 `%VAR%` 环境变量引用
    fn expand_env_vars(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(start) = rest.find('%') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            if let Some(end) = after.find('%') {
                let var_name = &after[..end];
                if !var_name.is_empty()
                    && let Ok(val) = std::env::var(var_name)
                {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var_name);
                    out.push('%');
                }
                rest = &after[end + 1..];
            } else {
                out.push_str(&rest[start..]);
                return out;
            }
        }
        out.push_str(rest);
        out
    }
}
