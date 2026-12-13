//! 程序设置模型与 Standard / Portable 目录布局管理
//!
//! 遵循“配置可同步、状态留本机、缓存可重建”原则，提供原子落盘与版本兼容加载。

use anyhow::{Context, Result};
use directories::ProjectDirs;
use launcher_protocol::{ExcludeRules, IndexScopeSpec};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 当前配置文件结构版本号（新增字段均使用 `#[serde(default)]` 保证向后与前向兼容）
pub const CURRENT_CONFIG_VERSION: u32 = 2;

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

        let proj = ProjectDirs::from("io", "nookloom", "quickup")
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

impl HotkeysConfig {
    /// 声明式映射全局热键动作到配置字符串（供多热键注册表统一同步）
    pub fn spec_for(&self, action: launcher_platform::HotkeyAction) -> &str {
        match action {
            launcher_platform::HotkeyAction::ToggleQuickBar => &self.quick_bar,
            launcher_platform::HotkeyAction::StartCapture => &self.capture,
            launcher_platform::HotkeyAction::PinClipboard => &self.pin,
            launcher_platform::HotkeyAction::OpenClipboardHistory => &self.clipboard,
        }
    }
}

/// 检索行为、自研索引范围、多模式排除与右键菜单可配置项分组
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// 快搜框单次最多显示的条数
    pub quick_limit: usize,
    /// 是否启用中文拼音与首字母匹配
    pub enable_pinyin: bool,
    /// 自研索引盘符与目录范围（默认仅索引 C 盘常规高价值目录）
    pub index_scope: IndexScopeSpec,
    /// 多模式排除规则（精确路径 / 目录名 / 后缀 / 通配符 / 隐藏与系统开关）
    pub excludes: ExcludeRules,
    /// 用户在设置页禁用的右键菜单动作 ID 列表
    pub disabled_context_actions: Vec<String>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            quick_limit: 12,
            enable_pinyin: true,
            index_scope: IndexScopeSpec::default(),
            excludes: ExcludeRules::default(),
            disabled_context_actions: Vec::new(),
        }
    }
}

/// 外观主题模式（使用 `#[serde(other)]` 保证未来版本新增枚举值时旧版本仍可平滑加载）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    /// 浅色外观
    Light,
    /// 深色外观
    Dark,
    /// 跟随 Windows 系统深浅色设置（置于末尾以支持 `#[serde(other)]` 前向兼容）
    #[default]
    #[serde(other)]
    System,
}

impl ThemePreference {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色模式",
            Self::Dark => "深色模式",
        }
    }
}

/// 品牌强调色预设（同样支持前向兼容回退）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentPreset {
    /// 靛紫
    Indigo,
    /// 翡翠绿
    Emerald,
    /// 琥珀橙
    Amber,
    /// 玫红
    Rose,
    /// 科技蓝（默认品牌色，置于末尾以支持 `#[serde(other)]` 前向兼容）
    #[default]
    #[serde(other)]
    Blue,
}

impl AccentPreset {
    pub const ALL: [Self; 5] = [
        Self::Blue,
        Self::Indigo,
        Self::Emerald,
        Self::Amber,
        Self::Rose,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "科技蓝",
            Self::Indigo => "星云紫",
            Self::Emerald => "翡翠绿",
            Self::Amber => "琥珀橙",
            Self::Rose => "珊瑚红",
        }
    }

    /// 返回 `(主色 0xRRGGBB, 悬停色 0xRRGGBB)`
    pub fn rgb_pair(self) -> (u32, u32) {
        match self {
            Self::Blue => (0x2563EB, 0x1D4ED8),
            Self::Indigo => (0x6366F1, 0x4F46E5),
            Self::Emerald => (0x10B981, 0x059669),
            Self::Amber => (0xF59E0B, 0xD97706),
            Self::Rose => (0xF43F5E, 0xE11D48),
        }
    }
}

/// 外观与界面主题配置分组（向后与前向完全兼容）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    /// 主题明暗偏好：跟随系统 / 浅色 / 深色
    pub theme_mode: ThemePreference,
    /// 全局主题强调色预设
    pub accent_color: AccentPreset,
    /// 是否启用紧凑列表行距（同屏展示更多搜索结果）
    pub compact_rows: bool,
    /// 系统托盘菜单与图标是否跟随当前外观主题自适应
    pub adapt_tray_theme: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme_mode: ThemePreference::System,
            accent_color: AccentPreset::Blue,
            compact_rows: false,
            adapt_tray_theme: true,
        }
    }
}

/// 顶层应用配置（落盘为 `config.toml`，所有字段均支持向后与前向兼容）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub config_version: u32,
    pub general: GeneralConfig,
    pub hotkeys: HotkeysConfig,
    pub search: SearchConfig,
    pub appearance: AppearanceConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            general: GeneralConfig::default(),
            hotkeys: HotkeysConfig::default(),
            search: SearchConfig::default(),
            appearance: AppearanceConfig::default(),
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

    #[test]
    fn config_is_backward_and_forward_compatible() {
        // 1. 向后兼容：模拟 v0.1.0 旧配置文件（无 [appearance] 且含已废弃字段）
        let old_toml = r#"
            config_version = 1
            [general]
            auto_start = true
            [search]
            quick_limit = 16
            legacy_everything_path = "C:\\Everything.exe"
        "#;
        let parsed_old: AppConfig = toml::from_str(old_toml).expect("旧版本配置应平滑加载");
        assert!(parsed_old.general.auto_start);
        assert_eq!(parsed_old.search.quick_limit, 16);
        assert_eq!(parsed_old.appearance, AppearanceConfig::default());

        // 2. 前向兼容：模拟未来版本新增字段与未知枚举变体
        let future_toml = r#"
            config_version = 99
            future_root_flag = "enabled"
            [appearance]
            theme_mode = "oled_midnight"
            accent_color = "neon_cyber"
            future_blur_radius = 24
        "#;
        let parsed_future: AppConfig = toml::from_str(future_toml).expect("未来版本配置应平滑回退");
        assert_eq!(parsed_future.appearance.theme_mode, ThemePreference::System);
        assert_eq!(parsed_future.appearance.accent_color, AccentPreset::Blue);
    }
}
