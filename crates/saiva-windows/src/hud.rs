#![cfg(windows)]

use std::sync::{Arc, Mutex};

use saiva_core::{
    physical_confirm_decision, ConfirmDecision, CoreError, HudPill, OverlayHud, TargetCue,
    CONFIRM_H as CORE_CONFIRM_H, PILL_H as CORE_PILL_H, PILL_W as CORE_PILL_W,
};
use saiva_protocol::{GuideShape, Origin};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen, DeleteDC, DeleteObject, DrawTextW, GetDC,
    LineTo, MoveToEx, ReleaseDC, ScreenToClient, SelectObject, SetBkMode, SetTextColor, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HDC, HGDIOBJ,
    ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FONT_QUALITY, FW_NORMAL, FW_SEMIBOLD, OUT_DEFAULT_PRECIS, PS_SOLID, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetMessageExtraInfo, GetSystemMetrics, PeekMessageW,
    RegisterClassW, RegisterWindowMessageW, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, UpdateLayeredWindowIndirect, CS_HREDRAW, CS_VREDRAW, HTCLIENT,
    HTTRANSPARENT, HWND_TOPMOST, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SW_SHOWNOACTIVATE, ULW_ALPHA,
    UPDATELAYEREDWINDOWINFO, WDA_EXCLUDEFROMCAPTURE, WM_LBUTTONDOWN, WM_NCHITTEST, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::tray::WindowsTray;

const PILL_W: i32 = CORE_PILL_W;
const PILL_H: i32 = CORE_PILL_H;
const CONFIRM_H: i32 = CORE_CONFIRM_H;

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
    overlay: HWND,
    inner: Arc<Mutex<HudInner>>,
    tray: WindowsTray,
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
            pump(self.hwnd, &self.inner, &self.tray);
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
        self.inner.lock().unwrap().pill = pill.label().to_string();
        self.redraw(pill == HudPill::Confirm);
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
                pump(self.hwnd, &self.inner, &self.tray);
            }
        }
        self.inner.lock().unwrap().decision.take()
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

unsafe fn pump(hwnd: HWND, inner: &Arc<Mutex<HudInner>>, tray: &WindowsTray) {
    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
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
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
        }
    }
}

fn handle_click(hwnd: HWND, lparam: LPARAM, inner: &Arc<Mutex<HudInner>>) {
    let extra = unsafe { GetMessageExtraInfo() }.0 as usize;
    let x = (lparam.0 as u32 & 0xffff) as i16 as i32;
    let y = ((lparam.0 as u32 >> 16) & 0xffff) as i16 as i32;
    let mut state = inner.lock().unwrap();
    if let Some(decision) = physical_confirm_decision(x, y, state.pending.is_some(), extra) {
        state.decision = Some(decision);
        state.pending = None;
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
        return if saiva_core::confirm_card_hit(pt.x, pt.y, pending) != saiva_core::ConfirmHit::Miss
        {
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

const PILL_ALPHA: f32 = 235.0;
const BG: [f32; 3] = [30.0, 30.0, 34.0]; // RGB of the dark pill surface

fn state_dot_color(pill: &str) -> [f32; 3] {
    match pill {
        "Listening" => [52.0, 211.0, 153.0], // emerald
        "Thinking" => [56.0, 189.0, 248.0],  // sky blue
        "Acting" => [167.0, 139.0, 250.0],   // violet
        "Confirm" => [251.0, 191.0, 36.0],   // amber
        "Paused" => [148.0, 163.0, 184.0],   // slate
        _ => [100.0, 116.0, 139.0],          // idle slate
    }
}

/// Signed-distance coverage of a rounded rectangle (1 = inside, 0 = outside).
fn rounded_coverage(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let dx = (x - w / 2.0).abs() - (w / 2.0 - r);
    let dy = (y - h / 2.0).abs() - (h / 2.0 - r);
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inside = dx.max(dy).min(0.0);
    let dist = outside + inside - r;
    (0.5 - dist).clamp(0.0, 1.0)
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

/// Skydive-style floating pill: rounded, dark translucent surface, state dot,
/// "SaiVa · <state>" title in Segoe UI, optional status subtitle, and the
/// Confirm / Cancel row while a confirmation is pending.
///
/// GDI text drawing writes zero into the alpha byte of every pixel it touches,
/// so the glyphs are recovered from their luminance against a known background
/// before the surface is premultiplied for UpdateLayeredWindow.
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
    // Known opaque background (BGRA) with alpha 255 so GDI output is predictable.
    for px in pixels.as_chunks_mut::<4>().0 {
        px[0] = BG[2] as u8;
        px[1] = BG[1] as u8;
        px[2] = BG[0] as u8;
        px[3] = 255;
    }

    let (pill, status, pending) = {
        let state = inner.lock().unwrap();
        (
            state.pill.clone(),
            state.status.clone(),
            state.pending.clone(),
        )
    };
    unsafe {
        let _ = SetBkMode(mem, TRANSPARENT);
    }
    let title_font = unsafe { make_font(16, FW_SEMIBOLD.0 as i32) };
    let sub_font = unsafe { make_font(12, FW_NORMAL.0 as i32) };
    let text_flags = DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
    let text_left = 40;
    let has_sub = !status.is_empty() && status != pill;
    let title = format!("SaiVa  \u{00B7}  {pill}");
    let (title_top, title_bottom) = if has_sub { (6, 30) } else { (0, PILL_H) };
    let mut title_rect = RECT {
        left: text_left,
        top: title_top,
        right: width - 14,
        bottom: title_bottom,
    };
    unsafe {
        draw_text(mem, &title, &mut title_rect, title_font, 0x00FFFFFF, text_flags);
    }
    if has_sub {
        let mut sub_rect = RECT {
            left: text_left,
            top: 30,
            right: width - 14,
            bottom: PILL_H - 4,
        };
        unsafe {
            draw_text(mem, &status, &mut sub_rect, sub_font, 0x00C8C8C8, text_flags);
        }
    }
    if pending.is_some() {
        let half = width / 2;
        let mut confirm_rect = RECT {
            left: 0,
            top: PILL_H + 24,
            right: half,
            bottom: height,
        };
        let mut cancel_rect = RECT {
            left: half,
            top: PILL_H + 24,
            right: width,
            bottom: height,
        };
        unsafe {
            draw_text(mem, "Confirm", &mut confirm_rect, title_font, 0x0024BFFB, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            draw_text(mem, "Cancel", &mut cancel_rect, title_font, 0x00C8C8C8, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        }
    }

    // Recover glyph coverage, round the corners, paint the state dot, premultiply.
    let radius = if pending.is_some() {
        18.0
    } else {
        PILL_H as f32 / 2.0
    };
    let dot = state_dot_color(&pill);
    let (dot_cx, dot_cy, dot_r) = (22.0f32, PILL_H as f32 / 2.0, 6.0f32);
    let bg_lum = 0.299 * BG[0] + 0.587 * BG[1] + 0.114 * BG[2];
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            let b = pixels[i] as f32;
            let g = pixels[i + 1] as f32;
            let r = pixels[i + 2] as f32;
            let a = pixels[i + 3];
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let shape = rounded_coverage(fx, fy, width as f32, height as f32, radius);
            let mut rgb = [r, g, b];
            if a == 0 {
                // Touched by GDI text: rebuild coverage from luminance.
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                let cov = ((lum - bg_lum) / (255.0 - bg_lum)).clamp(0.0, 1.0);
                for k in 0..3 {
                    rgb[k] = BG[k] * (1.0 - cov) + 255.0 * cov;
                }
                // Tinted glyphs (amber Confirm label): keep GDI hue when clearly coloured.
                if cov > 0.2 && (r - b).abs() > 40.0 {
                    rgb = [
                        (r / cov).min(255.0),
                        (g / cov).min(255.0),
                        (b / cov).min(255.0),
                    ];
                }
            }
            let dc = circle_coverage(fx, fy, dot_cx, dot_cy, dot_r);
            if dc > 0.0 {
                for k in 0..3 {
                    rgb[k] = rgb[k] * (1.0 - dc) + dot[k] * dc;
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
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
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
    let (drawings, cue) = {
        let state = inner.lock().unwrap();
        (state.drawings.clone(), state.cue.clone())
    };
    let pen = unsafe { CreatePen(PS_SOLID, 3, COLORREF(0x0000C8FF)) };
    let old_pen = unsafe { SelectObject(mem, HGDIOBJ(pen.0)) };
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
                let _ = windows::Win32::Graphics::Gdi::Rectangle(
                    mem,
                    x - origin_x,
                    y - origin_y,
                    x - origin_x + w,
                    y - origin_y + h,
                );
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
                    let _ = SetTextColor(mem, COLORREF(0x0000C8FF));
                    DrawTextW(mem, &mut wide, &mut rect, DT_SINGLELINE);
                }
            }
            GuideShape::Clear => {}
        }
    }
    if let Some(cue) = cue {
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
        SelectObject(mem, old_pen);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}
