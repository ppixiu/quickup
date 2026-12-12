//! 磁盘索引构建器：优先 NTFS `FSCTL_ENUM_USN_DATA` 毫秒全盘扫描，无管理员权限时自动降级目录扫描

use crate::index::{MultiVolumeIndex, VolumeIndex};
use crate::rules::CompiledExcludeRules;
use launcher_protocol::IndexScopeSpec;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// 流式构建索引：优先 NTFS `FSCTL_ENUM_USN_DATA`（仅扫描已勾选盘符），无权限自动降级逐卷目录遍历
pub fn build_volumes_streaming(
    scope: &IndexScopeSpec,
    excludes: &CompiledExcludeRules,
    index: &Arc<RwLock<MultiVolumeIndex>>,
) -> (bool, Vec<(char, usize)>) {
    let mut ntfs_watchers = Vec::new();
    let mut valid_prefixes = Vec::new();
    let mut ntfs_count = 0usize;

    #[cfg(windows)]
    {
        let wanted_drives = resolve_target_drive_chars(scope);
        let sys_drive = std::env::var("SystemDrive")
            .unwrap_or_else(|_| "C:".to_string())
            .chars()
            .next()
            .unwrap_or('C')
            .to_ascii_uppercase();

        for drive in wanted_drives {
            // 若用户对 C 盘选择了“仅常规目录”，优先走轻量目录扫描避免把海量 C:\Windows 塞入内存
            if drive == sys_drive && scope.c_drive_common_only {
                scan_c_common_volume(excludes, index);
                valid_prefixes.push(format!("{drive}:"));
                continue;
            }
            match scan_ntfs_volume(drive) {
                Ok(vol) => {
                    tracing::info!(drive = %format!("{drive}:"), entries = vol.nodes.len(), "NTFS USN 单卷建库完成");
                    index.write().expect("索引写锁异常").upsert_volume(vol, true);
                    valid_prefixes.push(format!("{drive}:"));
                    ntfs_watchers.push((drive, ntfs_count));
                    ntfs_count += 1;
                }
                Err(err) => {
                    tracing::debug!(drive = %format!("{drive}:"), error = %err, "无 NTFS 卷句柄权限，改由普通权限扫描");
                }
            }
        }
    }

    if ntfs_count > 0 {
        if !scope.custom_dirs.is_empty() {
            scan_custom_dirs_volume(&scope.custom_dirs, excludes, index);
            valid_prefixes.push(String::new());
        }
        index.write().expect("索引写锁异常").retain_volumes(&valid_prefixes);
        return (true, ntfs_watchers);
    }

    scan_normal_drives_streaming(scope, excludes, index);
    (false, Vec::new())
}

/// 纯普通权限按盘逐卷流式扫描（默认仅扫 C 盘常规目录 + 用户勾选盘符，逐卷替换杜绝 200MB 内存尖峰）
pub fn scan_normal_drives_streaming(
    scope: &IndexScopeSpec,
    excludes: &CompiledExcludeRules,
    index: &Arc<RwLock<MultiVolumeIndex>>,
) {
    let sys_drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .chars()
        .next()
        .unwrap_or('C')
        .to_ascii_uppercase();

    let mut valid_prefixes = Vec::new();
    for drive in resolve_target_drive_chars(scope) {
        let prefix = format!("{drive}:");
        if drive == sys_drive && scope.c_drive_common_only {
            scan_c_common_volume(excludes, index);
        } else {
            let root_str = format!("{drive}:\\");
            let mut vol = VolumeIndex::new(prefix.clone(), 0);
            let mut next_id: u64 = 1;
            walk_dir_fast(Path::new(&root_str), 0, 0, &mut next_id, 600_000, excludes, &mut vol);
            let count = vol.nodes.len();
            if count > 0 {
                index.write().expect("索引写锁异常").upsert_volume(vol, false);
            }
            tracing::info!(drive = %prefix, entries = count, "普通权限单盘逐卷扫描完成");
        }
        valid_prefixes.push(prefix);
    }

    if !scope.custom_dirs.is_empty() {
        scan_custom_dirs_volume(&scope.custom_dirs, excludes, index);
        valid_prefixes.push(String::new());
    }

    // 清理已被用户取消勾选的旧卷，立即释放对应内存
    index.write().expect("索引写锁异常").retain_volumes(&valid_prefixes);
}

fn resolve_target_drive_chars(scope: &IndexScopeSpec) -> Vec<char> {
    let mut out: Vec<char> = scope
        .indexed_drives
        .iter()
        .filter_map(|s| s.trim().chars().next())
        .map(|c| c.to_ascii_uppercase())
        .filter(|c| c.is_ascii_alphabetic())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn scan_c_common_volume(excludes: &CompiledExcludeRules, index: &Arc<RwLock<MultiVolumeIndex>>) {
    // (目录路径, 最大扫描深度)：程序目录适度控深，既完整收录应用主程序又不被深层运行时资源淹没
    let mut roots: Vec<(PathBuf, usize)> = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(&profile);
        for sub in ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music", "OneDrive"] {
            let p = base.join(sub);
            if p.is_dir() {
                roots.push((p, 12));
            }
        }
    }
    if let Ok(pub_dir) = std::env::var("PUBLIC") {
        let p = PathBuf::from(pub_dir).join("Desktop");
        if p.is_dir() {
            roots.push((p, 6));
        }
    }
    // 补齐 C 盘核心程序目录（Program Files / Local Programs / 开始菜单），强化程序启动场景覆盖
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(val) = std::env::var(env_key) {
            let p = PathBuf::from(val);
            if p.is_dir() {
                roots.push((p, 4));
            }
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local_app).join("Programs");
        if p.is_dir() {
            roots.push((p, 4));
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
                roots.push((p, 6));
            }
        }
    }

    let sys_prefix = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .to_ascii_uppercase();
    let mut vol = VolumeIndex::new(sys_prefix.clone(), 0);
    let mut next_id: u64 = 1;
    for (root, max_depth) in roots {
        let rel = root
            .to_string_lossy()
            .trim_start_matches(&sys_prefix)
            .trim_start_matches('\\')
            .to_string();
        if rel.is_empty() {
            continue;
        }
        let root_id = next_id;
        next_id += 1;
        vol.upsert_entry(root_id, 0, &rel, true);
        walk_dir_fast_depth(&root, root_id, 0, max_depth, &mut next_id, 350_000, excludes, &mut vol);
    }
    let count = vol.nodes.len();
    index.write().expect("索引写锁异常").upsert_volume(vol, false);
    tracing::info!(drive = %sys_prefix, entries = count, "C 盘常规用户目录与程序目录扫描完成");
}

fn scan_custom_dirs_volume(
    custom_dirs: &[String],
    excludes: &CompiledExcludeRules,
    index: &Arc<RwLock<MultiVolumeIndex>>,
) {
    let mut vol = VolumeIndex::new("", 0);
    let mut next_id: u64 = 1;
    for raw in custom_dirs {
        let root = PathBuf::from(raw.trim());
        if !root.is_dir() {
            continue;
        }
        let root_str = root.to_string_lossy().to_string();
        let root_id = next_id;
        next_id += 1;
        vol.upsert_entry(root_id, 0, &root_str, true);
        walk_dir_fast(&root, root_id, 0, &mut next_id, 500_000, excludes, &mut vol);
    }
    index.write().expect("索引写锁异常").upsert_volume(vol, false);
}

fn walk_dir_fast(
    dir: &Path,
    parent_id: u64,
    depth: usize,
    next_id: &mut u64,
    cap: usize,
    excludes: &CompiledExcludeRules,
    vol: &mut VolumeIndex,
) {
    walk_dir_fast_depth(dir, parent_id, depth, 14, next_id, cap, excludes, vol);
}

#[allow(clippy::too_many_arguments)]
fn walk_dir_fast_depth(
    dir: &Path,
    parent_id: u64,
    depth: usize,
    max_depth: usize,
    next_id: &mut u64,
    cap: usize,
    excludes: &CompiledExcludeRules,
    vol: &mut VolumeIndex,
) {
    if depth > max_depth || vol.nodes.len() >= cap {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if vol.nodes.len() >= cap {
            break;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let is_dir = ft.is_dir();
        let entry_path = entry.path();

        let is_hidden_or_sys = is_entry_hidden_or_system(&entry);
        if is_dir {
            let full_str = entry_path.to_string_lossy();
            if excludes.should_prune_dir(name, &full_str, is_hidden_or_sys) {
                continue;
            }
        } else {
            if excludes.ignore_hidden_and_system && is_hidden_or_sys {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if excludes.should_exclude_name_bytes(lower.as_bytes()) {
                continue;
            }
        }

        let id = *next_id;
        *next_id += 1;
        vol.upsert_entry(id, parent_id, name, is_dir);
        if is_dir && !ft.is_symlink() {
            walk_dir_fast_depth(&entry_path, id, depth + 1, max_depth, next_id, cap, excludes, vol);
        }
    }
}

#[cfg(windows)]
fn is_entry_hidden_or_system(entry: &fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    // 仅检测 HIDDEN 属性；Windows 会给自定义图标目录（如 Documents/开始菜单/OneDrive）打 SYSTEM 标记，切勿按 SYSTEM 误剪枝
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    entry
        .metadata()
        .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn is_entry_hidden_or_system(entry: &fs::DirEntry) -> bool {
    entry.file_name().to_str().is_some_and(|n| n.starts_with('.'))
}

/// 后台增量监听线程（占位接入：NTFS 卷运行期定期追平 USN Journal 变更）
pub fn spawn_usn_watchers(
    watchers: Vec<(char, usize)>,
    index: Arc<RwLock<MultiVolumeIndex>>,
) {
    #[cfg(windows)]
    for (drive, vol_idx) in watchers {
        let idx_ref = index.clone();
        std::thread::Builder::new()
            .name(format!("quickup-usn-{drive}"))
            .spawn(move || run_usn_incremental_loop(drive, vol_idx, idx_ref))
            .ok();
    }
    #[cfg(not(windows))]
    let _ = (watchers, index);
}

#[cfg(windows)]
fn open_volume_handle(drive: char) -> anyhow::Result<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::core::PCWSTR;

    let path: Vec<u16> = format!(r"\\.\{drive}:").encode_utf16().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }?;
    Ok(handle)
}

/// 通过 `FSCTL_QUERY_USN_JOURNAL` + `FSCTL_ENUM_USN_DATA` 高速构建单卷 NTFS 紧凑索引
#[cfg(windows)]
fn scan_ntfs_volume(drive: char) -> anyhow::Result<VolumeIndex> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, USN_JOURNAL_DATA_V0,
        USN_RECORD_V2,
    };

    let handle = open_volume_handle(drive)?;
    let result = (|| -> anyhow::Result<VolumeIndex> {
        let mut journal = USN_JOURNAL_DATA_V0::default();
        let mut bytes_ret = 0u32;
        unsafe {
            DeviceIoControl(
                handle,
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some(&mut journal as *mut _ as *mut c_void),
                size_of::<USN_JOURNAL_DATA_V0>() as u32,
                Some(&mut bytes_ret),
                None,
            )?;
        }

        // NTFS 根目录 FRN 固定为 5（低 48 位为 MFT 索引号）
        let mut vol = VolumeIndex::new(format!("{drive}:"), 5);
        vol.journal_id = journal.UsnJournalID;
        vol.next_usn = journal.NextUsn;

        let mut enum_data = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: journal.NextUsn,
        };
        let mut buf = vec![0u8; 64 * 1024];

        loop {
            bytes_ret = 0;
            let ok = unsafe {
                DeviceIoControl(
                    handle,
                    FSCTL_ENUM_USN_DATA,
                    Some(&enum_data as *const _ as *const c_void),
                    size_of::<MFT_ENUM_DATA_V0>() as u32,
                    Some(buf.as_mut_ptr() as *mut c_void),
                    buf.len() as u32,
                    Some(&mut bytes_ret),
                    None,
                )
            };
            if ok.is_err() || (bytes_ret as usize) <= 8 {
                break;
            }

            // 缓冲区前 8 字节为下一次枚举的起始 FRN 游标
            let next_frn = u64::from_le_bytes(buf[..8].try_into().unwrap());
            let mut offset = 8usize;
            let limit = bytes_ret as usize;

            while offset + size_of::<USN_RECORD_V2>() <= limit {
                let rec = unsafe { &*(buf.as_ptr().add(offset) as *const USN_RECORD_V2) };
                if rec.RecordLength == 0 || offset + rec.RecordLength as usize > limit {
                    break;
                }
                let name_start = offset + rec.FileNameOffset as usize;
                let name_bytes = rec.FileNameLength as usize;
                if name_start + name_bytes <= limit && name_bytes >= 2 {
                    let utf16_len = name_bytes / 2;
                    let slice = unsafe {
                        std::slice::from_raw_parts(
                            buf.as_ptr().add(name_start) as *const u16,
                            utf16_len,
                        )
                    };
                    let name = String::from_utf16_lossy(slice);
                    let frn = rec.FileReferenceNumber & 0x0000_FFFF_FFFF_FFFF;
                    let parent = rec.ParentFileReferenceNumber & 0x0000_FFFF_FFFF_FFFF;
                    let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    vol.upsert_entry(frn, parent, &name, is_dir);
                }
                offset += rec.RecordLength as usize;
            }
            enum_data.StartFileReferenceNumber = next_frn;
        }
        Ok(vol)
    })();

    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

/// 后台增量监听 USN Journal 变更（处理创建、删除与重命名事件）
#[cfg(windows)]
fn run_usn_incremental_loop(
    drive: char,
    vol_idx: usize,
    index: Arc<RwLock<MultiVolumeIndex>>,
) {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::Duration;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0, USN_REASON_FILE_CREATE,
        USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME, USN_RECORD_V2,
    };

    let Ok(handle) = open_volume_handle(drive) else {
        return;
    };
    let (mut next_usn, journal_id) = {
        let mut guard = index.write().unwrap();
        match guard.volume_mut(vol_idx) {
            Some(v) => (v.next_usn, v.journal_id),
            None => return,
        }
    };
    let mut buf = vec![0u8; 32 * 1024];

    loop {
        std::thread::sleep(Duration::from_millis(800));
        let read_req = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: next_usn,
            ReasonMask: USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE | USN_REASON_RENAME_NEW_NAME,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: journal_id,
        };
        let mut bytes_ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_READ_USN_JOURNAL,
                Some(&read_req as *const _ as *const c_void),
                size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                buf.len() as u32,
                Some(&mut bytes_ret),
                None,
            )
        };
        if ok.is_err() || (bytes_ret as usize) <= 8 {
            continue;
        }
        next_usn = i64::from_le_bytes(buf[..8].try_into().unwrap());
        let mut offset = 8usize;
        let limit = bytes_ret as usize;
        let mut guard = index.write().unwrap();
        let Some(vol) = guard.volume_mut(vol_idx) else {
            break;
        };
        vol.next_usn = next_usn;

        while offset + size_of::<USN_RECORD_V2>() <= limit {
            let rec = unsafe { &*(buf.as_ptr().add(offset) as *const USN_RECORD_V2) };
            if rec.RecordLength == 0 || offset + rec.RecordLength as usize > limit {
                break;
            }
            let frn = rec.FileReferenceNumber & 0x0000_FFFF_FFFF_FFFF;
            if (rec.Reason & USN_REASON_FILE_DELETE) != 0 {
                vol.remove_entry(frn);
            } else {
                let name_start = offset + rec.FileNameOffset as usize;
                let name_bytes = rec.FileNameLength as usize;
                if name_start + name_bytes <= limit && name_bytes >= 2 {
                    let slice = unsafe {
                        std::slice::from_raw_parts(
                            buf.as_ptr().add(name_start) as *const u16,
                            name_bytes / 2,
                        )
                    };
                    let name = String::from_utf16_lossy(slice);
                    let parent = rec.ParentFileReferenceNumber & 0x0000_FFFF_FFFF_FFFF;
                    let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    vol.upsert_entry(frn, parent, &name, is_dir);
                }
            }
            offset += rec.RecordLength as usize;
        }
        // 增量批次应用后同步刷新扁平扫描数组，确保新增/重命名文件立刻可被检索
        vol.rebuild_flat_cache();
    }

    unsafe {
        let _ = CloseHandle(handle);
    }
}
