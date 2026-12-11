//! 程序设置模型与 Standard / Portable 目录布局管理

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 当前配置文件结构版本号，用于后续平滑迁移
pub const CURRENT_CONFIG_VERSION: u32 = 1;

/// 运行期数据目录（自动兼容标准安装模式与便携模式）
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// 是否为便携模式（检测到 exe 同级 `portable.flag` 时启用）
    pub is_portable: bool,
    /// 可漫游配置目录（存放 `config.toml`）
    pub config_dir: PathBuf,
    /// 本机数据目录（存放 `quickup.db`、`blobs/`、`index_cache/`、`logs/`）
    pub data_dir: PathBuf,
}

impl AppPaths {
    /// 按架构规范解析当前进程的配置与数据路径
    pub fn resolve(exe_dir: &Path) -> Result<Self> {
        if exe_dir.join("portable.flag").exists() {
            let root = exe_dir.join("data");
            return Ok(Self {
                is_portable: true,
                config_dir: root.clone(),
                data_dir: root,
            });
        }

        let proj = ProjectDirs::from("io", "quickup", "QuickUp")
            .context("无法解析 Windows 系统配置与本地数据目录")?;
        Ok(Self {
            is_portable: false,
            config_dir: proj.config_dir().to_path_buf(),
            data_dir: proj.data_local_dir().to_path_buf(),
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("quickup.db")
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.data_dir.join("blobs")
    }

    pub fn index_cache_dir(&self) -> PathBuf {
        self.data_dir.join("index_cache")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }
}

/// 顶层应用配置（落盘为 `config.toml`，所有字段支持向后兼容默认值）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub config_version: u32,
    /// 快搜框默认最大展示条数
    pub quick_search_limit: usize,
    /// 全局唤醒快搜框快捷键
    pub hotkey_quick_bar: String,
    /// 截图快捷键
    pub hotkey_capture: String,
    /// 贴图快捷键
    pub hotkey_pin: String,
    /// 剪贴板历史上限条数
    pub clipboard_max_items: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            quick_search_limit: 12,
            hotkey_quick_bar: "Alt+Space".to_string(),
            hotkey_capture: "Ctrl+Shift+A".to_string(),
            hotkey_pin: "Ctrl+Shift+T".to_string(),
            clipboard_max_items: 1000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_toml_roundtrip_works() {
        let cfg = AppConfig::default();
        let text = toml::to_string_pretty(&cfg).expect("序列化 TOML 应成功");
        let parsed: AppConfig = toml::from_str(&text).expect("反序列化 TOML 应成功");
        assert_eq!(parsed.config_version, CURRENT_CONFIG_VERSION);
        assert_eq!(parsed.quick_search_limit, 12);
        assert_eq!(parsed.hotkey_quick_bar, "Alt+Space");
    }
}
