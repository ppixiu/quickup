//! 程序设置模型与 Standard / Portable 目录布局管理
//!
//! 遵循“配置可同步、状态留本机、缓存可重建”原则，提供原子落盘与版本兼容加载。

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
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

    /// 确保配置、数据库、大对象缓存与日志目录全部创建就绪
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.blobs_dir(),
            &self.index_cache_dir(),
            &self.logs_dir(),
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("创建目录失败: {}", dir.display()))?;
        }
        Ok(())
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

/// 常规设置分组
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub auto_start: bool,
    pub silent_tray_start: bool,
    pub log_level: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            auto_start: false,
            silent_tray_start: false,
            log_level: "info".to_string(),
        }
    }
}

/// 全局与窗口快捷键分组
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub quick_bar: String,
    pub full_window: String,
    pub capture: String,
    pub pin: String,
    pub clipboard: String,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            quick_bar: "Alt+Space".to_string(),
            full_window: "Ctrl+Enter".to_string(),
            capture: "Ctrl+Shift+A".to_string(),
            pin: "Ctrl+Shift+T".to_string(),
            clipboard: "Ctrl+Shift+V".to_string(),
        }
    }
}

/// 文件搜索引擎后端模式（方案 A：支持 Everything 优先 + 内置索引自动兜底）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSearchBackendMode {
    /// 自动模式：检测到本机 Everything 在线时优先直连 Everything，否则自动回落至内置 index_service
    #[default]
    Auto,
    /// 仅使用本机 Everything IPC
    EverythingOnly,
    /// 仅使用 QuickUp 内置索引服务
    BuiltinOnly,
}

impl FileSearchBackendMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动（优先 Everything）",
            Self::EverythingOnly => "仅 Everything",
            Self::BuiltinOnly => "仅内置索引",
        }
    }
}

/// 检索行为与过滤分组
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// 文件搜索引擎后端选择
    pub file_search_backend: FileSearchBackendMode,
    /// 可选自定义 `Everything.exe` 路径（留空则自动探测常见安装位置）
    pub everything_exe_path: String,
    /// 快搜框单次最多显示的条数
    pub quick_limit: usize,
    /// 是否启用中文拼音与首字母匹配
    pub enable_pinyin: bool,
    /// 非管理员降级模式下自定义扫描的目录列表（留空则扫描默认全部固定磁盘）
    pub index_dirs: Vec<String>,
    /// 排除目录路径关键词
    pub exclude_dirs: Vec<String>,
    /// 排除文件后缀
    pub exclude_extensions: Vec<String>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            file_search_backend: FileSearchBackendMode::Auto,
            everything_exe_path: String::new(),
            quick_limit: 12,
            enable_pinyin: true,
            index_dirs: Vec::new(),
            exclude_dirs: vec!["$Recycle.Bin".to_string(), "System Volume Information".to_string()],
            exclude_extensions: vec!["tmp".to_string(), "log".to_string()],
        }
    }
}

/// 顶层应用配置（落盘为 `config.toml`，所有字段均支持向后兼容默认值）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub config_version: u32,
    pub general: GeneralConfig,
    pub hotkeys: HotkeysConfig,
    pub search: SearchConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            general: GeneralConfig::default(),
            hotkeys: HotkeysConfig::default(),
            search: SearchConfig::default(),
        }
    }
}

impl AppConfig {
    /// 加载配置文件；若不存在则自动写入默认配置并返回
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if !path.exists() {
            let default_cfg = Self::default();
            default_cfg.save_atomic(path)?;
            return Ok(default_cfg);
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
        let mut cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("解析 config.toml 失败: {}", path.display()))?;
        if cfg.search.quick_limit == 0 {
            cfg.search.quick_limit = 12;
        }
        Ok(cfg)
    }

    /// 原子写入配置文件：先写 `.tmp` 并 `sync_all`，再原子 `rename` 防崩溃损坏
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
        }
        let content = toml::to_string_pretty(self).context("序列化 config.toml 失败")?;
        let tmp_path = path.with_extension("toml.tmp");
        {
            let mut file = fs::File::create(&tmp_path)
                .with_context(|| format!("创建临时配置文件失败: {}", tmp_path.display()))?;
            file.write_all(content.as_bytes())
                .context("写入临时配置文件失败")?;
            file.sync_all().context("刷新临时配置文件到磁盘失败")?;
        }
        fs::rename(&tmp_path, path)
            .with_context(|| format!("原子替换配置文件失败: {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_atomic_save_and_reload_works() {
        let dir = std::env::temp_dir().join(format!("quickup-cfg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cfg_path = dir.join("config.toml");

        let mut cfg = AppConfig::load_or_create(&cfg_path).expect("首次加载应自动创建");
        assert_eq!(cfg.search.quick_limit, 12);
        cfg.search.quick_limit = 20;
        cfg.hotkeys.quick_bar = "Ctrl+Space".to_string();
        cfg.save_atomic(&cfg_path).expect("原子覆盖写入应成功");

        let reloaded = AppConfig::load_or_create(&cfg_path).expect("二次加载应成功");
        assert_eq!(reloaded.search.quick_limit, 20);
        assert_eq!(reloaded.hotkeys.quick_bar, "Ctrl+Space");
        let _ = fs::remove_dir_all(&dir);
    }
}
