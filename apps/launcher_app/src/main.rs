//! QuickUp 主界面应用入口（普通权限常驻进程）
//!
//! 承载 GPUI-Kit 多窗口（快搜框/大结果窗/设置/截图/贴图），并与 Win32 系统事件线程、
//! Tokio 后台线程池通过 `flume` 通道解耦协作。

use anyhow::Result;
use launcher_core::config::{AppConfig, AppPaths};
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    // 初始化控制台结构化日志（Phase 1 将接入按日轮转文件日志）
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // 解析标准安装或便携模式路径
    let exe_dir = std::env::current_exe()?
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let paths = AppPaths::resolve(&exe_dir)?;
    let config = AppConfig::default();

    tracing::info!(
        portable = paths.is_portable,
        config_file = %paths.config_file().display(),
        quick_limit = config.quick_search_limit,
        pipe = launcher_protocol::DEFAULT_PIPE_NAME,
        "QuickUp launcher_app 骨架启动成功（Phase 0 基线）"
    );

    Ok(())
}
