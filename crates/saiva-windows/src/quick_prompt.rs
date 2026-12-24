//! Native Win32 quick-prompt popup. Capture-excluded, skipped on headless sessions.

#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use saiva_brain::{interactive_desktop_available, is_automated_session};
use saiva_core::{
    handle_quick_prompt_key, layout_quick_prompt, should_skip_quick_prompt, status_for_event,
    QuickPromptEvent, QuickPromptKey, SessionState,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetDlgItem, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, LoadCursorW,
    RegisterClassW, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL,
    GWLP_USERDATA, HMENU, IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
    WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_CREATE, WM_DESTROY,
    WM_KEYDOWN, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

const CLASS_NAME: PCWSTR = w!("SaiVaQuickPrompt");
const IDC_EDIT: i32 = 2001;
const IDC_STATUS: i32 = 2002;
const IDC_HINT: i32 = 2003;

static REQUESTED: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);

fn submitted_slot() -> &'static Mutex<Option<String>> {
    static SLOT: Mutex<Option<String>> = Mutex::new(None);
    &SLOT
}

pub fn request_quick_prompt() {
    REQUESTED.store(true, Ordering::SeqCst);
}

pub fn poll_quick_prompt() -> Option<String> {
    if REQUESTED.swap(false, Ordering::SeqCst) {
        let _ = show_quick_prompt();
    }
    submitted_slot().lock().ok().and_then(|mut g| g.take())
}

fn skip_popup() -> bool {
    let ci = std::env::var("CI")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    let no_setup = std::env::var("SAIVA_NO_SETUP")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    let fixture = std::env::var("SAIVA_STT").ok().as_deref() == Some("fixture");
    should_skip_quick_prompt(
        ci || is_automated_session(),
        no_setup,
        fixture,
        interactive_desktop_available(),
    )
}

struct PromptState {
    hwnd: HWND,
    dpi: u32,
    session_hint: SessionState,
}

pub fn show_quick_prompt() -> Result<(), String> {
    if skip_popup() {
        return Ok(());
    }
    if OPEN.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let result = unsafe { run_prompt() };
    OPEN.store(false, Ordering::SeqCst);
    result
}

unsafe fn run_prompt() -> Result<(), String> {
    crate::dpi::enable_thread_dpi();
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(instance.0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&class);
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(640);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(480);
        let layout = layout_quick_prompt(screen_w, screen_h, 96);
        let state = Box::new(PromptState {
            hwnd: HWND::default(),
            dpi: 96,
            session_hint: SessionState::Listening,
        });
        let state_ptr = Box::into_raw(state);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("SaiVa — type a request"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            layout.x,
            layout.y,
            layout.w,
            layout.h,
            None,
            None,
            Some(HINSTANCE(instance.0)),
            Some(state_ptr as *const _),
        )
        .map_err(|e| {
            drop(Box::from_raw(state_ptr));
            e.to_string()
        })?;
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                let key = match msg.wParam.0 as u32 {
                    0x0D => QuickPromptKey::Enter,
                    0x1B => QuickPromptKey::Escape,
                    _ => QuickPromptKey::Other,
                };
                if key != QuickPromptKey::Other {
                    handle_submit(hwnd, key);
                    if key == QuickPromptKey::Escape
                        || matches!(
                            handle_quick_prompt_key(key, &edit_text(hwnd), SessionState::Listening),
                            QuickPromptEvent::Submit { .. }
                        )
                    {
                        let _ = DestroyWindow(hwnd);
                    }
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

unsafe fn handle_submit(hwnd: HWND, key: QuickPromptKey) {
    unsafe {
        let text = edit_text(hwnd);
        let state = state_mut(hwnd)
            .map(|s| s.session_hint)
            .unwrap_or(SessionState::Listening);
        let event = handle_quick_prompt_key(key, &text, state);
        set_text(hwnd, IDC_STATUS, status_for_event(&event));
        if let QuickPromptEvent::Submit { text, .. } = event {
            if let Ok(mut slot) = submitted_slot().lock() {
                *slot = Some(text);
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                let create =
                    lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
                if !create.is_null() {
                    let ptr = (*create).lpCreateParams as *mut PromptState;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                    if let Some(state) = ptr.as_mut() {
                        state.hwnd = hwnd;
                        state.dpi = GetDpiForWindow(hwnd).max(96);
                    }
                }
                create_controls(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Some(state) = state_mut(hwnd) {
                    let ptr = state as *mut PromptState;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
                windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn create_controls(hwnd: HWND) {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(instance.0);
        let dpi = state_mut(hwnd).map(|s| s.dpi).unwrap_or(96);
        let layout = layout_quick_prompt(520, 148, dpi);
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("Type a request, or a mid-task steer. Enter submits, Esc cancels."),
            WS_CHILD | WS_VISIBLE,
            16,
            12,
            480,
            20,
            Some(hwnd),
            Some(HMENU(IDC_HINT as isize as *mut _)),
            Some(hinst),
            None,
        );
        let _ = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            layout.edit_x,
            layout.edit_y,
            layout.edit_w,
            layout.edit_h,
            Some(hwnd),
            Some(HMENU(IDC_EDIT as isize as *mut _)),
            Some(hinst),
            None,
        );
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD | WS_VISIBLE,
            16,
            layout.status_y,
            480,
            24,
            Some(hwnd),
            Some(HMENU(IDC_STATUS as isize as *mut _)),
            Some(hinst),
            None,
        );
    }
}

unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut PromptState> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PromptState;
        ptr.as_mut()
    }
}

unsafe fn edit_text(hwnd: HWND) -> String {
    unsafe { get_text(hwnd, IDC_EDIT) }
}

unsafe fn get_text(hwnd: HWND, id: i32) -> String {
    unsafe {
        let ctrl = GetDlgItem(Some(hwnd), id).unwrap_or_default();
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let read = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..read as usize])
    }
}

unsafe fn set_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
            let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(ctrl, PCWSTR(wide.as_mut_ptr()));
        }
    }
}
