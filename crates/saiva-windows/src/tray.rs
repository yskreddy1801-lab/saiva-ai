#![cfg(windows)]

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::{LPARAM, POINT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, PostMessageW,
    SetForegroundWindow, TrackPopupMenu, IDI_APPLICATION, MF_STRING, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP,
};

pub const TRAY_CALLBACK_MSG: u32 = WM_APP + 1;

fn submitted_resume() -> &'static std::sync::Mutex<Option<String>> {
    static SLOT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    &SLOT
}

/// Tray Resume posts the same text the quick-prompt uses.
pub fn poll_tray_resume() -> Option<String> {
    submitted_resume().lock().ok().and_then(|mut g| g.take())
}
const ID_CONFIGURE_LLM: usize = 1001;
const ID_QUICK_PROMPT: usize = 1002;
const ID_RESUME: usize = 1003;

pub struct WindowsTray {
    hwnd: HWND,
    added: bool,
}

/// Handle a tray callback posted to the HUD window. Right-click (and double
/// click) open a menu with the LLM setup action.
pub fn handle_tray_callback(hwnd: HWND, lparam: LPARAM) {
    let mouse = (lparam.0 as u32) & 0xffff;
    if mouse != WM_RBUTTONUP && mouse != WM_LBUTTONDBLCLK {
        return;
    }
    unsafe {
        show_tray_menu(hwnd);
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_QUICK_PROMPT,
            windows::core::w!("Quick prompt…"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_RESUME,
            windows::core::w!("Resume paused task"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_CONFIGURE_LLM,
            windows::core::w!("Configure LLM Provider…"),
        );
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, Default::default(), Default::default());
        let _ = DestroyMenu(menu);
        if cmd.0 as usize == ID_CONFIGURE_LLM {
            let _ = crate::setup_dialog::show_setup_dialog();
        } else if cmd.0 as usize == ID_QUICK_PROMPT {
            crate::quick_prompt::request_quick_prompt();
        } else if cmd.0 as usize == ID_RESUME {
            if let Ok(mut slot) = submitted_resume().lock() {
                *slot = Some("resume".into());
            }
        }
    }
}

impl WindowsTray {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd, added: false }
    }

    pub fn add(&mut self) -> windows::core::Result<()> {
        self.notify(NIM_ADD)?;
        self.added = true;
        Ok(())
    }

    /// Re-add the icon after Explorer recreates the taskbar.
    pub fn readd(&self) -> windows::core::Result<()> {
        let _ = self.notify(NIM_DELETE);
        self.notify(NIM_ADD)
    }

    fn notify(
        &self,
        message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE,
    ) -> windows::core::Result<()> {
        unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY_CALLBACK_MSG,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                ..Default::default()
            };
            let tip = w!("SaiVa AI");
            let tip_slice = tip.as_wide();
            for (i, c) in tip_slice.iter().enumerate().take(data.szTip.len() - 1) {
                data.szTip[i] = *c;
            }
            Shell_NotifyIconW(message, &data).ok()?;
        }
        Ok(())
    }
}

impl Drop for WindowsTray {
    fn drop(&mut self) {
        if self.added {
            let _ = self.notify(NIM_DELETE);
        }
    }
}
