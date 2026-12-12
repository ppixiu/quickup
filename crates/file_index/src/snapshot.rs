//! 文件索引快照（`volumes_v1.bin`）流式原子持久化读写模块
//!
//! 直接基于 `BufReader`/`BufWriter` 流式编解码，彻底避免全量字节缓冲复制造成的瞬时内存翻倍尖峰。

use crate::index::VolumeIndex;
use anyhow::Result;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;

/// 从磁盘快照流式恢复卷索引列表（文件不存在或损坏时安全返回 `None`）
pub fn load_snapshot(path: &Path) -> Option<(Vec<VolumeIndex>, bool)> {
    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(256 * 1024, file);
    bincode::deserialize_from::<_, (bool, Vec<VolumeIndex>)>(reader)
        .ok()
        .map(|(used_ntfs, vols)| (vols, used_ntfs))
}

/// 流式原子落盘索引快照：直接写入 `.tmp` 再 `rename`，零全量内存克隆开销
pub fn save_snapshot(path: &Path, volumes: &[VolumeIndex], used_ntfs: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("bin.tmp");
    {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        bincode::serialize_into(&mut writer, &(used_ntfs, volumes))?;
        writer.flush()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
