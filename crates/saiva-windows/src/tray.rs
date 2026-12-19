#![cfg(windows)]

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub struct WindowsTray {
    hwnd: HWND,
    added: bool,
}

impl WindowsTray {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd, added: false }
    }

    pub fn add(&mut self) -> windows::core::Result<()> {
        unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_APP + 1,
                ..Default::default()
            };
            let tip = w!("SaiVa AI");
            let tip_slice = tip.as_wide();
            for (i, c) in tip_slice.iter().enumerate().take(data.szTip.len() - 1) {
                data.szTip[i] = *c;
            }
            Shell_NotifyIconW(NIM_ADD, &data).ok()?;
            self.added = true;
        }
        Ok(())
    }
}

impl Drop for WindowsTray {
    fn drop(&mut self) {
        if self.added {
            unsafe {
                let data = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: 1,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
        }
    }
}
