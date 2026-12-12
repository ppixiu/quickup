//! 共享文件索引引擎库（供 `launcher_core` 进程内索引与 `index_service` 提权 NTFS 服务复用）
//!
//! 核心能力：扁平连续扫描数组、预小写缓冲、中文文件名全拼/首字母索引、多模式排除规则、
//! 浅路径加权排序、流式零尖峰快照持久化与按盘逐卷增量建库。

pub mod index;
pub mod rules;
pub mod scanner;
pub mod snapshot;

pub use index::{FileNode, MultiVolumeIndex, VolumeIndex};
pub use rules::{CompiledExcludeRules, shallow_path_bonus};
pub use scanner::{build_volumes_streaming, scan_normal_drives_streaming, spawn_usn_watchers};
pub use snapshot::{load_snapshot, save_snapshot};
