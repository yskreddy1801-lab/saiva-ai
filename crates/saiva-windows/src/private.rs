#![cfg(windows)]

use std::sync::OnceLock;

use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
};

/// Process-lifetime MTA hold required by Windows.Graphics.Capture.
static MTA: OnceLock<isize> = OnceLock::new();

pub fn hold_mta() {
    MTA.get_or_init(|| unsafe {
        match CoIncrementMTAUsage() {
            Ok(cookie) => cookie.0 as isize,
            Err(_) => 0,
        }
    });
}

#[derive(Debug, Clone)]
pub struct PrivateTarget {
    pub exe: String,
    pub pid: u32,
    pub start_time: u64,
}

impl PrivateTarget {
    pub fn matches(&self, pid: u32, start_time: u64) -> bool {
        if self.pid == 0 {
            return true;
        }
        self.pid == pid && (self.start_time == 0 || self.start_time == start_time)
    }

    pub fn exe_name(&self) -> String {
        self.exe
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&self.exe)
            .to_ascii_lowercase()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Visible top-level windows whose process image matches the private target.
pub fn matching_windows(target: &PrivateTarget) -> Vec<WindowRect> {
    matching_hwnds(target)
        .into_iter()
        .filter_map(|hwnd| {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
            Some(WindowRect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            })
        })
        .collect()
}

/// Visible HWNDs for the private target, used by `CreateForWindow`.
pub fn matching_hwnds(target: &PrivateTarget) -> Vec<HWND> {
    let mut found = Vec::new();
    let mut ctx = EnumCtx {
        target: target.clone(),
        found: &mut found,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    found
}

struct EnumCtx {
    target: PrivateTarget,
    found: *mut Vec<HWND>,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return BOOL(1);
    }
    if !process_matches(pid, &ctx.target) {
        return BOOL(1);
    }
    unsafe {
        (*ctx.found).push(hwnd);
    }
    BOOL(1)
}

fn process_matches(pid: u32, target: &PrivateTarget) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
        let name = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        name == target.exe_name() && target.matches(pid, 0)
    }
}
