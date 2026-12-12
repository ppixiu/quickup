//! 磁盘索引构建器：优先 NTFS `FSCTL_ENUM_USN_DATA` 毫秒全盘扫描，无管理员权限时自动降级目录扫描

use crate::index::{MultiVolumeIndex, VolumeIndex};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// 流式构建全盘索引：每完成单个磁盘立即发布到 `MultiVolumeIndex`，1 秒内即可开始搜索
pub fn build_volumes_streaming(
    custom_dirs: &[String],
    index: &Arc<RwLock<MultiVolumeIndex>>,
) -> (bool, Vec<(char, usize)>) {
    let mut ntfs_watchers = Vec::new();
    let mut ntfs_count = 0usize;

    #[cfg(windows)]
    {
        for drive in enumerate_fixed_drives() {
            match scan_ntfs_volume(drive) {
                Ok(vol) => {
                    tracing::info!(
                        drive = %format!("{drive}:"),
                        entries = vol.nodes.len(),
                        "NTFS USN 单卷建库完成并立即上线"
                    );
                    index.write().expect("索引写锁异常").upsert_volume(vol, true);
                    ntfs_watchers.push((drive, ntfs_count));
                    ntfs_count += 1;
                }
                Err(err) => {
                    tracing::debug!(drive = %format!("{drive}:"), error = %err, "无 NTFS 卷句柄权限，由普通权限全盘遍历接管");
                }
            }
        }
    }

    if ntfs_count > 0 {
        return (true, ntfs_watchers);
    }

    scan_normal_drives_streaming(custom_dirs, index);
    (false, Vec::new())
}

/// 纯普通权限多线程按盘流式全盘扫描（专供主程序进程内使用，绝不尝试打开需提权的卷句柄）
pub fn scan_normal_drives_streaming(
    custom_dirs: &[String],
    index: &Arc<RwLock<MultiVolumeIndex>>,
) {
    tracing::info!("启用普通权限多线程按盘流式全盘扫描");
    let custom_roots: Vec<PathBuf> = custom_dirs
        .iter()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .collect();

    if !custom_roots.is_empty() {
        let mut vol = VolumeIndex::new("", 0);
        let mut next_id: u64 = 1;
        for root in custom_roots {
            let root_str = root.to_string_lossy().to_string();
            let root_id = next_id;
            next_id += 1;
            vol.upsert_entry(root_id, 0, &root_str, true);
            walk_dir_fast(&root, root_id, 0, &mut next_id, 500_000, &mut vol);
        }
        index
            .write()
            .expect("索引写锁异常")
            .set_volumes(vec![vol], false);
        return;
    }

    #[cfg(windows)]
    let drives = enumerate_fixed_drives();
    #[cfg(not(windows))]
    let drives: Vec<char> = Vec::new();

    // 每个固定磁盘独立线程扫描，完成即流式并入内存索引，无需等待最慢大盘
    std::thread::scope(|scope| {
        for drive in drives {
            let idx_ref = index.clone();
            scope.spawn(move || {
                let root_str = format!("{drive}:\\");
                let mut vol = VolumeIndex::new(format!("{drive}:"), 0);
                let mut next_id: u64 = 1;
                walk_dir_fast(Path::new(&root_str), 0, 0, &mut next_id, 600_000, &mut vol);
                let count = vol.nodes.len();
                if count > 0 {
                    idx_ref
                        .write()
                        .expect("索引写锁异常")
                        .upsert_volume(vol, false);
                }
                tracing::info!(
                    drive = %format!("{drive}:"),
                    entries = count,
                    "普通权限单盘扫描完成并已上线可搜"
                );
            });
        }
    });
}

fn walk_dir_fast(
    dir: &Path,
    parent_id: u64,
    depth: usize,
    next_id: &mut u64,
    cap: usize,
    vol: &mut VolumeIndex,
) {
    if depth > 14 || vol.nodes.len() >= cap {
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
        if is_dir && should_skip_noise_dir(name, depth) {
            continue;
        }

        let id = *next_id;
        *next_id += 1;
        vol.upsert_entry(id, parent_id, name, is_dir);
        if is_dir && !ft.is_symlink() {
            walk_dir_fast(&entry.path(), id, depth + 1, next_id, cap, vol);
        }
    }
}

/// 智能跳过系统底层碎片与开发缓存目录，既免权限报错又让全盘遍历在数秒内完成
fn should_skip_noise_dir(name: &str, depth: usize) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "$recycle.bin"
            | "system volume information"
            | "recovery"
            | "perflogs"
            | "winsxs"
            | "servicing"
            | "installer"
            | "assembly"
            | "package cache"
            | "node_modules"
            | ".git"
            | "target"
            | "__pycache__"
            | ".venv"
            | "code cache"
            | "gpucache"
            | "cache"
            | "temp"
            | "tmp"
    ) {
        return true;
    }
    // 跳过 C:\Windows 根级系统目录（保留 Program Files / Users / 其余磁盘全部内容）
    depth == 0 && lower == "windows"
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
fn enumerate_fixed_drives() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    const DRIVE_FIXED: u32 = 3;

    let mut drives = Vec::new();
    for ch in 'A'..='Z' {
        let root: Vec<u16> = format!("{ch}:\\\0").encode_utf16().collect();
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == DRIVE_FIXED {
            drives.push(ch);
        }
    }
    drives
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
