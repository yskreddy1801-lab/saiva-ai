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
    /// The click point is currently on a Windows taskbar.
    pub point_on_taskbar: bool,
    pub screen: (i32, i32),
}

/// What an action is aimed at, which decides how much of the observation must
/// still hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightTarget {
    /// Typing and window-scoped key presses go to the captured window.
    Keys,
    /// An accessibility element of the captured window, by its center.
    Element(i32, i32),
    /// A raw screen coordinate, which may be on the taskbar or another window.
    Pointer(i32, i32),
}

impl PreflightTarget {
    pub fn point(self) -> Option<(i32, i32)> {
        match self {
            Self::Keys => None,
            Self::Element(x, y) | Self::Pointer(x, y) => Some((x, y)),
        }
    }
}

/// Shortcuts that Windows itself handles, whichever window has focus.
pub fn is_global_hotkey(keys: &[String]) -> bool {
    let (mut win, mut ctrl, mut alt, mut shift) = (false, false, false, false);
    let mut others = Vec::new();
    for key in keys {
        match key.trim().to_ascii_lowercase().as_str() {
            "win" | "lwin" | "rwin" | "windows" | "super" | "meta" | "cmd" | "command" => {
                win = true
            }
            "ctrl" | "control" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "esc" => others.push("escape".to_string()),
            "del" => others.push("delete".to_string()),
            other => others.push(other.to_string()),
        }
    }
    if win {
        return true;
    }
    let [key] = others.as_slice() else {
        return false;
    };
    match key.as_str() {
        // alt+tab, alt+shift+tab, ctrl+alt+tab
        "tab" => alt,
        // ctrl+esc, alt+esc, ctrl+shift+esc
        "escape" => ctrl || (alt && !shift),
        "delete" => ctrl && alt,
        _ => false,
    }
}

/// Compare the capture-time observation with the live probe.
pub fn evaluate_preflight(
    observed: &WindowObservation,
    probe: &WindowProbe,
    target: PreflightTarget,
) -> Result<(), &'static str> {
    let (al, at, ar, ab) = observed.bounds;
    let inside = |x: i32, y: i32| x >= al && x < ar && y >= at && y < ab;
    // A click on the taskbar or outside the captured window does not depend on
    // that window: a search box or popup may have closed since the capture.
    if let PreflightTarget::Pointer(x, y) = target {
        if probe.point_on_taskbar || !inside(x, y) {
            return if probe.screen == observed.screen {
                Ok(())
            } else {
                Err("screen size changed")
            };
        }
    }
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
    let (bl, bt, br, bb) = probe.bounds;
    if [al - bl, at - bt, ar - br, ab - bb]
        .iter()
        .any(|d| d.abs() > BOUNDS_TOLERANCE_PX)
    {
        return Err("window moved or resized");
    }
    if let Some((x, y)) = target.point() {
        if let Some(hit) = probe.window_at_point {
            if inside(x, y) && hit != observed.hwnd && !observed.covering.contains(&hit) {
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
            point_on_taskbar: false,
            screen: (1920, 1080),
        }
    }

    const INSIDE: PreflightTarget = PreflightTarget::Pointer(200, 200);
    const KEYS: PreflightTarget = PreflightTarget::Keys;

    fn chord(spec: &str) -> Vec<String> {
        spec.split('+').map(str::to_string).collect()
    }

    #[test]
    fn global_hotkeys_are_recognised() {
        for spec in [
            "win",
            "win+s",
            "win+r",
            "super+e",
            "alt+tab",
            "alt+shift+tab",
            "ctrl+alt+tab",
            "ctrl+esc",
            "alt+escape",
            "ctrl+shift+esc",
            "ctrl+alt+del",
            "ctrl+alt+delete",
        ] {
            assert!(is_global_hotkey(&chord(spec)), "{spec}");
        }
        for spec in [
            "enter",
            "tab",
            "shift+tab",
            "ctrl+tab",
            "escape",
            "ctrl+s",
            "alt+f4",
            "delete",
            "ctrl+delete",
            "ctrl+l",
        ] {
            assert!(!is_global_hotkey(&chord(spec)), "{spec}");
        }
    }

    #[test]
    fn taskbar_and_outside_clicks_survive_a_closed_or_unfocused_window() {
        let mut p = probe();
        p.exists = false;
        p.visible = false;
        p.foreground = 42;
        p.window_at_point = Some(55);
        let outside = PreflightTarget::Pointer(500, 1060);
        assert_eq!(evaluate_preflight(&observed(), &p, outside), Ok(()));
        assert!(evaluate_preflight(&observed(), &p, INSIDE).is_err());
        assert!(evaluate_preflight(&observed(), &p, KEYS).is_err());
        assert!(evaluate_preflight(&observed(), &p, PreflightTarget::Element(500, 1060)).is_err());
        // The captured window claimed the whole screen, taskbar included.
        p.point_on_taskbar = true;
        assert_eq!(evaluate_preflight(&observed(), &p, INSIDE), Ok(()));
        p.screen = (1280, 720);
        assert_eq!(
            evaluate_preflight(&observed(), &p, outside),
            Err("screen size changed")
        );
    }

    #[test]
    fn unchanged_window_allows_click_and_typing() {
        assert_eq!(evaluate_preflight(&observed(), &probe(), INSIDE), Ok(()));
        assert_eq!(evaluate_preflight(&observed(), &probe(), KEYS), Ok(()));
    }

    #[test]
    fn small_jitter_is_tolerated_but_a_move_is_rejected() {
        let mut p = probe();
        p.bounds = (104, 100, 904, 700);
        assert!(evaluate_preflight(&observed(), &p, KEYS).is_ok());
        p.bounds = (105, 100, 905, 700);
        assert_eq!(
            evaluate_preflight(&observed(), &p, KEYS),
            Err("window moved or resized")
        );
    }

    #[test]
    fn new_window_over_the_target_is_occlusion() {
        let mut p = probe();
        p.window_at_point = Some(99);
        assert_eq!(
            evaluate_preflight(&observed(), &p, INSIDE),
            Err("click target occluded by another window")
        );
        // A window that was already on top at capture time is what the model saw.
        p.window_at_point = Some(77);
        assert!(evaluate_preflight(&observed(), &p, INSIDE).is_ok());
    }

    #[test]
    fn clicks_outside_the_foreground_window_are_allowed() {
        let mut p = probe();
        p.window_at_point = Some(55);
        assert!(evaluate_preflight(&observed(), &p, PreflightTarget::Pointer(500, 1060)).is_ok());
    }

    #[test]
    fn focus_change_minimize_and_close_are_rejected() {
        let mut p = probe();
        p.foreground = 42;
        assert_eq!(
            evaluate_preflight(&observed(), &p, KEYS),
            Err("focus_changed")
        );
        p = probe();
        p.minimized = true;
        assert!(evaluate_preflight(&observed(), &p, KEYS).is_err());
        p = probe();
        p.exists = false;
        assert!(evaluate_preflight(&observed(), &p, KEYS).is_err());
    }
}
