//! Pure-Rust Set-of-Mark (SoM) visual grounding overlay rendered onto the
//! in-memory BGRA screenshot sent to the vision planner (never onto the user's
//! real screen, and skipped on sensitive windows).
//!
//! Uses UFO²-style interactive-first UIA prioritization so text inputs, compose
//! fields, and action buttons inside the main content area always rank ahead of
//! browser tab/toolbar chrome, with strict 1:1 parity between drawn [N] boxes
//! and the #N elements listed in the planner prompt.

use std::collections::HashSet;

use crate::traits::AccessibilityNode;

/// Set SAIVA_SOM_OVERLAY=0 (or false / no / off) to disable SoM boxes
/// and coordinate ruler ticks. Enabled by default for chat-completion planners.
pub const ENV_SOM_OVERLAY: &str = "SAIVA_SOM_OVERLAY";

/// Approximate vertical boundary (physical pixels) below which browser/app
/// main content begins (below Edge/Chrome/Teams top tab strip & toolbar).
pub const MAIN_CONTENT_Y_THRESHOLD: i32 = 120;

/// One numbered bounding box drawn onto the in-memory screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SomBox {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Dedup key for prioritized UIA nodes: role, name, and physical bounds.
type NodeDedupKey = (String, String, (i32, i32, i32, i32));

/// Axis-aligned pixel rectangle used by the in-memory SoM rasterizer.
#[derive(Clone, Copy)]
struct PixelRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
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

/// True if SAIVA_SOM_OVERLAY was explicitly set to an enabled value (1/true/yes/on).
pub fn som_explicitly_enabled() -> bool {
    std::env::var(ENV_SOM_OVERLAY)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub fn is_text_input_role(role: &str) -> bool {
    matches!(role.trim(), "Edit" | "ComboBox" | "Document")
}

pub fn is_interactive_som_role(role: &str) -> bool {
    is_text_input_role(role)
        || matches!(
            role.trim(),
            "Button"
                | "TabItem"
                | "ListItem"
                | "MenuItem"
                | "Hyperlink"
                | "CheckBox"
                | "RadioButton"
                | "TreeItem"
                | "SplitButton"
                | "DataItem"
        )
}

/// UFO²-style priority tier (lower is higher priority):
/// 0 = Text input / compose fields (Edit, ComboBox, Document) in main content (y >= 120)
/// 1 = Action / form controls (Button, MenuItem, TabItem, etc.) in main content (y >= 120)
/// 2 = Text inputs in top chrome (y < 120, e.g. address bar / search bar)
/// 3 = Other interactive controls in top chrome (y < 120, e.g. browser tabs / toolbar)
/// 4 = Passive named elements in main content (y >= 120)
/// 5 = Passive named elements in top chrome (y < 120)
fn ufo_priority_tier(node: &AccessibilityNode) -> u8 {
    let (_, y, _, _) = node.bounds;
    let in_main = y >= MAIN_CONTENT_Y_THRESHOLD;
    let role = node.role.trim();
    if is_text_input_role(role) {
        if in_main {
            0
        } else {
            2
        }
    } else if is_interactive_som_role(role) {
        if in_main {
            1
        } else {
            3
        }
    } else if in_main {
        4
    } else {
        5
    }
}

/// Select up to `max_nodes` visible, non-password, enabled UIA elements in
/// UFO² interactive-first priority order. This single canonical list feeds BOTH
/// Set-of-Mark box rendering and the planner prompt label list so every [N] box
/// on the image has an exact #N entry in text and vice versa.
pub fn select_prioritized_nodes(
    nodes: &[AccessibilityNode],
    max_nodes: usize,
) -> Vec<AccessibilityNode> {
    if max_nodes == 0 {
        return Vec::new();
    }
    let mut buckets: [Vec<AccessibilityNode>; 6] = Default::default();
    let mut seen: HashSet<NodeDedupKey> = HashSet::new();

    for node in nodes {
        if node.is_password || !node.enabled {
            continue;
        }
        let role = node.role.trim();
        let name = node.name.trim();
        // Keep unnamed Edit / ComboBox / Document fields (e.g. Outlook/Gmail compose body),
        // but skip unnamed passive or generic controls.
        if name.is_empty() && !is_text_input_role(role) {
            continue;
        }
        let (_, _, w, h) = node.bounds;
        if w <= 2 || h <= 2 {
            continue;
        }
        // Skip giant full-screen container wrappers so they don't frame the whole viewport.
        if w >= 1600 && h >= 900 {
            continue;
        }
        let key = (role.to_string(), name.to_string(), node.bounds);
        if !seen.insert(key) {
            continue;
        }
        let tier = ufo_priority_tier(node) as usize;
        buckets[tier].push(node.clone());
    }

    let mut out = Vec::with_capacity(max_nodes.min(nodes.len()));
    for bucket in buckets {
        for node in bucket {
            if out.len() >= max_nodes {
                return out;
            }
            out.push(node);
        }
    }
    out
}

/// Convert a prioritized node list directly into Set-of-Mark bounding boxes
/// preserving each node's exact `id` for 1:1 parity with the prompt.
pub fn som_boxes_from_nodes(nodes: &[AccessibilityNode]) -> Vec<SomBox> {
    nodes
        .iter()
        .map(|node| {
            let (x, y, w, h) = node.bounds;
            SomBox {
                id: node.id,
                x,
                y,
                w,
                h,
            }
        })
        .collect()
}

/// Select up to max_boxes visible, non-password UIA elements for Set-of-Mark
/// overlays in UFO² interactive-first priority order.
pub fn select_som_boxes(nodes: &[AccessibilityNode], max_boxes: usize) -> Vec<SomBox> {
    let prioritized = select_prioritized_nodes(nodes, max_boxes);
    som_boxes_from_nodes(&prioritized)
}

/// Built-in 5x7 bitmap font for ASCII digits '0'..='9'. Each row uses the
/// lower 5 bits (bit 4 is leftmost pixel, bit 0 is rightmost pixel).
const DIGIT_FONT_5X7: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ], // 0
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ], // 1
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
    ], // 2
    [
        0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
    ], // 3
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ], // 4
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ], // 5
    [
        0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
    ], // 6
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ], // 7
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ], // 8
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ], // 9
];

/// High-contrast BGRA palette for numbered bounding boxes.
const PALETTE_BGRA: [[u8; 4]; 6] = [
    [50, 50, 245, 255],  // bright red
    [245, 130, 30, 255], // bright blue
    [70, 200, 30, 255],  // bright green
    [20, 155, 250, 255], // bright orange
    [220, 60, 205, 255], // bright magenta
    [205, 180, 20, 255], // bright cyan/teal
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

fn fill_rect(bgra: &mut [u8], w: i32, h: i32, rect: PixelRect, color: [u8; 4]) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = (rect.x.saturating_add(rect.w)).min(w);
    let y1 = (rect.y.saturating_add(rect.h)).min(h);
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
    fill_rect(
        bgra,
        w,
        h,
        PixelRect {
            x: rx,
            y: ry,
            w: rw,
            h: t,
        },
        color,
    );
    fill_rect(
        bgra,
        w,
        h,
        PixelRect {
            x: rx,
            y: ry + rh - t,
            w: rw,
            h: t,
        },
        color,
    );
    fill_rect(
        bgra,
        w,
        h,
        PixelRect {
            x: rx,
            y: ry,
            w: t,
            h: rh,
        },
        color,
    );
    fill_rect(
        bgra,
        w,
        h,
        PixelRect {
            x: rx + rw - t,
            y: ry,
            w: t,
            h: rh,
        },
        color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_digits_scaled(
    bgra: &mut [u8],
    w: i32,
    h: i32,
    mut x: i32,
    y: i32,
    text: &str,
    fg: [u8; 4],
    scale: i32,
) {
    let s = scale.max(1);
    for ch in text.bytes() {
        if !ch.is_ascii_digit() {
            continue;
        }
        let glyph = &DIGIT_FONT_5X7[(ch - b'0') as usize];
        for (row_idx, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    fill_rect(
                        bgra,
                        w,
                        h,
                        PixelRect {
                            x: x + col * s,
                            y: y + (row_idx as i32) * s,
                            w: s,
                            h: s,
                        },
                        fg,
                    );
                }
            }
        }
        x += 6 * s;
    }
}

/// Compute badge outer dimensions (width, height) for a numeric label at `scale`.
pub fn badge_dimensions(label: &str, scale: i32) -> (i32, i32) {
    let s = scale.max(1);
    let digits = label.bytes().filter(u8::is_ascii_digit).count() as i32;
    if digits == 0 {
        return (0, 0);
    }
    let text_w = digits * 6 * s - s;
    let pad_x = 3 * s;
    let pad_y = 2 * s;
    (text_w + pad_x * 2, 7 * s + pad_y * 2)
}

#[allow(clippy::too_many_arguments)]
fn draw_badge_scaled(
    bgra: &mut [u8],
    w: i32,
    h: i32,
    anchor_x: i32,
    anchor_y: i32,
    label: &str,
    bg: [u8; 4],
    border: [u8; 4],
    fg: [u8; 4],
    scale: i32,
) {
    let s = scale.max(1);
    let (bw, bh) = badge_dimensions(label, s);
    if bw == 0 || bh == 0 {
        return;
    }
    let pad_x = 3 * s;
    let pad_y = 2 * s;
    let border_t = s.min(2);
    let bx = anchor_x.clamp(border_t, (w - bw - border_t).max(0));
    let by = anchor_y.clamp(border_t, (h - bh - border_t).max(0));
    fill_rect(
        bgra,
        w,
        h,
        PixelRect {
            x: bx - border_t,
            y: by - border_t,
            w: bw + border_t * 2,
            h: bh + border_t * 2,
        },
        border,
    );
    fill_rect(
        bgra,
        w,
        h,
        PixelRect {
            x: bx,
            y: by,
            w: bw,
            h: bh,
        },
        bg,
    );
    draw_digits_scaled(bgra, w, h, bx + pad_x, by + pad_y, label, fg, s);
}

fn map_coord(val: i32, origin: i32, screen_span: u32, img_span: u32) -> i32 {
    if screen_span == 0 || img_span == 0 {
        return 0;
    }
    let rel = (val - origin) as i64;
    ((rel * img_span as i64) / screen_span as i64) as i32
}

/// Draw Set-of-Mark numbered bounding boxes (crisp 2x bitmap digits in high-contrast
/// dark pills with colored borders) and an optional 200px coordinate ruler directly
/// onto an in-memory BGRA image buffer.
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
    let dark_pill = [18, 18, 22, 255];
    let ruler_bg = [25, 25, 25, 255];
    let ruler_tick = [0, 230, 255, 255];

    if draw_ruler {
        let step = 200i32;
        let mut sx = step;
        while sx < screen_w as i32 {
            let ix = map_coord(origin_x + sx, origin_x, screen_w, img_w);
            fill_rect(
                bgra,
                iw,
                ih,
                PixelRect {
                    x: ix,
                    y: 0,
                    w: 2,
                    h: 12,
                },
                ruler_tick,
            );
            let label = (origin_x + sx).max(0).to_string();
            draw_badge_scaled(
                bgra,
                iw,
                ih,
                ix + 3,
                1,
                &label,
                ruler_bg,
                ruler_tick,
                white,
                1,
            );
            sx += step;
        }
        let mut sy = step;
        while sy < screen_h as i32 {
            let iy = map_coord(origin_y + sy, origin_y, screen_h, img_h);
            fill_rect(
                bgra,
                iw,
                ih,
                PixelRect {
                    x: 0,
                    y: iy,
                    w: 12,
                    h: 2,
                },
                ruler_tick,
            );
            let label = (origin_y + sy).max(0).to_string();
            draw_badge_scaled(
                bgra,
                iw,
                ih,
                2,
                iy + 3,
                &label,
                ruler_bg,
                ruler_tick,
                white,
                1,
            );
            sy += step;
        }
    }

    // Use crisp 2x digits (10x14px per digit) on HD/FHD screenshots (>= 1000px wide),
    // falling back to 1x on small synthetic buffers.
    let badge_scale = if img_w >= 1000 { 2 } else { 1 };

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
        let (_, pill_h) = badge_dimensions(&label, badge_scale);
        // Place pill just above the top-left corner when there is headroom so it
        // does not obscure the element's own text label (e.g. "To", "Add a subject", "Send").
        let badge_y = if y0 >= pill_h + 2 {
            y0 - pill_h - 2
        } else {
            y0
        };
        draw_badge_scaled(
            bgra,
            iw,
            ih,
            x0,
            badge_y,
            &label,
            dark_pill,
            color,
            white,
            badge_scale,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: u32, name: &str, role: &str, bounds: (i32, i32, i32, i32)) -> AccessibilityNode {
        AccessibilityNode {
            id,
            name: name.into(),
            role: role.into(),
            is_password: false,
            enabled: true,
            bounds,
        }
    }

    #[test]
    fn som_overlay_modifies_buffer_and_handles_out_of_bounds_rects() {
        let w = 640u32;
        let h = 360u32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let boxes = vec![
            SomBox {
                id: 1,
                x: 100,
                y: 80,
                w: 120,
                h: 40,
            },
            SomBox {
                id: 42,
                x: -50,
                y: -20,
                w: 80,
                h: 50,
            },
            SomBox {
                id: 99,
                x: 600,
                y: 340,
                w: 200,
                h: 100,
            },
            SomBox {
                id: 100,
                x: 5000,
                y: 5000,
                w: 100,
                h: 40,
            },
            SomBox {
                id: 101,
                x: 10,
                y: 10,
                w: 0,
                h: 10,
            },
        ];
        draw_som_overlay(&mut buf, w, h, w, h, 0, 0, &boxes, true);
        assert!(buf.iter().any(|&b| b != 0));
        let idx = (80 * w as usize + 100) * 4;
        assert_eq!(buf[idx + 3], 255);
    }

    #[test]
    fn crisp_2x_badge_renders_on_1920x1080_with_1to1_physical_mapping() {
        let w = 1920u32;
        let h = 1080u32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        // Element at physical (959, 307) on 125% DPI 1920x1080 display
        let boxes = vec![SomBox {
            id: 162,
            x: 900,
            y: 290,
            w: 118,
            h: 34,
        }];
        draw_som_overlay(&mut buf, w, h, w, h, 0, 0, &boxes, false);
        // Box top-left border must hit exact physical pixel (900, 290)
        let border_idx = (290 * w as usize + 900) * 4;
        assert_eq!(buf[border_idx + 3], 255);
        // 2x badge for 3 digits ("162"): width = (3*12 - 2) + 12 = 46, height = 14 + 8 = 22
        let (bw, bh) = badge_dimensions("162", 2);
        assert_eq!((bw, bh), (46, 22));
        // Badge is placed above y=290 at y = 290 - 22 - 2 = 266, so pixel (905, 270) is drawn
        let badge_idx = (270 * w as usize + 905) * 4;
        assert_eq!(buf[badge_idx + 3], 255);
    }

    #[test]
    fn ufo_prioritization_puts_main_content_inputs_and_buttons_ahead_of_browser_chrome() {
        let mut nodes = Vec::new();
        // Simulate 80 Edge browser tabs & toolbar buttons in top chrome (y < 120)
        for i in 1..=80u32 {
            nodes.push(mk(
                i,
                &format!("Edge Tab {i}"),
                "TabItem",
                ((i as i32) * 15, 20, 120, 32),
            ));
        }
        // Main-content Outlook compose fields (y >= 120) appearing AFTER the 80 chrome nodes
        nodes.push(mk(160, "To", "Edit", (650, 250, 500, 34)));
        nodes.push(mk(161, "Add a subject", "Edit", (650, 310, 500, 34)));
        nodes.push(mk(162, "", "Document", (650, 370, 700, 350)));
        nodes.push(mk(163, "Send", "Button", (650, 190, 90, 36)));

        let prioritized = select_prioritized_nodes(&nodes, 70);
        assert_eq!(prioritized.len(), 70);
        // First 3 MUST be the main-content Edit/Document compose fields!
        assert_eq!(prioritized[0].id, 160);
        assert_eq!(prioritized[1].id, 161);
        assert_eq!(prioritized[2].id, 162);
        // 4th MUST be the main-content Send button!
        assert_eq!(prioritized[3].id, 163);

        // And select_som_boxes must have strict 1:1 ID parity with select_prioritized_nodes
        let boxes = select_som_boxes(&nodes, 70);
        let box_ids: Vec<u32> = boxes.iter().map(|b| b.id).collect();
        let node_ids: Vec<u32> = prioritized.iter().map(|n| n.id).collect();
        assert_eq!(box_ids, node_ids);
    }

    #[test]
    fn select_som_boxes_filters_passwords_and_giant_wrappers() {
        let nodes = vec![
            mk(1, "Desktop", "Window", (0, 0, 1920, 1080)),
            AccessibilityNode {
                id: 2,
                name: "Password".into(),
                role: "Edit".into(),
                is_password: true,
                enabled: true,
                bounds: (100, 200, 200, 30),
            },
            mk(3, "Send", "Button", (500, 200, 80, 32)),
            mk(4, "Status", "Text", (10, 900, 100, 20)),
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
