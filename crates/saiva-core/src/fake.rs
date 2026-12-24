use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use saiva_protocol::{GuideShape, MouseButton, Origin};

use crate::error::CoreError;
use crate::takeover::TakeoverEvent;
use crate::traits::{
    AccessibilityNode, AccessibilityTree, AudioEngine, CapturedFrame, ConfirmDecision,
    CredentialStore, DesktopBackends, InputDriver, OverlayHud, ScreenCapture, SpeechSynth,
    TakeoverHooks,
};

#[derive(Debug, Clone, Default)]
pub struct FakeCapture {
    pub private_target: Option<String>,
    pub fail_private: bool,
    /// Shared so tests can change the "live desktop" after boxing.
    pub window: Arc<Mutex<Option<(crate::WindowObservation, crate::WindowProbe)>>>,
}

impl ScreenCapture for FakeCapture {
    fn capture(&mut self) -> Result<CapturedFrame, CoreError> {
        if self.private_target.is_some() && self.fail_private {
            return Err(CoreError::PrivateFailedClosed(
                "target window missing".into(),
            ));
        }
        Ok(CapturedFrame {
            width: 64,
            height: 48,
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
            jpeg_width: 64,
            jpeg_height: 48,
            private_mode: self.private_target.is_some(),
            observation: self.window.lock().unwrap().as_ref().map(|w| w.0.clone()),
        })
    }

    fn set_private_target(&mut self, app: Option<String>) -> Result<(), CoreError> {
        self.private_target = app;
        Ok(())
    }

    fn window_observation(&mut self) -> Option<crate::WindowObservation> {
        let guard = self.window.lock().unwrap();
        guard.as_ref().map(|(obs, probe)| crate::WindowObservation {
            hwnd: probe.foreground,
            bounds: probe.bounds,
            ..obs.clone()
        })
    }

    fn probe_window(
        &mut self,
        _hwnd: u64,
        _point: Option<(i32, i32)>,
    ) -> Option<crate::WindowProbe> {
        self.window.lock().unwrap().as_ref().map(|w| w.1.clone())
    }
}

#[derive(Debug, Clone)]
pub struct FakeAccessibility {
    pub nodes: Vec<AccessibilityNode>,
    pub actions: Arc<Mutex<Vec<String>>>,
    pub foreground_app: Option<String>,
    pub foreground_title: Option<String>,
    pub field_value: Option<crate::FieldValue>,
}

impl Default for FakeAccessibility {
    fn default() -> Self {
        Self {
            nodes: vec![
                AccessibilityNode {
                    id: 1,
                    name: "OK".into(),
                    role: "button".into(),
                    is_password: false,
                    enabled: true,
                    bounds: (10, 10, 40, 20),
                },
                AccessibilityNode {
                    id: 2,
                    name: "Password".into(),
                    role: "edit".into(),
                    is_password: true,
                    enabled: true,
                    bounds: (10, 40, 80, 20),
                },
                AccessibilityNode {
                    id: 3,
                    name: "Delete".into(),
                    role: "button".into(),
                    is_password: false,
                    enabled: true,
                    bounds: (60, 10, 40, 20),
                },
            ],
            actions: Arc::new(Mutex::new(Vec::new())),
            foreground_app: None,
            foreground_title: None,
            field_value: None,
        }
    }
}

impl AccessibilityTree for FakeAccessibility {
    fn refresh(&mut self) -> Result<Vec<AccessibilityNode>, CoreError> {
        Ok(self
            .nodes
            .iter()
            .filter(|n| !n.is_password)
            .cloned()
            .collect())
    }

    fn node(&self, id: u32) -> Option<&AccessibilityNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    fn cached_nodes(&self) -> &[AccessibilityNode] {
        &self.nodes
    }

    fn press(&mut self, id: u32) -> Result<(), CoreError> {
        let node = self
            .node(id)
            .cloned()
            .ok_or(CoreError::MissingElement(id))?;
        if node.is_password {
            return Err(CoreError::PasswordExcluded);
        }
        self.actions.lock().unwrap().push(format!("press #{id}"));
        Ok(())
    }

    fn set_value(&mut self, id: u32, text: &str) -> Result<(), CoreError> {
        let node = self
            .node(id)
            .cloned()
            .ok_or(CoreError::MissingElement(id))?;
        if node.is_password {
            return Err(CoreError::PasswordExcluded);
        }
        self.actions
            .lock()
            .unwrap()
            .push(format!("type #{id} {text}"));
        Ok(())
    }

    fn focus(&mut self, id: u32) -> Result<(), CoreError> {
        if self.node(id).is_none() {
            return Err(CoreError::MissingElement(id));
        }
        self.actions.lock().unwrap().push(format!("focus #{id}"));
        Ok(())
    }

    fn read_value(&mut self, _id: Option<u32>) -> Option<crate::FieldValue> {
        self.field_value.clone()
    }

    fn foreground_window(&mut self) -> (Option<String>, Option<String>) {
        (self.foreground_app.clone(), self.foreground_title.clone())
    }
}

#[derive(Debug, Clone, Default)]
pub struct FakeInput {
    pub log: Arc<Mutex<Vec<String>>>,
    pub held: Vec<String>,
    pub pointer: (i32, i32),
    pub typed_delay_ms: u64,
    pub cancel: crate::WorkCancel,
}

impl FakeInput {
    fn push(&self, s: impl Into<String>) {
        self.log.lock().unwrap().push(s.into());
    }
}

impl InputDriver for FakeInput {
    fn move_pointer(&mut self, x: i32, y: i32) -> Result<(), CoreError> {
        self.pointer = (x, y);
        self.push(format!("move {x} {y}"));
        Ok(())
    }

    fn click(&mut self, x: i32, y: i32, button: MouseButton, count: u8) -> Result<(), CoreError> {
        self.pointer = (x, y);
        self.push(format!("click {x} {y} {button:?} x{count}"));
        Ok(())
    }

    fn drag(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) -> Result<(), CoreError> {
        self.push(format!("drag {x1} {y1} {x2} {y2}"));
        Ok(())
    }

    fn scroll(&mut self, x: i32, y: i32, dx: i32, dy: i32) -> Result<(), CoreError> {
        self.push(format!("scroll {x} {y} {dx} {dy}"));
        Ok(())
    }

    fn set_work_cancel(&mut self, cancel: crate::WorkCancel) {
        self.cancel = cancel;
    }

    fn work_cancelled(&self) -> bool {
        self.cancel.is_requested()
    }

    fn type_text(&mut self, text: &str) -> Result<(), CoreError> {
        let mut typed = String::new();
        for ch in text.chars() {
            if self.cancel.is_requested() {
                if !typed.is_empty() {
                    self.push(format!("type {typed}"));
                }
                return Err(CoreError::Stopped);
            }
            typed.push(ch);
            if self.typed_delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.typed_delay_ms));
            }
        }
        self.push(format!("type {text}"));
        Ok(())
    }

    fn press_keys(&mut self, keys: &[String]) -> Result<(), CoreError> {
        self.push(format!("press {}", keys.join("+")));
        Ok(())
    }

    fn hold_key(&mut self, key: &str) -> Result<(), CoreError> {
        if !self.held.iter().any(|k| k == key) {
            self.held.push(key.to_string());
        }
        self.push(format!("hold {key}"));
        Ok(())
    }

    fn release_key(&mut self, key: &str) -> Result<(), CoreError> {
        self.held.retain(|k| k != key);
        self.push(format!("release {key}"));
        Ok(())
    }

    fn release_held(&mut self) -> Result<(), CoreError> {
        let held = std::mem::take(&mut self.held);
        for key in held {
            self.push(format!("release {key}"));
        }
        Ok(())
    }

    fn held_keys(&self) -> Vec<String> {
        self.held.clone()
    }

    fn pointer(&self) -> (i32, i32) {
        self.pointer
    }

    fn mouse_down(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), CoreError> {
        self.pointer = (x, y);
        self.push(format!("mouse_down {x} {y} {button:?}"));
        Ok(())
    }

    fn mouse_up(&mut self, x: i32, y: i32, button: MouseButton) -> Result<(), CoreError> {
        self.pointer = (x, y);
        self.push(format!("mouse_up {x} {y} {button:?}"));
        Ok(())
    }

    fn open_target(&mut self, target: &str) -> Result<(), CoreError> {
        self.push(format!("open {target}"));
        Ok(())
    }

    fn open_url_in_browser(&mut self, url: &str, browser: &str) -> Result<(), CoreError> {
        self.push(format!("open {url} in {browser}"));
        Ok(())
    }

    fn background_click(&mut self, x: i32, y: i32) -> Result<(), CoreError> {
        self.push(format!("background_click {x} {y}"));
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct FakeTakeover {
    pub queue: Vec<TakeoverEvent>,
    pub hotkey_triggered: bool,
}

impl TakeoverHooks for FakeTakeover {
    fn poll(&mut self) -> Vec<TakeoverEvent> {
        std::mem::take(&mut self.queue)
    }

    fn poll_hotkey(&mut self) -> bool {
        std::mem::take(&mut self.hotkey_triggered)
    }
}

#[derive(Debug, Clone, Default)]
pub struct FakeHud {
    pub inner: Arc<Mutex<FakeHudInner>>,
}

#[derive(Debug, Default)]
pub struct FakeHudInner {
    pub status: String,
    pub pending: Option<String>,
    pub decision: Option<(ConfirmDecision, Origin)>,
    pub drawings: Vec<GuideShape>,
    pub pill: String,
    pub cue: Option<(i32, i32, String)>,
    pub fx: Vec<crate::ActionFx>,
    pub stop_requested: bool,
    pub toggle_requested: bool,
    pub cancel: crate::WorkCancel,
}

impl FakeHud {
    pub fn approve_physical(&self) {
        self.inner.lock().unwrap().decision =
            Some((ConfirmDecision::ApprovedPhysical, Origin::LocalPhysical));
    }

    pub fn approve_as(&self, origin: Origin) {
        self.inner.lock().unwrap().decision = Some((ConfirmDecision::ApprovedPhysical, origin));
    }

    pub fn deny_physical(&self) {
        self.inner.lock().unwrap().decision =
            Some((ConfirmDecision::Denied, Origin::LocalPhysical));
    }

    pub fn request_stop(&self) {
        self.inner.lock().unwrap().stop_requested = true;
    }

    pub fn request_toggle(&self) {
        self.inner.lock().unwrap().toggle_requested = true;
    }
}

impl OverlayHud for FakeHud {
    fn show_status(&mut self, text: &str) -> Result<(), CoreError> {
        self.inner.lock().unwrap().status = text.to_string();
        Ok(())
    }

    fn show_pill(&mut self, pill: crate::HudPill) -> Result<(), CoreError> {
        let mut inner = self.inner.lock().unwrap();
        inner.pill = pill.label().to_string();
        inner.status = pill.label().to_string();
        Ok(())
    }

    fn show_target_cue(&mut self, cue: &crate::TargetCue) -> Result<(), CoreError> {
        self.inner.lock().unwrap().cue = Some((cue.x, cue.y, cue.label.clone()));
        Ok(())
    }

    fn clear_target_cue(&mut self) -> Result<(), CoreError> {
        self.inner.lock().unwrap().cue = None;
        Ok(())
    }

    fn request_confirm(&mut self, summary: &str) -> Result<(), CoreError> {
        self.inner.lock().unwrap().pending = Some(summary.to_string());
        Ok(())
    }

    fn poll_confirm(&mut self) -> Option<(ConfirmDecision, Origin)> {
        self.inner.lock().unwrap().decision.take()
    }

    fn poll_toggle(&mut self) -> bool {
        std::mem::take(&mut self.inner.lock().unwrap().toggle_requested)
    }

    fn draw_guide(&mut self, shape: &GuideShape) -> Result<(), CoreError> {
        self.inner.lock().unwrap().drawings.push(shape.clone());
        Ok(())
    }

    fn clear_guide(&mut self) -> Result<(), CoreError> {
        self.inner.lock().unwrap().drawings.clear();
        Ok(())
    }

    fn show_action_fx(&mut self, fx: &crate::ActionFx) -> Result<(), CoreError> {
        self.inner.lock().unwrap().fx.push(fx.clone());
        Ok(())
    }

    fn poll_stop(&mut self) -> bool {
        std::mem::take(&mut self.inner.lock().unwrap().stop_requested)
    }

    fn set_work_cancel(&mut self, cancel: crate::WorkCancel) {
        self.inner.lock().unwrap().cancel = cancel;
    }

    fn exclude_from_capture(&self) -> bool {
        true
    }
}

#[derive(Debug, Default)]
pub struct FakeAudio {
    pub playing: bool,
    pub interrupted: bool,
    pub recorded: Vec<i16>,
    pub listening: bool,
    pub capture_queue: Vec<i16>,
}

impl AudioEngine for FakeAudio {
    fn start_ptt(&mut self) -> Result<(), CoreError> {
        self.recorded = vec![0; 240];
        Ok(())
    }

    fn stop_ptt(&mut self) -> Result<Vec<i16>, CoreError> {
        Ok(std::mem::take(&mut self.recorded))
    }

    fn play_pcm16(&mut self, _samples: &[i16]) -> Result<(), CoreError> {
        self.playing = true;
        Ok(())
    }

    fn interrupt_playback(&mut self) -> Result<(), CoreError> {
        self.playing = false;
        self.interrupted = true;
        Ok(())
    }

    fn start_listen(&mut self) -> Result<(), CoreError> {
        self.listening = true;
        Ok(())
    }

    fn stop_listen(&mut self) -> Result<(), CoreError> {
        self.listening = false;
        Ok(())
    }

    fn poll_capture_16k(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.capture_queue)
    }
}

#[derive(Debug, Default)]
pub struct FakeCredentials {
    pub map: HashMap<String, String>,
}

impl CredentialStore for FakeCredentials {
    fn get(&self, name: &str) -> Result<Option<String>, CoreError> {
        Ok(self.map.get(name).cloned())
    }

    fn set(&mut self, name: &str, secret: &str) -> Result<(), CoreError> {
        self.map.insert(name.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&mut self, name: &str) -> Result<(), CoreError> {
        self.map.remove(name);
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct FakeSpeech {
    pub spoken: Vec<String>,
    pub speaking: bool,
    pub interrupted: bool,
}

impl SpeechSynth for FakeSpeech {
    fn speak(&mut self, text: &str) -> Result<(), CoreError> {
        self.spoken.push(text.to_string());
        self.speaking = true;
        Ok(())
    }

    fn interrupt(&mut self) -> Result<(), CoreError> {
        self.speaking = false;
        self.interrupted = true;
        Ok(())
    }

    fn is_speaking(&self) -> bool {
        self.speaking
    }
}

/// Shared fake desktop used by unit and integration tests.
#[derive(Default)]
pub struct FakeDesktop {
    pub capture: FakeCapture,
    pub accessibility: FakeAccessibility,
    pub input: FakeInput,
    pub hooks: FakeTakeover,
    pub hud: FakeHud,
    pub audio: FakeAudio,
    pub credentials: FakeCredentials,
    pub speech: FakeSpeech,
    pub hud_handle: FakeHud,
}

impl FakeDesktop {
    pub fn into_backends(mut self) -> DesktopBackends {
        self.hud = self.hud_handle.clone();
        DesktopBackends {
            capture: Box::new(self.capture),
            accessibility: Box::new(self.accessibility),
            input: Box::new(self.input),
            hooks: Box::new(self.hooks),
            hud: Box::new(self.hud),
            audio: Box::new(self.audio),
            credentials: Box::new(self.credentials),
            speech: Box::new(self.speech),
        }
    }

    pub fn input_log(&self) -> Vec<String> {
        self.input.log.lock().unwrap().clone()
    }
}
