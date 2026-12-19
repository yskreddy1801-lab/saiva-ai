#![cfg(windows)]

use std::sync::{Arc, Mutex};

use saiva_core::{ConfirmDecision, CoreError, HudPill, OverlayHud, TargetCue};
use saiva_protocol::{GuideShape, Origin, SYNTHETIC_INPUT_MARKER};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetStockObject,
    InvalidateRect, SetBkMode, SetTextColor, BLACK_BRUSH, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    HBRUSH, HGDIOBJ, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetMessageExtraInfo, PeekMessageW, RegisterClassW,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, CS_HREDRAW,
    CS_VREDRAW, HWND_TOPMOST, LWA_ALPHA, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SW_SHOWNOACTIVATE,
    WDA_EXCLUDEFROMCAPTURE, WM_LBUTTONDOWN, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const PILL_W: i32 = 280;
const PILL_H: i32 = 56;
const CONFIRM_H: i32 = 120;

#[derive(Default)]
struct HudInner {
    pill: String,
    status: String,
    pending: Option<String>,
    decision: Option<(ConfirmDecision, Origin)>,
    cue: Option<TargetCue>,
    drawings: Vec<GuideShape>,
}

pub struct WindowsHud {
    hwnd: HWND,
    inner: Arc<Mutex<HudInner>>,
}

unsafe impl Send for WindowsHud {}

impl WindowsHud {
    pub fn new() -> Self {
        let inner = Arc::new(Mutex::new(HudInner {
            pill: HudPill::Idle.label().into(),
            ..HudInner::default()
        }));
        HUD_STATE.with(|slot| {
            *slot.borrow_mut() = Some(inner.clone());
        });
        let hwnd = unsafe { create_layered_hud() }.unwrap_or(HWND::default());
        if !hwnd.0.is_null() {
            unsafe {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 230, LWA_ALPHA);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        Self { hwnd, inner }
    }

    fn redraw(&self, confirm: bool) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let height = if confirm { CONFIRM_H } else { PILL_H };
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                PILL_W,
                height,
                SWP_NOMOVE | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, true);
            pump(self.hwnd, &self.inner);
        }
    }
}

impl OverlayHud for WindowsHud {
    fn show_status(&mut self, text: &str) -> Result<(), CoreError> {
        self.inner.lock().unwrap().status = text.to_string();
        self.redraw(self.inner.lock().unwrap().pending.is_some());
        Ok(())
    }

    fn show_pill(&mut self, pill: HudPill) -> Result<(), CoreError> {
        self.inner.lock().unwrap().pill = pill.label().to_string();
        self.redraw(pill == HudPill::Confirm);
        Ok(())
    }

    fn show_target_cue(&mut self, cue: &TargetCue) -> Result<(), CoreError> {
        self.inner.lock().unwrap().cue = Some(cue.clone());
        Ok(())
    }

    fn clear_target_cue(&mut self) -> Result<(), CoreError> {
        self.inner.lock().unwrap().cue = None;
        Ok(())
    }

    fn request_confirm(&mut self, summary: &str) -> Result<(), CoreError> {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.pending = Some(summary.to_string());
            inner.pill = HudPill::Confirm.label().into();
            inner.decision = None;
        }
        self.redraw(true);
        Ok(())
    }

    fn poll_confirm(&mut self) -> Option<(ConfirmDecision, Origin)> {
        if !self.hwnd.0.is_null() {
            unsafe {
                pump(self.hwnd, &self.inner);
            }
        }
        self.inner.lock().unwrap().decision.take()
    }

    fn draw_guide(&mut self, shape: &GuideShape) -> Result<(), CoreError> {
        self.inner.lock().unwrap().drawings.push(shape.clone());
        Ok(())
    }

    fn clear_guide(&mut self) -> Result<(), CoreError> {
        self.inner.lock().unwrap().drawings.clear();
        Ok(())
    }

    fn exclude_from_capture(&self) -> bool {
        true
    }
}

thread_local! {
    static HUD_STATE: std::cell::RefCell<Option<Arc<Mutex<HudInner>>>> =
        const { std::cell::RefCell::new(None) };
}

unsafe fn create_layered_hud() -> windows::core::Result<HWND> {
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
        lpszClassName: w!("SaiVaHud"),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("SaiVaHud"),
            w!("SaiVa"),
            WS_POPUP,
            40,
            40,
            PILL_W,
            PILL_H,
            None,
            None,
            None,
            None,
        )
    }
}

unsafe fn pump(hwnd: HWND, inner: &Arc<Mutex<HudInner>>) {
    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    while unsafe { PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE) }.as_bool() {
        if msg.message == WM_LBUTTONDOWN {
            handle_click(msg.lParam, inner);
        }
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
        }
    }
}

fn handle_click(lparam: LPARAM, inner: &Arc<Mutex<HudInner>>) {
    let extra = unsafe { GetMessageExtraInfo() }.0 as usize;
    if extra == SYNTHETIC_INPUT_MARKER {
        return;
    }
    let x = (lparam.0 as u32 & 0xffff) as i32;
    let y = ((lparam.0 as u32 >> 16) & 0xffff) as i32;
    let mut state = inner.lock().unwrap();
    if state.pending.is_none() {
        return;
    }
    if y >= PILL_H {
        if x < PILL_W / 2 {
            state.decision = Some((ConfirmDecision::ApprovedPhysical, Origin::LocalPhysical));
        } else {
            state.decision = Some((ConfirmDecision::Denied, Origin::LocalPhysical));
        }
        state.pending = None;
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_PAINT {
        unsafe { paint(hwnd) };
        return LRESULT(0);
    }
    if msg == WM_LBUTTONDOWN {
        HUD_STATE.with(|slot| {
            if let Some(inner) = slot.borrow().as_ref() {
                handle_click(lparam, inner);
            }
        });
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let brush = unsafe { CreateSolidBrush(COLORREF(0x001A1A1A)) };
    let rect = RECT {
        left: 0,
        top: 0,
        right: PILL_W,
        bottom: CONFIRM_H,
    };
    unsafe {
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(0x00F2F2F2));
    }
    let (label, pending) = HUD_STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|inner| {
                let state = inner.lock().unwrap();
                (
                    if state.status.is_empty() {
                        state.pill.clone()
                    } else {
                        format!("{}  {}", state.pill, state.status)
                    },
                    state.pending.clone(),
                )
            })
            .unwrap_or_else(|| ("Idle".into(), None))
    });
    let mut wide: Vec<u16> = label.encode_utf16().collect();
    let mut pill_rect = RECT {
        left: 8,
        top: 0,
        right: PILL_W - 8,
        bottom: PILL_H,
    };
    unsafe {
        DrawTextW(
            hdc,
            &mut wide,
            &mut pill_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }
    if let Some(summary) = pending {
        let mut confirm: Vec<u16> = format!("Confirm  {summary}     Cancel")
            .encode_utf16()
            .collect();
        let mut confirm_rect = RECT {
            left: 8,
            top: PILL_H,
            right: PILL_W - 8,
            bottom: CONFIRM_H,
        };
        unsafe {
            DrawTextW(
                hdc,
                &mut confirm,
                &mut confirm_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}
