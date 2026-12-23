//! Pure overlay scene model: semantic styles, numbered callouts, arrows,
//! rounded frames, and fade timing. Windows HUD drawing consumes this model.
//! Capture exclusion (`WDA_EXCLUDEFROMCAPTURE`) stays a window property.

use serde::{Deserialize, Serialize};

/// Semantic overlay colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayStyle {
    /// Reading / info — cyan.
    Info,
    /// Click / target — accent.
    Target,
    /// Typing — emerald.
    Typing,
    /// Confirm / warning — amber-red.
    Warning,
}

impl OverlayStyle {
    /// Premultiplied-friendly BGR COLORREF (`0x00BBGGRR`).
    pub fn colorref(self) -> u32 {
        match self {
            Self::Info => 0x00E8C84A,    // cyan-ish
            Self::Target => 0x0000A5FF,  // orange accent
            Self::Typing => 0x0000C878,  // emerald
            Self::Warning => 0x000040E0, // amber-red
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Info => (74, 200, 232),
            Self::Target => (255, 165, 0),
            Self::Typing => (120, 200, 0),
            Self::Warning => (224, 64, 0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverlayCmd {
    Frame {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        style: OverlayStyle,
    },
    Arrow {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        style: OverlayStyle,
    },
    Badge {
        x: i32,
        y: i32,
        n: u32,
        style: OverlayStyle,
    },
    Label {
        x: i32,
        y: i32,
        text: String,
        style: OverlayStyle,
    },
    Clear,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayScene {
    pub commands: Vec<OverlayCmd>,
    pub fade_in_ms: u32,
    pub hold_ms: u32,
    pub fade_out_ms: u32,
}

impl Default for OverlayScene {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            fade_in_ms: 120,
            hold_ms: 1_800,
            fade_out_ms: 280,
        }
    }
}

impl OverlayScene {
    pub fn push(&mut self, cmd: OverlayCmd) {
        if matches!(cmd, OverlayCmd::Clear) {
            self.commands.clear();
        } else {
            self.commands.push(cmd);
        }
    }

    /// Opacity in `0.0..=1.0` for a scene that started at `elapsed_ms`.
    pub fn opacity_at(&self, elapsed_ms: u32) -> f32 {
        let fade_in = self.fade_in_ms.max(1);
        let hold_end = fade_in.saturating_add(self.hold_ms);
        let fade_out_end = hold_end.saturating_add(self.fade_out_ms.max(1));
        if elapsed_ms < fade_in {
            elapsed_ms as f32 / fade_in as f32
        } else if elapsed_ms < hold_end {
            1.0
        } else if elapsed_ms < fade_out_end {
            1.0 - (elapsed_ms - hold_end) as f32 / self.fade_out_ms.max(1) as f32
        } else {
            0.0
        }
    }
}

/// Rounded-rect corner radius clamped to half the smaller side.
pub fn clamp_radius(w: i32, h: i32, radius: i32) -> i32 {
    let max = (w.abs().min(h.abs()) / 2).max(0);
    radius.clamp(0, max)
}

/// Axis-aligned bounds of an arrow, padded for the head.
pub fn arrow_bounds(x1: i32, y1: i32, x2: i32, y2: i32) -> (i32, i32, i32, i32) {
    let left = x1.min(x2) - 8;
    let top = y1.min(y2) - 8;
    let right = x1.max(x2) + 8;
    let bottom = y1.max(y2) + 8;
    (left, top, right - left, bottom - top)
}

/// Place a numbered badge just above-left of a target box.
pub fn badge_anchor(x: i32, y: i32) -> (i32, i32) {
    (x.saturating_sub(4), y.saturating_sub(18))
}

pub fn target_frame(x: i32, y: i32, w: i32, h: i32, n: u32) -> OverlayScene {
    let mut scene = OverlayScene::default();
    scene.push(OverlayCmd::Frame {
        x,
        y,
        w,
        h,
        radius: 8,
        style: OverlayStyle::Target,
    });
    let (bx, by) = badge_anchor(x, y);
    scene.push(OverlayCmd::Badge {
        x: bx,
        y: by,
        n,
        style: OverlayStyle::Target,
    });
    scene
}

pub fn confirm_frame(x: i32, y: i32, w: i32, h: i32, label: &str) -> OverlayScene {
    let mut scene = OverlayScene::default();
    scene.push(OverlayCmd::Frame {
        x,
        y,
        w,
        h,
        radius: 10,
        style: OverlayStyle::Warning,
    });
    scene.push(OverlayCmd::Label {
        x,
        y: y.saturating_sub(20),
        text: label.to_string(),
        style: OverlayStyle::Warning,
    });
    scene
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_have_distinct_colors() {
        assert_ne!(
            OverlayStyle::Info.colorref(),
            OverlayStyle::Target.colorref()
        );
        assert_ne!(
            OverlayStyle::Typing.colorref(),
            OverlayStyle::Warning.colorref()
        );
        assert_eq!(OverlayStyle::Info.rgb(), (74, 200, 232));
    }

    #[test]
    fn fade_timing_ramps_holds_and_clears() {
        let scene = OverlayScene::default();
        assert!(scene.opacity_at(0) < 0.1);
        assert!((scene.opacity_at(120) - 1.0).abs() < 1e-5);
        assert!((scene.opacity_at(1_000) - 1.0).abs() < 1e-5);
        assert!(scene.opacity_at(2_100) < 0.5);
        assert_eq!(scene.opacity_at(3_000), 0.0);
    }

    #[test]
    fn geometry_helpers_clamp_and_anchor() {
        assert_eq!(clamp_radius(10, 10, 40), 5);
        assert_eq!(clamp_radius(100, 40, 8), 8);
        let (x, y, w, h) = arrow_bounds(10, 20, 40, 5);
        assert!(w > 0 && h > 0);
        assert!(x <= 10 && y <= 5);
        assert_eq!(badge_anchor(50, 50), (46, 32));
        let scene = target_frame(10, 20, 80, 24, 3);
        assert_eq!(scene.commands.len(), 2);
        let warn = confirm_frame(0, 0, 40, 20, "Confirm delete");
        assert!(matches!(
            warn.commands[0],
            OverlayCmd::Frame {
                style: OverlayStyle::Warning,
                ..
            }
        ));
    }
}
