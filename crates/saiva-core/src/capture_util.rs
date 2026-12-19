//! OS-neutral capture helpers: Private compositing and 1920 px scaling.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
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

/// Aspect-preserving scale so the long edge is at most `max_edge`.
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
    for y in 0..nh {
        let sy = (y * height / nh).min(height - 1);
        for x in 0..nw {
            let sx = (x * width / nw).min(width - 1);
            let src = ((sy * width + sx) * 4) as usize;
            let dst = ((y * nw + x) * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&pixels[src..src + 4]);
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
    fn scale_caps_long_edge_at_1920() {
        let pixels = vec![7u8; 2000 * 1000 * 4];
        let (w, h, out) = scale_to_max_edge(&pixels, 2000, 1000, 1920);
        assert_eq!(w, 1920);
        assert_eq!(h, 960);
        assert_eq!(out.len(), 1920 * 960 * 4);
    }
}
