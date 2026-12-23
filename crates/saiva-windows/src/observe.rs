//! Foreground window observation and live probe used by action preflight.

use saiva_core::{WindowObservation, WindowProbe};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
    IsIconic, IsWindow, IsWindowVisible, WindowFromPoint, GA_ROOT, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN,
};

fn id(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

fn bounds(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut rect = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() {
        unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    }
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

fn screen() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

struct Above {
    target: u64,
    windows: Vec<u64>,
}

unsafe extern "system" fn collect_above(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut Above) };
    if id(hwnd) == state.target || state.windows.len() >= 512 {
        return BOOL(0);
    }
    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
        state.windows.push(id(hwnd));
    }
    BOOL(1)
}

/// State of the current foreground window, or `None` if there is none.
pub(crate) fn observe() -> Option<WindowObservation> {
    crate::dpi::enable_thread_dpi();
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut above = Above {
        target: id(hwnd),
        windows: Vec::new(),
    };
    // EnumWindows walks front to back; stopping at the target returns an error we ignore.
    let _ = unsafe {
        EnumWindows(
            Some(collect_above),
            LPARAM(&mut above as *mut Above as isize),
        )
    };
    Some(WindowObservation {
        hwnd: id(hwnd),
        bounds: bounds(hwnd)?,
        covering: above.windows,
        screen: screen(),
    })
}

fn is_taskbar(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
    class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd"
}

pub(crate) fn probe(observed: u64, point: Option<(i32, i32)>) -> WindowProbe {
    crate::dpi::enable_thread_dpi();
    let hwnd = HWND(observed as usize as *mut core::ffi::c_void);
    unsafe {
        let root_at_point = point.and_then(|(x, y)| {
            let hit = WindowFromPoint(POINT { x, y });
            if hit.0.is_null() {
                None
            } else {
                Some(GetAncestor(hit, GA_ROOT))
            }
        });
        WindowProbe {
            exists: IsWindow(Some(hwnd)).as_bool(),
            visible: IsWindowVisible(hwnd).as_bool(),
            minimized: IsIconic(hwnd).as_bool(),
            bounds: bounds(hwnd).unwrap_or_default(),
            foreground: id(GetForegroundWindow()),
            window_at_point: root_at_point.map(id),
            point_on_taskbar: root_at_point.is_some_and(is_taskbar),
            screen: screen(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_of_a_missing_window_reports_it_gone() {
        let probe = probe(0, Some((-30_000, -30_000)));
        assert!(!probe.exists && !probe.visible);
    }

    #[test]
    fn live_observation_matches_an_immediate_probe() {
        // No foreground window on a locked or headless session.
        let Some(obs) = observe() else { return };
        let probe = probe(obs.hwnd, None);
        if probe.foreground == obs.hwnd {
            assert!(probe.exists);
        }
    }
}
