//! QuickUp Windows 一体化安装/卸载程序（v0.1.0）
//!
//! - 内嵌 Release 版 `launcher_app.exe` 与 `index_service.exe`（零外部依赖单文件安装包）
//! - 自动请求 UAC 管理员权限，部署至 `C:\Program Files\QuickUp`
//! - 注册并启动开机自启的 `QuickUpIndexService` Windows 系统服务（NTFS USN 实时索引）
//! - 创建开始菜单与桌面快捷方式，写入 Windows「应用与功能」标准卸载注册表项
//! - 安装完成后通过 `explorer.exe` 以普通用户权限启动 `launcher_app.exe`（不继承管理员权限）

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

const APP_VERSION: &str = "0.1.0";
const SERVICE_NAME: &str = "QuickUpIndexService";
const LAUNCHER_BYTES: &[u8] = include_bytes!("../../../target/release/quickup.exe");
const SERVICE_BYTES: &[u8] = include_bytes!("../../../target/release/quickup_index_service.exe");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let silent = args.iter().any(|a| a.eq_ignore_ascii_case("--silent") || a.eq_ignore_ascii_case("/S"));
    let exe_is_uninstaller = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|n| n.contains("uninstall"));
    let uninstall_mode = exe_is_uninstaller
        || args.iter().any(|a| a.eq_ignore_ascii_case("--uninstall") || a.eq_ignore_ascii_case("/uninstall"));

    let res = if uninstall_mode {
        run_uninstall(silent)
    } else {
        run_install(silent)
    };

    if let Err(err) = res {
        eprintln!("\n[错误] 操作失败：{err}");
        if !silent {
            wait_enter("按回车键退出...");
        }
        std::process::exit(1);
    }
    if !silent {
        wait_enter("\n操作已完成，按回车键关闭窗口...");
    }
}

fn install_dir() -> PathBuf {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    PathBuf::from(pf).join("nookloom").join("quickup")
}

fn run_install(silent: bool) -> Result<(), String> {
    let dir = install_dir();
    println!("================================================");
    println!("  QuickUp v{APP_VERSION} 桌面快速启动器安装程序");
    println!("================================================");
    println!("安装目录：{}", dir.display());
    println!("系统服务：{SERVICE_NAME}（NTFS 实时索引，自动启动）");

    if !silent {
        print!("\n按回车键开始安装（Ctrl+C 取消）...");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
    }

    println!("\n[1/5] 停止旧进程与旧索引服务...");
    stop_running_processes_and_service();

    println!("[2/5] 释放程序文件至 {} ...", dir.display());
    fs::create_dir_all(&dir).map_err(|e| format!("创建安装目录失败: {e}"))?;
    let launcher_exe = dir.join("quickup.exe");
    let service_exe = dir.join("quickup_index_service.exe");
    let uninstall_exe = dir.join("uninstall.exe");
    fs::write(&launcher_exe, LAUNCHER_BYTES).map_err(|e| format!("写入 quickup.exe 失败: {e}"))?;
    fs::write(&service_exe, SERVICE_BYTES).map_err(|e| format!("写入 quickup_index_service.exe 失败: {e}"))?;
    if let Ok(self_exe) = std::env::current_exe()
        && !self_exe.eq(&uninstall_exe)
    {
        let _ = fs::copy(&self_exe, &uninstall_exe);
    }

    println!("[3/5] 注册并启动 Windows 服务 {SERVICE_NAME}...");
    register_and_start_service(&service_exe)?;

    println!("[4/5] 创建开始菜单/桌面快捷方式并写入系统卸载项...");
    create_shortcuts(&launcher_exe, &dir);
    register_add_remove_programs(&dir, &launcher_exe, &uninstall_exe);

    println!("[5/5] 以普通用户权限启动 QuickUp...");
    // 通过 explorer.exe 间接地以标准用户权限拉起 UI 主程序，不继承安装程序的管理员令牌
    let _ = Command::new("explorer.exe").arg(&launcher_exe).spawn();
    println!("\n✓ QuickUp v{APP_VERSION} 安装成功！服务已后台就绪，使用快捷键即可唤起快搜框。");
    Ok(())
}

fn run_uninstall(silent: bool) -> Result<(), String> {
    let dir = install_dir();
    println!("================================================");
    println!("  QuickUp v{APP_VERSION} 卸载程序");
    println!("================================================");

    if !silent {
        print!("\n将移除 QuickUp 程序及系统服务 {SERVICE_NAME}，按回车确认卸载...");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
    }

    println!("\n[1/3] 停止进程并卸载 Windows 服务 {SERVICE_NAME}...");
    stop_running_processes_and_service();

    println!("[2/3] 清理快捷方式与系统卸载注册表项...");
    remove_shortcuts();
    let _ = Command::new("reg.exe")
        .args(["delete", r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\QuickUp", "/f"])
        .status();

    println!("[3/3] 清理安装目录 {} ...", dir.display());
    let _ = fs::remove_file(dir.join("quickup.exe"));
    let _ = fs::remove_file(dir.join("quickup_index_service.exe"));
    // 通过延迟子进程自清理 uninstall.exe 与安装目录（忽略锁定失败）
    let cleanup = format!(
        "ping 127.0.0.1 -n 3 > nul & rmdir /S /Q \"{}\"",
        dir.display()
    );
    let _ = Command::new("cmd.exe").args(["/C", &cleanup]).spawn();

    println!("\n✓ QuickUp 已卸载完成（用户配置与日志保留在 AppData 中，如需彻底清除可手动删除）。");
    Ok(())
}

fn stop_running_processes_and_service() {
    let _ = Command::new("taskkill.exe").args(["/F", "/IM", "quickup.exe"]).status();
    let _ = Command::new("taskkill.exe").args(["/F", "/IM", "launcher_app.exe"]).status();
    let _ = Command::new("sc.exe").args(["stop", SERVICE_NAME]).status();
    thread::sleep(Duration::from_millis(600));
    let _ = Command::new("taskkill.exe").args(["/F", "/IM", "quickup_index_service.exe"]).status();
    let _ = Command::new("taskkill.exe").args(["/F", "/IM", "index_service.exe"]).status();
    let _ = Command::new("sc.exe").args(["delete", SERVICE_NAME]).status();
    thread::sleep(Duration::from_millis(500));
}

fn register_and_start_service(service_exe: &Path) -> Result<(), String> {
    let bin_path = format!("\"{}\" --service", service_exe.display());
    let status = Command::new("sc.exe")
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
        .map_err(|e| format!("调用 sc.exe create 失败: {e}"))?;
    if !status.success() {
        return Err("注册 Windows 服务失败（请确认已通过管理员 UAC 授权）".to_string());
    }
    let _ = Command::new("sc.exe")
        .args([
            "description",
            SERVICE_NAME,
            "QuickUp 自研 NTFS 实时文件索引后台服务（支持中文拼音全盘秒搜）",
        ])
        .status();
    let _ = Command::new("sc.exe")
        .args([
            "failure",
            SERVICE_NAME,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/10000/restart/30000",
        ])
        .status();
    let start_st = Command::new("sc.exe")
        .args(["start", SERVICE_NAME])
        .status()
        .map_err(|e| format!("启动服务失败: {e}"))?;
    if !start_st.success() {
        eprintln!("[提示] 服务已注册为开机自启，首次拉起返回非零状态，请稍候检查服务管理器。");
    }
    Ok(())
}

fn create_shortcuts(launcher_exe: &Path, work_dir: &Path) {
    let start_menu = PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()))
        .join(r"Microsoft\Windows\Start Menu\Programs\QuickUp");
    let _ = fs::create_dir_all(&start_menu);
    let desktop = PathBuf::from(std::env::var("PUBLIC").unwrap_or_else(|_| r"C:\Users\Public".into()))
        .join("Desktop");

    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         foreach ($lnk in @('{}','{}')) {{ \
           $s = $ws.CreateShortcut($lnk); \
           $s.TargetPath = '{}'; \
           $s.WorkingDirectory = '{}'; \
           $s.Description = 'QuickUp 快速启动器'; \
           $s.Save() \
         }}",
        start_menu.join("QuickUp.lnk").display(),
        desktop.join("QuickUp.lnk").display(),
        launcher_exe.display(),
        work_dir.display()
    );
    let _ = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .status();
}

fn remove_shortcuts() {
    let start_menu = PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()))
        .join(r"Microsoft\Windows\Start Menu\Programs\QuickUp");
    let desktop_lnk = PathBuf::from(std::env::var("PUBLIC").unwrap_or_else(|_| r"C:\Users\Public".into()))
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
        let _ = Command::new("reg.exe")
            .args(["add", key, "/v", name, "/t", "REG_SZ", "/d", &val, "/f"])
            .status();
    }
}

fn wait_enter(prompt: &str) {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
}
