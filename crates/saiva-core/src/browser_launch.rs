//! Cross-platform helpers for browser-targeted URL launches.

use saiva_protocol::{validate_browser_launch_url, validate_browser_name};

/// Map a spoken browser name or `.exe` token to a Windows executable file name.
pub fn browser_exe_name(browser: &str) -> Option<String> {
    let key = browser.trim().to_ascii_lowercase();
    let key = key.strip_prefix("the ").unwrap_or(&key).trim();
    let exe = match key {
        "chrome" | "google chrome" | "chrome.exe" => "chrome.exe",
        "edge" | "microsoft edge" | "msedge" | "msedge.exe" => "msedge.exe",
        "firefox" | "mozilla firefox" | "firefox.exe" => "firefox.exe",
        "brave" | "brave browser" | "brave.exe" => "brave.exe",
        "comet" | "comet.exe" => "comet.exe",
        "opera" | "opera.exe" => "opera.exe",
        "vivaldi" | "vivaldi.exe" => "vivaldi.exe",
        "arc" | "arc.exe" => "arc.exe",
        other
            if other.ends_with(".exe")
                && other
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) =>
        {
            return Some(other.to_string());
        }
        _ => return None,
    };
    Some(exe.to_string())
}

/// Error text used when a requested browser cannot be resolved. Never implies a
/// fallback to the OS default browser.
pub fn missing_browser_error(browser: &str) -> String {
    format!(
        "could not find browser '{browser}'; refusing to open the URL in the OS default browser"
    )
}

/// Validate a browser-targeted launch before any OS call.
pub fn validate_browser_launch(url: &str, browser: &str) -> Result<(String, String), String> {
    validate_browser_launch_url(url)?;
    validate_browser_name(browser)?;
    let exe = browser_exe_name(browser).ok_or_else(|| missing_browser_error(browser))?;
    Ok((url.trim().to_string(), exe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_protocol::quote_browser_url_arg;

    #[test]
    fn browser_alias_resolution_maps_common_names_and_exe_tokens() {
        assert_eq!(browser_exe_name("chrome").as_deref(), Some("chrome.exe"));
        assert_eq!(
            browser_exe_name("Google Chrome").as_deref(),
            Some("chrome.exe")
        );
        assert_eq!(browser_exe_name("Edge").as_deref(), Some("msedge.exe"));
        assert_eq!(
            browser_exe_name("Microsoft Edge").as_deref(),
            Some("msedge.exe")
        );
        assert_eq!(
            browser_exe_name("Mozilla Firefox").as_deref(),
            Some("firefox.exe")
        );
        assert_eq!(browser_exe_name("brave").as_deref(), Some("brave.exe"));
        assert_eq!(browser_exe_name("comet").as_deref(), Some("comet.exe"));
        assert_eq!(browser_exe_name("opera").as_deref(), Some("opera.exe"));
        assert_eq!(browser_exe_name("vivaldi").as_deref(), Some("vivaldi.exe"));
        assert_eq!(browser_exe_name("arc").as_deref(), Some("arc.exe"));
        assert_eq!(
            browser_exe_name("chrome.exe").as_deref(),
            Some("chrome.exe")
        );
        assert!(browser_exe_name("notepad").is_none());
    }

    #[test]
    fn strict_url_validation_for_browser_launch() {
        assert!(validate_browser_launch("https://youtube.com", "Chrome").is_ok());
        assert!(validate_browser_launch("http://example.com/a", "edge").is_ok());
        assert!(validate_browser_launch("file://localhost/x", "Chrome").is_err());
        assert!(validate_browser_launch("javascript:alert(1)", "Chrome").is_err());
        assert!(validate_browser_launch("https://youtube.com/a b", "Chrome").is_err());
        assert!(validate_browser_launch("-https://youtube.com", "Chrome").is_err());
        let quoted = quote_browser_url_arg("https://youtube.com").unwrap();
        assert_eq!(quoted, "\"https://youtube.com\"");
        assert!(!quoted.contains(" --"));
    }

    #[test]
    fn missing_browser_error_does_not_fall_back_to_default_handler() {
        let err = missing_browser_error("Google Chrome");
        assert!(err.contains("Google Chrome"));
        assert!(err.contains("OS default browser"));
        assert!(validate_browser_launch("https://youtube.com", "Notepad").is_err());
        let unknown = validate_browser_launch("https://youtube.com", "Notepad").unwrap_err();
        assert!(unknown.contains("Notepad"));
        assert!(unknown.contains("default browser"));
    }
}
