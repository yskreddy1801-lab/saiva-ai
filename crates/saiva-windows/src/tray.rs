#![cfg(windows)]

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{LoadIconW, IDI_APPLICATION, WM_APP};

pub struct WindowsTray {
    hwnd: HWND,
    added: bool,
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
                uCallbackMessage: WM_APP + 1,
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
