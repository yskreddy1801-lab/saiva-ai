use serde::{Deserialize, Serialize};

use crate::{CoreError, FieldValue, WindowObservation, WindowProbe};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
    /// Pixel size of `jpeg` after any downscale. Zero means "same as width/height".
    #[serde(default)]
    pub jpeg_width: u32,
    #[serde(default)]
    pub jpeg_height: u32,
    pub private_mode: bool,
    /// Foreground window state at capture time, used by action preflight.
    #[serde(default)]
    pub observation: Option<WindowObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessibilityNode {
    pub id: u32,
    pub name: String,
    pub role: String,
    pub is_password: bool,
    pub enabled: bool,
    pub bounds: (i32, i32, i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmDecision {
    ApprovedPhysical,
    Denied,
    Unavailable,
}

pub trait ScreenCapture: Send {
    fn capture(&mut self) -> Result<CapturedFrame, CoreError>;
    fn capture_annotated(
        &mut self,
        boxes: &[crate::SomBox],
        draw_ruler: bool,
    ) -> Result<CapturedFrame, CoreError> {
        let _ = (boxes, draw_ruler);
        self.capture()
    }
    fn set_private_target(&mut self, app: Option<String>) -> Result<(), CoreError>;
    /// Current foreground window state (`None` when unsupported).
    fn window_observation(&mut self) -> Option<WindowObservation> {
        None
    }
    /// Live state of a previously observed window and the window under `point`.
    fn probe_window(&mut self, hwnd: u64, point: Option<(i32, i32)>) -> Option<WindowProbe> {
        let _ = (hwnd, point);
        None
    }
}

pub trait AccessibilityTree: Send {
    fn refresh(&mut self) -> Result<Vec<AccessibilityNode>, CoreError>;
    fn node(&self, id: u32) -> Option<&AccessibilityNode>;
    fn cached_nodes(&self) -> &[AccessibilityNode] {
        &[]
    }
    fn press(&mut self, id: u32) -> Result<(), CoreError>;
    fn set_value(&mut self, id: u32, text: &str) -> Result<(), CoreError>;
    fn focus(&mut self, id: u32) -> Result<(), CoreError>;
    /// Best-effort value of element `id`, or of the focused element. Must never
    /// read a password field.
    fn read_value(&mut self, id: Option<u32>) -> Option<FieldValue> {
        let _ = id;
        None
    }
    /// Best-effort active foreground application/process name and window title.
    fn foreground_window(&mut self) -> (Option<String>, Option<String>) {
        (None, None)
    }
    /// Best-effort list of visible top-level application windows on screen
    /// in front-to-back Z-order with physical screen bounds (left,top)-(right,bottom).
    fn visible_windows(&mut self) -> Vec<String> {
        Vec::new()
    }
}

pub trait InputDriver: Send {
    fn move_pointer(&mut self, x: i32, y: i32) -> Result<(), CoreError>;
    fn click(
        &mut self,
        x: i32,
        y: i32,
        button: saiva_protocol::MouseButton,
        count: u8,
    ) -> Result<(), CoreError>;
    fn drag(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> Result<(), CoreError>;
    fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Result<(), CoreError>;
    fn type_text(&mut self, text: &str) -> Result<(), CoreError>;
    fn set_work_cancel(&mut self, cancel: crate::WorkCancel) {
        let _ = cancel;
    }
    fn work_cancelled(&self) -> bool {
        false
    }
    fn press_keys(&mut self, keys: &[String]) -> Result<(), CoreError>;
    fn hold_key(&mut self, key: &str) -> Result<(), CoreError>;
    fn release_key(&mut self, key: &str) -> Result<(), CoreError>;
    fn release_held(&mut self) -> Result<(), CoreError>;
    fn held_keys(&self) -> Vec<String>;
    fn pointer(&self) -> (i32, i32);
    /// Live OS cursor position if available (defaults to last tracked pointer).
    fn actual_pointer(&self) -> (i32, i32) {
        self.pointer()
    }
    /// Press and hold a mouse button at `(x, y)` (used for stepped animated drags).
    fn mouse_down(
        &mut self,
        x: i32,
        y: i32,
        _button: saiva_protocol::MouseButton,
    ) -> Result<(), CoreError> {
        self.move_pointer(x, y)
    }
    /// Release a held mouse button at `(x, y)` (used for stepped animated drags).
    fn mouse_up(
        &mut self,
        x: i32,
        y: i32,
        _button: saiva_protocol::MouseButton,
    ) -> Result<(), CoreError> {
        self.move_pointer(x, y)
    }
    fn open_target(&mut self, target: &str) -> Result<(), CoreError>;
    /// Open `url` in a specific browser. Must not fall back to the OS default handler.
    fn open_url_in_browser(&mut self, url: &str, browser: &str) -> Result<(), CoreError> {
        let _ = url;
        Err(crate::CoreError::Backend(crate::missing_browser_error(
            browser,
        )))
    }
    fn background_click(&mut self, x: i32, y: i32) -> Result<(), CoreError>;
}

pub trait TakeoverHooks: Send {
    fn poll(&mut self) -> Vec<crate::TakeoverEvent>;
    /// Returns `true` once when the global Listen/Stop hotkey has been pressed.
    fn poll_hotkey(&mut self) -> bool {
        false
    }
}

pub trait OverlayHud: Send {
    fn show_status(&mut self, text: &str) -> Result<(), CoreError>;
    fn show_pill(&mut self, pill: crate::HudPill) -> Result<(), CoreError> {
        self.show_status(pill.label())
    }
    fn show_target_cue(&mut self, cue: &crate::TargetCue) -> Result<(), CoreError> {
        let _ = cue;
        Ok(())
    }
    fn clear_target_cue(&mut self) -> Result<(), CoreError> {
        Ok(())
    }
    fn request_confirm(&mut self, summary: &str) -> Result<(), CoreError>;
    fn poll_confirm(&mut self) -> Option<(ConfirmDecision, saiva_protocol::Origin)>;
    fn poll_toggle(&mut self) -> bool {
        false
    }
    /// Emit a Skydive-style action visual effect on the capture-excluded overlay.
    fn show_action_fx(&mut self, _fx: &crate::ActionFx) -> Result<(), CoreError> {
        Ok(())
    }
    /// Returns `true` once when the user physically clicks the pill's Stop chip.
    fn poll_stop(&mut self) -> bool {
        false
    }
    fn set_work_cancel(&mut self, cancel: crate::WorkCancel) {
        let _ = cancel;
    }
    fn draw_guide(&mut self, shape: &saiva_protocol::GuideShape) -> Result<(), CoreError>;
    fn clear_guide(&mut self) -> Result<(), CoreError>;
    fn exclude_from_capture(&self) -> bool;
}

pub trait AudioEngine: Send {
    fn start_ptt(&mut self) -> Result<(), CoreError>;
    fn stop_ptt(&mut self) -> Result<Vec<i16>, CoreError>;
    fn play_pcm16(&mut self, samples: &[i16]) -> Result<(), CoreError>;
    fn interrupt_playback(&mut self) -> Result<(), CoreError>;
    fn sample_rate_hz(&self) -> u32 {
        24_000
    }
    fn start_listen(&mut self) -> Result<(), CoreError> {
        Ok(())
    }
    fn stop_listen(&mut self) -> Result<(), CoreError> {
        Ok(())
    }
    /// Drain newly captured 16 kHz mono PCM for VoiceGate.
    fn poll_capture_16k(&mut self) -> Vec<i16> {
        Vec::new()
    }
}

/// Local TTS. Windows uses SAPI / SpeechSynthesizer; tests use a fake.
pub trait SpeechSynth: Send {
    fn speak(&mut self, text: &str) -> Result<(), CoreError>;
    fn interrupt(&mut self) -> Result<(), CoreError>;
    fn is_speaking(&self) -> bool;
}

pub trait CredentialStore: Send {
    fn get(&self, name: &str) -> Result<Option<String>, CoreError>;
    fn set(&mut self, name: &str, secret: &str) -> Result<(), CoreError>;
    fn delete(&mut self, name: &str) -> Result<(), CoreError>;
}

/// Bundle of backends used by a session. Tests inject fakes; Windows injects
/// native implementations.
pub struct DesktopBackends {
    pub capture: Box<dyn ScreenCapture>,
    pub accessibility: Box<dyn AccessibilityTree>,
    pub input: Box<dyn InputDriver>,
    pub hooks: Box<dyn TakeoverHooks>,
    pub hud: Box<dyn OverlayHud>,
    pub audio: Box<dyn AudioEngine>,
    pub credentials: Box<dyn CredentialStore>,
    pub speech: Box<dyn SpeechSynth>,
}
