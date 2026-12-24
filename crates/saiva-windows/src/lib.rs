//! Windows desktop backends. Native Win32/WinRT code is compiled only on Windows.
//! Linux builds export the same factory and return deterministic fakes so the
//! workspace stays testable.

use saiva_core::DesktopBackends;
#[cfg(not(windows))]
use saiva_core::FakeDesktop;

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod creds;
#[cfg(windows)]
mod cursor;
#[cfg(windows)]
mod dpi;
#[cfg(windows)]
mod hooks;
#[cfg(windows)]
mod hud;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod jpeg;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod observe;
#[cfg(windows)]
mod private;
#[cfg(windows)]
mod quick_prompt;
#[cfg(windows)]
mod setup_dialog;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod tts;
#[cfg(windows)]
mod uia;

pub fn windows_backend_available() -> bool {
    cfg!(windows)
}

/// Native backends on Windows; fakes everywhere else.
pub fn desktop_backends() -> DesktopBackends {
    #[cfg(windows)]
    {
        native_backends()
    }
    #[cfg(not(windows))]
    {
        FakeDesktop::default().into_backends()
    }
}

#[cfg(windows)]
fn native_backends() -> DesktopBackends {
    dpi::enable_per_monitor_v2();
    private::hold_mta();
    DesktopBackends {
        capture: Box::new(capture::WindowsCapture::new()),
        accessibility: Box::new(uia::WindowsUia::new()),
        input: Box::new(input::WindowsInput::new()),
        hooks: Box::new(hooks::WindowsHooks::start()),
        hud: Box::new(hud::WindowsHud::new()),
        audio: Box::new(audio::WasapiAudio::new()),
        credentials: Box::new(creds::WindowsCredentials),
        speech: Box::new(tts::SapiSpeech::new()),
    }
}

#[cfg(windows)]
pub use setup_dialog::{show_setup_dialog, SetupDialogResult};
#[cfg(windows)]
pub use tray::WindowsTray;

/// Open the native LLM setup dialog. Non-Windows builds return a clear error.
pub fn open_llm_setup_dialog() -> Result<bool, String> {
    #[cfg(windows)]
    {
        match show_setup_dialog()? {
            SetupDialogResult::Saved => Ok(true),
            SetupDialogResult::Cancelled => Ok(false),
        }
    }
    #[cfg(not(windows))]
    {
        Err("The LLM setup dialog is only available on Windows. Set the provider API key in the environment, or run SaiVa on Windows and use `saiva setup`.".into())
    }
}

/// Prompt for LLM credentials on interactive daemon startup when needed.
pub fn maybe_prompt_llm_setup_on_startup() {
    #[cfg(windows)]
    {
        let interactive = saiva_brain::interactive_desktop_available();
        let ctx = saiva_brain::live_setup_prompt_context(interactive);
        if saiva_brain::should_prompt_llm_setup(&ctx) {
            let _ = show_setup_dialog();
        }
    }
}

/// Consume the "setup saved" flag so a running daemon can reload routing.
pub fn take_llm_setup_reload() -> bool {
    saiva_brain::take_llm_setup_saved()
}

/// Ask the native quick-prompt popup to open. No-op on headless / non-Windows.
pub fn request_quick_prompt() {
    #[cfg(windows)]
    {
        quick_prompt::request_quick_prompt();
    }
}

/// Take a submitted quick-prompt string, if any.
pub fn poll_quick_prompt() -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(text) = tray::poll_tray_resume() {
            Some(text)
        } else {
            quick_prompt::poll_quick_prompt()
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}
