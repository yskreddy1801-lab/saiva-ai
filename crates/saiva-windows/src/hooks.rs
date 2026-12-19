#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::thread;

use saiva_core::{TakeoverEvent, TakeoverHooks};
use saiva_protocol::SYNTHETIC_INPUT_MARKER;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_SYSKEYDOWN,
};

pub struct WindowsHooks {
    queue: Arc<Mutex<Vec<TakeoverEvent>>>,
}

impl WindowsHooks {
    pub fn start() -> Self {
        let queue = Arc::new(Mutex::new(Vec::new()));
        let q = queue.clone();
        thread::Builder::new()
            .name("saiva-hooks".into())
            .spawn(move || hook_thread(q))
            .ok();
        Self { queue }
    }
}

impl TakeoverHooks for WindowsHooks {
    fn poll(&mut self) -> Vec<TakeoverEvent> {
        self.queue.lock().unwrap().drain(..).collect()
    }
}

fn hook_thread(queue: Arc<Mutex<Vec<TakeoverEvent>>>) {
    HOOK_QUEUE.with(|slot| {
        *slot.borrow_mut() = Some(queue);
    });
    unsafe {
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0);
        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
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

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.dwExtraInfo == SYNTHETIC_INPUT_MARKER {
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
        if info.dwExtraInfo == SYNTHETIC_INPUT_MARKER {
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
