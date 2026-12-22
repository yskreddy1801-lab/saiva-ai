//! Observation state-binding: refuse to click or type when the desktop no
//! longer matches the screenshot the planner reasoned about.

use serde::{Deserialize, Serialize};

/// Window movement or resize (per edge, physical pixels) still treated as unchanged.
pub const BOUNDS_TOLERANCE_PX: i32 = 4;

/// Foreground window state recorded when a frame was captured. Bounds are
/// `(left, top, right, bottom)` in physical screen pixels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowObservation {
    pub hwnd: u64,
    pub bounds: (i32, i32, i32, i32),
    /// Visible top-level windows already above the foreground window at capture.
    pub covering: Vec<u64>,
    pub screen: (i32, i32),
}

/// Live state of the captured window, read right before acting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowProbe {
    pub exists: bool,
    pub visible: bool,
    pub minimized: bool,
    pub bounds: (i32, i32, i32, i32),
    pub foreground: u64,
    /// Top-level window under the click point, when one was given.
    pub window_at_point: Option<u64>,
    pub screen: (i32, i32),
}

/// Compare the capture-time observation with the live probe. `point` is the
/// click target; pass `None` for keyboard actions.
pub fn evaluate_preflight(
    observed: &WindowObservation,
    probe: &WindowProbe,
    point: Option<(i32, i32)>,
) -> Result<(), &'static str> {
    if !probe.exists || !probe.visible {
        return Err("window closed or hidden");
    }
    if probe.minimized {
        return Err("window minimized");
    }
    if probe.screen != observed.screen {
        return Err("screen size changed");
    }
    if probe.foreground != observed.hwnd {
        return Err("focus_changed");
    }
    let (al, at, ar, ab) = observed.bounds;
    let (bl, bt, br, bb) = probe.bounds;
    if [al - bl, at - bt, ar - br, ab - bb]
        .iter()
        .any(|d| d.abs() > BOUNDS_TOLERANCE_PX)
    {
        return Err("window moved or resized");
    }
    // Clicks outside the foreground window (taskbar, another app) are allowed.
    if let Some((x, y)) = point {
        let inside = x >= al && x < ar && y >= at && y < ab;
        if let Some(hit) = probe.window_at_point {
            if inside && hit != observed.hwnd && !observed.covering.contains(&hit) {
                return Err("click target occluded by another window");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed() -> WindowObservation {
        WindowObservation {
            hwnd: 10,
            bounds: (100, 100, 900, 700),
            covering: vec![77],
            screen: (1920, 1080),
        }
    }

    fn probe() -> WindowProbe {
        WindowProbe {
            exists: true,
            visible: true,
            minimized: false,
            bounds: (100, 100, 900, 700),
            foreground: 10,
            window_at_point: Some(10),
            screen: (1920, 1080),
        }
    }

    #[test]
    fn unchanged_window_allows_click_and_typing() {
        assert_eq!(evaluate_preflight(&observed(), &probe(), Some((200, 200))), Ok(()));
        assert_eq!(evaluate_preflight(&observed(), &probe(), None), Ok(()));
    }

    #[test]
    fn small_jitter_is_tolerated_but_a_move_is_rejected() {
        let mut p = probe();
        p.bounds = (104, 100, 904, 700);
        assert!(evaluate_preflight(&observed(), &p, None).is_ok());
        p.bounds = (105, 100, 905, 700);
        assert_eq!(evaluate_preflight(&observed(), &p, None), Err("window moved or resized"));
    }

    #[test]
    fn new_window_over_the_target_is_occlusion() {
        let mut p = probe();
        p.window_at_point = Some(99);
        assert_eq!(
            evaluate_preflight(&observed(), &p, Some((200, 200))),
            Err("click target occluded by another window")
        );
        // A window that was already on top at capture time is what the model saw.
        p.window_at_point = Some(77);
        assert!(evaluate_preflight(&observed(), &p, Some((200, 200))).is_ok());
    }

    #[test]
    fn clicks_outside_the_foreground_window_are_allowed() {
        let mut p = probe();
        p.window_at_point = Some(55);
        assert!(evaluate_preflight(&observed(), &p, Some((500, 1060))).is_ok());
    }

    #[test]
    fn focus_change_minimize_and_close_are_rejected() {
        let mut p = probe();
        p.foreground = 42;
        assert_eq!(evaluate_preflight(&observed(), &p, None), Err("focus_changed"));
        p = probe();
        p.minimized = true;
        assert!(evaluate_preflight(&observed(), &p, None).is_err());
        p = probe();
        p.exists = false;
        assert!(evaluate_preflight(&observed(), &p, None).is_err());
    }
}
