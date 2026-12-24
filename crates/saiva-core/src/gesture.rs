//! Skydive-style visual controls, smooth mouse gestures, and hotkey config.
//!
//! Smooth eased pointer motion is **on** by default (`SAIVA_GESTURES=0` opts
//! out to instant). Visual HUD effects stay opt-in. A conflict-safe global
//! hotkey (`ctrl+alt+space`) opens the quick-prompt popup unless disabled.

use serde::{Deserialize, Serialize};

/// Pointer glide speed when `SAIVA_GESTURES=1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseSpeed {
    Slow,
    #[default]
    Normal,
    Fast,
}

impl MouseSpeed {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "slow" => Self::Slow,
            "fast" => Self::Fast,
            _ => Self::Normal,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Slow => "slow",
            Self::Normal => "normal",
            Self::Fast => "fast",
        }
    }

    /// Target glide duration in milliseconds.
    pub fn glide_duration_ms(self) -> u64 {
        match self {
            Self::Slow => 420,
            Self::Normal => 220,
            Self::Fast => 90,
        }
    }

    /// Number of interpolated pointer steps for a glide or drag.
    pub fn steps(self) -> usize {
        match self {
            Self::Slow => 28,
            Self::Normal => 16,
            Self::Fast => 8,
        }
    }
}

/// Runtime feature flags for visual controls and smooth gestures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureConfig {
    /// `SAIVA_VISUAL_CONTROLS=1` (default OFF).
    pub visual_controls: bool,
    /// Smooth eased pointer motion. Default ON; `SAIVA_GESTURES=0` opts out.
    pub gestures: bool,
    /// `SAIVA_MOUSE_SPEED=slow|normal|fast` (default `normal`).
    pub mouse_speed: MouseSpeed,
    /// `SAIVA_PARK_POINTER=1` (default OFF).
    pub park_pointer: bool,
    /// Global quick-prompt hotkey. Default `ctrl+alt+space`; `off` / `none` disables.
    pub hotkey: Option<String>,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            visual_controls: false,
            // Session::new stays instant so unit tests that do not opt in keep
            // the historical direct-drag path. Production uses `from_env()`.
            gestures: false,
            mouse_speed: MouseSpeed::Normal,
            park_pointer: false,
            hotkey: None,
        }
    }
}

impl GestureConfig {
    /// Production defaults: eased mouse on, quick-prompt hotkey registered.
    pub fn production_defaults() -> Self {
        Self {
            visual_controls: false,
            gestures: true,
            mouse_speed: MouseSpeed::Normal,
            park_pointer: false,
            hotkey: Some("ctrl+alt+space".into()),
        }
    }

    pub fn from_env() -> Self {
        let visual_controls = env_flag("SAIVA_VISUAL_CONTROLS");
        let gestures = match std::env::var("SAIVA_GESTURES") {
            Ok(v) => env_flag_value(&v),
            Err(_) => true,
        };
        let mouse_speed = std::env::var("SAIVA_MOUSE_SPEED")
            .map(|v| MouseSpeed::parse(&v))
            .unwrap_or_default();
        let park_pointer = env_flag("SAIVA_PARK_POINTER");
        let hotkey = match std::env::var("SAIVA_HOTKEY") {
            Ok(v) => {
                let trimmed = v.trim().to_string();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("off")
                    || trimmed.eq_ignore_ascii_case("none")
                {
                    None
                } else {
                    Some(trimmed)
                }
            }
            Err(_) => Some("ctrl+alt+space".to_string()),
        };
        Self {
            visual_controls,
            gestures,
            mouse_speed,
            park_pointer,
            hotkey,
        }
    }
}

/// Result of attempting to register a global hotkey. Failure is non-fatal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRegisterResult {
    Registered { spec: String },
    Disabled,
    Conflict { spec: String },
    Invalid { spec: String },
}

pub fn classify_hotkey_registration(spec: Option<&str>, registered: bool) -> HotkeyRegisterResult {
    let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return HotkeyRegisterResult::Disabled;
    };
    if parse_hotkey_spec(spec).is_none() {
        return HotkeyRegisterResult::Invalid {
            spec: spec.to_string(),
        };
    }
    if registered {
        HotkeyRegisterResult::Registered {
            spec: spec.to_string(),
        }
    } else {
        HotkeyRegisterResult::Conflict {
            spec: spec.to_string(),
        }
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| env_flag_value(&v))
        .unwrap_or(false)
}

fn env_flag_value(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Cubic ease-out curve: fast start, smooth deceleration into the target.
pub fn ease_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Generate `steps` eased screen coordinates from `from` to `to`.
/// Always ends at the exact target `to`.
pub fn interpolate_path(from: (i32, i32), to: (i32, i32), steps: usize) -> Vec<(i32, i32)> {
    if from == to || steps <= 1 {
        return vec![to];
    }
    let dx = f64::from(to.0 - from.0);
    let dy = f64::from(to.1 - from.1);
    let mut out = Vec::with_capacity(steps);
    for i in 1..=steps {
        if i == steps {
            out.push(to);
        } else {
            let e = ease_out_cubic(i as f64 / steps as f64);
            let x = (f64::from(from.0) + dx * e).round() as i32;
            let y = (f64::from(from.1) + dy * e).round() as i32;
            out.push((x, y));
        }
    }
    out
}

/// Split a total signed scroll delta into smaller step increments whose sum
/// equals `total`, for smooth multi-step scroll swipes.
pub fn smooth_scroll_steps(total: i32, max_chunks: usize) -> Vec<i32> {
    if total == 0 {
        return Vec::new();
    }
    let sign = if total > 0 { 1 } else { -1 };
    let abs = total.unsigned_abs() as usize;
    let chunks = abs.min(max_chunks.max(1));
    let base = abs / chunks;
    let rem = abs % chunks;
    let mut out = Vec::with_capacity(chunks);
    for i in 0..chunks {
        let mag = base + usize::from(i < rem);
        out.push(sign * (mag as i32));
    }
    out
}

/// Win32 modifier bitmask constants matching `RegisterHotKey`.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Parse a hotkey spec such as `"ctrl+alt+space"` or `"ctrl+shift+s"` into
/// `(win32_modifiers, virtual_key_code)`. Returns `None` for `"off"` or invalid specs.
pub fn parse_hotkey_spec(spec: &str) -> Option<(u32, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return None;
    }
    let mut mods: u32 = MOD_NOREPEAT;
    let mut vk: Option<u32> = None;
    for raw in trimmed.split('+') {
        let tok = raw.trim().to_ascii_lowercase();
        if tok.is_empty() {
            continue;
        }
        match tok.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" => mods |= MOD_WIN,
            "space" => vk = Some(0x20),
            "enter" | "return" => vk = Some(0x0D),
            "tab" => vk = Some(0x09),
            "esc" | "escape" => vk = Some(0x1B),
            "f1" => vk = Some(0x70),
            "f2" => vk = Some(0x71),
            "f3" => vk = Some(0x72),
            "f4" => vk = Some(0x73),
            "f5" => vk = Some(0x74),
            "f6" => vk = Some(0x75),
            "f7" => vk = Some(0x76),
            "f8" => vk = Some(0x77),
            "f9" => vk = Some(0x78),
            "f10" => vk = Some(0x79),
            "f11" => vk = Some(0x7A),
            "f12" => vk = Some(0x7B),
            other if other.len() == 1 => {
                let ch = other.chars().next().unwrap().to_ascii_uppercase();
                if ch.is_ascii_alphanumeric() {
                    vk = Some(ch as u32);
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    // Require at least one modifier key + a non-modifier virtual key so global
    // hotkeys never hijack ordinary typing.
    let key = vk?;
    if (mods & (MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN)) == 0 {
        return None;
    }
    Some((mods, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_speed_parsing_and_timings() {
        assert_eq!(MouseSpeed::parse("slow"), MouseSpeed::Slow);
        assert_eq!(MouseSpeed::parse("FAST"), MouseSpeed::Fast);
        assert_eq!(MouseSpeed::parse("normal"), MouseSpeed::Normal);
        assert_eq!(MouseSpeed::parse("unknown"), MouseSpeed::Normal);
        assert_eq!(MouseSpeed::Slow.glide_duration_ms(), 420);
        assert_eq!(MouseSpeed::Normal.glide_duration_ms(), 220);
        assert_eq!(MouseSpeed::Fast.glide_duration_ms(), 90);
        assert_eq!(MouseSpeed::Slow.as_str(), "slow");
        assert_eq!(MouseSpeed::Normal.as_str(), "normal");
        assert_eq!(MouseSpeed::Fast.as_str(), "fast");
    }

    #[test]
    fn ease_out_cubic_is_monotonic_and_bounded() {
        assert!((ease_out_cubic(0.0) - 0.0).abs() < 1e-9);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < 1e-9);
        let mid = ease_out_cubic(0.5);
        assert!(
            mid > 0.5 && mid < 1.0,
            "ease-out should front-load motion: {mid}"
        );
        assert!(ease_out_cubic(0.25) < ease_out_cubic(0.75));
    }

    #[test]
    fn interpolate_path_hits_exact_destination() {
        let pts = interpolate_path((100, 100), (500, 300), 16);
        assert_eq!(pts.len(), 16);
        assert_eq!(*pts.last().unwrap(), (500, 300));
        // Monotonically non-decreasing along x and y.
        for pair in pts.windows(2) {
            assert!(pair[1].0 >= pair[0].0);
            assert!(pair[1].1 >= pair[0].1);
        }
        // Zero-distance collapses to single target point.
        assert_eq!(interpolate_path((42, 42), (42, 42), 16), vec![(42, 42)]);
    }

    #[test]
    fn smooth_scroll_steps_preserves_signed_sum() {
        let down = smooth_scroll_steps(-7, 4);
        assert_eq!(down.len(), 4);
        assert_eq!(down.iter().sum::<i32>(), -7);
        assert!(down.iter().all(|&d| d < 0));

        let up = smooth_scroll_steps(3, 6);
        assert_eq!(up.len(), 3);
        assert_eq!(up.iter().sum::<i32>(), 3);
        assert!(smooth_scroll_steps(0, 4).is_empty());
    }

    #[test]
    fn parse_hotkey_spec_handles_valid_and_disabled() {
        assert_eq!(
            parse_hotkey_spec("ctrl+alt+space"),
            Some((MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x20))
        );
        assert_eq!(
            parse_hotkey_spec("Ctrl+Shift+S"),
            Some((MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, b'S' as u32))
        );
        assert_eq!(parse_hotkey_spec("off"), None);
        assert_eq!(parse_hotkey_spec("space"), None); // no modifier
        assert_eq!(parse_hotkey_spec("ctrl+alt"), None); // no key
    }

    #[test]
    fn default_gesture_config_has_all_flags_off() {
        let cfg = GestureConfig::default();
        assert!(!cfg.visual_controls);
        assert!(!cfg.gestures);
        assert!(!cfg.park_pointer);
        assert_eq!(cfg.mouse_speed, MouseSpeed::Normal);
        assert_eq!(cfg.hotkey, None);
    }

    #[test]
    fn production_defaults_enable_easing_and_hotkey() {
        let cfg = GestureConfig::production_defaults();
        assert!(cfg.gestures);
        assert_eq!(cfg.hotkey.as_deref(), Some("ctrl+alt+space"));
        assert_eq!(
            classify_hotkey_registration(cfg.hotkey.as_deref(), true),
            HotkeyRegisterResult::Registered {
                spec: "ctrl+alt+space".into()
            }
        );
        assert_eq!(
            classify_hotkey_registration(Some("ctrl+alt+space"), false),
            HotkeyRegisterResult::Conflict {
                spec: "ctrl+alt+space".into()
            }
        );
        assert_eq!(
            classify_hotkey_registration(Some("off"), false),
            HotkeyRegisterResult::Invalid { spec: "off".into() }
        );
        assert_eq!(
            classify_hotkey_registration(None, false),
            HotkeyRegisterResult::Disabled
        );
    }
}
