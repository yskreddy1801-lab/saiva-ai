//! Pure-Rust Set-of-Mark (SoM) visual grounding overlay rendered onto the
//! in-memory BGRA screenshot sent to the vision planner (never onto the user's
//! real screen, and skipped on sensitive windows).

use crate::traits::AccessibilityNode;

/// Set SAIVA_SOM_OVERLAY=0 (or false / no / off) to disable SoM boxes
/// and coordinate ruler ticks. Enabled by default.
pub const ENV_SOM_OVERLAY: &str = "SAIVA_SOM_OVERLAY";

/// One numbered bounding box drawn onto the in-memory screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SomBox {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Returns true unless SAIVA_SOM_OVERLAY is explicitly disabled.
pub fn som_enabled() -> bool {
    som_enabled_from_value(std::env::var(ENV_SOM_OVERLAY).ok().as_deref())
}

pub fn som_enabled_from_value(val: Option<&str>) -> bool {
    let Some(raw) = val else {
        return true;
    };
    let v = raw.trim().to_ascii_lowercase();
    !matches!(v.as_str(), "0" | "false" | "no" | "off")
}

fn is_interactive_som_role(role: &str) -> bool {
    matches!(
        role.trim(),
        "Button"
            | "Edit"
            | "TabItem"
            | "ListItem"
            | "MenuItem"
            | "Hyperlink"
            | "CheckBox"
            | "RadioButton"
            | "ComboBox"
            | "TreeItem"
            | "SplitButton"
            | "DataItem"
            | "Document"
    )
}

/// Select up to max_boxes visible, non-password UIA elements for Set-of-Mark
/// overlays, prioritizing interactive controls and skipping giant full-screen
/// container wrappers.
pub fn select_som_boxes(nodes: &[AccessibilityNode], max_boxes: usize) -> Vec<SomBox> {
    if max_boxes == 0 {
        return Vec::new();
    }
    let mut interactive = Vec::new();
    let mut passive = Vec::new();
    for node in nodes {
        if node.is_password || !node.enabled {
            continue;
        }
        if node.name.trim().is_empty() {
            continue;
        }
        let (x, y, w, h) = node.bounds;
        if w <= 2 || h <= 2 {
            continue;
        }
        if w >= 1600 && h >= 900 {
            continue;
        }
        let b = SomBox {
            id: node.id,
            x,
            y,
            w,
            h,
        };
        if is_interactive_som_role(&node.role) {
            interactive.push(b);
        } else {
            passive.push(b);
        }
    }
    let mut out = interactive;
    if out.len() < max_boxes {
        out.extend(passive.into_iter().take(max_boxes - out.len()));
    }
    out.truncate(max_boxes);
    out
}

/// Built-in 5x7 bitmap font for ASCII digits '0'..='9'. Each row uses the
/// lower 5 bits (bit 4 is leftmost pixel, bit 0 is rightmost pixel).
const DIGIT_FONT_5X7: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110], // 0
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 1
    [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111], // 2
    [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110], // 3
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010], // 4
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110], // 5
    [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110], // 6
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000], // 7
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110], // 8
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100], // 9
];

/// High-contrast BGRA palette for numbered bounding boxes.
const PALETTE_BGRA: [[u8; 4]; 6] = [
    [40, 40, 235, 255],  // red
    [235, 110, 20, 255], // blue
    [60, 175, 20, 255],  // green
    [15, 130, 240, 255], // orange
    [200, 45, 185, 255], // magenta
    [185, 155, 15, 255], // teal
];

#[inline]
fn put_pixel(bgra: &mut [u8], w: i32, h: i32, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
    if idx + 3 < bgra.len() {
        bgra[idx] = color[0];
        bgra[idx + 1] = color[1];
        bgra[idx + 2] = color[2];
        bgra[idx + 3] = color[3];
    }
}

fn fill_rect(bgra: &mut [u8], w: i32, h: i32, rx: i32, ry: i32, rw: i32, rh: i32, color: [u8; 4]) {
    if rw <= 0 || rh <= 0 {
        return;
    }
    let x0 = rx.max(0);
    let y0 = ry.max(0);
    let x1 = (rx.saturating_add(rw)).min(w);
    let y1 = (ry.saturating_add(rh)).min(h);
    for y in y0..y1 {
        for x in x0..x1 {
            put_pixel(bgra, w, h, x, y, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rect(
    bgra: &mut [u8],
    w: i32,
    h: i32,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    thickness: i32,
    color: [u8; 4],
) {
    if rw <= 0 || rh <= 0 || thickness <= 0 {
        return;
    }
    let t = thickness.min(rw).min(rh);
    fill_rect(bgra, w, h, rx, ry, rw, t, color);
    fill_rect(bgra, w, h, rx, ry + rh - t, rw, t, color);
    fill_rect(bgra, w, h, rx, ry, t, rh, color);
    fill_rect(bgra, w, h, rx + rw - t, ry, t, rh, color);
}

fn draw_digits(
    bgra: &mut [u8],
    w: i32,
    h: i32,
    mut x: i32,
    y: i32,
    text: &str,
    fg: [u8; 4],
) {
    for ch in text.bytes() {
        if !ch.is_ascii_digit() {
            continue;
        }
        let glyph = &DIGIT_FONT_5X7[(ch - b'0') as usize];
        for (row_idx, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    put_pixel(bgra, w, h, x + col, y + row_idx as i32, fg);
                }
            }
        }
        x += 6;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_badge(
    bgra: &mut [u8],
    w: i32,
    h: i32,
    anchor_x: i32,
    anchor_y: i32,
    label: &str,
    bg: [u8; 4],
    fg: [u8; 4],
) {
    let digits = label.bytes().filter(u8::is_ascii_digit).count() as i32;
    if digits == 0 {
        return;
    }
    let text_w = digits * 6 - 1;
    let pad_x = 3;
    let pad_y = 2;
    let bw = text_w + pad_x * 2;
    let bh = 7 + pad_y * 2;
    let bx = anchor_x.clamp(0, (w - bw).max(0));
    let by = anchor_y.clamp(0, (h - bh).max(0));
    fill_rect(bgra, w, h, bx - 1, by - 1, bw + 2, bh + 2, [15, 15, 15, 255]);
    fill_rect(bgra, w, h, bx, by, bw, bh, bg);
    draw_digits(bgra, w, h, bx + pad_x, by + pad_y, label, fg);
}

fn map_coord(val: i32, origin: i32, screen_span: u32, img_span: u32) -> i32 {
    if screen_span == 0 || img_span == 0 {
        return 0;
    }
    let rel = (val - origin) as i64;
    ((rel * img_span as i64) / screen_span as i64) as i32
}

/// Draw Set-of-Mark numbered bounding boxes and an optional 200px coordinate
/// ruler directly onto an in-memory BGRA image buffer.
#[allow(clippy::too_many_arguments)]
pub fn draw_som_overlay(
    bgra: &mut [u8],
    img_w: u32,
    img_h: u32,
    screen_w: u32,
    screen_h: u32,
    origin_x: i32,
    origin_y: i32,
    boxes: &[SomBox],
    draw_ruler: bool,
) {
    if img_w == 0 || img_h == 0 || screen_w == 0 || screen_h == 0 {
        return;
    }
    let expected = (img_w as usize)
        .saturating_mul(img_h as usize)
        .saturating_mul(4);
    if bgra.len() < expected {
        return;
    }
    let iw = img_w as i32;
    let ih = img_h as i32;
    let white = [255, 255, 255, 255];
    let ruler_bg = [25, 25, 25, 255];
    let ruler_tick = [0, 230, 255, 255];

    if draw_ruler {
        let step = 200i32;
        let mut sx = step;
        while sx < screen_w as i32 {
            let ix = map_coord(origin_x + sx, origin_x, screen_w, img_w);
            fill_rect(bgra, iw, ih, ix, 0, 2, 12, ruler_tick);
            let label = (origin_x + sx).max(0).to_string();
            draw_badge(bgra, iw, ih, ix + 3, 1, &label, ruler_bg, white);
            sx += step;
        }
        let mut sy = step;
        while sy < screen_h as i32 {
            let iy = map_coord(origin_y + sy, origin_y, screen_h, img_h);
            fill_rect(bgra, iw, ih, 0, iy, 12, 2, ruler_tick);
            let label = (origin_y + sy).max(0).to_string();
            draw_badge(bgra, iw, ih, 2, iy + 3, &label, ruler_bg, white);
            sy += step;
        }
    }

    for (idx, b) in boxes.iter().enumerate() {
        if b.w <= 0 || b.h <= 0 {
            continue;
        }
        let x0 = map_coord(b.x, origin_x, screen_w, img_w);
        let y0 = map_coord(b.y, origin_y, screen_h, img_h);
        let x1 = map_coord(b.x.saturating_add(b.w), origin_x, screen_w, img_w);
        let y1 = map_coord(b.y.saturating_add(b.h), origin_y, screen_h, img_h);
        let bw = (x1 - x0).max(2);
        let bh = (y1 - y0).max(2);
        if x1 <= 0 || y1 <= 0 || x0 >= iw || y0 >= ih {
            continue;
        }
        let color = PALETTE_BGRA[idx % PALETTE_BGRA.len()];
        stroke_rect(bgra, iw, ih, x0, y0, bw, bh, 2, color);
        let label = b.id.to_string();
        draw_badge(bgra, iw, ih, x0, y0, &label, color, white);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn som_overlay_modifies_buffer_and_handles_out_of_bounds_rects() {
        let w = 640u32;
        let h = 360u32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let boxes = vec![
            SomBox { id: 1, x: 100, y: 80, w: 120, h: 40 },
            SomBox { id: 42, x: -50, y: -20, w: 80, h: 50 },
            SomBox { id: 99, x: 600, y: 340, w: 200, h: 100 },
            SomBox { id: 100, x: 5000, y: 5000, w: 100, h: 40 },
            SomBox { id: 101, x: 10, y: 10, w: 0, h: 10 },
        ];
        draw_som_overlay(&mut buf, w, h, w, h, 0, 0, &boxes, true);
        assert!(buf.iter().any(|&b| b != 0));
        let idx = (80 * w as usize + 100) * 4;
        assert_eq!(buf[idx + 3], 255);
    }

    #[test]
    fn select_som_boxes_filters_passwords_and_giant_wrappers() {
        let nodes = vec![
            AccessibilityNode {
                id: 1,
                name: "Desktop".into(),
                role: "Window".into(),
                is_password: false,
                enabled: true,
                bounds: (0, 0, 1920, 1080),
            },
            AccessibilityNode {
                id: 2,
                name: "Password".into(),
                role: "Edit".into(),
                is_password: true,
                enabled: true,
                bounds: (100, 100, 200, 30),
            },
            AccessibilityNode {
                id: 3,
                name: "Send".into(),
                role: "Button".into(),
                is_password: false,
                enabled: true,
                bounds: (500, 200, 80, 32),
            },
            AccessibilityNode {
                id: 4,
                name: "Status".into(),
                role: "Text".into(),
                is_password: false,
                enabled: true,
                bounds: (10, 900, 100, 20),
            },
        ];
        let boxes = select_som_boxes(&nodes, 10);
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].id, 3);
        assert_eq!(boxes[1].id, 4);
    }

    #[test]
    fn som_enabled_defaults_true_and_respects_disable_values() {
        assert!(som_enabled_from_value(None));
        assert!(som_enabled_from_value(Some("1")));
        assert!(som_enabled_from_value(Some("true")));
        assert!(!som_enabled_from_value(Some("0")));
        assert!(!som_enabled_from_value(Some("false")));
        assert!(!som_enabled_from_value(Some("off")));
    }
}
