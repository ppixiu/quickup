//! 文件索引快照（`volumes_v1.bin`）原子持久化读写模块

use crate::index::VolumeIndex;
use anyhow::Result;
use std::fs;
use std::path::Path;

/// 从磁盘快照毫秒级恢复卷索引列表（文件不存在或损坏时安全返回 `None`）
pub fn load_snapshot(path: &Path) -> Option<(Vec<VolumeIndex>, bool)> {
    let bytes = fs::read(path).ok()?;
    bincode::deserialize::<(bool, Vec<VolumeIndex>)>(&bytes)
        .ok()
        .map(|(used_ntfs, vols)| (vols, used_ntfs))
}

/// 原子落盘索引快照：先写 `.tmp` 再 `rename`，避免进程异常退出损坏快照
pub fn save_snapshot(path: &Path, volumes: &[VolumeIndex], used_ntfs: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("bin.tmp");
    let bytes = bincode::serialize(&(used_ntfs, volumes))?;
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}
