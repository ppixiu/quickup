//! 图形化安装/卸载后台执行引擎与原生目录选择器
//!
//! 所有外部系统命令（`sc.exe` / `taskkill.exe` / `reg.exe` / `powershell.exe`）均附加
//! `CREATE_NO_WINDOW`，保证安装与卸载全程零黑框闪烁。

use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::HWND;

pub const APP_VERSION: &str = "1.1.0";
pub const SERVICE_NAME: &str = "QuickUpIndexService";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(not(test))]
const LAUNCHER_BYTES: &[u8] = include_bytes!("../../../target/release/quickup.exe");
#[cfg(test)]
const LAUNCHER_BYTES: &[u8] = b"";

#[cfg(not(test))]
const SERVICE_BYTES: &[u8] = include_bytes!("../../../target/release/quickup_index_service.exe");
#[cfg(test)]
const SERVICE_BYTES: &[u8] = b"";

/// 已安装旧版 QuickUp 探测信息
#[derive(Debug, Clone)]
pub struct ExistingInstall {
    pub install_dir: PathBuf,
    pub version: String,
    pub has_legacy_binary: bool,
}

/// 根据已安装版本与目标路径自动判定的部署策略
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeStrategy {
    /// 未检测到旧版本，执行全新安装
    FreshInstall,
    /// 同目录且同主版本（平滑原地覆盖升级，保留配置与数据）
    InPlaceUpgrade { prev_version: String },
    /// 跨大版本、安装目录变更、旧架构残留或版本降级：先卸载旧版再全新安装
    UninstallThenInstall {
        prev_dir: PathBuf,
        prev_version: String,
        reason: &'static str,
    },
}

/// 用户在图形界面上勾选的安装选项
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub install_dir: PathBuf,
    pub existing_install: Option<ExistingInstall>,
    pub uninstall_existing_first: bool,
    pub install_service: bool,
    pub create_start_menu: bool,
    pub create_desktop: bool,
    pub launch_after: bool,
}

/// 默认安装目录：`C:\Program Files\nookloom\quickup`
pub fn default_install_dir() -> PathBuf {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    PathBuf::from(pf).join("nookloom").join("quickup")
}

/// 自动检测本机是否已安装 QuickUp（先读 HKLM 卸载注册表，再兜底扫描标准与历史安装目录）
pub fn detect_existing_install() -> Option<ExistingInstall> {
    if let Some((dir, ver)) = read_uninstall_registry() {
        let has_legacy = dir.join("launcher_app.exe").exists() || dir.join("index_service.exe").exists();
        if dir.exists() || !ver.is_empty() {
            return Some(ExistingInstall {
                install_dir: dir,
                version: if ver.is_empty() { "未知版本".to_string() } else { ver },
                has_legacy_binary: has_legacy,
            });
        }
    }
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    for candidate in [
        PathBuf::from(&pf).join("nookloom").join("quickup"),
        PathBuf::from(&pf).join("QuickUp"),
    ] {
        let has_new = candidate.join("quickup.exe").exists();
        let has_legacy = candidate.join("launcher_app.exe").exists();
        if has_new || has_legacy {
            return Some(ExistingInstall {
                install_dir: candidate,
                version: if has_legacy { "0.1.0 (旧版)".to_string() } else { "已安装版本".to_string() },
                has_legacy_binary: has_legacy,
            });
        }
    }
    None
}

/// 按旧版信息与当前选定目录自动决策「直接原地升级」或「先卸载原程序再安装」
pub fn decide_upgrade_strategy(
    existing: Option<&ExistingInstall>,
    target_dir: &Path,
) -> UpgradeStrategy {
    let Some(old) = existing else {
        return UpgradeStrategy::FreshInstall;
    };
    let same_dir = normalize_path(&old.install_dir) == normalize_path(target_dir);
    if !same_dir {
        return UpgradeStrategy::UninstallThenInstall {
            prev_dir: old.install_dir.clone(),
            prev_version: old.version.clone(),
            reason: "安装路径已变更，将先卸载原目录旧程序以防双份残留",
        };
    }
    if old.has_legacy_binary {
        return UpgradeStrategy::UninstallThenInstall {
            prev_dir: old.install_dir.clone(),
            prev_version: old.version.clone(),
            reason: "检测到旧架构程序文件，将先彻底清理旧版再安装",
        };
    }
    let cur = parse_semver(APP_VERSION);
    let prev = parse_semver(&old.version);
    match (prev, cur) {
        (Some(p), Some(c)) if p.0 != c.0 => UpgradeStrategy::UninstallThenInstall {
            prev_dir: old.install_dir.clone(),
            prev_version: old.version.clone(),
            reason: "跨大版本升级，推荐先卸载原版服务与程序再全新部署",
        },
        (Some(p), Some(c)) if p > c => UpgradeStrategy::UninstallThenInstall {
            prev_dir: old.install_dir.clone(),
            prev_version: old.version.clone(),
            reason: "目标版本低于当前已安装版本，将先卸载原版再安装",
        },
        _ => UpgradeStrategy::InPlaceUpgrade {
            prev_version: old.version.clone(),
        },
    }
}

fn normalize_path(p: &Path) -> String {
    p.display()
        .to_string()
        .trim()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn parse_semver(ver: &str) -> Option<(u32, u32, u32)> {
    let clean = ver.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let patch_raw = parts.next().unwrap_or("0");
    let patch_digits: String = patch_raw.chars().take_while(|c| c.is_ascii_digit()).collect();
    let patch = patch_digits.parse::<u32>().unwrap_or(0);
    Some((major, minor, patch))
}

/// 生成带 `CREATE_NO_WINDOW` 标志的静默系统命令
fn silent_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// 执行完整安装或升级流程并实时回调 `(进度 0..=100, 状态文本)`
pub fn run_install(
    opts: &InstallOptions,
    on_progress: impl Fn(u32, &str),
) -> Result<(), String> {
    let dir = &opts.install_dir;
    on_progress(10, "正在停止旧版进程与索引服务...");
    stop_running_processes_and_service();

    if opts.uninstall_existing_first
        && let Some(prev) = &opts.existing_install
    {
        on_progress(24, "正在卸载并清理原位置旧版程序与注册表项...");
        cleanup_previous_installation(&prev.install_dir, dir);
    }

    on_progress(40, "正在释放 quickup.exe 与索引服务文件...");
    fs::create_dir_all(dir).map_err(|e| format!("创建安装目录失败 ({})：{e}", dir.display()))?;
    let launcher_exe = dir.join("quickup.exe");
    let service_exe = dir.join("quickup_index_service.exe");
    let uninstall_exe = dir.join("uninstall.exe");
    fs::write(&launcher_exe, LAUNCHER_BYTES)
        .map_err(|e| format!("写入 quickup.exe 失败：{e}"))?;
    fs::write(&service_exe, SERVICE_BYTES)
        .map_err(|e| format!("写入 quickup_index_service.exe 失败：{e}"))?;
    if let Ok(self_exe) = std::env::current_exe()
        && self_exe != uninstall_exe
    {
        let _ = fs::copy(&self_exe, &uninstall_exe);
    }

    if opts.install_service {
        on_progress(64, "正在注册并启动 NTFS 实时索引系统服务...");
        register_and_start_service(&service_exe)?;
    } else {
        on_progress(64, "已跳过系统服务注册（将采用进程内自研索引）");
    }

    on_progress(82, "正在更新快捷方式、卸载项与开机自启路径...");
    create_shortcuts(&launcher_exe, dir, opts.create_start_menu, opts.create_desktop);
    register_add_remove_programs(dir, &launcher_exe, &uninstall_exe);
    sync_autostart_if_enabled(&launcher_exe);

    if opts.launch_after {
        on_progress(95, "正在以普通用户权限启动 QuickUp...");
        let _ = Command::new("explorer.exe").arg(&launcher_exe).spawn();
    }

    on_progress(100, "安装完成！可通过系统托盘或快捷键唤起 QuickUp");
    Ok(())
}

/// 执行完整卸载流程并实时汇报进度
pub fn run_uninstall(on_progress: impl Fn(u32, &str)) -> Result<(), String> {
    let dir = resolve_installed_dir();
    on_progress(20, "正在停止 QuickUp 与系统索引服务...");
    stop_running_processes_and_service();

    on_progress(55, "正在移除快捷方式与系统应用卸载项...");
    remove_shortcuts();
    let _ = silent_cmd("reg.exe")
        .args([
            "delete",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\QuickUp",
            "/f",
        ])
        .status();

    on_progress(85, "正在清理安装目录程序文件...");
    let _ = fs::remove_file(dir.join("quickup.exe"));
    let _ = fs::remove_file(dir.join("quickup_index_service.exe"));
    let cleanup = format!("ping 127.0.0.1 -n 3 > nul & rmdir /S /Q \"{}\"", dir.display());
    let _ = silent_cmd("cmd.exe").args(["/C", &cleanup]).spawn();

    on_progress(100, "QuickUp 与索引服务已卸载完成");
    Ok(())
}

fn resolve_installed_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
        && (parent.join("quickup.exe").exists() || parent.join("launcher_app.exe").exists())
    {
        return parent.to_path_buf();
    }
    if let Some(existing) = detect_existing_install() {
        return existing.install_dir;
    }
    default_install_dir()
}

/// 清理原位置旧版二进制、旧快捷方式与卸载注册表项（保留用户 `%APPDATA%` 配置数据）
fn cleanup_previous_installation(prev_dir: &Path, new_dir: &Path) {
    remove_shortcuts();
    let _ = silent_cmd("reg.exe")
        .args([
            "delete",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\QuickUp",
            "/f",
        ])
        .status();

    for name in [
        "quickup.exe",
        "quickup_index_service.exe",
        "launcher_app.exe",
        "index_service.exe",
        "uninstall.exe",
    ] {
        let p = prev_dir.join(name);
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }
    // 若用户更换了安装目录，尝试移除已清空的旧安装目录避免桌面/系统残留空壳
    if normalize_path(prev_dir) != normalize_path(new_dir) {
        let _ = fs::remove_dir(prev_dir);
    }
}

/// 读取 HKLM 卸载注册表中的原安装目录与版本号
fn read_uninstall_registry() -> Option<(PathBuf, String)> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW};
    use windows::core::PCWSTR;

    let subkey = to_wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\QuickUp");
    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_err() {
        return None;
    }
    let loc = read_reg_sz(hkey, "InstallLocation");
    let ver = read_reg_sz(hkey, "DisplayVersion").unwrap_or_default();
    unsafe { let _ = RegCloseKey(hkey); }
    loc.filter(|s| !s.trim().is_empty()).map(|s| (PathBuf::from(s.trim()), ver))
}

fn read_reg_sz(hkey: windows::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{REG_VALUE_TYPE, RegQueryValueExW};
    use windows::core::PCWSTR;

    let val_w = to_wide(name);
    let mut size: u32 = 0;
    let mut kind = REG_VALUE_TYPE(0);
    unsafe {
        if RegQueryValueExW(hkey, PCWSTR(val_w.as_ptr()), None, Some(&mut kind), None, Some(&mut size)).is_err()
            || size < 2
        {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        if RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

/// 若当前用户已启用 QuickUp 开机自启，升级/换目录后自动把注册表路径刷新为新版 `quickup.exe`
fn sync_autostart_if_enabled(launcher_exe: &Path) {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    let subkey = to_wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run");
    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    };
    if status.is_err() {
        return;
    }
    if read_reg_sz(hkey, "QuickUp").is_some() {
        let val_name = to_wide("QuickUp");
        let cmd = to_wide(&format!("\"{}\"", launcher_exe.display()));
        let bytes = unsafe { std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * 2) };
        unsafe {
            let _ = RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), Some(0), REG_SZ, Some(bytes));
        }
    }
    unsafe { let _ = RegCloseKey(hkey); }
}

fn stop_running_processes_and_service() {
    let _ = silent_cmd("taskkill.exe").args(["/F", "/IM", "quickup.exe"]).status();
    let _ = silent_cmd("taskkill.exe").args(["/F", "/IM", "launcher_app.exe"]).status();
    let _ = silent_cmd("sc.exe").args(["stop", SERVICE_NAME]).status();
    thread::sleep(Duration::from_millis(600));
    let _ = silent_cmd("taskkill.exe").args(["/F", "/IM", "quickup_index_service.exe"]).status();
    let _ = silent_cmd("taskkill.exe").args(["/F", "/IM", "index_service.exe"]).status();
    let _ = silent_cmd("sc.exe").args(["delete", SERVICE_NAME]).status();
    thread::sleep(Duration::from_millis(500));
}

fn register_and_start_service(service_exe: &Path) -> Result<(), String> {
    let bin_path = format!("\"{}\" --service", service_exe.display());
    let status = silent_cmd("sc.exe")
        .args([
            "create",
            SERVICE_NAME,
            "binPath=",
            &bin_path,
            "start=",
            "auto",
            "DisplayName=",
            "QuickUp File Index Service",
        ])
        .status()
        .map_err(|e| format!("调用 sc.exe create 失败：{e}"))?;
    if !status.success() {
        return Err("注册 Windows 服务失败（请确认已授予管理员 UAC 权限）".to_string());
    }
    let _ = silent_cmd("sc.exe")
        .args([
            "description",
            SERVICE_NAME,
            "QuickUp 自研 NTFS 实时文件索引后台服务（支持中文拼音全盘秒搜）",
        ])
        .status();
    let _ = silent_cmd("sc.exe")
        .args([
            "failure",
            SERVICE_NAME,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/10000/restart/30000",
        ])
        .status();
    let _ = silent_cmd("sc.exe").args(["start", SERVICE_NAME]).status();
    Ok(())
}

fn create_shortcuts(launcher_exe: &Path, work_dir: &Path, start_menu: bool, desktop: bool) {
    let mut targets = Vec::new();
    if start_menu {
        let dir = PathBuf::from(
            std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()),
        )
        .join(r"Microsoft\Windows\Start Menu\Programs\QuickUp");
        let _ = fs::create_dir_all(&dir);
        targets.push(dir.join("QuickUp.lnk"));
    }
    if desktop {
        let dir = PathBuf::from(
            std::env::var("PUBLIC").unwrap_or_else(|_| r"C:\Users\Public".into()),
        )
        .join("Desktop");
        targets.push(dir.join("QuickUp.lnk"));
    }
    if targets.is_empty() {
        return;
    }

    let list_ps: Vec<String> = targets.iter().map(|p| format!("'{}'", p.display())).collect();
    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         foreach ($lnk in @({})) {{ \
           $s = $ws.CreateShortcut($lnk); \
           $s.TargetPath = '{}'; \
           $s.WorkingDirectory = '{}'; \
           $s.Description = 'QuickUp 桌面快速启动器'; \
           $s.Save() \
         }}",
        list_ps.join(","),
        launcher_exe.display(),
        work_dir.display()
    );
    let _ = silent_cmd("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .status();
}

fn remove_shortcuts() {
    let start_menu = PathBuf::from(
        std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()),
    )
    .join(r"Microsoft\Windows\Start Menu\Programs\QuickUp");
    let desktop_lnk = PathBuf::from(
        std::env::var("PUBLIC").unwrap_or_else(|_| r"C:\Users\Public".into()),
    )
    .join(r"Desktop\QuickUp.lnk");
    let _ = fs::remove_dir_all(start_menu);
    let _ = fs::remove_file(desktop_lnk);
}

fn register_add_remove_programs(dir: &Path, launcher_exe: &Path, uninstall_exe: &Path) {
    let key = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\QuickUp";
    let uninst = format!("\"{}\" --uninstall", uninstall_exe.display());
    for (name, val) in [
        ("DisplayName", "QuickUp 快速启动器".to_string()),
        ("DisplayVersion", APP_VERSION.to_string()),
        ("Publisher", "Nookloom".to_string()),
        ("InstallLocation", dir.display().to_string()),
        ("DisplayIcon", launcher_exe.display().to_string()),
        ("UninstallString", uninst),
    ] {
        let _ = silent_cmd("reg.exe")
            .args(["add", key, "/v", name, "/t", "REG_SZ", "/d", &val, "/f"])
            .status();
    }
}

/// 弹出 Windows 原生文件夹选择框供用户自定义安装目录
pub fn pick_install_folder(owner: HWND) -> Option<PathBuf> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let res = (|| -> Option<PathBuf> {
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()? };
        let mut opts = unsafe { dialog.GetOptions().ok()? };
        opts |= FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS;
        unsafe { dialog.SetOptions(opts).ok()? };
        let title_w = to_wide("选择 QuickUp 安装目录");
        unsafe {
            let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
            dialog.Show(Some(owner)).ok()?;
        }
        let item = unsafe { dialog.GetResult().ok()? };
        let raw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).ok()? };
        let text = unsafe { raw.to_string().ok() };
        unsafe { CoTaskMemFree(Some(raw.0.cast())) };
        text.map(PathBuf::from)
    })();
    if hr.is_ok() {
        unsafe { CoUninitialize() };
    }
    res
}

/// UTF-8 字符串转 NUL 结尾 UTF-16 缓冲
pub fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_strategy_handles_fresh_inplace_major_and_relocation() {
        let dir_a = PathBuf::from(r"C:\Program Files\nookloom\quickup");
        let dir_b = PathBuf::from(r"D:\Apps\QuickUp");

        assert_eq!(decide_upgrade_strategy(None, &dir_a), UpgradeStrategy::FreshInstall);

        let same_major = ExistingInstall {
            install_dir: dir_a.clone(),
            version: "1.0.0".to_string(),
            has_legacy_binary: false,
        };
        assert!(matches!(
            decide_upgrade_strategy(Some(&same_major), &dir_a),
            UpgradeStrategy::InPlaceUpgrade { .. }
        ));

        // 变更安装路径必须先卸载原目录
        assert!(matches!(
            decide_upgrade_strategy(Some(&same_major), &dir_b),
            UpgradeStrategy::UninstallThenInstall { .. }
        ));

        // 跨大版本升级（0.1.0 -> 1.0.1）必须先卸载旧版
        let old_major = ExistingInstall {
            install_dir: dir_a.clone(),
            version: "0.1.0".to_string(),
            has_legacy_binary: false,
        };
        assert!(matches!(
            decide_upgrade_strategy(Some(&old_major), &dir_a),
            UpgradeStrategy::UninstallThenInstall { .. }
        ));
    }
}
