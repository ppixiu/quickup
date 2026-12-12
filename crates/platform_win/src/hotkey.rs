//! 快捷键解析与“连续双击修饰键（如 Ctrl+Ctrl）”防误触状态机

use anyhow::{Context, Result};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use std::time::{Duration, Instant};

/// 双击修饰键允许的最大间隔时间（毫秒）
const DOUBLE_TAP_WINDOW_MS: u64 = 380;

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

    /// 判断 Windows 虚拟键码（VK）是否属于当前修饰键（含左右键）
    pub fn matches_vk(self, vk: u32) -> bool {
        match self {
            Self::Ctrl => matches!(vk, 0x11 | 0xA2 | 0xA3), // VK_CONTROL / VK_LCONTROL / VK_RCONTROL
            Self::Alt => matches!(vk, 0x12 | 0xA4 | 0xA5),  // VK_MENU / VK_LMENU / VK_RMENU
            Self::Shift => matches!(vk, 0x10 | 0xA0 | 0xA1), // VK_SHIFT / VK_LSHIFT / VK_RSHIFT
        }
    }
}

/// 统一快捷键定义：常规组合键或双击修饰键
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyBinding {
    Combo(HotKey),
    DoubleTap(DoubleTapModifier),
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
        "a" => Code::KeyA,
        "b" => Code::KeyB,
        "c" => Code::KeyC,
        "d" => Code::KeyD,
        "e" => Code::KeyE,
        "f" => Code::KeyF,
        "g" => Code::KeyG,
        "h" => Code::KeyH,
        "i" => Code::KeyI,
        "j" => Code::KeyJ,
        "k" => Code::KeyK,
        "l" => Code::KeyL,
        "m" => Code::KeyM,
        "n" => Code::KeyN,
        "o" => Code::KeyO,
        "p" => Code::KeyP,
        "q" => Code::KeyQ,
        "r" => Code::KeyR,
        "s" => Code::KeyS,
        "t" => Code::KeyT,
        "u" => Code::KeyU,
        "v" => Code::KeyV,
        "w" => Code::KeyW,
        "x" => Code::KeyX,
        "y" => Code::KeyY,
        "z" => Code::KeyZ,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "f1" => Code::F1,
        "f2" => Code::F2,
        "f3" => Code::F3,
        "f4" => Code::F4,
        "f5" => Code::F5,
        "f6" => Code::F6,
        "f7" => Code::F7,
        "f8" => Code::F8,
        "f9" => Code::F9,
        "f10" => Code::F10,
        "f11" => Code::F11,
        "f12" => Code::F12,
        _ => anyhow::bail!("暂不支持的快捷键键值: {token}"),
    };
    Ok(code)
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

    /// 消费一次底层键盘事件；当检测到干净的连续两次目标修饰键敲击时返回 `true`
    pub fn on_key_event(&mut self, vk: u32, is_down: bool, now: Instant) -> bool {
        let Some(target) = self.target else {
            return false;
        };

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
                if let Some(prev) = self.first_tap_at {
                    if now.duration_since(prev) <= Duration::from_millis(DOUBLE_TAP_WINDOW_MS) {
                        self.first_tap_at = None;
                        return true;
                    }
                }
                self.first_tap_at = Some(now);
            }
            return false;
        }

        // 任意其他键按下都会打断当前双击序列，防止 Ctrl+C / Alt+Tab 误触发
        if is_down {
            self.interrupted = true;
            self.first_tap_at = None;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combo_and_double_tap_hotkeys() {
        assert_eq!(
            parse_hotkey_binding("Ctrl+Ctrl").unwrap(),
            HotkeyBinding::DoubleTap(DoubleTapModifier::Ctrl)
        );
        assert_eq!(
            parse_hotkey_binding("Alt+Alt").unwrap(),
            HotkeyBinding::DoubleTap(DoubleTapModifier::Alt)
        );
        assert!(matches!(
            parse_hotkey_binding("Alt+Space").unwrap(),
            HotkeyBinding::Combo(_)
        ));
    }

    #[test]
    fn double_tap_detector_ignores_ctrl_c_and_triggers_clean_double_ctrl() {
        let mut detector = DoubleTapDetector::default();
        detector.set_target(Some(DoubleTapModifier::Ctrl));
        let t0 = Instant::now();

        // 模拟 Ctrl+C：不应触发
        assert!(!detector.on_key_event(0xA2, true, t0));
        assert!(!detector.on_key_event(0x43, true, t0 + Duration::from_millis(20)));
        assert!(!detector.on_key_event(0x43, false, t0 + Duration::from_millis(40)));
        assert!(!detector.on_key_event(0xA2, false, t0 + Duration::from_millis(60)));
        assert!(!detector.on_key_event(0xA2, true, t0 + Duration::from_millis(120)));
        assert!(!detector.on_key_event(0xA2, false, t0 + Duration::from_millis(160)));

        // 模拟干净的双击 Ctrl：第二次松开应立即触发
        let t1 = t0 + Duration::from_millis(800);
        assert!(!detector.on_key_event(0xA2, true, t1));
        assert!(!detector.on_key_event(0xA2, false, t1 + Duration::from_millis(50)));
        assert!(!detector.on_key_event(0xA2, true, t1 + Duration::from_millis(160)));
        assert!(detector.on_key_event(0xA2, false, t1 + Duration::from_millis(210)));
    }
}
