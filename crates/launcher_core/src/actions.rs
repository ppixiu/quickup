//! 解耦式右键上下文菜单动作框架（`ContextActionProvider` 注册表）
//!
//! UI 层仅负责通用渲染与分发，后续可按文件类型（图片贴图/OCR、代码终端/VSCode 打开等）
//! 无侵入注册新 Provider，并支持用户在设置页按动作 ID 自由勾选启停。

use crate::ItemKind;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;

/// 构建右键菜单时的目标上下文信息
#[derive(Debug, Clone)]
pub struct ActionContext {
    pub title: String,
    pub kind: ItemKind,
    pub path: Option<PathBuf>,
    pub ext: Option<String>,
    pub is_dir: bool,
}

impl ActionContext {
    pub fn from_path(title: impl Into<String>, kind: ItemKind, path: PathBuf, is_dir: bool) -> Self {
        let ext = if is_dir {
            None
        } else {
            path.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
        };
        Self {
            title: title.into(),
            kind,
            path: Some(path),
            ext,
            is_dir,
        }
    }
}

/// 供设置页展示与启停勾选的动作元数据定义
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextActionDef {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

/// 渲染给右键菜单的单条可执行动作
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAction {
    pub id: String,
    pub label: String,
    pub shortcut: Option<&'static str>,
    /// 分组编号（UI 在分组切换处绘制柔和分割线）
    pub group: u8,
}

/// 动作执行结果反馈
#[derive(Debug, Clone, Default)]
pub struct ActionOutcome {
    pub message: Option<String>,
    pub hide_quick_bar: bool,
}

/// 可插拔右键动作提供者接口
pub trait ContextActionProvider: Send + Sync {
    /// 返回该提供者注册的全部可配置动作清单
    fn definitions(&self) -> Vec<ContextActionDef>;

    /// 根据当前条目上下文（文件类型/后缀/目录）动态返回适用菜单项
    fn actions_for(&self, ctx: &ActionContext) -> Vec<ContextAction>;

    /// 执行指定动作；若不属于本提供者则返回 `Ok(None)`
    fn execute(&self, action_id: &str, ctx: &ActionContext) -> Result<Option<ActionOutcome>>;
}

/// 全局右键动作注册表：聚合所有 Provider 并自动过滤用户禁用的菜单项
pub struct ContextActionRegistry {
    providers: Vec<Arc<dyn ContextActionProvider>>,
}

impl Default for ContextActionRegistry {
    fn default() -> Self {
        Self {
            providers: vec![Arc::new(CoreFileActionProvider)],
        }
    }
}

impl ContextActionRegistry {
    /// 注册新的扩展动作提供者（预留给 Phase 3/4 图片 OCR/贴图与开发工具扩展）
    pub fn register(&mut self, provider: Arc<dyn ContextActionProvider>) {
        self.providers.push(provider);
    }

    pub fn all_definitions(&self) -> Vec<ContextActionDef> {
        self.providers.iter().flat_map(|p| p.definitions()).collect()
    }

    pub fn actions_for(&self, ctx: &ActionContext, disabled: &[String]) -> Vec<ContextAction> {
        self.providers
            .iter()
            .flat_map(|p| p.actions_for(ctx))
            .filter(|act| !disabled.iter().any(|d| d == &act.id))
            .collect()
    }

    pub fn execute(&self, action_id: &str, ctx: &ActionContext) -> Result<ActionOutcome> {
        for p in &self.providers {
            if let Some(outcome) = p.execute(action_id, ctx)? {
                return Ok(outcome);
            }
        }
        Ok(ActionOutcome::default())
    }
}

/// 内置基础文件/程序操作提供者（打开、管理员运行、定位、复制路径/文件名、属性）
pub struct CoreFileActionProvider;

impl CoreFileActionProvider {
    fn is_runnable_as_admin(ctx: &ActionContext) -> bool {
        if ctx.is_dir {
            return false;
        }
        matches!(
            ctx.ext.as_deref(),
            Some("exe" | "lnk" | "bat" | "cmd" | "msi" | "ps1")
        )
    }
}

impl ContextActionProvider for CoreFileActionProvider {
    fn definitions(&self) -> Vec<ContextActionDef> {
        vec![
            ContextActionDef { id: "core.open", label: "打开", description: "使用默认关联程序打开文件或启动应用" },
            ContextActionDef { id: "core.run_as_admin", label: "以管理员身份运行", description: "仅对 .exe/.lnk/.bat 等可执行项显示" },
            ContextActionDef { id: "core.reveal", label: "打开所在文件夹", description: "在 Windows 资源管理器中定位并高亮目标" },
            ContextActionDef { id: "core.copy_path", label: "复制完整路径", description: "将完整绝对路径写入系统剪贴板" },
            ContextActionDef { id: "core.copy_name", label: "复制文件名", description: "仅复制文件或目录名称到剪贴板" },
            ContextActionDef { id: "core.properties", label: "属性", description: "打开 Windows 原生文件属性对话框" },
        ]
    }

    fn actions_for(&self, ctx: &ActionContext) -> Vec<ContextAction> {
        if ctx.path.is_none() {
            return Vec::new();
        }
        let mut list = vec![ContextAction {
            id: "core.open".to_string(),
            label: if ctx.is_dir { "打开文件夹" } else { "打开" }.to_string(),
            shortcut: Some("Enter"),
            group: 0,
        }];
        if Self::is_runnable_as_admin(ctx) {
            list.push(ContextAction {
                id: "core.run_as_admin".to_string(),
                label: "以管理员身份运行".to_string(),
                shortcut: None,
                group: 0,
            });
        }
        list.push(ContextAction {
            id: "core.reveal".to_string(),
            label: "打开所在文件夹".to_string(),
            shortcut: Some("Ctrl+O"),
            group: 1,
        });
        list.push(ContextAction {
            id: "core.copy_path".to_string(),
            label: "复制完整路径".to_string(),
            shortcut: Some("Ctrl+C"),
            group: 1,
        });
        list.push(ContextAction {
            id: "core.copy_name".to_string(),
            label: "复制文件名".to_string(),
            shortcut: None,
            group: 1,
        });
        list.push(ContextAction {
            id: "core.properties".to_string(),
            label: "属性".to_string(),
            shortcut: None,
            group: 2,
        });
        list
    }

    fn execute(&self, action_id: &str, ctx: &ActionContext) -> Result<Option<ActionOutcome>> {
        let Some(path) = ctx.path.as_ref() else {
            return Ok(None);
        };
        let outcome = match action_id {
            "core.open" => {
                launcher_platform::open_with_default_app(path)?;
                ActionOutcome { message: None, hide_quick_bar: true }
            }
            "core.run_as_admin" => {
                launcher_platform::run_as_admin(path)?;
                ActionOutcome { message: None, hide_quick_bar: true }
            }
            "core.reveal" => {
                launcher_platform::reveal_in_explorer(path)?;
                ActionOutcome { message: None, hide_quick_bar: true }
            }
            "core.copy_path" => {
                launcher_platform::copy_text_to_clipboard(&path.display().to_string())?;
                ActionOutcome { message: Some("已复制完整路径".to_string()), hide_quick_bar: true }
            }
            "core.copy_name" => {
                let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| ctx.title.clone());
                launcher_platform::copy_text_to_clipboard(&name)?;
                ActionOutcome { message: Some("已复制文件名".to_string()), hide_quick_bar: true }
            }
            "core.properties" => {
                launcher_platform::show_file_properties(path)?;
                ActionOutcome { message: None, hide_quick_bar: true }
            }
            _ => return Ok(None),
        };
        Ok(Some(outcome))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_registry_filters_disabled_and_adapts_by_file_type() {
        let reg = ContextActionRegistry::default();
        let exe_ctx = ActionContext::from_path("微信", ItemKind::Application, PathBuf::from(r"C:\WeChat.exe"), false);
        let txt_ctx = ActionContext::from_path("note.txt", ItemKind::File, PathBuf::from(r"D:\note.txt"), false);

        let exe_actions = reg.actions_for(&exe_ctx, &[]);
        assert!(exe_actions.iter().any(|a| a.id == "core.run_as_admin"));

        let txt_actions = reg.actions_for(&txt_ctx, &["core.properties".to_string()]);
        assert!(!txt_actions.iter().any(|a| a.id == "core.run_as_admin"));
        assert!(!txt_actions.iter().any(|a| a.id == "core.properties"));
        assert!(txt_actions.iter().any(|a| a.id == "core.copy_path"));
    }
}
