//! QuickUp 全盘文件索引服务入口（提权 / Windows Service 进程）
//!
//! 负责维护 NTFS MFT + USN Journal 紧凑内存索引，并通过 Windows Named Pipe
//! 向低权限 `launcher_app` 提供毫秒级检索与分页服务。

use anyhow::Result;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    // 初始化服务端结构化日志
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    tracing::info!(
        pipe = launcher_protocol::DEFAULT_PIPE_NAME,
        "QuickUp index_service 骨架启动成功（Phase 0 基线）"
    );

    Ok(())
}
