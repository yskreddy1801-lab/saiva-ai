#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use saiva_core::{
    extend_bounded_pcm, to_voice_gate_pcm, AudioEngine, CoreError, MAX_CAPTURE_SAMPLES,
    MAX_PTT_SAMPLES,
};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const SAMPLE_RATE: u32 = 24_000;
const VOICE_RATE: u32 = 16_000;

pub struct WasapiAudio {
    recording: Vec<i16>,
    playing: Arc<AtomicBool>,
    interrupt: Arc<AtomicBool>,
    capture_queue: Arc<Mutex<Vec<i16>>>,
    listening: Arc<AtomicBool>,
    capture_started: bool,
}

impl WasapiAudio {
    pub fn new() -> Self {
        Self {
            recording: Vec::new(),
            playing: Arc::new(AtomicBool::new(false)),
            interrupt: Arc::new(AtomicBool::new(false)),
            capture_queue: Arc::new(Mutex::new(Vec::new())),
            listening: Arc::new(AtomicBool::new(false)),
            capture_started: false,
        }
    }

    fn ensure_capture(&mut self) -> Result<(), CoreError> {
        if self.capture_started {
            return Ok(());
        }
        let queue = self.capture_queue.clone();
        let listening = self.listening.clone();
        thread::Builder::new()
            .name("saiva-wasapi-capture".into())
            .spawn(move || {
                let _ = capture_loop(queue, listening);
            })
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        self.capture_started = true;
        Ok(())
    }
}

impl AudioEngine for WasapiAudio {
    fn start_ptt(&mut self) -> Result<(), CoreError> {
        self.recording.clear();
        self.start_listen()
    }

    fn stop_ptt(&mut self) -> Result<Vec<i16>, CoreError> {
        // poll_capture_16k() already drains the capture queue into self.recording
        // in chronological order, so just flush once and take self.recording.
        let _ = self.poll_capture_16k();
        Ok(std::mem::take(&mut self.recording))
    }

    fn play_pcm16(&mut self, samples: &[i16]) -> Result<(), CoreError> {
        if samples.is_empty() {
            return Ok(());
        }
        self.interrupt.store(false, Ordering::SeqCst);
        self.playing.store(true, Ordering::SeqCst);
        let pcm = samples.to_vec();
        let playing = self.playing.clone();
        let interrupt = self.interrupt.clone();
        thread::Builder::new()
            .name("saiva-wasapi-render".into())
            .spawn(move || {
                let _ = render_loop(&pcm, playing, interrupt);
            })
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        Ok(())
    }

    fn interrupt_playback(&mut self) -> Result<(), CoreError> {
        self.interrupt.store(true, Ordering::SeqCst);
        self.playing.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn sample_rate_hz(&self) -> u32 {
        SAMPLE_RATE
    }

    fn start_listen(&mut self) -> Result<(), CoreError> {
        self.listening.store(true, Ordering::SeqCst);
        self.ensure_capture()
    }

    fn stop_listen(&mut self) -> Result<(), CoreError> {
        self.listening.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn poll_capture_16k(&mut self) -> Vec<i16> {
        let mut q = self.capture_queue.lock().unwrap();
        let out = std::mem::take(&mut *q);
        extend_bounded_pcm(&mut self.recording, &out, MAX_PTT_SAMPLES);
        out
    }
}

fn pcm16_format(rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 1,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

fn capture_loop(queue: Arc<Mutex<Vec<i16>>>, listening: Arc<AtomicBool>) -> Result<(), CoreError> {
    loop {
        if capture_session(&queue, &listening).is_err() {
            thread::sleep(Duration::from_millis(500));
        }
    }
}

fn capture_session(
    queue: &Arc<Mutex<Vec<i16>>>,
    listening: &Arc<AtomicBool>,
) -> Result<(), CoreError> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let requested = pcm16_format(VOICE_RATE);
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let (src_hz, channels, bits, is_float) = if client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                10_000_000,
                0,
                &requested,
                None,
            )
            .is_ok()
        {
            (VOICE_RATE, 1u16, 16u16, false)
        } else {
            let mix = client
                .GetMixFormat()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            let fmt = *mix;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 10_000_000, 0, mix, None)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            CoTaskMemFree(Some(mix.cast()));
            let is_float =
                fmt.wFormatTag == 3 || (fmt.wFormatTag == 0xFFFE && fmt.wBitsPerSample == 32);
            (
                fmt.nSamplesPerSec,
                fmt.nChannels,
                fmt.wBitsPerSample,
                is_float,
            )
        };
        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        client
            .Start()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        loop {
            let mut packet = capture
                .GetNextPacketSize()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            while packet > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags_out = 0u32;
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags_out, None, None)
                    .map_err(|e| CoreError::Backend(e.to_string()))?;
                if listening.load(Ordering::SeqCst) && !data.is_null() && frames > 0 {
                    let pcm = decode_frames(data, frames, channels, bits, is_float);
                    let voice = to_voice_gate_pcm(&pcm, channels, src_hz);
                    let mut q = queue.lock().unwrap();
                    extend_bounded_pcm(&mut q, &voice, MAX_CAPTURE_SAMPLES);
                }
                capture
                    .ReleaseBuffer(frames)
                    .map_err(|e| CoreError::Backend(e.to_string()))?;
                packet = capture
                    .GetNextPacketSize()
                    .map_err(|e| CoreError::Backend(e.to_string()))?;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

unsafe fn decode_frames(
    data: *mut u8,
    frames: u32,
    channels: u16,
    bits: u16,
    is_float: bool,
) -> Vec<i16> {
    let samples = frames as usize * channels.max(1) as usize;
    let mut out = Vec::with_capacity(samples);
    if is_float || bits == 32 {
        let ptr = data as *const f32;
        for i in 0..samples {
            let v = unsafe { *ptr.add(i) }.clamp(-1.0, 1.0);
            out.push((v * 32767.0) as i16);
        }
    } else {
        let ptr = data as *const i16;
        for i in 0..samples {
            out.push(unsafe { *ptr.add(i) });
        }
    }
    out
}

fn render_loop(
    samples: &[i16],
    playing: Arc<AtomicBool>,
    interrupt: Arc<AtomicBool>,
) -> Result<(), CoreError> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let format = pcm16_format(SAMPLE_RATE);
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                10_000_000,
                0,
                &format,
                None,
            )
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let render: IAudioRenderClient = client
            .GetService()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let buffer_frames = client
            .GetBufferSize()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        client
            .Start()
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        let mut offset = 0usize;
        while offset < samples.len() {
            if interrupt.load(Ordering::SeqCst) {
                break;
            }
            let padding = client
                .GetCurrentPadding()
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            let avail = buffer_frames.saturating_sub(padding) as usize;
            if avail == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            let take = avail.min(samples.len() - offset);
            let dest = render
                .GetBuffer(take as u32)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            std::ptr::copy_nonoverlapping(samples[offset..].as_ptr(), dest as *mut i16, take);
            render
                .ReleaseBuffer(take as u32, 0)
                .map_err(|e| CoreError::Backend(e.to_string()))?;
            offset += take;
        }
        let _ = client.Stop();
        playing.store(false, Ordering::SeqCst);
        Ok(())
    }
}

#[allow(dead_code)]
fn _ext(_: WAVEFORMATEXTENSIBLE) {}
