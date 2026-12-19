#![cfg(windows)]

use saiva_core::{AudioEngine, CoreError};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const SAMPLE_RATE: u32 = 24_000;

pub struct WasapiAudio {
    recording: Vec<i16>,
    playing: bool,
}

impl WasapiAudio {
    pub fn new() -> Self {
        Self {
            recording: Vec::new(),
            playing: false,
        }
    }
}

impl AudioEngine for WasapiAudio {
    fn start_ptt(&mut self) -> Result<(), CoreError> {
        self.recording.clear();
        let _ = open_capture();
        Ok(())
    }

    fn stop_ptt(&mut self) -> Result<Vec<i16>, CoreError> {
        Ok(std::mem::take(&mut self.recording))
    }

    fn play_pcm16(&mut self, samples: &[i16]) -> Result<(), CoreError> {
        self.playing = !samples.is_empty();
        Ok(())
    }

    fn interrupt_playback(&mut self) -> Result<(), CoreError> {
        self.playing = false;
        Ok(())
    }

    fn sample_rate_hz(&self) -> u32 {
        SAMPLE_RATE
    }
}

fn open_capture() -> Result<IAudioClient, CoreError> {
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
        let format = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 10_000_000, 0, &format, None)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        Ok(client)
    }
}
