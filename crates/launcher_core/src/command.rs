//! 统一应用命令总线（`AppCommand` / `CommandBus` / `UiEffect`）
//!
//! 将全局热键、托盘菜单、快搜框、大结果窗与内置命令的所有交互统一收口到单向命令流，
//! 彻底取代跨窗口嵌套回调闭包，为剪贴板、截图贴图等后续窗口提供统一调度入口。

use std::fmt;

/// 全局统一应用指令（所有 UI 入口与系统热键均发送此枚举）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCommand {
    /// 切换快搜框显示/隐藏
    ToggleQuickBar,
    /// 强制唤醒并聚焦快搜框（例如二次启动单实例唤醒）
    ShowQuickBar,
    /// 隐藏快搜框
    HideQuickBar,
    /// 打开或前激活全盘大结果窗并带入查询词
    OpenFullWindow { query: String },
    /// 打开或前激活偏好设置窗口
    OpenSettings,
    /// 在指定屏幕坐标附近弹出主题化托盘菜单
    OpenTrayMenu { x: i32, y: i32 },
    /// 后台刷新本机应用索引
    RefreshApps,
    /// 触发自研文件索引重建
    RebuildFileIndex,
    /// 进入区域截图模式（Phase 4 接入）
    StartScreenCapture,
    /// 从剪贴板创建置顶贴图（Phase 4 接入）
    PinFromClipboard,
    /// 打开剪贴板历史窗口（Phase 3 接入）
    OpenClipboardHistory,
    /// 优雅退出整个应用（同步停机索引服务与系统线程）
    QuitApp,
}

/// 核心动作执行后反馈给 UI 层的标准副作用描述
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEffect {
    /// 隐藏快搜框（例如成功打开应用/文件）
    HideQuickBar,
    /// 向命令总线派发后续应用级指令
    Dispatch(AppCommand),
    /// 向当前窗口展示状态/错误提示
    Notify { message: String, is_error: bool },
    /// 无额外 UI 副作用
    None,
}

/// 线程安全、可廉价克隆的全局命令发送端（供各 UI 视图与桥接任务共享）
#[derive(Clone)]
pub struct CommandBus {
    tx: flume::Sender<AppCommand>,
}

impl fmt::Debug for CommandBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandBus").finish_non_exhaustive()
    }
}

impl CommandBus {
    /// 创建一对 `(CommandBus, Receiver<AppCommand>)` 命令总线通道
    pub fn new() -> (Self, flume::Receiver<AppCommand>) {
        let (tx, rx) = flume::unbounded();
        (Self { tx }, rx)
    }

    /// 创建一个丢弃所有指令的空总线（专供单元测试与无头视图构造）
    pub fn noop() -> Self {
        let (tx, _rx) = flume::unbounded();
        Self { tx }
    }

    /// 发送一条应用级命令至统一调度器
    pub fn dispatch(&self, cmd: AppCommand) {
        let _ = self.tx.send(cmd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_bus_delivers_commands_in_fifo_order() {
        let (bus, rx) = CommandBus::new();
        bus.dispatch(AppCommand::ToggleQuickBar);
        bus.dispatch(AppCommand::OpenFullWindow {
            query: "rust".to_string(),
        });
        bus.dispatch(AppCommand::OpenSettings);

        assert_eq!(rx.try_recv().ok(), Some(AppCommand::ToggleQuickBar));
        assert_eq!(
            rx.try_recv().ok(),
            Some(AppCommand::OpenFullWindow {
                query: "rust".to_string()
            })
        );
        assert_eq!(rx.try_recv().ok(), Some(AppCommand::OpenSettings));
    }
}
