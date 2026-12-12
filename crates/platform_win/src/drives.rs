//! 本机逻辑磁盘盘符探测与 C 盘常规安全目录解析
//!
//! 为设置页提供自动检测的本地盘符列表（含卷标、文件系统类型与容量），
//! 并为默认索引模式提供 C 盘常规高价值目录集合（避免默认全扫 `C:\Windows` 等系统冗余目录）。

use std::path::PathBuf;

/// 探测到的本地逻辑磁盘信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalDriveInfo {
    /// 大写盘符前缀（如 `"C:"`、`"D:"`）
    pub drive: String,
    /// 磁盘卷标（如 `"系统"`、`"数据"`）
    pub volume_label: String,
    /// 文件系统类型（如 `"NTFS"`、`"exFAT"`）
    pub fs_name: String,
    /// 总容量（字节）
    pub total_bytes: u64,
    /// 可用空间（字节）
    pub free_bytes: u64,
    /// 是否为固定本地磁盘
    pub is_fixed: bool,
    /// 是否为系统所在盘（通常为 `C:`）
    pub is_system_drive: bool,
}

impl LogicalDriveInfo {
    pub fn is_ntfs(&self) -> bool {
        self.fs_name.eq_ignore_ascii_case("NTFS")
    }

    /// 格式化展示容量摘要（如 `"128 / 512 GB 可用"`）
    pub fn capacity_summary(&self) -> String {
        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        if self.total_bytes == 0 {
            return "未知容量".to_string();
        }
        format!(
            "{:.0} / {:.0} GB 可用",
            self.free_bytes as f64 / GB,
            self.total_bytes as f64 / GB
        )
    }
}

/// 枚举本机所有本地固定/可移动逻辑磁盘（优先按盘符升序排列）
#[cfg(windows)]
pub fn detect_logical_drives() -> Vec<LogicalDriveInfo> {
    use windows::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    };
    use windows::core::PCWSTR;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

    let system_drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .to_ascii_uppercase();

    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for slice in buf[..len].split(|&c| c == 0).filter(|s| !s.is_empty()) {
        let mut root_w = slice.to_vec();
        root_w.push(0);
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
        if drive_type != DRIVE_FIXED && drive_type != DRIVE_REMOVABLE {
            continue;
        }
        let root_str = String::from_utf16_lossy(slice);
        let drive = root_str.trim_end_matches('\\').to_ascii_uppercase();

        let mut label_buf = [0u16; 128];
        let mut fs_buf = [0u16; 64];
        let _ = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut label_buf),
                None,
                None,
                None,
                Some(&mut fs_buf),
            )
        };
        let label = utf16_z_to_string(&label_buf);
        let fs_name = utf16_z_to_string(&fs_buf);

        let (mut free_bytes, mut total_bytes) = (0u64, 0u64);
        let _ = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(root_w.as_ptr()),
                None,
                Some(&mut total_bytes),
                Some(&mut free_bytes),
            )
        };

        out.push(LogicalDriveInfo {
            is_system_drive: drive == system_drive,
            drive,
            volume_label: label,
            fs_name,
            total_bytes,
            free_bytes,
            is_fixed: drive_type == DRIVE_FIXED,
        });
    }
    out
}

#[cfg(not(windows))]
pub fn detect_logical_drives() -> Vec<LogicalDriveInfo> {
    Vec::new()
}

#[cfg(windows)]
fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// 解析默认的 C 盘常规高价值目录（用户常用目录 + 程序安装与开始菜单目录，跳过 `C:\Windows` 等系统底层目录）
pub fn default_c_common_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(&profile);
        for sub in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Videos",
            "Music",
            "OneDrive",
        ] {
            let p = base.join(sub);
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    if let Ok(pub_dir) = std::env::var("PUBLIC") {
        let p = PathBuf::from(pub_dir).join("Desktop");
        if p.is_dir() {
            dirs.push(p);
        }
    }
    // 补齐 C 盘常用程序目录（侧重快速启动程序场景）
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(val) = std::env::var(env_key) {
            let p = PathBuf::from(val);
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local_app).join("Programs");
        if p.is_dir() {
            dirs.push(p);
        }
    }
    for env_key in ["APPDATA", "ProgramData"] {
        if let Ok(base) = std::env::var(env_key) {
            let p = PathBuf::from(base)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    dirs
}
