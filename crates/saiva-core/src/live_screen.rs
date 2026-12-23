//! Adaptive, diff-gated screen keyframe stream.
//!
//! REST vision planners receive a bounded set of recent keyframes, not a
//! continuous WebRTC/WebSocket video track. [`LiveVideoSession`] is the seam
//! for a future true live API (Gemini Live / OpenAI Realtime).

use std::time::{Duration, Instant};

/// Tunable limits for the adaptive keyframe stream.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameStreamConfig {
    pub max_fps: f32,
    pub idle_backoff_ms: u64,
    pub frame_budget: usize,
    pub diff_threshold: f32,
}

impl Default for FrameStreamConfig {
    fn default() -> Self {
        Self {
            max_fps: 2.0,
            idle_backoff_ms: 1_200,
            frame_budget: 4,
            diff_threshold: 0.035,
        }
    }
}

/// One retained keyframe. JPEG bytes stay in memory only for the current turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyframe {
    pub seq: u64,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Why a captured frame was kept or dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecision {
    EmitKeyframe,
    SkipUnchanged,
    SkipRateLimited,
    SkipPaused,
    SkipBudget,
}

/// Future live-video sink (WebRTC / WebSocket). REST planners use
/// [`AdaptiveKeyframeStream`] instead.
pub trait LiveVideoSession: Send {
    fn push_frame(&mut self, jpeg: &[u8], width: u32, height: u32) -> Result<(), String>;
    fn pause(&mut self);
    fn resume(&mut self);
    fn close(&mut self);
    fn transport_name(&self) -> &'static str;
}

/// REST planners never open a live video socket. This sink records that fact.
#[derive(Debug, Default)]
pub struct RestKeyframeSink {
    pub frames_seen: usize,
    pub paused: bool,
}

impl LiveVideoSession for RestKeyframeSink {
    fn push_frame(&mut self, _jpeg: &[u8], _width: u32, _height: u32) -> Result<(), String> {
        if self.paused {
            return Ok(());
        }
        self.frames_seen += 1;
        Ok(())
    }

    fn pause(&mut self) {
        self.paused = true;
    }

    fn resume(&mut self) {
        self.paused = false;
    }

    fn close(&mut self) {
        self.paused = true;
    }

    fn transport_name(&self) -> &'static str {
        "rest-keyframes"
    }
}

/// Bounded adaptive stream: emit a keyframe only when the screen changed
/// enough, the FPS cap allows it, and the session is not paused.
#[derive(Debug, Clone)]
pub struct AdaptiveKeyframeStream {
    cfg: FrameStreamConfig,
    last_emit: Option<Instant>,
    last_jpeg: Option<Vec<u8>>,
    frames: Vec<Keyframe>,
    seq: u64,
    paused: bool,
    idle: bool,
}

impl AdaptiveKeyframeStream {
    pub fn new(cfg: FrameStreamConfig) -> Self {
        Self {
            cfg,
            last_emit: None,
            last_jpeg: None,
            frames: Vec::new(),
            seq: 0,
            paused: false,
            idle: false,
        }
    }

    pub fn pause(&mut self) {
        self.paused = true;
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    pub fn set_idle(&mut self, idle: bool) {
        self.idle = idle;
    }

    pub fn keyframes(&self) -> &[Keyframe] {
        &self.frames
    }

    pub fn latest_jpegs(&self) -> Vec<Vec<u8>> {
        self.frames.iter().map(|f| f.jpeg.clone()).collect()
    }

    pub fn consider(
        &mut self,
        jpeg: &[u8],
        width: u32,
        height: u32,
        now: Instant,
    ) -> FrameDecision {
        if self.paused {
            return FrameDecision::SkipPaused;
        }
        if jpeg.is_empty() {
            return FrameDecision::SkipUnchanged;
        }
        let min_gap = self.min_gap();
        if let Some(prev) = self.last_emit {
            if now.saturating_duration_since(prev) < min_gap {
                return FrameDecision::SkipRateLimited;
            }
        }
        if let Some(prev) = self.last_jpeg.as_deref() {
            if frame_diff(prev, jpeg) < self.cfg.diff_threshold {
                return FrameDecision::SkipUnchanged;
            }
        }
        if self.frames.len() >= self.cfg.frame_budget.max(1) {
            self.frames.remove(0);
        }
        if self.frames.len() >= self.cfg.frame_budget.max(1) {
            return FrameDecision::SkipBudget;
        }
        self.seq = self.seq.saturating_add(1);
        self.frames.push(Keyframe {
            seq: self.seq,
            jpeg: jpeg.to_vec(),
            width,
            height,
        });
        self.last_jpeg = Some(jpeg.to_vec());
        self.last_emit = Some(now);
        FrameDecision::EmitKeyframe
    }

    fn min_gap(&self) -> Duration {
        if self.idle {
            return Duration::from_millis(self.cfg.idle_backoff_ms.max(1));
        }
        let fps = self.cfg.max_fps.clamp(0.2, 15.0);
        Duration::from_secs_f32(1.0 / fps)
    }
}

/// Cheap JPEG-byte difference in `0.0..=1.0`. This is a sampled checksum, not
/// a decoded perceptual hash, and is enough to skip identical captures.
pub fn frame_diff(a: &[u8], b: &[u8]) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    if a.is_empty() || b.is_empty() {
        return 1.0;
    }
    if a == b {
        return 0.0;
    }
    let samples = 64usize;
    let mut changed = 0usize;
    let mut compared = 0usize;
    for i in 0..samples {
        let ia = i * a.len() / samples;
        let ib = i * b.len() / samples;
        compared += 1;
        if a[ia] != b[ib] {
            changed += 1;
        }
    }
    let len_penalty =
        (a.len() as i64 - b.len() as i64).unsigned_abs() as f32 / (a.len().max(b.len()) as f32);
    let sample = changed as f32 / compared.max(1) as f32;
    (sample * 0.75 + len_penalty * 0.25).clamp(0.0, 1.0)
}

/// Honest planner hint: REST providers get adaptive keyframes, not live video.
pub fn rest_keyframe_hint(stream: &AdaptiveKeyframeStream) -> String {
    let n = stream.keyframes().len();
    format!(
        "Live screen context: {n} adaptive keyframe(s) from a diff-gated capture stream. REST vision APIs receive these still frames, not continuous WebRTC/WebSocket video."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_frames_are_skipped_and_budget_is_bounded() {
        let mut stream = AdaptiveKeyframeStream::new(FrameStreamConfig {
            max_fps: 10.0,
            idle_backoff_ms: 50,
            frame_budget: 2,
            diff_threshold: 0.02,
        });
        let t0 = Instant::now();
        let a = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        let b = vec![9u8, 8, 7, 6, 5, 4, 3, 2];
        let c = vec![3u8, 3, 3, 3, 9, 9, 9, 9];
        assert_eq!(stream.consider(&a, 10, 10, t0), FrameDecision::EmitKeyframe);
        assert_eq!(
            stream.consider(&a, 10, 10, t0 + Duration::from_millis(200)),
            FrameDecision::SkipUnchanged
        );
        assert_eq!(
            stream.consider(&b, 10, 10, t0 + Duration::from_millis(400)),
            FrameDecision::EmitKeyframe
        );
        assert_eq!(
            stream.consider(&c, 10, 10, t0 + Duration::from_millis(600)),
            FrameDecision::EmitKeyframe
        );
        assert_eq!(stream.keyframes().len(), 2);
        assert_eq!(stream.keyframes()[0].jpeg, b);
    }

    #[test]
    fn pause_and_rate_limit_drop_frames() {
        let mut stream = AdaptiveKeyframeStream::new(FrameStreamConfig {
            max_fps: 2.0,
            idle_backoff_ms: 1_000,
            frame_budget: 4,
            diff_threshold: 0.01,
        });
        let t0 = Instant::now();
        let a = vec![1u8; 32];
        let b = vec![2u8; 32];
        assert_eq!(stream.consider(&a, 8, 8, t0), FrameDecision::EmitKeyframe);
        assert_eq!(
            stream.consider(&b, 8, 8, t0 + Duration::from_millis(50)),
            FrameDecision::SkipRateLimited
        );
        stream.pause();
        assert_eq!(
            stream.consider(&b, 8, 8, t0 + Duration::from_secs(2)),
            FrameDecision::SkipPaused
        );
        stream.resume();
        assert_eq!(
            stream.consider(&b, 8, 8, t0 + Duration::from_secs(2)),
            FrameDecision::EmitKeyframe
        );
    }

    #[test]
    fn frame_diff_is_zero_for_identical_and_high_for_empty() {
        assert_eq!(frame_diff(&[1, 2, 3], &[1, 2, 3]), 0.0);
        assert_eq!(frame_diff(&[], &[1]), 1.0);
        assert!(frame_diff(&[1, 1, 1, 1], &[9, 9, 9, 9]) > 0.5);
    }

    #[test]
    fn rest_sink_is_not_webrtc() {
        let mut sink = RestKeyframeSink::default();
        assert_eq!(sink.transport_name(), "rest-keyframes");
        sink.push_frame(&[1, 2, 3], 1, 1).unwrap();
        sink.pause();
        sink.push_frame(&[4], 1, 1).unwrap();
        assert_eq!(sink.frames_seen, 1);
        let stream = AdaptiveKeyframeStream::new(FrameStreamConfig::default());
        assert!(rest_keyframe_hint(&stream).contains("not continuous WebRTC"));
    }
}
