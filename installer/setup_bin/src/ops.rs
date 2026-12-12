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

pub const APP_VERSION: &str = "1.0.1";
pub const SERVICE_NAME: &str = "QuickUpIndexService";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const LAUNCHER_BYTES: &[u8] = include_bytes!("../../../target/release/quickup.exe");
const SERVICE_BYTES: &[u8] = include_bytes!("../../../target/release/quickup_index_service.exe");

/// 用户在图形界面上勾选的安装选项
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub install_dir: PathBuf,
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

/// 生成带 `CREATE_NO_WINDOW` 标志的静默系统命令
fn silent_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// 执行完整安装流程并实时回调 `(进度 0..=100, 状态文本)`
pub fn run_install(
    opts: &InstallOptions,
    on_progress: impl Fn(u32, &str),
) -> Result<(), String> {
    let dir = &opts.install_dir;
    on_progress(10, "正在停止旧版进程与索引服务...");
    stop_running_processes_and_service();

    on_progress(35, "正在释放 quickup.exe 与索引服务文件...");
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
        on_progress(62, "正在注册并启动 NTFS 实时索引系统服务...");
        register_and_start_service(&service_exe)?;
    } else {
        on_progress(62, "已跳过系统服务注册（将采用进程内自研索引）");
    }

    on_progress(82, "正在创建快捷方式并写入系统卸载项...");
    create_shortcuts(&launcher_exe, dir, opts.create_start_menu, opts.create_desktop);
    register_add_remove_programs(dir, &launcher_exe, &uninstall_exe);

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
        && parent.join("quickup.exe").exists()
    {
        return parent.to_path_buf();
    }
    default_install_dir()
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
