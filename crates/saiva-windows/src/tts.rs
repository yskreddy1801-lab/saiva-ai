#![cfg(windows)]

use saiva_core::{CoreError, SpeechSynth};
use windows::Win32::Media::Speech::{ISpVoice, SpVoice, SPRS_IS_SPEAKING, SPVOICESTATUS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};

/// Free local Windows TTS via SAPI. Playback is interruption-aware.
pub struct SapiSpeech {
    voice: Option<ISpVoice>,
    speaking: bool,
}

unsafe impl Send for SapiSpeech {}

impl SapiSpeech {
    pub fn new() -> Self {
        let voice = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok()
        };
        Self {
            voice,
            speaking: false,
        }
    }
}

impl SpeechSynth for SapiSpeech {
    fn speak(&mut self, text: &str) -> Result<(), CoreError> {
        self.speaking = true;
        if let Some(voice) = &self.voice {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = voice.Speak(
                    windows::core::PCWSTR(wide.as_ptr()),
                    1, // SPF_ASYNC
                    None,
                );
            }
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<(), CoreError> {
        self.speaking = false;
        if let Some(voice) = &self.voice {
            unsafe {
                let _ = voice.Speak(windows::core::PCWSTR::null(), 2, None); // SPF_PURGEBEFORESPEAK
            }
        }
        Ok(())
    }

    fn is_speaking(&self) -> bool {
        if !self.speaking {
            return false;
        }
        if let Some(voice) = &self.voice {
            let mut status = SPVOICESTATUS::default();
            if unsafe { voice.GetStatus(&mut status, std::ptr::null_mut()) }.is_ok() {
                return status.dwRunningState == SPRS_IS_SPEAKING.0 as u32;
            }
        }
        self.speaking
    }
}
