#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use saiva_core::{
    physical_confirm_decision, pill_bar_hit, ActionFx, ConfirmDecision, CoreError, GestureConfig,
    HudPill, OverlayHud, PillHit, TargetCue, CONFIRM_H as CORE_CONFIRM_H, PILL_H as CORE_PILL_H,
    PILL_W as CORE_PILL_W, STOP_CHIP_W, STOP_CHIP_X,
};
use saiva_protocol::{GuideShape, MouseButton, Origin};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen, DeleteDC, DeleteObject,
    DrawTextW, GetDC, GetStockObject, LineTo, MoveToEx, ReleaseDC, ScreenToClient, SelectObject,
    SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_NORMAL, FW_SEMIBOLD, HDC, HGDIOBJ, HOLLOW_BRUSH,
    OUT_DEFAULT_PRECIS, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetMessageExtraInfo, GetSystemMetrics, KillTimer,
    PeekMessageW, RegisterClassW, RegisterWindowMessageW, SetTimer, SetWindowDisplayAffinity,
    SetWindowPos, ShowWindow, UpdateLayeredWindow, UpdateLayeredWindowIndirect, CS_HREDRAW,
    CS_VREDRAW, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SW_SHOWNOACTIVATE, ULW_ALPHA, UPDATELAYEREDWINDOWINFO, WDA_EXCLUDEFROMCAPTURE,
    WM_LBUTTONDOWN, WM_NCHITTEST, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::tray::WindowsTray;

const PILL_W: i32 = CORE_PILL_W;
const PILL_H: i32 = CORE_PILL_H;
const CONFIRM_H: i32 = CORE_CONFIRM_H;
const FX_TIMER_ID: usize = 0x5346; // "SF"
const RIPPLE_DURATION_MS: f32 = 520.0;
const FX_BADGE_TTL_MS: u64 = 2_500;
/// An unchanged pill is still repainted this often, to stay topmost and follow
/// resolution changes. The daemon calls `show_pill` on every 20 ms tick.
const REPAINT_KEEPALIVE: Duration = Duration::from_secs(2);

/// `painted` is the last repaint: whether it drew the confirm layout, and when.
fn pill_needs_repaint(
    painted: Option<(bool, Instant)>,
    current: &str,
    next: &str,
    confirm: bool,
    now: Instant,
) -> bool {
    current != next
        || painted.is_none_or(|(was_confirm, at)| {
            was_confirm != confirm || now.duration_since(at) >= REPAINT_KEEPALIVE
        })
}

#[derive(Clone)]
struct Ripple {
    x: i32,
    y: i32,
    started: Instant,
    max_radius: f32,
    color: [f32; 3],
}

#[derive(Default)]
struct HudInner {
    pill: String,
    status: String,
    pending: Option<String>,
    decision: Option<(ConfirmDecision, Origin)>,
    cue: Option<TargetCue>,
    drawings: Vec<GuideShape>,
    toggle_requested: bool,
    stop_requested: bool,
    visual_controls: bool,
    last_fx: Option<(ActionFx, Instant)>,
    ripples: Vec<Ripple>,
    confirm_anchor: Option<(i32, i32, String)>,
    timer_active: bool,
    painted: Option<(bool, Instant)>,
    cancel: saiva_core::WorkCancel,
}

pub struct WindowsHud {
    hwnd: HWND,
    overlay: HWND,
    inner: Arc<Mutex<HudInner>>,
    tray: WindowsTray,
}

unsafe impl Send for WindowsHud {}

impl WindowsHud {
    pub fn new() -> Self {
        let visual_controls = GestureConfig::from_env().visual_controls;
        let inner = Arc::new(Mutex::new(HudInner {
            pill: HudPill::Idle.label().into(),
            visual_controls,
            ..HudInner::default()
        }));
        HUD_STATE.with(|slot| {
            *slot.borrow_mut() = Some(inner.clone());
        });
        TASKBAR_CREATED.with(|slot| {
            *slot.borrow_mut() = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        });
        let hwnd = unsafe { create_layered_hud() }.unwrap_or(HWND::default());
        let overlay = unsafe { create_overlay() }.unwrap_or(HWND::default());
        if !hwnd.0.is_null() {
            unsafe {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        if !overlay.0.is_null() {
            unsafe {
                let _ = SetWindowDisplayAffinity(overlay, WDA_EXCLUDEFROMCAPTURE);
                let _ = ShowWindow(overlay, SW_SHOWNOACTIVATE);
            }
        }
        let mut tray = WindowsTray::new(hwnd);
        let _ = tray.add();
        let hud = Self {
            hwnd,
            overlay,
            inner,
            tray,
        };
        hud.redraw(false);
        hud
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
            paint_layered(self.hwnd, PILL_W, height, &self.inner);
            paint_overlay(self.overlay, &self.inner);
            self.inner.lock().unwrap().painted = Some((confirm, Instant::now()));
            pump(self.hwnd, self.overlay, &self.inner, &self.tray);
        }
    }

    fn ensure_fx_timer(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let mut state = self.inner.lock().unwrap();
        if !state.timer_active {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), FX_TIMER_ID, 33, None);
            }
            state.timer_active = true;
        }
    }
}

impl OverlayHud for WindowsHud {
    fn show_status(&mut self, text: &str) -> Result<(), CoreError> {
        self.inner.lock().unwrap().status = text.to_string();
        let confirm = self.inner.lock().unwrap().pending.is_some();
        self.redraw(confirm);
        Ok(())
    }

    fn show_pill(&mut self, pill: HudPill) -> Result<(), CoreError> {
        let confirm = pill == HudPill::Confirm;
        let repaint = {
            let mut state = self.inner.lock().unwrap();
            let repaint = pill_needs_repaint(
                state.painted,
                &state.pill,
                pill.label(),
                confirm,
                Instant::now(),
            );
            state.pill = pill.label().to_string();
            repaint
        };
        if repaint {
            self.redraw(confirm);
        } else if !self.hwnd.0.is_null() {
            unsafe {
                pump(self.hwnd, self.overlay, &self.inner, &self.tray);
            }
        }
        Ok(())
    }

    fn show_target_cue(&mut self, cue: &TargetCue) -> Result<(), CoreError> {
        self.inner.lock().unwrap().cue = Some(cue.clone());
        let confirm = self.inner.lock().unwrap().pending.is_some();
        self.redraw(confirm);
        Ok(())
    }

    fn clear_target_cue(&mut self) -> Result<(), CoreError> {
        self.inner.lock().unwrap().cue = None;
        let confirm = self.inner.lock().unwrap().pending.is_some();
        self.redraw(confirm);
        Ok(())
    }

    fn show_action_fx(&mut self, fx: &ActionFx) -> Result<(), CoreError> {
        let mut needs_timer = false;
        let confirm = {
            let mut state = self.inner.lock().unwrap();
            if !state.visual_controls {
                return Ok(());
            }
            let now = Instant::now();
            match fx {
                ActionFx::Clear => {
                    state.last_fx = None;
                    state.confirm_anchor = None;
                    state.ripples.clear();
                }
                ActionFx::ConfirmAnchor { x, y, label } => {
                    state.confirm_anchor = Some((*x, *y, label.clone()));
                }
                ActionFx::Click { x, y, button } => {
                    let color = match button {
                        MouseButton::Right => [251.0, 191.0, 36.0], // amber for right-click
                        _ => [56.0, 189.0, 248.0],                  // sky cyan
                    };
                    state.last_fx = Some((fx.clone(), now));
                    state.ripples.push(Ripple {
                        x: *x,
                        y: *y,
                        started: now,
                        max_radius: 36.0,
                        color,
                    });
                    needs_timer = true;
                }
                ActionFx::DoubleClick { x, y } => {
                    state.last_fx = Some((fx.clone(), now));
                    state.ripples.push(Ripple {
                        x: *x,
                        y: *y,
                        started: now,
                        max_radius: 42.0,
                        color: [56.0, 189.0, 248.0],
                    });
                    state.ripples.push(Ripple {
                        x: *x,
                        y: *y,
                        started: now,
                        max_radius: 26.0,
                        color: [167.0, 139.0, 250.0],
                    });
                    needs_timer = true;
                }
                ActionFx::Drag { x1, y1, .. } => {
                    state.last_fx = Some((fx.clone(), now));
                    state.ripples.push(Ripple {
                        x: *x1,
                        y: *y1,
                        started: now,
                        max_radius: 32.0,
                        color: [56.0, 189.0, 248.0],
                    });
                    needs_timer = true;
                }
                _ => {
                    state.last_fx = Some((fx.clone(), now));
                    needs_timer = true;
                }
            }
            state.pending.is_some()
        };
        if needs_timer {
            self.ensure_fx_timer();
        }
        self.redraw(confirm);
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
                pump(self.hwnd, self.overlay, &self.inner, &self.tray);
            }
        }
        self.inner.lock().unwrap().decision.take()
    }

    fn poll_toggle(&mut self) -> bool {
        if !self.hwnd.0.is_null() {
            unsafe {
                pump(self.hwnd, self.overlay, &self.inner, &self.tray);
            }
        }
        std::mem::take(&mut self.inner.lock().unwrap().toggle_requested)
    }

    fn poll_stop(&mut self) -> bool {
        if !self.hwnd.0.is_null() {
            unsafe {
                pump(self.hwnd, self.overlay, &self.inner, &self.tray);
            }
        }
        std::mem::take(&mut self.inner.lock().unwrap().stop_requested)
    }

    fn set_work_cancel(&mut self, cancel: saiva_core::WorkCancel) {
        self.inner.lock().unwrap().cancel = cancel;
    }

    fn draw_guide(&mut self, shape: &GuideShape) -> Result<(), CoreError> {
        self.inner.lock().unwrap().drawings.push(shape.clone());
        let confirm = self.inner.lock().unwrap().pending.is_some();
        self.redraw(confirm);
        Ok(())
    }

    fn clear_guide(&mut self) -> Result<(), CoreError> {
        self.inner.lock().unwrap().drawings.clear();
        let confirm = self.inner.lock().unwrap().pending.is_some();
        self.redraw(confirm);
        Ok(())
    }

    fn exclude_from_capture(&self) -> bool {
        true
    }
}

thread_local! {
    static HUD_STATE: std::cell::RefCell<Option<Arc<Mutex<HudInner>>>> =
        const { std::cell::RefCell::new(None) };
    static TASKBAR_CREATED: std::cell::RefCell<u32> = const { std::cell::RefCell::new(0) };
}

unsafe fn create_layered_hud() -> windows::core::Result<HWND> {
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        lpszClassName: w!("SaiVaHud"),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&class);
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(PILL_W);
        let x = (screen_w - PILL_W) / 2;
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("SaiVaHud"),
            w!("SaiVa"),
            WS_POPUP,
            x,
            14,
            PILL_W,
            PILL_H,
            None,
            None,
            None,
            None,
        )
    }
}

unsafe fn create_overlay() -> windows::core::Result<HWND> {
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(overlay_proc),
        lpszClassName: w!("SaiVaGuide"),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&class);
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("SaiVaGuide"),
            w!("SaiVa Guide"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            None,
            None,
        )
    }
}

unsafe fn pump(hwnd: HWND, overlay: HWND, inner: &Arc<Mutex<HudInner>>, tray: &WindowsTray) {
    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    let mut repaint_fx = false;
    while unsafe {
        PeekMessageW(
            &mut msg,
            Some(hwnd),
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::PM_REMOVE,
        )
    }
    .as_bool()
    {
        let taskbar = TASKBAR_CREATED.with(|slot| *slot.borrow());
        if taskbar != 0 && msg.message == taskbar {
            let _ = tray.readd();
        }
        if msg.message == WM_LBUTTONDOWN {
            handle_click(hwnd, msg.lParam, inner);
        }
        if msg.message == crate::tray::TRAY_CALLBACK_MSG {
            crate::tray::handle_tray_callback(hwnd, msg.lParam);
        }
        if msg.message == WM_TIMER && msg.wParam.0 == FX_TIMER_ID {
            repaint_fx = true;
        }
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
        }
    }
    if repaint_fx {
        let stop_timer = {
            let mut state = inner.lock().unwrap();
            let now = Instant::now();
            state.ripples.retain(|r| {
                now.duration_since(r.started).as_secs_f32() * 1000.0 < RIPPLE_DURATION_MS
            });
            if let Some((_, ts)) = &state.last_fx {
                if now.duration_since(*ts) >= Duration::from_millis(FX_BADGE_TTL_MS) {
                    state.last_fx = None;
                }
            }
            let done = state.ripples.is_empty() && state.last_fx.is_none();
            if done && state.timer_active {
                state.timer_active = false;
                true
            } else {
                false
            }
        };
        if stop_timer {
            unsafe {
                let _ = KillTimer(Some(hwnd), FX_TIMER_ID);
            }
        }
        unsafe {
            paint_overlay(overlay, inner);
        }
    }
}

fn handle_click(hwnd: HWND, lparam: LPARAM, inner: &Arc<Mutex<HudInner>>) {
    let extra = unsafe { GetMessageExtraInfo() }.0 as usize;
    let x = (lparam.0 as u32 & 0xffff) as i16 as i32;
    let y = ((lparam.0 as u32 >> 16) & 0xffff) as i16 as i32;
    let mut state = inner.lock().unwrap();
    if state.pending.is_some() && y >= PILL_H {
        if let Some(decision) = physical_confirm_decision(x, y, true, extra) {
            state.decision = Some(decision);
            state.pending = None;
            state.confirm_anchor = None;
        }
    } else if extra != saiva_protocol::SYNTHETIC_INPUT_MARKER {
        match pill_bar_hit(x, y, state.visual_controls) {
            PillHit::Stop => {
                state.stop_requested = true;
                state.cancel.request();
            }
            PillHit::Toggle => state.toggle_requested = true,
            PillHit::Miss => {}
        }
    }
    let _ = hwnd;
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar = TASKBAR_CREATED.with(|slot| *slot.borrow());
    if taskbar != 0 && msg == taskbar {
        return LRESULT(0);
    }
    if msg == WM_NCHITTEST {
        let pending = HUD_STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|inner| inner.lock().unwrap().pending.is_some())
                .unwrap_or(false)
        });
        let mut pt = POINT {
            x: (lparam.0 as u32 & 0xffff) as i16 as i32,
            y: ((lparam.0 as u32 >> 16) & 0xffff) as i16 as i32,
        };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut pt);
        }
        let in_pill = (0..PILL_W).contains(&pt.x) && (0..PILL_H).contains(&pt.y);
        let in_confirm =
            saiva_core::confirm_card_hit(pt.x, pt.y, pending) != saiva_core::ConfirmHit::Miss;
        return if in_pill || in_confirm {
            LRESULT(HTCLIENT as isize)
        } else {
            LRESULT(HTTRANSPARENT as isize)
        };
    }
    if msg == WM_LBUTTONDOWN {
        HUD_STATE.with(|slot| {
            if let Some(inner) = slot.borrow().as_ref() {
                handle_click(hwnd, lparam, inner);
            }
        });
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

const PILL_ALPHA: f32 = 238.0;
const BG: [f32; 3] = [22.0, 24.0, 30.0]; // Sleek dark slate surface
const CHIP_BG: [f32; 3] = [44.0, 48.0, 62.0]; // Subtle right-side button chip
const STOP_BG: [f32; 3] = [110.0, 36.0, 46.0]; // Dedicated Stop chip surface

fn state_dot_color(pill: &str) -> [f32; 3] {
    match pill {
        "Listening" => [52.0, 211.0, 153.0], // emerald
        "Thinking" => [56.0, 189.0, 248.0],  // sky blue
        "Acting" => [167.0, 139.0, 250.0],   // violet
        "Confirm" => [251.0, 191.0, 36.0],   // amber
        "Paused" => [148.0, 163.0, 184.0],   // slate
        _ => [100.0, 116.0, 139.0],          // idle dim
    }
}

/// Signed distance to a rounded rectangle centered at (cx, cy). Negative = inside.
fn rounded_sdf(x: f32, y: f32, cx: f32, cy: f32, w: f32, h: f32, r: f32) -> f32 {
    let dx = (x - cx).abs() - (w / 2.0 - r);
    let dy = (y - cy).abs() - (h / 2.0 - r);
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - r
}

fn circle_coverage(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    (r + 0.5 - d).clamp(0.0, 1.0)
}

unsafe fn make_font(height: i32, weight: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(OUT_DEFAULT_PRECIS.0),
            FONT_CLIP_PRECISION(CLIP_DEFAULT_PRECIS.0),
            FONT_QUALITY(ANTIALIASED_QUALITY.0),
            DEFAULT_PITCH.0 as u32,
            w!("Segoe UI"),
        )
    }
}

unsafe fn draw_text(
    mem: HDC,
    text: &str,
    rect: &mut RECT,
    font: windows::Win32::Graphics::Gdi::HFONT,
    color: u32,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(mem, HGDIOBJ(font.0));
        let _ = SetTextColor(mem, COLORREF(color));
        DrawTextW(mem, &mut wide, rect, flags);
        SelectObject(mem, old);
    }
}

/// Skydive-style floating pill positioned top-center: rounded dark translucent
/// surface with subtle 1px border, glowing state dot, "SaiVa · <State>" header,
/// live transcript / action subtitle, clickable Pause/Listen chip (+ Stop chip
/// when SAIVA_VISUAL_CONTROLS=1), and physical-click-only Confirm / Cancel card.
unsafe fn paint_layered(hwnd: HWND, width: i32, height: i32, inner: &Arc<Mutex<HudInner>>) {
    let screen = unsafe { GetDC(None) };
    let mem = unsafe { CreateCompatibleDC(Some(screen)) };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bmp = unsafe { CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) };
    let Ok(bmp) = bmp else {
        unsafe {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        }
        return;
    };
    let old = unsafe { SelectObject(mem, HGDIOBJ(bmp.0)) };
    if bits.is_null() {
        unsafe {
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        }
        return;
    }
    let count = (width * height) as usize;
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, count * 4) };
    for px in pixels.as_chunks_mut::<4>().0 {
        px[0] = BG[2] as u8;
        px[1] = BG[1] as u8;
        px[2] = BG[0] as u8;
        px[3] = 255;
    }

    let (pill, status, pending, visual_controls) = {
        let state = inner.lock().unwrap();
        (
            state.pill.clone(),
            state.status.clone(),
            state.pending.clone(),
            state.visual_controls,
        )
    };
    unsafe {
        let _ = SetBkMode(mem, TRANSPARENT);
    }
    let title_font = unsafe { make_font(16, FW_SEMIBOLD.0 as i32) };
    let sub_font = unsafe { make_font(12, FW_NORMAL.0 as i32) };
    let chip_font = unsafe { make_font(12, FW_SEMIBOLD.0 as i32) };
    let text_flags = DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;

    let chip_h = 26;
    let chip_y = (PILL_H - chip_h) / 2;
    let (chip_w, chip_x) = if visual_controls {
        (56, STOP_CHIP_X - 6 - 56)
    } else {
        (64, width - 64 - 14)
    };
    let chip_label = match pill.as_str() {
        "Paused" | "Idle" => "Listen",
        _ => "Pause",
    };

    let text_left = 42;
    let text_right = chip_x - 8;
    let has_sub = !status.is_empty() && status != pill;
    let title = format!("SaiVa  ·  {pill}");
    let (title_top, title_bottom) = if has_sub { (7, 29) } else { (0, PILL_H) };
    let mut title_rect = RECT {
        left: text_left,
        top: title_top,
        right: text_right,
        bottom: title_bottom,
    };
    unsafe {
        draw_text(
            mem,
            &title,
            &mut title_rect,
            title_font,
            0x00FFFFFF,
            text_flags,
        );
    }
    if has_sub {
        let mut sub_rect = RECT {
            left: text_left,
            top: 29,
            right: text_right,
            bottom: PILL_H - 5,
        };
        unsafe {
            draw_text(
                mem,
                &status,
                &mut sub_rect,
                sub_font,
                0x00B8C0CC,
                text_flags,
            );
        }
    }
    let mut chip_rect = RECT {
        left: chip_x,
        top: chip_y,
        right: chip_x + chip_w,
        bottom: chip_y + chip_h,
    };
    unsafe {
        draw_text(
            mem,
            chip_label,
            &mut chip_rect,
            chip_font,
            0x00E8EEF5,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
    if visual_controls {
        let mut stop_rect = RECT {
            left: STOP_CHIP_X,
            top: chip_y,
            right: STOP_CHIP_X + STOP_CHIP_W,
            bottom: chip_y + chip_h,
        };
        unsafe {
            draw_text(
                mem,
                "Stop",
                &mut stop_rect,
                chip_font,
                0x00F8D7DA,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
        }
    }
    if let Some(summary) = pending.as_ref() {
        let mut sum_rect = RECT {
            left: 16,
            top: PILL_H + 2,
            right: width - 16,
            bottom: PILL_H + 26,
        };
        unsafe {
            draw_text(
                mem,
                summary,
                &mut sum_rect,
                sub_font,
                0x00E2E8F0,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
        let half = width / 2;
        let mut confirm_rect = RECT {
            left: 0,
            top: PILL_H + 26,
            right: half,
            bottom: height,
        };
        let mut cancel_rect = RECT {
            left: half,
            top: PILL_H + 26,
            right: width,
            bottom: height,
        };
        unsafe {
            draw_text(
                mem,
                "Confirm",
                &mut confirm_rect,
                title_font,
                0x0024BFFB,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
            draw_text(
                mem,
                "Cancel",
                &mut cancel_rect,
                title_font,
                0x00C8C8C8,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
        }
    }

    let radius = if pending.is_some() {
        18.0
    } else {
        PILL_H as f32 / 2.0
    };
    let dot = state_dot_color(&pill);
    let (dot_cx, dot_cy, dot_r, glow_r) = (22.0f32, PILL_H as f32 / 2.0, 5.5f32, 13.5f32);
    let chip_cx = chip_x as f32 + chip_w as f32 / 2.0;
    let chip_cy = chip_y as f32 + chip_h as f32 / 2.0;
    let stop_cx = STOP_CHIP_X as f32 + STOP_CHIP_W as f32 / 2.0;
    let bg_lum = 0.299 * BG[0] + 0.587 * BG[1] + 0.114 * BG[2];

    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            let b = pixels[i] as f32;
            let g = pixels[i + 1] as f32;
            let r = pixels[i + 2] as f32;
            let a = pixels[i + 3];
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let dist = rounded_sdf(
                fx,
                fy,
                width as f32 / 2.0,
                height as f32 / 2.0,
                width as f32,
                height as f32,
                radius,
            );
            let shape = (0.5 - dist).clamp(0.0, 1.0);

            let chip_d = rounded_sdf(
                fx,
                fy,
                chip_cx,
                chip_cy,
                chip_w as f32,
                chip_h as f32,
                chip_h as f32 / 2.0,
            );
            let chip_cov = (0.5 - chip_d).clamp(0.0, 1.0);
            let mut rgb = [
                BG[0] * (1.0 - chip_cov) + CHIP_BG[0] * chip_cov,
                BG[1] * (1.0 - chip_cov) + CHIP_BG[1] * chip_cov,
                BG[2] * (1.0 - chip_cov) + CHIP_BG[2] * chip_cov,
            ];
            if chip_d > -1.2 && chip_d <= 0.3 {
                for c_ch in &mut rgb {
                    *c_ch = *c_ch * 0.85 + 255.0 * 0.15;
                }
            }

            if visual_controls {
                let stop_d = rounded_sdf(
                    fx,
                    fy,
                    stop_cx,
                    chip_cy,
                    STOP_CHIP_W as f32,
                    chip_h as f32,
                    chip_h as f32 / 2.0,
                );
                let stop_cov = (0.5 - stop_d).clamp(0.0, 1.0);
                if stop_cov > 0.0 {
                    for k in 0..3 {
                        rgb[k] = rgb[k] * (1.0 - stop_cov) + STOP_BG[k] * stop_cov;
                    }
                }
                if stop_d > -1.2 && stop_d <= 0.3 {
                    rgb[0] = rgb[0] * 0.7 + 248.0 * 0.3;
                    rgb[1] = rgb[1] * 0.7 + 113.0 * 0.3;
                    rgb[2] = rgb[2] * 0.7 + 113.0 * 0.3;
                }
            }

            if dist > -1.4 && dist <= 0.2 {
                for c_ch in &mut rgb {
                    *c_ch = *c_ch * 0.86 + 255.0 * 0.14;
                }
            }

            let dd = ((fx - dot_cx).powi(2) + (fy - dot_cy).powi(2)).sqrt();
            if dd < glow_r {
                let glow = 0.42 * (1.0 - dd / glow_r).powi(2);
                for k in 0..3 {
                    rgb[k] = rgb[k] * (1.0 - glow) + dot[k] * glow;
                }
            }
            let dc = circle_coverage(fx, fy, dot_cx, dot_cy, dot_r);
            if dc > 0.0 {
                for k in 0..3 {
                    rgb[k] = rgb[k] * (1.0 - dc) + dot[k] * dc;
                }
            }

            if a == 0 {
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                let cov = ((lum - bg_lum) / (255.0 - bg_lum)).clamp(0.0, 1.0);
                let mut glyph = [255.0, 255.0, 255.0];
                if cov > 0.2 && (r - b).abs() > 40.0 {
                    glyph = [
                        (r / cov).min(255.0),
                        (g / cov).min(255.0),
                        (b / cov).min(255.0),
                    ];
                }
                for k in 0..3 {
                    rgb[k] = rgb[k] * (1.0 - cov) + glyph[k] * cov;
                }
            }

            let alpha = PILL_ALPHA * shape;
            let pm = alpha / 255.0;
            pixels[i] = (rgb[2] * pm).round().clamp(0.0, 255.0) as u8;
            pixels[i + 1] = (rgb[1] * pm).round().clamp(0.0, 255.0) as u8;
            pixels[i + 2] = (rgb[0] * pm).round().clamp(0.0, 255.0) as u8;
            pixels[i + 3] = alpha.round().clamp(0.0, 255.0) as u8;
        }
    }

    let src = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
        BlendOp: 0,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: 1,
    };
    let info = UPDATELAYEREDWINDOWINFO {
        cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
        hdcDst: HDC::default(),
        pptDst: std::ptr::null(),
        psize: &size,
        hdcSrc: mem,
        pptSrc: &src,
        crKey: COLORREF(0),
        pblend: &blend,
        dwFlags: ULW_ALPHA,
        prcDirty: std::ptr::null(),
    };
    unsafe {
        let _ = UpdateLayeredWindowIndirect(hwnd, &info as *const _);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(title_font.0));
        let _ = DeleteObject(HGDIOBJ(sub_font.0));
        let _ = DeleteObject(HGDIOBJ(chip_font.0));
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

/// Mutable BGRA DIB view used by overlay raster helpers.
struct PixelCanvas<'a> {
    pixels: &'a mut [u8],
    width: i32,
    height: i32,
}

/// Blend an RGBA pixel onto a premultiplied BGRA DIB buffer at `(x, y)`.
fn blend_px(pixels: &mut [u8], width: i32, height: i32, x: i32, y: i32, rgb: [f32; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= width || y >= height || alpha <= 0.0 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let idx = ((y * width + x) * 4) as usize;
    let dst_a = pixels[idx + 3] as f32 / 255.0;
    let out_a = a + dst_a * (1.0 - a);
    if out_a <= 0.001 {
        return;
    }
    let out_b = (rgb[2] * a + pixels[idx] as f32 * (1.0 - a)).clamp(0.0, 255.0);
    let out_g = (rgb[1] * a + pixels[idx + 1] as f32 * (1.0 - a)).clamp(0.0, 255.0);
    let out_r = (rgb[0] * a + pixels[idx + 2] as f32 * (1.0 - a)).clamp(0.0, 255.0);
    pixels[idx] = out_b as u8;
    pixels[idx + 1] = out_g as u8;
    pixels[idx + 2] = out_r as u8;
    pixels[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn draw_ring_px(
    canvas: &mut PixelCanvas<'_>,
    cx: i32,
    cy: i32,
    radius: f32,
    thickness: f32,
    rgb: [f32; 3],
    alpha: f32,
) {
    let bound = (radius + thickness + 2.0).ceil() as i32;
    let min_x = (cx - bound).max(0);
    let max_x = (cx + bound).min(canvas.width - 1);
    let min_y = (cy - bound).max(0);
    let max_y = (cy + bound).min(canvas.height - 1);
    let half_t = thickness * 0.5;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let d = (((x - cx) as f32).powi(2) + ((y - cy) as f32).powi(2)).sqrt();
            let edge = (d - radius).abs();
            let cov = (half_t + 0.7 - edge).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_px(
                    canvas.pixels,
                    canvas.width,
                    canvas.height,
                    x,
                    y,
                    rgb,
                    alpha * cov,
                );
            }
        }
    }
}

fn draw_dot_px(
    canvas: &mut PixelCanvas<'_>,
    cx: i32,
    cy: i32,
    radius: f32,
    rgb: [f32; 3],
    alpha: f32,
) {
    let bound = (radius + 2.0).ceil() as i32;
    let min_x = (cx - bound).max(0);
    let max_x = (cx + bound).min(canvas.width - 1);
    let min_y = (cy - bound).max(0);
    let max_y = (cy + bound).min(canvas.height - 1);
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let cov = circle_coverage(
                x as f32 + 0.5,
                y as f32 + 0.5,
                cx as f32 + 0.5,
                cy as f32 + 0.5,
                radius,
            );
            if cov > 0.0 {
                blend_px(
                    canvas.pixels,
                    canvas.width,
                    canvas.height,
                    x,
                    y,
                    rgb,
                    alpha * cov,
                );
            }
        }
    }
}

fn draw_rounded_badge_bg(
    canvas: &mut PixelCanvas<'_>,
    left: i32,
    top: i32,
    bw: i32,
    bh: i32,
    border_rgb: [f32; 3],
    alpha: f32,
) {
    let cx = left as f32 + bw as f32 / 2.0;
    let cy = top as f32 + bh as f32 / 2.0;
    let r = (bh as f32 / 2.0).min(11.0);
    let min_x = left.max(0);
    let max_x = (left + bw).min(canvas.width - 1);
    let min_y = top.max(0);
    let max_y = (top + bh).min(canvas.height - 1);
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let d = rounded_sdf(
                x as f32 + 0.5,
                y as f32 + 0.5,
                cx,
                cy,
                bw as f32,
                bh as f32,
                r,
            );
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                let is_border = d > -1.4 && d <= 0.4;
                let rgb = if is_border {
                    border_rgb
                } else {
                    [20.0, 23.0, 32.0]
                };
                let a = if is_border { alpha } else { alpha * 0.88 };
                blend_px(
                    canvas.pixels,
                    canvas.width,
                    canvas.height,
                    x,
                    y,
                    rgb,
                    a * cov,
                );
            }
        }
    }
}

fn fx_badge_info(fx: &ActionFx, screen_w: i32) -> Option<(i32, i32, String, [f32; 3])> {
    match fx {
        ActionFx::Click { x, y, button } => {
            let (label, color) = match button {
                MouseButton::Right => ("Right-click", [251.0, 191.0, 36.0]),
                MouseButton::Middle => ("Middle-click", [56.0, 189.0, 248.0]),
                MouseButton::Left => ("Click", [56.0, 189.0, 248.0]),
            };
            Some((*x, *y, label.into(), color))
        }
        ActionFx::DoubleClick { x, y } => {
            Some((*x, *y, "Double-click".into(), [167.0, 139.0, 250.0]))
        }
        ActionFx::Move { x, y } => Some((*x, *y, "Move".into(), [56.0, 189.0, 248.0])),
        ActionFx::Hover { x, y } => Some((*x, *y, "Hover".into(), [52.0, 211.0, 153.0])),
        ActionFx::Drag { x2, y2, .. } => Some((*x2, *y2, "Drag".into(), [56.0, 189.0, 248.0])),
        ActionFx::Scroll { x, y, .. } => Some((*x, *y, "Scroll".into(), [56.0, 189.0, 248.0])),
        ActionFx::Type { label } => Some((screen_w / 2, 86, label.clone(), [167.0, 139.0, 250.0])),
        ActionFx::ConfirmAnchor { .. } | ActionFx::Clear => None,
    }
}

unsafe fn paint_overlay(hwnd: HWND, inner: &Arc<Mutex<HudInner>>) {
    if hwnd.0.is_null() {
        return;
    }
    let width = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) };
    let height = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) };
    let origin_x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let origin_y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let primary_w = unsafe { GetSystemMetrics(SM_CXSCREEN).max(1) };
    let primary_h = unsafe { GetSystemMetrics(SM_CYSCREEN).max(1) };
    let screen = unsafe { GetDC(None) };
    let mem = unsafe { CreateCompatibleDC(Some(screen)) };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(bmp) =
        (unsafe { CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) })
    else {
        unsafe {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        }
        return;
    };
    let old = unsafe { SelectObject(mem, HGDIOBJ(bmp.0)) };
    if !bits.is_null() {
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize)
        };
        pixels.fill(0);
    }
    let (drawings, cue, visual_controls, pill, last_fx, ripples, confirm_anchor) = {
        let state = inner.lock().unwrap();
        (
            state.drawings.clone(),
            state.cue.clone(),
            state.visual_controls,
            state.pill.clone(),
            state.last_fx.clone(),
            state.ripples.clone(),
            state.confirm_anchor.clone(),
        )
    };
    let pen = unsafe {
        CreatePen(
            PS_SOLID,
            3,
            COLORREF(saiva_core::OverlayStyle::Info.colorref()),
        )
    };
    let old_pen = unsafe { SelectObject(mem, HGDIOBJ(pen.0)) };
    let hollow = unsafe { GetStockObject(HOLLOW_BRUSH) };
    let old_brush = unsafe { SelectObject(mem, hollow) };
    for shape in drawings {
        match shape {
            GuideShape::Circle { x, y, r } => unsafe {
                let _ = windows::Win32::Graphics::Gdi::Ellipse(
                    mem,
                    x - origin_x - r,
                    y - origin_y - r,
                    x - origin_x + r,
                    y - origin_y + r,
                );
            },
            GuideShape::Box { x, y, w, h } => unsafe {
                let radius = saiva_core::clamp_radius(w, h, 8);
                let _ = radius;
                let target_pen = CreatePen(
                    PS_SOLID,
                    3,
                    COLORREF(saiva_core::OverlayStyle::Target.colorref()),
                );
                let prev = SelectObject(mem, HGDIOBJ(target_pen.0));
                let _ = windows::Win32::Graphics::Gdi::Rectangle(
                    mem,
                    x - origin_x,
                    y - origin_y,
                    x - origin_x + w,
                    y - origin_y + h,
                );
                let _ = SelectObject(mem, prev);
                let _ = DeleteObject(HGDIOBJ(target_pen.0));
            },
            GuideShape::Arrow { x1, y1, x2, y2 } => unsafe {
                let _ = MoveToEx(mem, x1 - origin_x, y1 - origin_y, None);
                let _ = LineTo(mem, x2 - origin_x, y2 - origin_y);
            },
            GuideShape::Label { x, y, text } => {
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut rect = RECT {
                    left: x - origin_x,
                    top: y - origin_y,
                    right: x - origin_x + 240,
                    bottom: y - origin_y + 24,
                };
                unsafe {
                    let _ = SetTextColor(mem, COLORREF(saiva_core::OverlayStyle::Info.colorref()));
                    DrawTextW(mem, &mut wide, &mut rect, DT_SINGLELINE);
                }
            }
            GuideShape::Clear => {}
        }
    }
    if let Some(cue) = cue {
        if !visual_controls {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::Ellipse(
                    mem,
                    cue.x - origin_x - 18,
                    cue.y - origin_y - 18,
                    cue.x - origin_x + 18,
                    cue.y - origin_y + 18,
                );
            }
        }
    }
    // Premultiply GDI-drawn guide shapes before compositing anti-aliased visual FX.
    if !bits.is_null() {
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize)
        };
        for px in pixels.as_chunks_mut::<4>().0 {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                px[3] = 220;
                let a = px[3] as u16;
                px[0] = ((px[0] as u16 * a) / 255) as u8;
                px[1] = ((px[1] as u16 * a) / 255) as u8;
                px[2] = ((px[2] as u16 * a) / 255) as u8;
            }
        }

        if visual_controls {
            let now = Instant::now();
            // 1. Subtle screen border glow while Acting (cyan) or Thinking (soft violet).
            let glow_color = match pill.as_str() {
                "Acting" => Some([56.0f32, 189.0, 248.0]),
                "Thinking" => Some([167.0f32, 139.0, 250.0]),
                _ => None,
            };
            if let Some(rgb) = glow_color {
                let left = (-origin_x).max(0);
                let top = (-origin_y).max(0);
                let right = (primary_w - origin_x).min(width);
                let bottom = (primary_h - origin_y).min(height);
                let border = 5;
                for d in 0..border {
                    let a = 0.55 * (1.0 - d as f32 / border as f32);
                    for x in left..right {
                        blend_px(pixels, width, height, x, top + d, rgb, a);
                        blend_px(pixels, width, height, x, bottom - 1 - d, rgb, a);
                    }
                    for y in (top + border)..(bottom - border) {
                        blend_px(pixels, width, height, left + d, y, rgb, a);
                        blend_px(pixels, width, height, right - 1 - d, y, rgb, a);
                    }
                }
            }

            let mut badge_draws: Vec<(i32, i32, i32, i32, String, u32)> = Vec::new();
            {
                let mut canvas = PixelCanvas {
                    pixels: &mut *pixels,
                    width,
                    height,
                };

                // 2. Expanding / fading click ripples.
                for r in &ripples {
                    let age_ms = now.duration_since(r.started).as_secs_f32() * 1000.0;
                    if age_ms < RIPPLE_DURATION_MS {
                        let t = (age_ms / RIPPLE_DURATION_MS).clamp(0.0, 1.0);
                        let ease = 1.0 - (1.0 - t).powi(3);
                        let radius = 8.0 + (r.max_radius - 8.0) * ease;
                        let alpha = (1.0 - t) * 0.85;
                        draw_ring_px(
                            &mut canvas,
                            r.x - origin_x,
                            r.y - origin_y,
                            radius,
                            2.6,
                            r.color,
                            alpha,
                        );
                    }
                }

                // 3. Agent cursor marker + drag trajectory + action badge.
                if let Some((ref fx, ts)) = last_fx {
                    let age = now.duration_since(ts).as_millis() as u64;
                    if age < FX_BADGE_TTL_MS {
                        let fade = if age > FX_BADGE_TTL_MS - 500 {
                            (FX_BADGE_TTL_MS - age) as f32 / 500.0
                        } else {
                            1.0
                        };
                        if let ActionFx::Drag { x1, y1, x2, y2 } = fx {
                            // Draw start dot and dashed trajectory line.
                            draw_dot_px(
                                &mut canvas,
                                *x1 - origin_x,
                                *y1 - origin_y,
                                5.0,
                                [56.0, 189.0, 248.0],
                                0.85 * fade,
                            );
                            let steps = 24;
                            for s in 1..steps {
                                let t = s as f32 / steps as f32;
                                let lx = *x1 + ((*x2 - *x1) as f32 * t).round() as i32 - origin_x;
                                let ly = *y1 + ((*y2 - *y1) as f32 * t).round() as i32 - origin_y;
                                draw_dot_px(
                                    &mut canvas,
                                    lx,
                                    ly,
                                    2.0,
                                    [56.0, 189.0, 248.0],
                                    0.65 * fade,
                                );
                            }
                        }
                        if let Some((ax, ay, label, color)) = fx_badge_info(fx, primary_w) {
                            let px = ax - origin_x;
                            let py = ay - origin_y;
                            if !matches!(fx, ActionFx::Type { .. }) {
                                // Glowing agent cursor dot with crisp white core.
                                draw_ring_px(&mut canvas, px, py, 11.0, 2.2, color, 0.9 * fade);
                                draw_dot_px(
                                    &mut canvas,
                                    px,
                                    py,
                                    4.5,
                                    [255.0, 255.0, 255.0],
                                    0.95 * fade,
                                );
                            }
                            let bw = ((label.len() as i32) * 7 + 22).clamp(62, 160);
                            let bh = 24;
                            let bx = (px + 16).min(width - bw - 8).max(8);
                            let by = (py - 12).min(height - bh - 8).max(8);
                            draw_rounded_badge_bg(&mut canvas, bx, by, bw, bh, color, 0.92 * fade);
                            badge_draws.push((bx, by, bw, bh, label, 0x00F1F5F9));
                        }
                    }
                }

                // 4. Anchored confirmation target ring + label.
                if let Some((cx, cy, ref label)) = confirm_anchor {
                    let px = cx - origin_x;
                    let py = cy - origin_y;
                    let amber = [251.0f32, 191.0, 36.0];
                    draw_ring_px(&mut canvas, px, py, 22.0, 3.0, amber, 0.95);
                    draw_ring_px(&mut canvas, px, py, 14.0, 1.8, [255.0, 255.0, 255.0], 0.85);
                    let text = format!("Confirm: {label}");
                    let bw = ((text.len() as i32) * 7 + 24).clamp(96, 260);
                    let bh = 26;
                    let bx = (px + 26).min(width - bw - 8).max(8);
                    let by = (py - 13).min(height - bh - 8).max(8);
                    draw_rounded_badge_bg(&mut canvas, bx, by, bw, bh, amber, 0.95);
                    badge_draws.push((bx, by, bw, bh, text, 0x0036C0FB));
                }
            }

            // Render crisp badge text via GDI and fix up glyph alpha in badge rects.
            if !badge_draws.is_empty() {
                let badge_font = unsafe { make_font(12, FW_SEMIBOLD.0 as i32) };
                unsafe {
                    let _ = SetBkMode(mem, TRANSPARENT);
                }
                for (bx, by, bw, bh, text, color) in badge_draws {
                    let mut rect = RECT {
                        left: bx + 6,
                        top: by,
                        right: bx + bw - 6,
                        bottom: by + bh,
                    };
                    unsafe {
                        draw_text(
                            mem,
                            &text,
                            &mut rect,
                            badge_font,
                            color,
                            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                    }
                    // GDI DrawText clears alpha byte on glyph pixels; restore solid premultiplied alpha.
                    for y in by.max(0)..(by + bh).min(height) {
                        for x in bx.max(0)..(bx + bw).min(width) {
                            let idx = ((y * width + x) * 4) as usize;
                            if pixels[idx + 3] == 0
                                && (pixels[idx] != 0
                                    || pixels[idx + 1] != 0
                                    || pixels[idx + 2] != 0)
                            {
                                pixels[idx + 3] = 245;
                            }
                        }
                    }
                }
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(badge_font.0));
                }
            }
        }
    }
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let src = POINT { x: 0, y: 0 };
    let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
        BlendOp: 0,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: 1,
    };
    unsafe {
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&size),
            Some(mem),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(mem, old_brush);
        SelectObject(mem, old_pen);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_pill_is_not_repainted_every_tick() {
        let at = Instant::now();
        let soon = at + Duration::from_millis(20);
        let painted = Some((false, at));
        assert!(!pill_needs_repaint(
            painted,
            "Listening",
            "Listening",
            false,
            soon
        ));
        assert!(pill_needs_repaint(
            painted,
            "Listening",
            "Acting",
            false,
            soon
        ));
        assert!(pill_needs_repaint(
            painted, "Confirm", "Confirm", true, soon
        ));
        assert!(pill_needs_repaint(None, "Idle", "Idle", false, soon));
        assert!(pill_needs_repaint(
            painted,
            "Idle",
            "Idle",
            false,
            at + REPAINT_KEEPALIVE
        ));
    }
}
