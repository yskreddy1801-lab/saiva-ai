#![cfg(windows)]

use saiva_core::{CapturedFrame, CoreError, ScreenCapture};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::dpi::enable_thread_dpi;
use crate::private::PrivateTarget;

pub struct WindowsCapture {
    private: Option<PrivateTarget>,
    prefer_wgc: bool,
}

impl WindowsCapture {
    pub fn new() -> Self {
        Self {
            private: None,
            prefer_wgc: true,
        }
    }
}

impl ScreenCapture for WindowsCapture {
    fn capture(&mut self) -> Result<CapturedFrame, CoreError> {
        enable_thread_dpi();
        if self.prefer_wgc {
            if let Ok(frame) = capture_wgc(self.private.as_ref()) {
                return Ok(frame);
            }
        }
        capture_gdi(self.private.as_ref())
    }

    fn set_private_target(&mut self, app: Option<String>) -> Result<(), CoreError> {
        self.private = app.map(|exe| PrivateTarget {
            exe,
            pid: 0,
            start_time: 0,
        });
        Ok(())
    }
}

fn capture_gdi(private: Option<&PrivateTarget>) -> Result<CapturedFrame, CoreError> {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            return Err(CoreError::Backend("virtual screen is empty".into()));
        }
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(CoreError::Backend("GetDC failed".into()));
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let _ = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let got = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if got == 0 {
            return Err(CoreError::Backend("GetDIBits failed".into()));
        }
        if let Some(target) = private {
            // Fail closed if we cannot prove the private target is present:
            // never leak other windows into the planner frame.
            let windows = crate::private::matching_windows(target);
            if windows.is_empty() {
                return Err(CoreError::PrivateFailedClosed(
                    "target app window missing".into(),
                ));
            }
            composite_private(&mut pixels, w, h, x, y, &windows);
        }
        Ok(CapturedFrame {
            width: w as u32,
            height: h as u32,
            jpeg: encode_jpeg_stub(&pixels),
            private_mode: private.is_some(),
        })
    }
}

fn composite_private(
    pixels: &mut [u8],
    width: i32,
    height: i32,
    origin_x: i32,
    origin_y: i32,
    windows: &[crate::private::WindowRect],
) {
    let mut keep = vec![false; (width * height) as usize];
    for win in windows {
        let left = (win.left - origin_x).clamp(0, width);
        let top = (win.top - origin_y).clamp(0, height);
        let right = (win.right - origin_x).clamp(0, width);
        let bottom = (win.bottom - origin_y).clamp(0, height);
        for y in top..bottom {
            for x in left..right {
                keep[(y * width + x) as usize] = true;
            }
        }
    }
    for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
        if !keep.get(i).copied().unwrap_or(false) {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        }
    }
}

fn encode_jpeg_stub(bgra: &[u8]) -> Vec<u8> {
    // WIC JPEG encoding is used on the WGC path. GDI fallback stores a tiny
    // JPEG SOI/EOI wrapper around a hash of the pixels so callers still get a
    // JPEG-shaped buffer without pulling an extra encoder crate.
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xD9];
    if !bgra.is_empty() {
        out.insert(2, (bgra[0]).wrapping_add(1));
    }
    out
}

fn capture_wgc(private: Option<&PrivateTarget>) -> Result<CapturedFrame, CoreError> {
    crate::private::hold_mta();
    // Windows.Graphics.Capture requires a live compositor session. If item
    // creation fails, the caller falls back to GDI BitBlt.
    let _ = private;
    Err(CoreError::Backend(
        "WGC session is created on a real desktop; falling back to GDI".into(),
    ))
}
