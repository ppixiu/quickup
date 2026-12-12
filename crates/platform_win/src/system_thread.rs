//! 独立 Win32 系统事件线程
//!
//! 集中托管 `global-hotkey`、`WH_KEYBOARD_LL` 双击修饰键钩子与 `tray-icon`，支持运行时热重绑快捷键。

use crate::SystemEvent;
use crate::hotkey::{DoubleTapDetector, HotkeyBinding, parse_hotkey_binding};
use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Instant;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

/// 自定义线程消息 ID，用于唤醒 `GetMessageW` 立即应用快捷键热更新
#[cfg(windows)]
const WM_APP_SYNC_CMD: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

enum SystemCommand {
    UpdateQuickBarHotkey(HotkeyBinding),
}

struct HookContext {
    detector: Mutex<DoubleTapDetector>,
    tx: flume::Sender<SystemEvent>,
}

static HOOK_CTX: OnceLock<HookContext> = OnceLock::new();

/// 系统线程控制句柄（支持从 UI 线程实时热重绑全局快捷键）
#[derive(Clone)]
pub struct SystemThreadHandle {
    cmd_tx: flume::Sender<SystemCommand>,
    win32_tid: Arc<AtomicU32>,
}

impl SystemThreadHandle {
    /// 运行期热更新快搜框唤醒快捷键（支持常规组合键与 `Ctrl+Ctrl` 等双击修饰键）
    pub fn update_quick_bar_hotkey(&self, spec: &str) -> Result<()> {
        let binding = parse_hotkey_binding(spec)?;
        let _ = self.cmd_tx.send(SystemCommand::UpdateQuickBarHotkey(binding));
        #[cfg(windows)]
        {
            let tid = self.win32_tid.load(Ordering::Acquire);
            if tid != 0 {
                use windows::Win32::Foundation::{LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_APP_SYNC_CMD, WPARAM(0), LPARAM(0));
                }
            }
        }
        Ok(())
    }
}

/// 启动独立 Win32 系统线程，返回控制句柄与事件接收通道
pub fn spawn_system_thread(
    quick_bar_hotkey: String,
) -> Result<(SystemThreadHandle, flume::Receiver<SystemEvent>)> {
    let initial_binding = parse_hotkey_binding(&quick_bar_hotkey)?;
    let (ev_tx, ev_rx) = flume::unbounded();
    let (cmd_tx, cmd_rx) = flume::unbounded();
    let win32_tid = Arc::new(AtomicU32::new(0));
    let tid_slot = win32_tid.clone();

    thread::Builder::new()
        .name("quickup-win32-sys".to_string())
        .spawn(move || {
            if let Err(err) = run_system_loop(initial_binding, ev_tx, cmd_rx, tid_slot) {
                tracing::error!(error = %err, "Win32 系统事件线程异常退出");
            }
        })
        .context("创建 Win32 系统事件线程失败")?;

    Ok((SystemThreadHandle { cmd_tx, win32_tid }, ev_rx))
}

fn run_system_loop(
    initial_binding: HotkeyBinding,
    tx: flume::Sender<SystemEvent>,
    cmd_rx: flume::Receiver<SystemCommand>,
    tid_slot: Arc<AtomicU32>,
) -> Result<()> {
    #[cfg(windows)]
    {
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        tid_slot.store(tid, Ordering::Release);
    }

    // 初始化低级键盘钩子共享上下文（用于双击 Ctrl/Alt/Shift 检测）
    let _ = HOOK_CTX.set(HookContext {
        detector: Mutex::new(DoubleTapDetector::default()),
        tx: tx.clone(),
    });

    let hk_manager = GlobalHotKeyManager::new().context("初始化全局热键管理器失败")?;
    let mut active_combo: Option<HotKey> = None;
    apply_hotkey_binding(&hk_manager, &mut active_combo, initial_binding);

    let item_toggle = MenuItem::new("显示/隐藏快搜框", true, None);
    let item_settings = MenuItem::new("设置", true, None);
    let item_quit = MenuItem::new("退出 QuickUp", true, None);
    let id_toggle = item_toggle.id().clone();
    let id_settings = item_settings.id().clone();
    let id_quit = item_quit.id().clone();

    let menu = Menu::new();
    let _ = menu.append(&item_toggle);
    let _ = menu.append(&item_settings);
    let _ = menu.append(&item_quit);

    let _tray = TrayIconBuilder::new()
        .with_tooltip("QuickUp 快速启动器")
        .with_menu(Box::new(menu))
        .with_icon(build_default_tray_icon()?)
        .build()
        .context("创建系统托盘图标失败")?;

    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, MSG, SetWindowsHookExW, TranslateMessage,
            UnhookWindowsHookEx, WH_KEYBOARD_LL,
        };
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_ll_proc), None, 0) }
            .ok();
        if hook.is_none() {
            tracing::warn!("安装 WH_KEYBOARD_LL 钩子失败，双击修饰键快捷键将不可用");
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.message == WM_APP_SYNC_CMD {
                while let Ok(SystemCommand::UpdateQuickBarHotkey(next)) = cmd_rx.try_recv() {
                    apply_hotkey_binding(&hk_manager, &mut active_combo, next);
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            drain_platform_events(
                active_combo.map(|h| h.id()),
                &id_toggle,
                &id_settings,
                &id_quit,
                &tx,
            );
        }

        if let Some(h) = hook {
            unsafe {
                let _ = UnhookWindowsHookEx(h);
            }
        }
    }

    drop(hk_manager);
    Ok(())
}

/// 切换当前生效的全局快捷键（自动在 `GlobalHotKey` 与 `DoubleTapDetector` 间无缝切换）
fn apply_hotkey_binding(
    hk_manager: &GlobalHotKeyManager,
    active_combo: &mut Option<HotKey>,
    next: HotkeyBinding,
) {
    if let Some(prev) = active_combo.take() {
        let _ = hk_manager.unregister(prev);
    }
    match next {
        HotkeyBinding::Combo(hk) => {
            if let Some(ctx) = HOOK_CTX.get() {
                ctx.detector.lock().unwrap().set_target(None);
            }
            if let Err(err) = hk_manager.register(hk) {
                tracing::warn!(error = %err, "注册组合快捷键失败（可能与其他程序冲突）");
            } else {
                *active_combo = Some(hk);
            }
        }
        HotkeyBinding::DoubleTap(modifier) => {
            if let Some(ctx) = HOOK_CTX.get() {
                ctx.detector.lock().unwrap().set_target(Some(modifier));
            }
            tracing::info!(hotkey = modifier.display_name(), "已激活双击修饰键唤醒");
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn keyboard_ll_proc(
    code: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, HC_ACTION, KBDLLHOOKSTRUCT, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
        WM_SYSKEYUP,
    };

    if code == HC_ACTION as i32 {
        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if is_down || is_up {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            if let Some(ctx) = HOOK_CTX.get() {
                if let Ok(mut detector) = ctx.detector.try_lock() {
                    if detector.on_key_event(kb.vkCode, is_down, Instant::now()) {
                        let _ = ctx.tx.send(SystemEvent::ToggleQuickBar);
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn drain_platform_events(
    active_combo_id: Option<u32>,
    id_toggle: &tray_icon::menu::MenuId,
    id_settings: &tray_icon::menu::MenuId,
    id_quit: &tray_icon::menu::MenuId,
    tx: &flume::Sender<SystemEvent>,
) {
    while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
        if ev.state == HotKeyState::Pressed && Some(ev.id) == active_combo_id {
            let _ = tx.send(SystemEvent::ToggleQuickBar);
        }
    }
    while let Ok(ev) = MenuEvent::receiver().try_recv() {
        if ev.id == *id_toggle {
            let _ = tx.send(SystemEvent::ToggleQuickBar);
        } else if ev.id == *id_settings {
            let _ = tx.send(SystemEvent::OpenSettings);
        } else if ev.id == *id_quit {
            let _ = tx.send(SystemEvent::QuitApp);
        }
    }
    while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            let _ = tx.send(SystemEvent::ToggleQuickBar);
        }
    }
}

/// 在内存中生成 16x16 圆角蓝色 Q 托盘图标，无需外部 `.ico` 文件依赖
fn build_default_tray_icon() -> Result<Icon> {
    const SIZE: u32 = 16;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            let in_corner = (x < 2 || x > 13) && (y < 2 || y > 13);
            if in_corner {
                continue;
            }
            let is_q_ring = (4..=11).contains(&x)
                && (4..=11).contains(&y)
                && !((6..=9).contains(&x) && (6..=9).contains(&y));
            let is_q_tail = (9..=12).contains(&x) && (9..=12).contains(&y) && x == y;
            if is_q_ring || is_q_tail {
                rgba[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]);
            } else {
                rgba[idx..idx + 4].copy_from_slice(&[59, 130, 246, 255]);
            }
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE).context("生成默认托盘图标失败")
}
