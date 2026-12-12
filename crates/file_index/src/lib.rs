//! 共享文件索引引擎库（供 `launcher_core` 进程内普通全盘检索与 `index_service` 提权 NTFS 服务复用）
//!
//! 核心能力：扁平连续扫描数组、预小写缓冲、中文文件名全拼/首字母索引、快照原子持久化与多线程按盘流式建库。

pub mod index;
pub mod scanner;
pub mod snapshot;

pub use index::{FileNode, MultiVolumeIndex, VolumeIndex};
pub use scanner::{build_volumes_streaming, scan_normal_drives_streaming, spawn_usn_watchers};
pub use snapshot::{load_snapshot, save_snapshot};
