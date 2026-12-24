//! Validation for browser-targeted `open URL in BROWSER` launches.

/// True when `url` is a safe `http://` or `https://` launch target.
pub fn validate_browser_launch_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("browser-targeted open requires an http(s) URL".into());
    }
    if url.starts_with('-') {
        return Err("browser-targeted open URL must not start with '-'".into());
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(
            "browser-targeted open URL must not contain whitespace or control characters".into(),
        );
    }
    if url.contains('"') || url.contains('\'') {
        return Err("browser-targeted open URL must not contain quotes".into());
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("browser-targeted open accepts only http:// or https:// URLs".into());
    }
    let rest = if lower.starts_with("https://") {
        &url["https://".len()..]
    } else {
        &url["http://".len()..]
    };
    if rest.is_empty() || rest.starts_with('-') || rest.starts_with('/') {
        return Err("browser-targeted open URL is missing a host".into());
    }
    Ok(())
}

/// True when `browser` is a safe spoken name or `.exe` token.
pub fn validate_browser_name(browser: &str) -> Result<(), String> {
    let browser = browser.trim();
    if browser.is_empty() {
        return Err("browser-targeted open requires a browser name".into());
    }
    if browser.starts_with('-') {
        return Err("browser name must not start with '-'".into());
    }
    if browser
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\'' | '&' | '|' | '<' | '>' | '\n' | '\r'))
    {
        return Err("browser name contains unsafe characters".into());
    }
    Ok(())
}

/// Quote a validated URL for Windows `lpParameters` so it cannot inject extra args.
pub fn quote_browser_url_arg(url: &str) -> Result<String, String> {
    validate_browser_launch_url(url)?;
    Ok(format!("\"{}\"", url.trim()))
}
