//! OS-neutral capture helpers: Private compositing, bilinear scaling, and
//! virtual-screen absolute mouse coordinate conversion.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Convert a virtual-desktop pixel coordinate `(x, y)` into Windows
/// `SendInput` absolute virtual-desktop coordinates in `0..=65535`.
pub fn virtual_screen_to_abs(
    x: i32,
    y: i32,
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> (i32, i32) {
    let w = (width - 1).max(1) as i64;
    let h = (height - 1).max(1) as i64;
    let rx = (x as i64 - origin_x as i64).clamp(0, w);
    let ry = (y as i64 - origin_y as i64).clamp(0, h);
    let abs_x = ((rx * 65535 + w / 2) / w) as i32;
    let abs_y = ((ry * 65535 + h / 2) / h) as i32;
    (abs_x, abs_y)
}

/// Keep only pixels that fall inside `windows`; paint everything else black.
pub fn composite_private(
    pixels: &mut [u8],
    width: i32,
    height: i32,
    origin_x: i32,
    origin_y: i32,
    windows: &[Rect],
) {
    if width <= 0 || height <= 0 {
        return;
    }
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
    for (i, px) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if !keep.get(i).copied().unwrap_or(false) {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        }
    }
}

/// Read JPEG SOF0/SOF2 dimensions. Returns None when the buffer is not a JPEG.
pub fn jpeg_dimensions(jpeg: &[u8]) -> Option<(u32, u32)> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 9 < jpeg.len() {
        if jpeg[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = jpeg[i + 1];
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if i + 3 >= jpeg.len() {
            break;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC2) && i + 8 < jpeg.len() {
            let height = u16::from_be_bytes([jpeg[i + 5], jpeg[i + 6]]) as u32;
            let width = u16::from_be_bytes([jpeg[i + 7], jpeg[i + 8]]) as u32;
            return Some((width, height));
        }
        if len < 2 {
            break;
        }
        i += 2 + len;
    }
    None
}

/// Map a coordinate from a (possibly downscaled) screenshot back to physical
/// desktop pixels. Identity when the image was not scaled.
pub fn map_image_coord_to_desktop(value: i32, image_extent: u32, desktop_extent: u32) -> i32 {
    if image_extent == 0 || desktop_extent == 0 || image_extent == desktop_extent {
        return value;
    }
    ((value as i64 * desktop_extent as i64) / image_extent as i64) as i32
}

pub fn map_image_point_to_desktop(
    x: i32,
    y: i32,
    image_w: u32,
    image_h: u32,
    desktop_w: u32,
    desktop_h: u32,
) -> (i32, i32) {
    (
        map_image_coord_to_desktop(x, image_w, desktop_w),
        map_image_coord_to_desktop(y, image_h, desktop_h),
    )
}

/// Aspect-preserving bilinear scale so the long edge is at most `max_edge`.
/// Keeps small UI text readable instead of dropping rows/columns like
/// nearest-neighbor sampling.
pub fn scale_to_max_edge(
    pixels: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 {
        return (width, height, pixels.to_vec());
    }
    let long = width.max(height);
    if long <= max_edge {
        return (width, height, pixels.to_vec());
    }
    let scale = max_edge as f32 / long as f32;
    let nw = ((width as f32) * scale).round().max(1.0) as u32;
    let nh = ((height as f32) * scale).round().max(1.0) as u32;
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    let x_ratio = width as f32 / nw as f32;
    let y_ratio = height as f32 / nh as f32;
    let max_x = width - 1;
    let max_y = height - 1;
    for y in 0..nh {
        let src_y = ((y as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, max_y as f32);
        let y0 = src_y.floor() as u32;
        let y1 = (y0 + 1).min(max_y);
        let wy = src_y - y0 as f32;
        let wy0 = 1.0 - wy;
        for x in 0..nw {
            let src_x = ((x as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, max_x as f32);
            let x0 = src_x.floor() as u32;
            let x1 = (x0 + 1).min(max_x);
            let wx = src_x - x0 as f32;
            let wx0 = 1.0 - wx;

            let i00 = ((y0 * width + x0) * 4) as usize;
            let i10 = ((y0 * width + x1) * 4) as usize;
            let i01 = ((y1 * width + x0) * 4) as usize;
            let i11 = ((y1 * width + x1) * 4) as usize;
            let dst = ((y * nw + x) * 4) as usize;

            let w00 = wx0 * wy0;
            let w10 = wx * wy0;
            let w01 = wx0 * wy;
            let w11 = wx * wy;
            for c in 0..4 {
                let v = pixels[i00 + c] as f32 * w00
                    + pixels[i10 + c] as f32 * w10
                    + pixels[i01 + c] as f32 * w01
                    + pixels[i11 + c] as f32 * w11;
                out[dst + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (nw, nh, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_composite_blacks_non_target_pixels() {
        let mut pixels = vec![255u8; 4 * 4 * 4];
        composite_private(
            &mut pixels,
            4,
            4,
            0,
            0,
            &[Rect {
                left: 1,
                top: 1,
                right: 3,
                bottom: 3,
            }],
        );
        assert_eq!(&pixels[0..3], &[0, 0, 0]);
        let inside = (5 * 4) as usize;
        assert_eq!(&pixels[inside..inside + 3], &[255, 255, 255]);
    }

    #[test]
    fn cua_image_coords_map_back_to_physical_desktop() {
        for (dw, dh) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
            let (iw, ih, _) = scale_to_max_edge(&vec![0u8; (dw * dh * 4) as usize], dw, dh, 1920);
            let (x, y) =
                map_image_point_to_desktop((iw as i32) - 1, (ih as i32) - 1, iw, ih, dw, dh);
            assert!(x > 0 && y > 0, "{dw}x{dh} -> {iw}x{ih} mapped {x},{y}");
            if dw <= 1920 && dh <= 1920 {
                assert_eq!((iw, ih), (dw, dh));
                assert_eq!((x, y), ((iw as i32) - 1, (ih as i32) - 1));
            } else {
                assert!(iw <= 1920 && ih <= 1920);
                assert!(x >= dw as i32 - 8, "{dw} mapped x={x}");
            }
        }
        assert_eq!(map_image_coord_to_desktop(960, 1920, 3840), 1920);
    }

    #[test]
    fn scale_caps_long_edge_at_1920() {
        let pixels = vec![7u8; 2000 * 1000 * 4];
        let (w, h, out) = scale_to_max_edge(&pixels, 2000, 1000, 1920);
        assert_eq!(w, 1920);
        assert_eq!(h, 960);
        assert_eq!(out.len(), 1920 * 960 * 4);
    }

    #[test]
    fn scale_uses_bilinear_averaging_for_sharp_downscales() {
        // 4x2 checkerboard of black (0) and white (200) scaled to 2x1 should average to ~100.
        let mut pixels = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let v = if (x + y) % 2 == 0 { 200 } else { 0 };
                let idx = (y * 4 + x) * 4;
                pixels[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (w, h, out) = scale_to_max_edge(&pixels, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out[0], 100);
        assert_eq!(out[4], 100);
    }

    #[test]
    fn virtual_screen_abs_maps_corners_and_negative_origins() {
        assert_eq!(virtual_screen_to_abs(0, 0, 0, 0, 1920, 1080), (0, 0));
        assert_eq!(
            virtual_screen_to_abs(1919, 1079, 0, 0, 1920, 1080),
            (65535, 65535)
        );
        // Multi-monitor with left monitor at x = -1920..0 and primary at 0..1920
        assert_eq!(
            virtual_screen_to_abs(-1920, 0, -1920, 0, 3840, 1080),
            (0, 0)
        );
        assert_eq!(
            virtual_screen_to_abs(1919, 1079, -1920, 0, 3840, 1080),
            (65535, 65535)
        );
        let (mid_x, _) = virtual_screen_to_abs(0, 540, -1920, 0, 3840, 1080);
        assert!((mid_x - 32776).abs() <= 20, "unexpected mid_x={mid_x}");
    }
}
