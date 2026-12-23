//! Clipping and pixel copies used to composite the mouse cursor onto a BGRA frame.

/// Overlap of a `size` cursor tile at `(left, top)` with a canvas:
/// `(canvas_x, canvas_y, tile_x, tile_y, width, height)`, or `None` if off-canvas.
pub fn clip_tile(
    left: i32,
    top: i32,
    size: (i32, i32),
    canvas: (i32, i32),
) -> Option<(usize, usize, usize, usize, usize, usize)> {
    let x0 = left.max(0);
    let y0 = top.max(0);
    let x1 = left.saturating_add(size.0).min(canvas.0);
    let y1 = top.saturating_add(size.1).min(canvas.1);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some((
        x0 as usize,
        y0 as usize,
        (x0 - left) as usize,
        (y0 - top) as usize,
        (x1 - x0) as usize,
        (y1 - y0) as usize,
    ))
}

/// Copy a `w`x`h` BGRA block between two buffers; strides are in pixels.
#[allow(clippy::too_many_arguments)]
pub fn copy_bgra_block(
    src: &[u8],
    src_stride: usize,
    src_at: (usize, usize),
    dst: &mut [u8],
    dst_stride: usize,
    dst_at: (usize, usize),
    w: usize,
    h: usize,
) {
    for row in 0..h {
        let s = ((src_at.1 + row) * src_stride + src_at.0) * 4;
        let d = ((dst_at.1 + row) * dst_stride + dst_at.0) * 4;
        if let (Some(from), Some(to)) = (src.get(s..s + w * 4), dst.get_mut(d..d + w * 4)) {
            to.copy_from_slice(from);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_is_clipped_at_edges_and_skipped_off_screen() {
        assert_eq!(
            clip_tile(-5, -3, (32, 32), (100, 100)),
            Some((0, 0, 5, 3, 27, 29))
        );
        assert_eq!(
            clip_tile(90, 95, (32, 32), (100, 100)),
            Some((90, 95, 0, 0, 10, 5))
        );
        assert_eq!(clip_tile(100, 10, (32, 32), (100, 100)), None);
        assert_eq!(clip_tile(-32, 10, (32, 32), (100, 100)), None);
        assert_eq!(clip_tile(i32::MAX, 0, (32, 32), (100, 100)), None);
    }

    #[test]
    fn block_copy_touches_only_the_block_and_never_panics() {
        let src = vec![9u8; 2 * 2 * 4];
        let mut dst = vec![0u8; 4 * 4 * 4];
        copy_bgra_block(&src, 2, (0, 0), &mut dst, 4, (1, 1), 2, 2);
        assert_eq!(dst.iter().filter(|&&b| b == 9).count(), 16);
        copy_bgra_block(&src, 2, (0, 0), &mut dst, 4, (3, 3), 2, 2);
    }
}
