//! 独立 Win32 系统事件线程
//!
//! 集中托管 `global-hotkey`、`WH_KEYBOARD_LL` 双击修饰键钩子与 `tray-icon`，支持运行时热重绑快捷键。

use crate::SystemEvent;
use crate::hotkey::{
    DoubleTapDetector, HotkeyBinding, HotkeyConflict, HotkeyRecorderState, RecorderOutput,
    check_hotkey_conflict, parse_hotkey_binding,
};
use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Instant;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

/// 自定义线程消息 ID，用于唤醒 `GetMessageW` 立即处理热更新或录制状态切换
#[cfg(windows)]
const WM_APP_SYNC_CMD: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

/// 全局热键绑定的逻辑动作标识（支持多组热键共存与独立热重绑）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    ToggleQuickBar,
    StartCapture,
    PinClipboard,
    OpenClipboardHistory,
}

impl HotkeyAction {
    fn to_system_event(self) -> SystemEvent {
        match self {
            Self::ToggleQuickBar => SystemEvent::ToggleQuickBar,
            Self::StartCapture => SystemEvent::StartCapture,
            Self::PinClipboard => SystemEvent::PinClipboard,
            Self::OpenClipboardHistory => SystemEvent::OpenClipboardHistory,
        }
    }
}

/// 快捷键录制会话发回设置页的实时事件
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRecordEvent {
    /// 交互提示（例如“再按一次 Ctrl 确认 Ctrl+Ctrl”）
    Hint(String),
    /// 用户按下 Esc 取消录制
    Cancelled,
    /// 已捕获完整快捷键并完成系统全局冲突探测
    Captured {
        spec: String,
        conflict: HotkeyConflict,
    },
}

enum SystemCommand {
    UpdateHotkey {
        action: HotkeyAction,
        binding: Option<HotkeyBinding>,
    },
    StartRecording(flume::Sender<HotkeyRecordEvent>),
    StopRecording,
    FinishRecordingProbe {
        spec: String,
        reply_tx: flume::Sender<HotkeyRecordEvent>,
    },
    ProbeHotkey {
        spec: String,
        reply_tx: flume::Sender<HotkeyConflict>,
    },
    UpdateTrayIcon {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
    },
    SetMouseDismissEnabled(bool),
    Shutdown,
}

struct RecordingSession {
    state: HotkeyRecorderState,
    reply_tx: flume::Sender<HotkeyRecordEvent>,
}

struct HookContext {
    detector: Mutex<(Option<HotkeyAction>, DoubleTapDetector)>,
    recording: Mutex<Option<RecordingSession>>,
    tx: flume::Sender<SystemEvent>,
    cmd_tx: flume::Sender<SystemCommand>,
    win32_tid: Arc<AtomicU32>,
}

static HOOK_CTX: OnceLock<HookContext> = OnceLock::new();
/// 快搜框原生句柄（用于可见态下检测点击外部区域并立即自动隐藏，无锁读取零开销）
static QUICK_BAR_HWND: AtomicIsize = AtomicIsize::new(0);
/// 自定义美化托盘弹窗原生句柄（可见态下点击外部区域自动隐藏）
static TRAY_MENU_HWND: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
fn wake_system_thread(tid: u32) {
    if tid != 0 {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_SYNC_CMD, WPARAM(0), LPARAM(0));
        }
    }
}

/// 系统线程控制句柄（支持热重绑全局快捷键与防误触底层录制模式）
#[derive(Clone)]
pub struct SystemThreadHandle {
    cmd_tx: flume::Sender<SystemCommand>,
    win32_tid: Arc<AtomicU32>,
}

impl SystemThreadHandle {
    /// 运行期热更新任意命名动作的全局快捷键（支持组合键与双击修饰键）
    pub fn update_hotkey(&self, action: HotkeyAction, spec: &str) -> Result<()> {
        let binding = if spec.trim().is_empty() {
            None
        } else {
            Some(parse_hotkey_binding(spec)?)
        };
        let _ = self
            .cmd_tx
            .send(SystemCommand::UpdateHotkey { action, binding });
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
        Ok(())
    }

    /// 按需启停外部点击隐藏所需的 `WH_MOUSE_LL` 钩子（弹窗隐藏时自动卸载，空闲期零鼠标拦截开销）
    pub fn set_mouse_dismiss_enabled(&self, enabled: bool) {
        let _ = self
            .cmd_tx
            .send(SystemCommand::SetMouseDismissEnabled(enabled));
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
    }

    /// 通知独立 Win32 系统线程优雅退出并卸载所有全局钩子与托盘资源
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(SystemCommand::Shutdown);
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
    }

    /// 进入底层无冲突快捷键录制模式（暂停自身热键并拦截系统/第三方快捷键防止误触发）
    pub fn begin_hotkey_recording(&self) -> flume::Receiver<HotkeyRecordEvent> {
        let (tx, rx) = flume::unbounded();
        let _ = self.cmd_tx.send(SystemCommand::StartRecording(tx));
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
        rx
    }

    /// 退出快捷键录制模式并立即恢复 QuickUp 原有全局热键
    pub fn end_hotkey_recording(&self) {
        if let Some(ctx) = HOOK_CTX.get()
            && let Ok(mut guard) = ctx.recording.lock()
        {
            *guard = None;
        }
        let _ = self.cmd_tx.send(SystemCommand::StopRecording);
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
    }

    /// 注册快搜框原生句柄，启用“鼠标点击窗口外部自动隐藏”能力
    pub fn set_quick_bar_hwnd(&self, hwnd: crate::NativeHwnd) {
        QUICK_BAR_HWND.store(hwnd.0, Ordering::Release);
    }

    /// 注册主题自适应托盘弹窗原生句柄，启用“鼠标点击外部自动隐藏”能力
    pub fn set_tray_menu_hwnd(&self, hwnd: crate::NativeHwnd) {
        TRAY_MENU_HWND.store(hwnd.0, Ordering::Release);
    }

    /// 运行期热替换系统托盘高清 RGBA 图标（用于跟随外观主题与强调色动态适配）
    pub fn update_tray_icon(&self, rgba: Vec<u8>, width: u32, height: u32) {
        let _ = self.cmd_tx.send(SystemCommand::UpdateTrayIcon { rgba, width, height });
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
    }

    /// 精确探测某个候选快捷键是否与系统或其他软件冲突（自动临时避开 QuickUp 自身已注册热键）
    pub fn probe_hotkey_conflict(&self, spec: &str) -> HotkeyConflict {
        let (tx, rx) = flume::bounded(1);
        let _ = self.cmd_tx.send(SystemCommand::ProbeHotkey {
            spec: spec.to_string(),
            reply_tx: tx,
        });
        #[cfg(windows)]
        wake_system_thread(self.win32_tid.load(Ordering::Acquire));
        rx.recv_timeout(std::time::Duration::from_millis(500))
            .unwrap_or_else(|_| check_hotkey_conflict(spec))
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

    let cmd_tx_for_hook = cmd_tx.clone();
    thread::Builder::new()
        .name("quickup-win32-sys".to_string())
        .spawn(move || {
            if let Err(err) =
                run_system_loop(initial_binding, ev_tx, cmd_tx_for_hook, cmd_rx, tid_slot)
            {
                tracing::error!(error = %err, "Win32 系统事件线程异常退出");
            }
        })
        .context("创建 Win32 系统事件线程失败")?;

    Ok((SystemThreadHandle { cmd_tx, win32_tid }, ev_rx))
}

fn run_system_loop(
    initial_binding: HotkeyBinding,
    tx: flume::Sender<SystemEvent>,
    cmd_tx: flume::Sender<SystemCommand>,
    cmd_rx: flume::Receiver<SystemCommand>,
    tid_slot: Arc<AtomicU32>,
) -> Result<()> {
    #[cfg(windows)]
    {
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        tid_slot.store(tid, Ordering::Release);
    }

    // 初始化低级键盘钩子共享上下文（兼顾双击修饰键唤醒与无冲突快捷键录制）
    let _ = HOOK_CTX.set(HookContext {
        detector: Mutex::new((None, DoubleTapDetector::default())),
        recording: Mutex::new(None),
        tx: tx.clone(),
        cmd_tx,
        win32_tid: tid_slot,
    });

    let hk_manager = GlobalHotKeyManager::new().context("初始化全局热键管理器失败")?;
    let mut saved_bindings: HashMap<HotkeyAction, HotkeyBinding> = HashMap::new();
    saved_bindings.insert(HotkeyAction::ToggleQuickBar, initial_binding);
    let mut active_combos: HashMap<HotkeyAction, HotKey> = HashMap::new();
    let mut id_to_action: HashMap<u32, HotkeyAction> = HashMap::new();
    rebind_all_hotkeys(&hk_manager, &saved_bindings, &mut active_combos, &mut id_to_action);

    let tray = TrayIconBuilder::new()
        .with_tooltip("QuickUp 桌面快速启动器")
        .with_icon(build_default_tray_icon()?)
        .build()
        .context("创建系统托盘图标失败")?;

    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, HHOOK, MSG, PostQuitMessage, SetWindowsHookExW,
            TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
        };
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_ll_proc), None, 0) }
            .ok();
        if hook.is_none() {
            tracing::warn!("安装 WH_KEYBOARD_LL 钩子失败，双击修饰键快捷键将不可用");
        }
        // 按需安装 WH_MOUSE_LL：仅当快搜框或托盘菜单可见时挂钩，空闲态零鼠标拦截开销
        let mut mouse_hook: Option<HHOOK> = None;

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.message == WM_APP_SYNC_CMD {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        SystemCommand::UpdateHotkey { action, binding } => {
                            if let Some(b) = binding {
                                saved_bindings.insert(action, b);
                            } else {
                                saved_bindings.remove(&action);
                            }
                            rebind_all_hotkeys(
                                &hk_manager,
                                &saved_bindings,
                                &mut active_combos,
                                &mut id_to_action,
                            );
                        }
                        SystemCommand::StartRecording(reply_tx) => {
                            unregister_all_hotkeys(&hk_manager, &mut active_combos, &mut id_to_action);
                            if let Some(ctx) = HOOK_CTX.get() {
                                let mut det = ctx.detector.lock().unwrap();
                                det.0 = None;
                                det.1.set_target(None);
                                *ctx.recording.lock().unwrap() = Some(RecordingSession {
                                    state: HotkeyRecorderState::default(),
                                    reply_tx,
                                });
                            }
                        }
                        SystemCommand::StopRecording => {
                            if let Some(ctx) = HOOK_CTX.get() {
                                *ctx.recording.lock().unwrap() = None;
                            }
                            rebind_all_hotkeys(
                                &hk_manager,
                                &saved_bindings,
                                &mut active_combos,
                                &mut id_to_action,
                            );
                        }
                        SystemCommand::FinishRecordingProbe { spec, reply_tx } => {
                            let conflict = check_hotkey_conflict(&spec);
                            let _ = reply_tx.send(HotkeyRecordEvent::Captured { spec, conflict });
                            rebind_all_hotkeys(
                                &hk_manager,
                                &saved_bindings,
                                &mut active_combos,
                                &mut id_to_action,
                            );
                        }
                        SystemCommand::ProbeHotkey { spec, reply_tx } => {
                            unregister_all_hotkeys(&hk_manager, &mut active_combos, &mut id_to_action);
                            let conflict = check_hotkey_conflict(&spec);
                            rebind_all_hotkeys(
                                &hk_manager,
                                &saved_bindings,
                                &mut active_combos,
                                &mut id_to_action,
                            );
                            let _ = reply_tx.send(conflict);
                        }
                        SystemCommand::UpdateTrayIcon { rgba, width, height } => {
                            if let Ok(icon) = Icon::from_rgba(rgba, width, height) {
                                let _ = tray.set_icon(Some(icon));
                            }
                        }
                        SystemCommand::SetMouseDismissEnabled(enable) => {
                            let should_hook = enable || any_popup_visible();
                            if should_hook && mouse_hook.is_none() {
                                mouse_hook = unsafe {
                                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), None, 0)
                                }
                                .ok();
                            } else if !should_hook
                                && let Some(h) = mouse_hook.take()
                            {
                                unsafe {
                                    let _ = UnhookWindowsHookEx(h);
                                }
                            }
                        }
                        SystemCommand::Shutdown => unsafe {
                            PostQuitMessage(0);
                        },
                    }
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            drain_platform_events(&id_to_action, &tx);
        }

        if let Some(h) = mouse_hook {
            unsafe {
                let _ = UnhookWindowsHookEx(h);
            }
        }
        if let Some(h) = hook {
            unsafe {
                let _ = UnhookWindowsHookEx(h);
            }
        }
    }

    unregister_all_hotkeys(&hk_manager, &mut active_combos, &mut id_to_action);
    drop(hk_manager);
    Ok(())
}

#[cfg(windows)]
fn any_popup_visible() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    for slot in [&QUICK_BAR_HWND, &TRAY_MENU_HWND] {
        let raw = slot.load(Ordering::Acquire);
        if raw != 0 && unsafe { IsWindowVisible(HWND(raw as *mut std::ffi::c_void)).as_bool() } {
            return true;
        }
    }
    false
}

fn unregister_all_hotkeys(
    hk_manager: &GlobalHotKeyManager,
    active_combos: &mut HashMap<HotkeyAction, HotKey>,
    id_to_action: &mut HashMap<u32, HotkeyAction>,
) {
    for (_, hk) in active_combos.drain() {
        let _ = hk_manager.unregister(hk);
    }
    id_to_action.clear();
}

/// 按注册表全量重绑所有命名全局快捷键（自动分派组合键与双击修饰键）
fn rebind_all_hotkeys(
    hk_manager: &GlobalHotKeyManager,
    saved: &HashMap<HotkeyAction, HotkeyBinding>,
    active_combos: &mut HashMap<HotkeyAction, HotKey>,
    id_to_action: &mut HashMap<u32, HotkeyAction>,
) {
    unregister_all_hotkeys(hk_manager, active_combos, id_to_action);
    let mut double_tap: Option<(HotkeyAction, crate::DoubleTapModifier)> = None;

    for (&action, &binding) in saved {
        match binding {
            HotkeyBinding::Combo(hk) => {
                if let Err(err) = hk_manager.register(hk) {
                    tracing::warn!(?action, error = %err, "注册组合快捷键失败（可能与其他程序冲突）");
                } else {
                    id_to_action.insert(hk.id(), action);
                    active_combos.insert(action, hk);
                }
            }
            HotkeyBinding::DoubleTap(modifier) => {
                double_tap = Some((action, modifier));
                tracing::info!(?action, hotkey = modifier.display_name(), "已激活双击修饰键唤醒");
            }
        }
    }

    if let Some(ctx) = HOOK_CTX.get() {
        let mut det = ctx.detector.lock().unwrap();
        match double_tap {
            Some((action, modifier)) => {
                det.0 = Some(action);
                det.1.set_target(Some(modifier));
            }
            None => {
                det.0 = None;
                det.1.set_target(None);
            }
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
                // 若处于快捷键录制态，优先由底层录制状态机消费并拦截，防止触发系统或第三方全局快捷键
                if let Ok(mut rec_guard) = ctx.recording.try_lock()
                    && let Some(session) = rec_guard.as_mut()
                {
                    let (out, swallow) = session.state.on_key_event(kb.vkCode, is_down, Instant::now());
                    match out {
                        RecorderOutput::Pending => {}
                        RecorderOutput::Hint(msg) => {
                            let _ = session.reply_tx.send(HotkeyRecordEvent::Hint(msg));
                        }
                        RecorderOutput::Cancelled => {
                            let reply_tx = session.reply_tx.clone();
                            *rec_guard = None;
                            let _ = reply_tx.send(HotkeyRecordEvent::Cancelled);
                            let _ = ctx.cmd_tx.send(SystemCommand::StopRecording);
                            wake_system_thread(ctx.win32_tid.load(Ordering::Acquire));
                        }
                        RecorderOutput::Captured(spec) => {
                            let reply_tx = session.reply_tx.clone();
                            *rec_guard = None;
                            let _ = ctx
                                .cmd_tx
                                .send(SystemCommand::FinishRecordingProbe { spec, reply_tx });
                            wake_system_thread(ctx.win32_tid.load(Ordering::Acquire));
                        }
                    }
                    if swallow {
                        return windows::Win32::Foundation::LRESULT(1);
                    }
                    return unsafe { CallNextHookEx(None, code, wparam, lparam) };
                }

                if let Ok(mut det) = ctx.detector.try_lock()
                    && det.1.on_key_event(kb.vkCode, is_down, Instant::now())
                    && let Some(action) = det.0
                {
                    let _ = ctx.tx.send(action.to_system_event());
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 低级鼠标钩子：仅在快搜框可见且用户点击其外接矩形外部时立即异步隐藏快搜框
#[cfg(windows)]
unsafe extern "system" fn mouse_ll_proc(
    code: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetWindowRect, HC_ACTION, IsWindowVisible, MSLLHOOKSTRUCT, SW_HIDE,
        ShowWindowAsync, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN,
    };

    if code == HC_ACTION as i32 {
        let msg = wparam.0 as u32;
        if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN {
            let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let mut hid_any = false;
            for slot in [&QUICK_BAR_HWND, &TRAY_MENU_HWND] {
                let raw_hwnd = slot.load(Ordering::Acquire);
                if raw_hwnd == 0 {
                    continue;
                }
                let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);
                if unsafe { IsWindowVisible(hwnd).as_bool() } {
                    let mut rect = RECT::default();
                    if unsafe { GetWindowRect(hwnd, &mut rect).is_ok() } {
                        let inside = ms.pt.x >= rect.left
                            && ms.pt.x <= rect.right
                            && ms.pt.y >= rect.top
                            && ms.pt.y <= rect.bottom;
                        if !inside {
                            unsafe {
                                let _ = ShowWindowAsync(hwnd, SW_HIDE);
                            }
                            hid_any = true;
                        }
                    }
                }
            }
            if hid_any && let Some(ctx) = HOOK_CTX.get() {
                let _ = ctx.cmd_tx.send(SystemCommand::SetMouseDismissEnabled(false));
                wake_system_thread(ctx.win32_tid.load(Ordering::Acquire));
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn drain_platform_events(
    id_to_action: &HashMap<u32, HotkeyAction>,
    tx: &flume::Sender<SystemEvent>,
) {
    while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
        if ev.state == HotKeyState::Pressed
            && let Some(&action) = id_to_action.get(&ev.id)
        {
            let _ = tx.send(action.to_system_event());
        }
    }
    while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
        if let TrayIconEvent::Click {
            button,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            match button {
                MouseButton::Left => {
                    let _ = tx.send(SystemEvent::ToggleQuickBar);
                }
                MouseButton::Right => {
                    let (x, y) = current_cursor_pos();
                    let _ = tx.send(SystemEvent::OpenTrayMenu { x, y });
                }
                _ => {}
            }
        }
    }
}

fn current_cursor_pos() -> (i32, i32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            return (pt.x, pt.y);
        }
    }
    (1600, 960)
}

/// 在内存中生成 16x16 圆角蓝色 Q 托盘图标，无需外部 `.ico` 文件依赖
fn build_default_tray_icon() -> Result<Icon> {
    const SIZE: u32 = 16;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            let in_corner = !(2..=13).contains(&x) && !(2..=13).contains(&y);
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
