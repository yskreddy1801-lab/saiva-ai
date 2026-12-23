//! Composite the live mouse cursor onto a captured BGRA canvas.

use saiva_core::{clip_tile, copy_bgra_block};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetObjectW,
    SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON, ICONINFO,
};

/// Largest cursor tile drawn (accessibility cursors reach 256 px).
const MAX_CURSOR: i32 = 256;

/// Draw the visible system cursor. Does nothing when it is hidden or off-canvas.
pub(crate) fn draw_cursor(pixels: &mut [u8], width: i32, height: i32, origin: (i32, i32)) {
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetCursorInfo(&mut info) }.is_err() || (info.flags.0 & CURSOR_SHOWING.0) == 0 {
        return;
    }
    let at = (info.ptScreenPos.x - origin.0, info.ptScreenPos.y - origin.1);
    draw_icon_at(pixels, (width, height), HICON(info.hCursor.0), at);
}

/// Draw `icon` so that its hotspot lands on canvas position `at`.
fn draw_icon_at(pixels: &mut [u8], canvas: (i32, i32), icon: HICON, at: (i32, i32)) {
    if canvas.0 <= 0 || canvas.1 <= 0 || pixels.len() < (canvas.0 as usize * canvas.1 as usize) * 4
    {
        return;
    }
    unsafe {
        let mut ii = ICONINFO::default();
        if GetIconInfo(icon, &mut ii).is_err() {
            return;
        }
        let monochrome = ii.hbmColor.0.is_null();
        let source = if monochrome { ii.hbmMask } else { ii.hbmColor };
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            HGDIOBJ(source.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        );
        // A monochrome mask stacks the AND and XOR images vertically.
        let size = (
            bm.bmWidth.min(MAX_CURSOR),
            (if monochrome {
                bm.bmHeight / 2
            } else {
                bm.bmHeight
            })
            .min(MAX_CURSOR),
        );
        let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        if !monochrome {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if got == 0 || size.0 <= 0 || size.1 <= 0 {
            return;
        }
        let left = at.0.saturating_sub(ii.xHotspot as i32);
        let top = at.1.saturating_sub(ii.yHotspot as i32);
        let Some((cx, cy, tx, ty, w, h)) = clip_tile(left, top, size, canvas) else {
            return;
        };

        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0,
                biHeight: -size.1,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        if let Ok(dib) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() {
                let tile = std::slice::from_raw_parts_mut(
                    bits.cast::<u8>(),
                    size.0 as usize * size.1 as usize * 4,
                );
                let (ts, cs) = (size.0 as usize, canvas.0 as usize);
                copy_bgra_block(pixels, cs, (cx, cy), tile, ts, (tx, ty), w, h);
                let old = SelectObject(dc, HGDIOBJ(dib.0));
                let drawn = DrawIconEx(dc, 0, 0, icon, size.0, size.1, 0, None, DI_NORMAL);
                let _ = GdiFlush();
                if drawn.is_ok() {
                    copy_bgra_block(tile, ts, (tx, ty), pixels, cs, (cx, cy), w, h);
                }
                SelectObject(dc, old);
            }
            let _ = DeleteObject(HGDIOBJ(dib.0));
        }
        let _ = DeleteDC(dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{LoadCursorW, IDC_ARROW};

    #[test]
    fn arrow_cursor_draws_inside_the_canvas_and_never_panics_off_edge() {
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("system arrow");
        let icon = HICON(cursor.0);
        let mut canvas = vec![128u8; 100 * 80 * 4];
        draw_icon_at(&mut canvas, (100, 80), icon, (20, 20));
        assert!(canvas.iter().any(|&b| b != 128));
        let mut untouched = vec![128u8; 100 * 80 * 4];
        draw_icon_at(&mut untouched, (100, 80), icon, (5_000, 5_000));
        assert!(untouched.iter().all(|&b| b == 128));
        for at in [(0, 0), (99, 79), (-3, -3)] {
            draw_icon_at(&mut untouched, (100, 80), icon, at);
        }
        draw_icon_at(&mut [0u8; 4], (100, 80), icon, (0, 0));
    }
}
