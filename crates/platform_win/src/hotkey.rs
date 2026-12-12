//! 快捷键解析、系统全局冲突检测与底层防误触录制状态机
//!
//! - 支持常规组合键（如 `Alt+Space`、`Ctrl+Shift+A`）与双击修饰键（`Ctrl+Ctrl`/`Alt+Alt`/`Shift+Shift`）
//! - 提供基于 Win32 `RegisterHotKey` 探测与系统保留键表的实时冲突检测
//! - 提供供 `WH_KEYBOARD_LL` 底层钩子驱动的录制状态机，录制时拦截按键避免误触发系统/第三方快捷键

use anyhow::{Context, Result};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use std::time::{Duration, Instant};

/// 双击修饰键允许的最大间隔时间（毫秒）
const DOUBLE_TAP_WINDOW_MS: u64 = 380;
/// 录制模式下双击修饰键宽容间隔（毫秒）
const RECORDER_DOUBLE_TAP_MS: u64 = 450;

/// 支持连续双击触发的修饰键类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleTapModifier {
    Ctrl,
    Alt,
    Shift,
}

impl DoubleTapModifier {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Ctrl => "Ctrl+Ctrl",
            Self::Alt => "Alt+Alt",
            Self::Shift => "Shift+Shift",
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
        }
    }

    /// 判断 Windows 虚拟键码（VK）是否属于当前修饰键（含左右键）
    pub fn matches_vk(self, vk: u32) -> bool {
        match self {
            Self::Ctrl => matches!(vk, 0x11 | 0xA2 | 0xA3),
            Self::Alt => matches!(vk, 0x12 | 0xA4 | 0xA5),
            Self::Shift => matches!(vk, 0x10 | 0xA0 | 0xA1),
        }
    }
}

/// 统一快捷键定义：常规组合键或双击修饰键
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyBinding {
    Combo(HotKey),
    DoubleTap(DoubleTapModifier),
}

/// 系统全局快捷键冲突检测结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyConflict {
    /// 无冲突，可正常注册使用
    None,
    /// Windows 系统保留键或高危常用编辑快捷键
    SystemReserved(String),
    /// 已被系统或其他正在运行的程序占用为全局快捷键
    AlreadyRegistered,
}

impl HotkeyConflict {
    pub fn is_conflict(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn message(&self, spec: &str) -> Option<String> {
        match self {
            Self::None => None,
            Self::SystemReserved(reason) => Some(format!("快捷键 {spec} 与系统快捷键冲突：{reason}")),
            Self::AlreadyRegistered => Some(format!(
                "快捷键 {spec} 已被系统或其他运行中的程序占用，建议更换组合键"
            )),
        }
    }
}

/// 解析快捷键配置字符串（如 `"Alt+Space"`、`"Ctrl+Shift+A"`、`"Ctrl+Ctrl"`）
pub fn parse_hotkey_binding(spec: &str) -> Result<HotkeyBinding> {
    let trimmed = spec.trim();
    let lower = trimmed.to_ascii_lowercase().replace(' ', "");
    match lower.as_str() {
        "ctrl+ctrl" | "doublectrl" | "control+control" => {
            return Ok(HotkeyBinding::DoubleTap(DoubleTapModifier::Ctrl));
        }
        "alt+alt" | "doublealt" => {
            return Ok(HotkeyBinding::DoubleTap(DoubleTapModifier::Alt));
        }
        "shift+shift" | "doubleshift" => {
            return Ok(HotkeyBinding::DoubleTap(DoubleTapModifier::Shift));
        }
        _ => {}
    }

    let mut modifiers = Modifiers::empty();
    let mut key_code: Option<Code> = None;
    for raw in trimmed.split('+') {
        let token = raw.trim().to_ascii_lowercase();
        match token.as_str() {
            "alt" => modifiers |= Modifiers::ALT,
            "ctrl" | "control" => modifiers |= Modifiers::CONTROL,
            "shift" => modifiers |= Modifiers::SHIFT,
            "win" | "super" | "meta" => modifiers |= Modifiers::SUPER,
            other => key_code = Some(parse_key_code(other)?),
        }
    }
    let code = key_code.with_context(|| format!("快捷键缺少主键定义: {spec}"))?;
    let mods = (!modifiers.is_empty()).then_some(modifiers);
    Ok(HotkeyBinding::Combo(HotKey::new(mods, code)))
}

fn parse_key_code(token: &str) -> Result<Code> {
    let code = match token {
        "space" => Code::Space,
        "enter" | "return" => Code::Enter,
        "tab" => Code::Tab,
        "escape" | "esc" => Code::Escape,
        "a" => Code::KeyA, "b" => Code::KeyB, "c" => Code::KeyC, "d" => Code::KeyD,
        "e" => Code::KeyE, "f" => Code::KeyF, "g" => Code::KeyG, "h" => Code::KeyH,
        "i" => Code::KeyI, "j" => Code::KeyJ, "k" => Code::KeyK, "l" => Code::KeyL,
        "m" => Code::KeyM, "n" => Code::KeyN, "o" => Code::KeyO, "p" => Code::KeyP,
        "q" => Code::KeyQ, "r" => Code::KeyR, "s" => Code::KeyS, "t" => Code::KeyT,
        "u" => Code::KeyU, "v" => Code::KeyV, "w" => Code::KeyW, "x" => Code::KeyX,
        "y" => Code::KeyY, "z" => Code::KeyZ,
        "0" => Code::Digit0, "1" => Code::Digit1, "2" => Code::Digit2, "3" => Code::Digit3,
        "4" => Code::Digit4, "5" => Code::Digit5, "6" => Code::Digit6, "7" => Code::Digit7,
        "8" => Code::Digit8, "9" => Code::Digit9,
        "f1" => Code::F1, "f2" => Code::F2, "f3" => Code::F3, "f4" => Code::F4,
        "f5" => Code::F5, "f6" => Code::F6, "f7" => Code::F7, "f8" => Code::F8,
        "f9" => Code::F9, "f10" => Code::F10, "f11" => Code::F11, "f12" => Code::F12,
        _ => anyhow::bail!("暂不支持的快捷键键值: {token}"),
    };
    Ok(code)
}

/// 探测指定快捷键是否与 Windows 保留键或已注册的系统全局快捷键冲突
pub fn check_hotkey_conflict(spec: &str) -> HotkeyConflict {
    let Ok(binding) = parse_hotkey_binding(spec) else {
        return HotkeyConflict::None;
    };
    if matches!(binding, HotkeyBinding::DoubleTap(_)) {
        return HotkeyConflict::None;
    }
    let Some((mods, vk, canonical)) = parse_win32_combo(spec) else {
        return HotkeyConflict::None;
    };

    // 1. 先检查 Windows 系统级保留键与高危常用编辑组合键
    if let Some(reason) = match_system_reserved(&canonical) {
        return HotkeyConflict::SystemReserved(reason.to_string());
    }

    // 2. 通过 Win32 RegisterHotKey 临时探测是否被 OS 或其他软件全局占用
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
        };
        const PROBE_ID: i32 = 0x5155;
        let ok = unsafe { RegisterHotKey(None, PROBE_ID, HOT_KEY_MODIFIERS(mods), vk) };
        if ok.is_ok() {
            unsafe {
                let _ = UnregisterHotKey(None, PROBE_ID);
            }
            HotkeyConflict::None
        } else {
            HotkeyConflict::AlreadyRegistered
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (mods, vk);
        HotkeyConflict::None
    }
}

/// 将规范快捷键字符串解析为 Win32 `RegisterHotKey` 参数 `(fsModifiers, vk, canonical)`
fn parse_win32_combo(spec: &str) -> Option<(u32, u32, String)> {
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;
    const MOD_NOREPEAT: u32 = 0x4000;

    let mut mods = MOD_NOREPEAT;
    let (mut c, mut a, mut s, mut w) = (false, false, false, false);
    let mut key: Option<(u32, String)> = None;

    for raw in spec.split('+') {
        let tok = raw.trim().to_ascii_lowercase();
        match tok.as_str() {
            "ctrl" | "control" => { mods |= MOD_CONTROL; c = true; }
            "alt" => { mods |= MOD_ALT; a = true; }
            "shift" => { mods |= MOD_SHIFT; s = true; }
            "win" | "super" | "meta" => { mods |= MOD_WIN; w = true; }
            other => {
                let (vk, label) = token_to_vk(other)?;
                key = Some((vk, label));
            }
        }
    }

    let (vk, key_label) = key?;
    let mut parts = Vec::new();
    if c { parts.push("Ctrl"); }
    if a { parts.push("Alt"); }
    if s { parts.push("Shift"); }
    if w { parts.push("Win"); }
    parts.push(key_label.as_str());
    Some((mods, vk, parts.join("+")))
}

fn token_to_vk(tok: &str) -> Option<(u32, String)> {
    let pair = match tok {
        "space" => (0x20, "Space".to_string()),
        "tab" => (0x09, "Tab".to_string()),
        "enter" | "return" => (0x0D, "Enter".to_string()),
        "esc" | "escape" => (0x1B, "Esc".to_string()),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => {
            let up = k.as_bytes()[0].to_ascii_uppercase();
            (up as u32, (up as char).to_string())
        }
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => {
            (k.as_bytes()[0] as u32, k.to_string())
        }
        k if k.starts_with('f') => {
            let n: u32 = k[1..].parse().ok()?;
            if !(1..=12).contains(&n) {
                return None;
            }
            (0x6F + n, format!("F{n}"))
        }
        _ => return None,
    };
    Some(pair)
}

fn match_system_reserved(canonical: &str) -> Option<&'static str> {
    match canonical {
        "Alt+Tab" | "Alt+Shift+Tab" => Some("Windows 窗口切换系统保留快捷键"),
        "Alt+F4" => Some("Windows 关闭当前窗口系统快捷键"),
        "Ctrl+Shift+Esc" => Some("Windows 任务管理器系统快捷键"),
        "Win+L" => Some("Windows 锁屏系统保留快捷键"),
        "Win+D" => Some("Windows 显示桌面系统快捷键"),
        "Win+E" => Some("Windows 资源管理器系统快捷键"),
        "Win+R" => Some("Windows 运行对话框系统快捷键"),
        "Win+S" => Some("Windows 系统搜索快捷键"),
        "Win+V" => Some("Windows 系统剪贴板历史快捷键"),
        "Win+I" => Some("Windows 系统设置快捷键"),
        "Win+Tab" => Some("Windows 任务视图快捷键"),
        "Ctrl+C" | "Ctrl+V" | "Ctrl+X" | "Ctrl+Z" | "Ctrl+A" | "Ctrl+S" | "Ctrl+W" | "Ctrl+F" => {
            Some("系统通用编辑快捷键，设为全局唤醒会拦截所有应用的正常操作")
        }
        _ => None,
    }
}

/// 连续双击修饰键（如 `Ctrl+Ctrl`）防误触状态机
#[derive(Debug, Default)]
pub struct DoubleTapDetector {
    target: Option<DoubleTapModifier>,
    holding_target: bool,
    interrupted: bool,
    first_tap_at: Option<Instant>,
}

impl DoubleTapDetector {
    pub fn set_target(&mut self, target: Option<DoubleTapModifier>) {
        self.target = target;
        self.holding_target = false;
        self.interrupted = false;
        self.first_tap_at = None;
    }

    pub fn on_key_event(&mut self, vk: u32, is_down: bool, now: Instant) -> bool {
        let Some(target) = self.target else { return false; };
        if target.matches_vk(vk) {
            if is_down {
                if !self.holding_target {
                    self.holding_target = true;
                    self.interrupted = false;
                }
            } else if self.holding_target {
                self.holding_target = false;
                if self.interrupted {
                    self.first_tap_at = None;
                    return false;
                }
                if let Some(prev) = self.first_tap_at
                    && now.duration_since(prev) <= Duration::from_millis(DOUBLE_TAP_WINDOW_MS)
                {
                    self.first_tap_at = None;
                    return true;
                }
                self.first_tap_at = Some(now);
            }
            return false;
        }
        if is_down {
            self.interrupted = true;
            self.first_tap_at = None;
        }
        false
    }
}

/// 底层键盘钩子录制模式输出事件
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderOutput {
    /// 尚未完成录制（如刚按下修饰键）
    Pending,
    /// 需要给用户的即时交互提示（如“再按一次 Ctrl 确认 Ctrl+Ctrl”）
    Hint(String),
    /// 用户按下 Esc 取消录制
    Cancelled,
    /// 已捕获完整快捷键字符串（组合键或双击修饰键）
    Captured(String),
}

/// 供 `WH_KEYBOARD_LL` 驱动的无冲突快捷键录制状态机
#[derive(Debug, Default)]
pub struct HotkeyRecorderState {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    held_single: Option<DoubleTapModifier>,
    interrupted: bool,
    last_tap: Option<(DoubleTapModifier, Instant)>,
}

impl HotkeyRecorderState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 消费一次底层按键事件，返回 `(输出状态, 是否吞掉该按键避免触发系统/第三方快捷键)`
    pub fn on_key_event(&mut self, vk: u32, is_down: bool, now: Instant) -> (RecorderOutput, bool) {
        // 1. 处理修饰键状态（修饰键松开一律放行，防止系统修饰键粘滞）
        if let Some(mod_kind) = vk_to_modifier(vk) {
            self.set_mod_flag(mod_kind, is_down);
            if !is_down {
                let out = self.on_modifier_up(mod_kind, now);
                return (out, false);
            }
            let active_count = self.active_mod_count();
            if active_count == 1 {
                if let Some(dt) = mod_kind.as_double_tap() {
                    if self.held_single != Some(dt) {
                        self.held_single = Some(dt);
                        self.interrupted = false;
                    }
                } else {
                    self.held_single = None;
                }
            } else {
                self.held_single = None;
                self.interrupted = true;
                self.last_tap = None;
            }
            // 按下 Win 键时吞掉可阻止弹开始菜单；其他修饰键放行确保系统键状态一致
            return (RecorderOutput::Pending, matches!(mod_kind, ModKind::Win));
        }

        // 2. 非修饰键松开直接吞掉，避免释放事件触发其他软件
        if !is_down {
            return (RecorderOutput::Pending, true);
        }

        // 3. 非修饰键按下：打断双击序列，吞掉按键避免触发系统/第三方全局快捷键
        self.interrupted = true;
        self.held_single = None;
        self.last_tap = None;

        if vk == 0x1B && self.active_mod_count() == 0 {
            self.reset();
            return (RecorderOutput::Cancelled, true);
        }

        let Some(label) = vk_to_key_label(vk) else {
            return (RecorderOutput::Pending, true);
        };
        let is_fn_key = label.starts_with('F') && label.len() >= 2;
        if !is_fn_key && self.active_mod_count() == 0 {
            return (
                RecorderOutput::Hint("请搭配 Ctrl / Alt / Shift / Win，或连续按两次修饰键".into()),
                true,
            );
        }

        let mut parts = Vec::new();
        if self.ctrl { parts.push("Ctrl"); }
        if self.alt { parts.push("Alt"); }
        if self.shift { parts.push("Shift"); }
        if self.win { parts.push("Win"); }
        parts.push(label.as_str());
        let formatted = parts.join("+");
        self.reset();
        (RecorderOutput::Captured(formatted), true)
    }

    fn on_modifier_up(&mut self, released: ModKind, now: Instant) -> RecorderOutput {
        let Some(dt) = released.as_double_tap() else { return RecorderOutput::Pending; };
        if self.active_mod_count() == 0 && self.held_single == Some(dt) {
            self.held_single = None;
            if !self.interrupted {
                if let Some((prev, at)) = self.last_tap
                    && prev == dt
                    && now.duration_since(at) <= Duration::from_millis(RECORDER_DOUBLE_TAP_MS)
                {
                    self.reset();
                    return RecorderOutput::Captured(dt.display_name().to_string());
                }
                self.last_tap = Some((dt, now));
                return RecorderOutput::Hint(format!(
                    "再按一次 {} 确认 {}",
                    dt.short_name(),
                    dt.display_name()
                ));
            }
        }
        RecorderOutput::Pending
    }

    fn active_mod_count(&self) -> usize {
        [self.ctrl, self.alt, self.shift, self.win].into_iter().filter(|&v| v).count()
    }

    fn set_mod_flag(&mut self, m: ModKind, down: bool) {
        match m {
            ModKind::Ctrl => self.ctrl = down,
            ModKind::Alt => self.alt = down,
            ModKind::Shift => self.shift = down,
            ModKind::Win => self.win = down,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModKind {
    Ctrl,
    Alt,
    Shift,
    Win,
}

impl ModKind {
    fn as_double_tap(self) -> Option<DoubleTapModifier> {
        match self {
            Self::Ctrl => Some(DoubleTapModifier::Ctrl),
            Self::Alt => Some(DoubleTapModifier::Alt),
            Self::Shift => Some(DoubleTapModifier::Shift),
            Self::Win => None,
        }
    }
}

fn vk_to_modifier(vk: u32) -> Option<ModKind> {
    match vk {
        0x11 | 0xA2 | 0xA3 => Some(ModKind::Ctrl),
        0x12 | 0xA4 | 0xA5 => Some(ModKind::Alt),
        0x10 | 0xA0 | 0xA1 => Some(ModKind::Shift),
        0x5B | 0x5C => Some(ModKind::Win),
        _ => None,
    }
}

fn vk_to_key_label(vk: u32) -> Option<String> {
    match vk {
        0x20 => Some("Space".to_string()),
        0x09 => Some("Tab".to_string()),
        0x0D => Some("Enter".to_string()),
        0x41..=0x5A => Some(((vk as u8) as char).to_string()),
        0x30..=0x39 => Some(((vk as u8) as char).to_string()),
        0x70..=0x7B => Some(format!("F{}", vk - 0x6F)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combo_and_double_tap_hotkeys() {
        assert_eq!(parse_hotkey_binding("Ctrl+Ctrl").unwrap(), HotkeyBinding::DoubleTap(DoubleTapModifier::Ctrl));
        assert_eq!(parse_hotkey_binding("Alt+Alt").unwrap(), HotkeyBinding::DoubleTap(DoubleTapModifier::Alt));
        assert!(matches!(parse_hotkey_binding("Alt+Space").unwrap(), HotkeyBinding::Combo(_)));
    }

    #[test]
    fn double_tap_detector_ignores_ctrl_c_and_triggers_clean_double_ctrl() {
        let mut detector = DoubleTapDetector::default();
        detector.set_target(Some(DoubleTapModifier::Ctrl));
        let t0 = Instant::now();

        assert!(!detector.on_key_event(0xA2, true, t0));
        assert!(!detector.on_key_event(0x43, true, t0 + Duration::from_millis(20)));
        assert!(!detector.on_key_event(0x43, false, t0 + Duration::from_millis(40)));
        assert!(!detector.on_key_event(0xA2, false, t0 + Duration::from_millis(60)));
        assert!(!detector.on_key_event(0xA2, true, t0 + Duration::from_millis(120)));
        assert!(!detector.on_key_event(0xA2, false, t0 + Duration::from_millis(160)));

        let t1 = t0 + Duration::from_millis(800);
        assert!(!detector.on_key_event(0xA2, true, t1));
        assert!(!detector.on_key_event(0xA2, false, t1 + Duration::from_millis(50)));
        assert!(!detector.on_key_event(0xA2, true, t1 + Duration::from_millis(160)));
        assert!(detector.on_key_event(0xA2, false, t1 + Duration::from_millis(210)));
    }

    #[test]
    fn recorder_captures_combo_and_double_tap_and_detects_reserved_conflicts() {
        let mut rec = HotkeyRecorderState::default();
        let t0 = Instant::now();
        // 模拟按下 Alt+A，应被吞掉并捕获 "Alt+A"
        assert_eq!(rec.on_key_event(0xA4, true, t0), (RecorderOutput::Pending, false));
        assert_eq!(
            rec.on_key_event(0x41, true, t0 + Duration::from_millis(20)),
            (RecorderOutput::Captured("Alt+A".to_string()), true)
        );
        // 模拟系统保留快捷键检测
        assert!(matches!(check_hotkey_conflict("Win+E"), HotkeyConflict::SystemReserved(_)));
        assert!(matches!(check_hotkey_conflict("Ctrl+C"), HotkeyConflict::SystemReserved(_)));
        assert_eq!(check_hotkey_conflict("Ctrl+Ctrl"), HotkeyConflict::None);
    }
}
