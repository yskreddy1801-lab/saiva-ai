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
pub use tray::WindowsTray;
