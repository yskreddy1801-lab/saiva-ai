//! Resolve spoken "open <app>" targets to something Windows can actually launch.
//!
//! Order: clean punctuation -> URLs / protocols / existing paths / explicit
//! .exe names -> friendly-name aliases -> installed Start Menu & Store apps
//! (launched through "shell:AppsFolder\<AppID>") -> ShellExecute fallback.
//! Every launch uses ShellExecuteExW with SEE_MASK_FLAG_NO_UI so a missing
//! target returns an error instead of popping the Windows "cannot find" dialog.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use saiva_core::CoreError;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APPS_CACHE_TTL: Duration = Duration::from_secs(120);

/// Characters that speech-to-text engines append as sentence punctuation.
fn is_sentence_punct(c: char) -> bool {
    matches!(
        c,
        '.' | '!'
            | '?'
            | ','
            | ';'
            | ':'
            | '"'
            | '\''
            | '\u{201c}'
            | '\u{201d}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{2026}'
    )
}

/// Trim whitespace, surrounding quotes, and trailing sentence punctuation,
/// while keeping interior dots such as "calc.exe" or "google.com".
pub fn clean_target(target: &str) -> String {
    let mut t = target.trim();
    loop {
        let next = t
            .trim_matches(|c: char| c == '"' || c == '\'' || c == '\u{201c}' || c == '\u{201d}')
            .trim();
        let next = next
            .trim_end_matches(|c: char| is_sentence_punct(c) || c.is_whitespace())
            .trim();
        if next == t {
            break;
        }
        t = next;
    }
    t.to_string()
}

/// Spoken friendly name -> directly launchable target.
pub fn friendly_alias(name: &str) -> Option<&'static str> {
    let key = name.trim().to_ascii_lowercase();
    let key = key.strip_prefix("the ").unwrap_or(&key).trim();
    Some(match key {
        "notepad" => "notepad.exe",
        "calculator" | "calc" => "calc.exe",
        "paint" | "ms paint" | "mspaint" => "mspaint.exe",
        "settings" | "windows settings" | "system settings" => "ms-settings:",
        "file explorer" | "explorer" | "windows explorer" | "files" => "explorer.exe",
        "cmd" | "command prompt" | "command line" => "cmd.exe",
        "powershell" | "windows powershell" => "powershell.exe",
        "chrome" | "google chrome" => "chrome",
        "edge" | "microsoft edge" => "msedge",
        "task manager" => "taskmgr.exe",
        "control panel" => "control.exe",
        "snipping tool" => "snippingtool.exe",
        "wordpad" => "write.exe",
        "registry editor" | "regedit" => "regedit.exe",
        _ => return None,
    })
}

/// Extra Start Menu names to try for a spoken name (after the spoken name itself).
fn start_menu_names(name: &str) -> Vec<String> {
    let key = name.trim().to_ascii_lowercase();
    let key = key.strip_prefix("the ").unwrap_or(&key).trim().to_string();
    let mut names = vec![key.clone()];
    let extra: &[&str] = match key.as_str() {
        "teams" | "microsoft teams" | "ms teams" => &["Microsoft Teams", "Teams"],
        "vs code" | "vscode" | "visual studio code" | "code" => &["Visual Studio Code"],
        "whatsapp" => &["WhatsApp"],
        "spotify" => &["Spotify"],
        "chrome" | "google chrome" => &["Google Chrome"],
        "edge" | "microsoft edge" => &["Microsoft Edge"],
        "terminal" | "windows terminal" => &["Terminal"],
        "word" | "microsoft word" => &["Word"],
        "excel" | "microsoft excel" => &["Excel"],
        "outlook" | "microsoft outlook" => &["Outlook"],
        "store" | "microsoft store" => &["Microsoft Store"],
        "photos" => &["Photos"],
        _ => &[],
    };
    for e in extra {
        let e = e.to_string();
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&e)) {
            names.push(e);
        }
    }
    names
}

fn looks_like_url_or_protocol(t: &str) -> bool {
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
        return true;
    }
    // scheme:rest, but not a drive letter like C:\...
    if let Some((scheme, _)) = t.split_once(':') {
        return scheme.len() > 1
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    }
    false
}

fn looks_like_path(t: &str) -> bool {
    t.contains('\\') || t.contains('/') || Path::new(t).exists()
}

fn looks_like_executable(t: &str) -> bool {
    let lower = t.to_ascii_lowercase();
    [".exe", ".lnk", ".bat", ".cmd", ".msc", ".cpl", ".msi"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Common top-level domains used to recognise bare website hostnames.
const COMMON_TLDS: &[&str] = &[
    "com", "org", "net", "io", "ai", "dev", "app", "co", "edu", "gov", "in", "uk", "us", "ca",
    "de", "fr", "jp", "au", "me", "tv", "gg", "xyz", "cloud", "site", "online", "tech", "info",
    "biz", "live",
];

fn is_valid_host_label(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// True for a bare hostname (optionally with path/query/port) that has no
/// spaces, e.g. `outlook.com`, `www.google.com`, `github.com/openai`.
fn looks_like_domain(t: &str) -> bool {
    if t.contains(' ') || t.contains('\\') || looks_like_executable(t) {
        return false;
    }
    let host = t.split(['/', '?', '#']).next().unwrap_or(t);
    let host = host.split(':').next().unwrap_or(host);
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() < 2 || !parts.iter().all(|p| is_valid_host_label(p)) {
        return false;
    }
    let tld = parts[parts.len() - 1].to_ascii_lowercase();
    COMMON_TLDS.contains(&tld.as_str())
}

/// Normalize explicit HTTP(S) URLs, `www.` hostnames, and bare domains with
/// common TLDs (e.g. `outlook.com`, `google.com/search`) to a launchable URL.
pub fn normalize_web_target(target: &str) -> Option<String> {
    let cleaned = clean_target(target);
    if cleaned.is_empty() || cleaned.contains(' ') || cleaned.contains('\\') {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(cleaned);
    }
    if looks_like_domain(&cleaned) {
        return Some(format!("https://{cleaned}"));
    }
    None
}

/// One installed Start Menu / Store entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartApp {
    pub name: String,
    pub app_id: String,
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pick the best installed app for a spoken name: exact, then prefix
/// (shortest first), then whole-word contains (shortest first).
pub fn best_start_app<'a>(query: &str, apps: &'a [StartApp]) -> Option<&'a StartApp> {
    let q = norm(query);
    if q.is_empty() {
        return None;
    }
    if let Some(app) = apps.iter().find(|a| norm(&a.name) == q) {
        return Some(app);
    }
    let mut prefix: Vec<&StartApp> = apps
        .iter()
        .filter(|a| {
            let n = norm(&a.name);
            n.starts_with(&format!("{q} ")) || n.starts_with(&q)
        })
        .collect();
    prefix.sort_by_key(|a| a.name.len());
    if let Some(app) = prefix.first() {
        return Some(app);
    }
    let mut contains: Vec<&StartApp> = apps
        .iter()
        .filter(|a| {
            let n = format!(" {} ", norm(&a.name));
            n.contains(&format!(" {q} "))
        })
        .collect();
    contains.sort_by_key(|a| a.name.len());
    contains.first().copied()
}

static APPS_CACHE: Mutex<Option<(Instant, Vec<StartApp>)>> = Mutex::new(None);

/// Query installed Start Menu & Store apps via Get-StartApps (cached briefly).
pub fn installed_start_apps() -> Vec<StartApp> {
    if let Ok(guard) = APPS_CACHE.lock() {
        if let Some((at, apps)) = guard.as_ref() {
            if at.elapsed() < APPS_CACHE_TTL {
                return apps.clone();
            }
        }
    }
    let apps = query_start_apps();
    if let Ok(mut guard) = APPS_CACHE.lock() {
        *guard = Some((Instant::now(), apps.clone()));
    }
    apps
}

fn query_start_apps() -> Vec<StartApp> {
    let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + [char]9 + $_.AppID }";
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (name, id) = line.trim_end_matches('\r').split_once('\t')?;
            let name = name.trim();
            let id = id.trim();
            if name.is_empty() || id.is_empty() {
                None
            } else {
                Some(StartApp {
                    name: name.to_string(),
                    app_id: id.to_string(),
                })
            }
        })
        .collect()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// ShellExecuteExW without any error UI. Returns Err with the Win32 code on failure.
fn shell_open(file: &str) -> Result<(), CoreError> {
    let file_w = wide(file);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file_w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: info is fully initialized, file_w is NUL-terminated and outlives the call.
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|e| CoreError::Backend(format!("could not open '{file}': {e}")))
}

fn try_shell_open(file: &str) -> bool {
    shell_open(file).is_ok()
}

fn launch_start_app(app: &StartApp) -> Result<(), CoreError> {
    shell_open(&format!("shell:AppsFolder\\{}", app.app_id))
}

fn resolve_start_app(name: &str, apps: &[StartApp]) -> Option<StartApp> {
    for candidate in start_menu_names(name) {
        if let Some(app) = best_start_app(&candidate, apps) {
            return Some(app.clone());
        }
    }
    None
}

/// Open `url` in a specific browser. Never falls back to the OS default handler.
pub fn open_url_in_browser(url: &str, browser: &str) -> Result<(), CoreError> {
    let (url, exe_name) =
        saiva_core::validate_browser_launch(url, browser).map_err(CoreError::Backend)?;
    let exe = resolve_browser_exe(&exe_name)
        .ok_or_else(|| CoreError::Backend(saiva_core::missing_browser_error(browser)))?;
    let params = saiva_protocol::quote_browser_url_arg(&url).map_err(CoreError::Backend)?;
    shell_open_with_args(&exe, &params)
}

fn resolve_browser_exe(exe_name: &str) -> Option<String> {
    if let Some(path) = app_paths_exe(exe_name) {
        return Some(path);
    }
    for candidate in standard_browser_paths(exe_name) {
        if Path::new(&candidate).is_file() {
            return Some(candidate);
        }
    }
    find_on_path(exe_name)
}

fn app_paths_exe(exe_name: &str) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };

    let subkey = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}");
    let subkey_w = HSTRING::from(subkey);
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = [0u16; 512];
        let mut size = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                &subkey_w,
                None,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_ok() {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let path = String::from_utf16_lossy(&buf[..len]);
            let path = path.trim().trim_matches('"').to_string();
            if !path.is_empty() && Path::new(&path).is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn env_dir(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn standard_browser_paths(exe_name: &str) -> Vec<String> {
    let mut roots = Vec::new();
    for key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(dir) = env_dir(key) {
            roots.push(dir);
        }
    }
    let rels: &[&str] = match exe_name {
        "chrome.exe" => &[
            r"Google\Chrome\Application\chrome.exe",
            r"Google\Chrome\Application\chrome.exe",
        ],
        "msedge.exe" => &[r"Microsoft\Edge\Application\msedge.exe"],
        "firefox.exe" => &[r"Mozilla Firefox\firefox.exe"],
        "brave.exe" => &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
        "comet.exe" => &[
            r"Comet\Application\comet.exe",
            r"Perplexity\Comet\Application\comet.exe",
        ],
        "opera.exe" => &[r"Opera\opera.exe", r"Programs\Opera\opera.exe"],
        "vivaldi.exe" => &[r"Vivaldi\Application\vivaldi.exe"],
        "arc.exe" => &[r"Arc\Arc.exe", r"Arc\Application\arc.exe"],
        _ => &[],
    };
    let mut out = Vec::new();
    for root in roots {
        for rel in rels {
            out.push(format!(r"{root}\{rel}"));
        }
        out.push(format!(r"{root}\{exe_name}"));
    }
    out
}

fn find_on_path(exe_name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn shell_open_with_args(file: &str, params: &str) -> Result<(), CoreError> {
    let file_w = wide(file);
    let params_w = wide(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: info is fully initialized; file_w/params_w are NUL-terminated and outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
        CoreError::Backend(format!("could not launch '{file}' with validated URL: {e}"))
    })
}

/// Open a spoken or typed target on Windows.
pub fn open_target(target: &str) -> Result<(), CoreError> {
    let cleaned = clean_target(target);
    if cleaned.is_empty() {
        return Err(CoreError::Backend("open: empty target".into()));
    }

    // Bare domains (outlook.com, www.google.com, github.com/user) and HTTP(S) URLs.
    if let Some(url) = normalize_web_target(&cleaned) {
        return shell_open(&url);
    }

    // Protocol handlers (ms-settings:, mailto:, ...), paths, explicit executables.
    if looks_like_url_or_protocol(&cleaned) || looks_like_path(&cleaned) {
        return shell_open(&cleaned);
    }
    if looks_like_executable(&cleaned) && try_shell_open(&cleaned) {
        return Ok(());
    }

    // Start Menu / Store apps by spoken name (handles Teams, WhatsApp, Spotify, VS Code...).
    let apps = installed_start_apps();
    if let Some(app) = resolve_start_app(&cleaned, &apps) {
        if launch_start_app(&app).is_ok() {
            return Ok(());
        }
    }

    // Friendly built-in aliases.
    if let Some(alias) = friendly_alias(&cleaned) {
        if try_shell_open(alias) {
            return Ok(());
        }
    }

    // Teams protocol as a last resort for Teams.
    let lower = cleaned.to_ascii_lowercase();
    if matches!(lower.as_str(), "teams" | "microsoft teams" | "ms teams")
        && try_shell_open("ms-teams:")
    {
        return Ok(());
    }

    // Plain executable name on PATH, e.g. "code" -> code.cmd shim.
    if !cleaned.contains(' ') && try_shell_open(&cleaned) {
        return Ok(());
    }

    // Final fallback: let the shell try, but never show the "cannot find" dialog.
    shell_open(&cleaned).map_err(|_| {
        CoreError::Backend(format!(
            "could not find an app, file, or website named '{cleaned}'"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> Vec<StartApp> {
        [
            (
                "Calculator",
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            ),
            ("Google Chrome", "Chrome"),
            ("Microsoft Edge", "MSEdge"),
            ("Microsoft Teams", "MSTeams_8wekyb3d8bbwe!MSTeams"),
            ("Notepad", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            ("Notepad++", "{6D}\\Notepad++\\notepad++.exe"),
            ("Visual Studio Code", "Microsoft.VisualStudioCode"),
            ("Spotify", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
        ]
        .into_iter()
        .map(|(n, i)| StartApp {
            name: n.into(),
            app_id: i.into(),
        })
        .collect()
    }

    #[test]
    fn cleans_trailing_punctuation_and_quotes() {
        assert_eq!(clean_target("notepad."), "notepad");
        assert_eq!(clean_target("  Microsoft Teams. "), "Microsoft Teams");
        assert_eq!(clean_target("\"Notepad.\""), "Notepad");
        assert_eq!(clean_target("calc.exe."), "calc.exe");
        assert_eq!(clean_target("google.com"), "google.com");
    }

    #[test]
    fn maps_friendly_names() {
        assert_eq!(friendly_alias("Notepad"), Some("notepad.exe"));
        assert_eq!(friendly_alias("calculator"), Some("calc.exe"));
        assert_eq!(friendly_alias("the file explorer"), Some("explorer.exe"));
        assert_eq!(friendly_alias("Settings"), Some("ms-settings:"));
        assert_eq!(friendly_alias("Microsoft Teams"), None);
    }

    #[test]
    fn resolves_start_menu_apps() {
        let apps = apps();
        assert_eq!(
            resolve_start_app("Microsoft Teams", &apps).unwrap().app_id,
            "MSTeams_8wekyb3d8bbwe!MSTeams"
        );
        assert_eq!(
            resolve_start_app("teams", &apps).unwrap().name,
            "Microsoft Teams"
        );
        assert_eq!(resolve_start_app("notepad", &apps).unwrap().name, "Notepad");
        assert_eq!(
            resolve_start_app("vs code", &apps).unwrap().name,
            "Visual Studio Code"
        );
        assert_eq!(resolve_start_app("spotify", &apps).unwrap().name, "Spotify");
        assert!(resolve_start_app("nonexistent app xyz", &apps).is_none());
    }

    #[test]
    fn classifies_urls_paths_and_executables() {
        assert!(looks_like_url_or_protocol("https://example.com"));
        assert!(looks_like_url_or_protocol("ms-settings:"));
        assert!(!looks_like_url_or_protocol("C:\\Windows\\notepad.exe"));
        assert!(looks_like_path("C:\\Windows"));
        assert!(looks_like_executable("calc.exe"));
        assert!(looks_like_domain("google.com"));
        assert!(!looks_like_domain("Microsoft Teams"));
    }

    #[test]
    fn normalizes_bare_domains_to_https_urls() {
        assert_eq!(
            normalize_web_target("outlook.com"),
            Some("https://outlook.com".into())
        );
        assert_eq!(
            normalize_web_target("google.com."),
            Some("https://google.com".into())
        );
        assert_eq!(
            normalize_web_target("www.outlook.com"),
            Some("https://www.outlook.com".into())
        );
        assert_eq!(
            normalize_web_target("github.com/openai"),
            Some("https://github.com/openai".into())
        );
        assert_eq!(
            normalize_web_target("https://outlook.com"),
            Some("https://outlook.com".into())
        );
        assert_eq!(normalize_web_target("calc.exe"), None);
        assert_eq!(normalize_web_target("Microsoft Teams"), None);
        assert_eq!(normalize_web_target("website outlook.com"), None);
        assert_eq!(normalize_web_target("C:\\Windows\\notepad.exe"), None);
        assert_eq!(normalize_web_target("notepad"), None);
    }
}
