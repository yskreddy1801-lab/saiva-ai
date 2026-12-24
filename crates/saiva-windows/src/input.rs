#![cfg(windows)]

use std::thread;
use std::time::Duration;

use saiva_core::{CoreError, InputDriver};
use saiva_protocol::{MouseButton, SYNTHETIC_INPUT_MARKER};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, PostMessageW, WindowFromPoint, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_LBUTTONDOWN, WM_LBUTTONUP,
};

pub struct WindowsInput {
    held: Vec<String>,
    pointer: (i32, i32),
    cancel: saiva_core::WorkCancel,
}

impl WindowsInput {
    pub fn new() -> Self {
        Self {
            held: Vec::new(),
            pointer: (0, 0),
            cancel: saiva_core::WorkCancel::new(),
        }
    }
}

impl InputDriver for WindowsInput {
    fn move_pointer(&mut self, x: i32, y: i32) -> Result<(), CoreError> {
        self.pointer = (x, y);
        send_mouse(x, y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, 0)
    }

    fn click(&mut self, x: i32, y: i32, button: MouseButton, count: u8) -> Result<(), CoreError> {
        self.move_pointer(x, y)?;
        let (down, up) = button_flags(button);
        for _ in 0..count.max(1) {
            send_mouse(x, y, down, 0)?;
            send_mouse(x, y, up, 0)?;
        }
        Ok(())
    }

    fn drag(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> Result<(), CoreError> {
        self.move_pointer(x1, y1)?;
        send_mouse(x1, y1, MOUSEEVENTF_LEFTDOWN, 0)?;
        self.move_pointer(x2, y2)?;
        send_mouse(x2, y2, MOUSEEVENTF_LEFTUP, 0)
    }

    fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Result<(), CoreError> {
        // Put the pointer over the target pane first so Windows delivers the
        // wheel event to the window under that point.
        self.move_pointer(x, y)?;
        self.pointer = (x, y);
        if dy != 0 {
            // One notch (WHEEL_DELTA = 120) per unit, sent separately so apps
            // that scroll per wheel message respond reliably.
            let step = if dy > 0 { WHEEL_DELTA } else { -WHEEL_DELTA };
            for _ in 0..dy.unsigned_abs().min(30) {
                send_wheel(MOUSEEVENTF_WHEEL, step)?;
            }
        }
        if dx != 0 {
            let step = if dx > 0 { WHEEL_DELTA } else { -WHEEL_DELTA };
            for _ in 0..dx.unsigned_abs().min(30) {
                send_wheel(MOUSEEVENTF_HWHEEL, step)?;
            }
        }
        Ok(())
    }

    fn set_work_cancel(&mut self, cancel: saiva_core::WorkCancel) {
        self.cancel = cancel;
    }

    fn work_cancelled(&self) -> bool {
        self.cancel.is_requested()
    }

    fn type_text(&mut self, text: &str) -> Result<(), CoreError> {
        for ch in text.encode_utf16() {
            if self.cancel.is_requested() {
                return Err(CoreError::Stopped);
            }
            send_unicode(ch, false)?;
            send_unicode(ch, true)?;
            // Win11 Notepad drops characters without pacing.
            thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    fn press_keys(&mut self, keys: &[String]) -> Result<(), CoreError> {
        let mut vks = Vec::with_capacity(keys.len());
        for key in keys {
            let vk = vk_from_name(key);
            if vk == 0 {
                return Err(CoreError::Backend(format!("unknown key name: {key}")));
            }
            vks.push(vk);
        }
        for (idx, &vk) in vks.iter().enumerate() {
            send_vk(vk, false)?;
            // Brief pacing between modifiers and the target key so Windows shell
            // shortcuts (Win+Up, Win+E, Alt+Left, Ctrl+L) register reliably.
            if idx + 1 < vks.len() {
                thread::sleep(Duration::from_millis(15));
            }
        }
        thread::sleep(Duration::from_millis(15));
        for &vk in vks.iter().rev() {
            send_vk(vk, true)?;
        }
        let settle_ms = post_key_settle_ms(keys);
        if settle_ms > 0 {
            thread::sleep(Duration::from_millis(settle_ms));
        }
        Ok(())
    }

    fn hold_key(&mut self, key: &str) -> Result<(), CoreError> {
        let vk = vk_from_name(key);
        if vk == 0 {
            return Err(CoreError::Backend(format!("unknown key name: {key}")));
        }
        send_vk(vk, false)?;
        if !self.held.iter().any(|k| k == key) {
            self.held.push(key.to_string());
        }
        Ok(())
    }

    fn release_key(&mut self, key: &str) -> Result<(), CoreError> {
        let vk = vk_from_name(key);
        if vk == 0 {
            return Err(CoreError::Backend(format!("unknown key name: {key}")));
        }
        send_vk(vk, true)?;
        self.held.retain(|k| k != key);
        Ok(())
    }

    fn release_held(&mut self) -> Result<(), CoreError> {
        let held = std::mem::take(&mut self.held);
        for key in held {
            send_vk(vk_from_name(&key), true)?;
        }
        Ok(())
    }

    fn held_keys(&self) -> Vec<String> {
        self.held.clone()
    }

    fn pointer(&self) -> (i32, i32) {
        self.pointer
    }

    fn actual_pointer(&self) -> (i32, i32) {
        crate::dpi::enable_thread_dpi();
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            (pt.x, pt.y)
        } else {
            self.pointer
        }
    }

    fn mouse_down(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), CoreError> {
        self.move_pointer(x, y)?;
        let (down, _) = button_flags(button);
        send_mouse(x, y, down, 0)
    }

    fn mouse_up(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), CoreError> {
        self.move_pointer(x, y)?;
        let (_, up) = button_flags(button);
        send_mouse(x, y, up, 0)
    }

    fn open_target(&mut self, target: &str) -> Result<(), CoreError> {
        crate::launch::open_target(target)
    }

    fn open_url_in_browser(&mut self, url: &str, browser: &str) -> Result<(), CoreError> {
        crate::launch::open_url_in_browser(url, browser)
    }

    fn background_click(&mut self, x: i32, y: i32) -> Result<(), CoreError> {
        unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            if hwnd.0.is_null()
                || !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)).as_bool()
            {
                return Err(CoreError::Backend("WindowFromPoint missed".into()));
            }
            let mut client = POINT { x, y };
            if !windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut client).as_bool() {
                return Err(CoreError::Backend("ScreenToClient failed".into()));
            }
            let again = WindowFromPoint(POINT { x, y });
            if again != hwnd
                && windows::Win32::UI::WindowsAndMessaging::GetAncestor(
                    again,
                    windows::Win32::UI::WindowsAndMessaging::GA_ROOT,
                ) != hwnd
            {
                return Err(CoreError::Backend(
                    "WindowFromPoint changed before PostMessageW".into(),
                ));
            }
            let lp = LPARAM(saiva_core::client_lparam(client.x, client.y));
            PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), lp)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), lp)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
        }
        Ok(())
    }
}

fn button_flags(
    button: MouseButton,
) -> (
    windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) {
    match button {
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    }
}

const WHEEL_DELTA: i32 = 120;

/// Send a wheel event at the current pointer position. Wheel events ignore
/// dx/dy coordinates, so no absolute-move flags are mixed in.
fn send_wheel(
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    delta: i32,
) -> Result<(), CoreError> {
    unsafe {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: delta as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: SYNTHETIC_INPUT_MARKER,
                },
            },
        };
        let sent = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        if sent != 1 {
            return Err(CoreError::Backend("SendInput wheel failed".into()));
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(15));
    Ok(())
}

fn send_mouse(
    x: i32,
    y: i32,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    data: i32,
) -> Result<(), CoreError> {
    crate::dpi::enable_thread_dpi();
    unsafe {
        let ox = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let oy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vx = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vy = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let (abs_x, abs_y) = saiva_core::virtual_screen_to_abs(x, y, ox, oy, vx, vy);
        let effective_flags = if (flags.0 & MOUSEEVENTF_ABSOLUTE.0) != 0 {
            flags | MOUSEEVENTF_VIRTUALDESK
        } else {
            flags
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: data as u32,
                    dwFlags: effective_flags,
                    time: 0,
                    dwExtraInfo: SYNTHETIC_INPUT_MARKER,
                },
            },
        };
        let sent = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        if sent != 1 {
            return Err(CoreError::Backend("SendInput mouse failed".into()));
        }
    }
    Ok(())
}

fn send_unicode(unit: u16, up: bool) -> Result<(), CoreError> {
    unsafe {
        let mut flags = KEYEVENTF_UNICODE;
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: SYNTHETIC_INPUT_MARKER,
                },
            },
        };
        if SendInput(&[input], std::mem::size_of::<INPUT>() as i32) != 1 {
            return Err(CoreError::Backend("SendInput unicode failed".into()));
        }
    }
    Ok(())
}

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x5B // VK_LWIN
            | 0x5C // VK_RWIN
            | 0x21
            ..=0x28 // PRIOR, NEXT, END, HOME, LEFT, UP, RIGHT, DOWN
            | 0x2D // VK_INSERT
            | 0x2E // VK_DELETE
    )
}

fn send_vk(vk: u16, up: bool) -> Result<(), CoreError> {
    unsafe {
        let mut flags = if is_extended_vk(vk) {
            KEYEVENTF_EXTENDEDKEY
        } else {
            Default::default()
        };
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: SYNTHETIC_INPUT_MARKER,
                },
            },
        };
        if SendInput(&[input], std::mem::size_of::<INPUT>() as i32) != 1 {
            return Err(CoreError::Backend("SendInput vk failed".into()));
        }
    }
    Ok(())
}

/// Smart inter-action settle delay after key presses so shell surfaces (Start
/// Menu, Run dialog, Explorer, browser address bar) finish opening before the
/// next action in a CUA batch fires.
pub fn post_key_settle_ms(keys: &[String]) -> u64 {
    let norm: Vec<String> = keys.iter().map(|k| k.trim().to_ascii_lowercase()).collect();
    if norm.len() == 1 {
        return match norm[0].as_str() {
            "win" | "lwin" | "super" | "meta" | "cmd" | "command" => 350,
            "enter" | "return" => 100,
            "tab" | "up" | "down" | "left" | "right" | "arrowup" | "arrowdown" | "arrowleft"
            | "arrowright" | "esc" | "escape" => 40,
            _ => 25,
        };
    }
    let has = |k: &str| norm.iter().any(|x| x == k);
    let has_win = has("win") || has("lwin") || has("super") || has("meta") || has("cmd");
    let has_alt = has("alt") || has("menu") || has("option");
    let has_ctrl = has("ctrl") || has("control");
    if has_win && (has("r") || has("e")) {
        return 400;
    }
    if (has_alt || has_win) && has("tab") {
        return 250;
    }
    if (has_ctrl && (has("l") || has("t") || has("n"))) || (has_alt && (has("d") || has("space"))) {
        return 150;
    }
    40
}

pub fn vk_from_name(name: &str) -> u16 {
    match name.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "lctrl" | "rctrl" => 0x11,
        "alt" | "menu" | "option" | "lalt" | "ralt" => 0x12,
        "shift" | "lshift" | "rshift" => 0x10,
        "win" | "lwin" | "windows" | "super" | "meta" | "cmd" | "command" => 0x5B,
        "rwin" => 0x5C,
        "enter" | "return" | "kp_enter" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "space" | " " => 0x20,
        "backspace" | "back" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "left" | "arrowleft" => 0x25,
        "up" | "arrowup" => 0x26,
        "right" | "arrowright" => 0x27,
        "down" | "arrowdown" => 0x28,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "page_up" | "pgup" | "prior" => 0x21,
        "pagedown" | "page_down" | "pgdn" | "next" => 0x22,
        "capslock" | "caps_lock" => 0x14,
        "printscreen" | "prtsc" | "snapshot" => 0x2C,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        "minus" | "-" => 0xBD,
        "equal" | "equals" | "plus" | "=" => 0xBB,
        "comma" | "," => 0xBC,
        "period" | "dot" | "." => 0xBE,
        "slash" | "/" => 0xBF,
        "backslash" | "\\" => 0xDC,
        "semicolon" | ";" => 0xBA,
        "quote" | "apostrophe" | "'" => 0xDE,
        "bracketleft" | "[" => 0xDB,
        "bracketright" | "]" => 0xDD,
        "grave" | "backquote" => 0xC0,
        other if other.len() == 1 => {
            let ch = other.chars().next().unwrap();
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase() as u16
            } else {
                0
            }
        }
        _ => 0,
    }
}

#[allow(dead_code)]
fn _hwnd(_: HWND) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vk_from_name_maps_arrows_escape_navigation_and_function_keys() {
        assert_eq!(vk_from_name("up"), 0x26);
        assert_eq!(vk_from_name("down"), 0x28);
        assert_eq!(vk_from_name("left"), 0x25);
        assert_eq!(vk_from_name("right"), 0x27);
        assert_eq!(vk_from_name("escape"), 0x1B);
        assert_eq!(vk_from_name("esc"), 0x1B);
        assert_eq!(vk_from_name("home"), 0x24);
        assert_eq!(vk_from_name("end"), 0x23);
        assert_eq!(vk_from_name("pageup"), 0x21);
        assert_eq!(vk_from_name("pagedown"), 0x22);
        assert_eq!(vk_from_name("f4"), 0x73);
        assert_eq!(vk_from_name("win"), 0x5B);
        assert_eq!(vk_from_name("a"), b'A' as u16);
        assert!(is_extended_vk(vk_from_name("up")));
        assert!(is_extended_vk(vk_from_name("win")));
        assert!(is_extended_vk(vk_from_name("delete")));
        assert!(!is_extended_vk(vk_from_name("a")));
    }

    #[test]
    fn post_key_settle_gives_start_menu_and_shell_shortcuts_time_to_open() {
        assert!(post_key_settle_ms(&["win".into()]) >= 300);
        assert!(post_key_settle_ms(&["win".into(), "r".into()]) >= 350);
        assert!(post_key_settle_ms(&["win".into(), "e".into()]) >= 350);
        assert!(post_key_settle_ms(&["alt".into(), "d".into()]) >= 120);
        assert!(post_key_settle_ms(&["ctrl".into(), "l".into()]) >= 120);
    }
}
