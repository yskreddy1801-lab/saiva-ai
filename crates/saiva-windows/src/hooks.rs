#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use saiva_core::{parse_hotkey_spec, GestureConfig, TakeoverEvent, TakeoverHooks};
use saiva_protocol::SYNTHETIC_INPUT_MARKER;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, MSG,
    MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_SYSKEYDOWN,
};

const SAIVA_HOTKEY_ID: i32 = 0x5341; // "SA"

pub struct WindowsHooks {
    queue: Arc<Mutex<Vec<TakeoverEvent>>>,
    hotkey_triggered: Arc<AtomicBool>,
}

impl WindowsHooks {
    pub fn start() -> Self {
        let queue = Arc::new(Mutex::new(Vec::new()));
        let hotkey_triggered = Arc::new(AtomicBool::new(false));
        let hotkey = GestureConfig::from_env()
            .hotkey
            .and_then(|spec| parse_hotkey_spec(&spec));
        let q = queue.clone();
        let hk_flag = hotkey_triggered.clone();
        thread::Builder::new()
            .name("saiva-hooks".into())
            .spawn(move || hook_thread(q, hk_flag, hotkey))
            .ok();
        Self {
            queue,
            hotkey_triggered,
        }
    }
}

impl TakeoverHooks for WindowsHooks {
    fn poll(&mut self) -> Vec<TakeoverEvent> {
        self.queue.lock().unwrap().drain(..).collect()
    }

    fn poll_hotkey(&mut self) -> bool {
        self.hotkey_triggered.swap(false, Ordering::SeqCst)
    }
}

fn hook_thread(
    queue: Arc<Mutex<Vec<TakeoverEvent>>>,
    hotkey_triggered: Arc<AtomicBool>,
    hotkey: Option<(u32, u32)>,
) {
    HOOK_QUEUE.with(|slot| {
        *slot.borrow_mut() = Some(queue);
    });
    unsafe {
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0);
        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
        let hotkey_registered = if let Some((mods, vk)) = hotkey {
            match RegisterHotKey(None, SAIVA_HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(
                        "global hotkey could not be registered ({err}); another app may own the combo. SaiVa continues without it. Change or disable with SAIVA_HOTKEY."
                    );
                    false
                }
            }
        } else {
            false
        };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            if msg.message == WM_HOTKEY && msg.wParam.0 == SAIVA_HOTKEY_ID as usize {
                hotkey_triggered.store(true, Ordering::SeqCst);
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if hotkey_registered {
            let _ = UnregisterHotKey(None, SAIVA_HOTKEY_ID);
        }
        if let Ok(h) = kb {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Ok(h) = ms {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

thread_local! {
    static HOOK_QUEUE: std::cell::RefCell<Option<Arc<Mutex<Vec<TakeoverEvent>>>>> =
        const { std::cell::RefCell::new(None) };
}

/// LLKHF_INJECTED (0x10) and LLKHF_LOWER_IL_INJECTED (0x02) flags on
/// KBDLLHOOKSTRUCT.flags. Just like mouse_event_is_synthetic, checking these
/// prevents SaiVa's own SendInput keystrokes from looking like a physical human
/// takeover when dwExtraInfo is stripped by a driver or OS path.
pub fn key_event_is_synthetic(flags: u32, dw_extra_info: usize) -> bool {
    const LLKHF_LOWER_IL_INJECTED: u32 = 0x0000_0002;
    const LLKHF_INJECTED: u32 = 0x0000_0010;
    dw_extra_info == SYNTHETIC_INPUT_MARKER
        || (flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED)) != 0
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if key_event_is_synthetic(info.flags.0, info.dwExtraInfo) {
            push(TakeoverEvent::SyntheticIgnored);
        } else if wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN {
            if info.vkCode == 0x1B {
                push(TakeoverEvent::Escape);
            } else {
                push(TakeoverEvent::PhysicalKey {
                    key: format!("{}", info.vkCode),
                });
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if mouse_event_is_synthetic(info.flags, info.dwExtraInfo) {
            push(TakeoverEvent::SyntheticIgnored);
        } else if wparam.0 as u32 == WM_MOUSEMOVE || wparam.0 as u32 == WM_LBUTTONDOWN {
            push(TakeoverEvent::PhysicalPointer {
                x: info.pt.x,
                y: info.pt.y,
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn push(event: TakeoverEvent) {
    HOOK_QUEUE.with(|slot| {
        if let Some(queue) = slot.borrow().as_ref() {
            queue.lock().unwrap().push(event);
        }
    });
}

/// Decide whether a low-level mouse hook event was produced by injected input
/// (SaiVa's own SendInput, or any other injected source) rather than the
/// physical mouse.
///
/// SendInput events always carry LLMHF_INJECTED (or LLMHF_LOWER_IL_INJECTED)
/// in MSLLHOOKSTRUCT.flags, but dwExtraInfo is not guaranteed to survive on
/// every Windows build / driver path. Relying on
/// dwExtraInfo == SYNTHETIC_INPUT_MARKER alone made SaiVa's own smooth pointer
/// glides (SAIVA_GESTURES=1) look like a physical human takeover, pausing the
/// session mid-glide so the click failed with
/// "session is paused; resume before acting".
///
/// Real physical mouse movement sets neither injected flag and carries no
/// SaiVa marker, so it is still reported as PhysicalPointer.
pub fn mouse_event_is_synthetic(flags: u32, dw_extra_info: usize) -> bool {
    dw_extra_info == SYNTHETIC_INPUT_MARKER
        || (flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED)) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injected_glide_steps_without_extra_info_are_synthetic() {
        // SendInput move whose dwExtraInfo was dropped by the OS path.
        assert!(mouse_event_is_synthetic(LLMHF_INJECTED, 0));
        assert!(mouse_event_is_synthetic(LLMHF_LOWER_IL_INJECTED, 0));
        assert!(mouse_event_is_synthetic(
            LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED,
            0
        ));
    }

    #[test]
    fn marker_alone_is_synthetic() {
        assert!(mouse_event_is_synthetic(0, SYNTHETIC_INPUT_MARKER));
    }

    #[test]
    fn physical_mouse_movement_is_not_synthetic() {
        assert!(!mouse_event_is_synthetic(0, 0));
        // Unrelated extra info from other software is not our marker.
        assert!(!mouse_event_is_synthetic(0, 0x1234));
    }

    #[test]
    fn injected_keyboard_events_without_extra_info_are_synthetic() {
        assert!(key_event_is_synthetic(0x10, 0));
        assert!(key_event_is_synthetic(0x02, 0));
        assert!(key_event_is_synthetic(0, SYNTHETIC_INPUT_MARKER));
        assert!(!key_event_is_synthetic(0, 0));
    }
}
