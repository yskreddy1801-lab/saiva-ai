use saiva_protocol::{parse_line, Command, ParseOutcome};

/// Characters that speech-to-text engines append as sentence punctuation.
/// They are never part of a spoken command, so they are trimmed before matching.
fn is_sentence_punct(c: char) -> bool {
    matches!(
        c,
        '.' | '!' | '?' | ',' | ';' | ':' | '"' | '\'' | '\u{201c}' | '\u{201d}' | '\u{2018}' | '\u{2019}' | '\u{2026}'
    )
}

/// Trim whitespace and trailing sentence punctuation from a spoken phrase,
/// e.g. `"Open notepad."` -> `"Open notepad"`. Interior dots (`calc.exe`,
/// `google.com`) are preserved because only the end of the string is trimmed.
pub fn trim_spoken(text: &str) -> &str {
    text.trim()
        .trim_end_matches(|c: char| is_sentence_punct(c) || c.is_whitespace())
        .trim()
}

/// Trim an `open` target: surrounding quotes/whitespace plus trailing
/// sentence punctuation, keeping interior dots and path separators intact.
pub fn clean_open_target(target: &str) -> String {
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

/// Whole words that mean the user wants to navigate inside the current app
/// (a chat, email, tab, profile, ...) rather than launch a Windows app.
const IN_APP_NOUNS: &[&str] = &[
    "chat", "chats", "message", "messages", "dm", "dms", "email", "emails", "mail", "inbox",
    "thread", "threads", "channel", "channels", "conversation", "conversations", "contact",
    "contacts", "tab", "tabs", "link", "links", "button", "menu", "notification",
    "notifications", "profile", "group", "groups", "meeting", "meetings", "call", "calls",
    "post", "posts", "comment", "comments", "reply", "replies", "search", "first", "second",
    "third", "last", "that", "this", "page",
];

fn is_url_or_path(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.starts_with("ms-settings:")
    {
        return true;
    }
    if target.contains('\\') || target.contains('/') {
        return true;
    }
    // Drive path such as C:\Users\...
    let bytes = target.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// True when an open-target phrase is really in-app navigation and should
/// be planned by the AI brain instead of launching a Windows app.
pub fn is_in_app_open(target: &str) -> bool {
    let target = clean_open_target(target);
    if target.is_empty() || is_url_or_path(&target) {
        return false;
    }
    let words: Vec<String> = target
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if words.len() > 3 {
        return true;
    }
    words.iter().any(|w| IN_APP_NOUNS.contains(&w.as_str()))
}

/// Clean an instant command. Returns None when an open target is really
/// in-app navigation, so the request is routed to the AI brain.
fn normalize(mut cmd: Command) -> Option<Command> {
    if let Command::Open { target } = &mut cmd {
        *target = clean_open_target(target);
        if target.is_empty() || is_in_app_open(target) {
            return None;
        }
    }
    Some(cmd)
}

/// Instant local commands skip the LLM. They still pass through the safety gate.
pub fn instant_command(text: &str) -> Option<Command> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(cmd) = match_instant(trimmed) {
        return normalize(cmd);
    }
    // Voice transcripts usually end with sentence punctuation ("Scroll down!").
    // Retry once with it removed. `type ...` keeps its punctuation verbatim.
    let stripped = trim_spoken(trimmed);
    if stripped.len() != trimmed.len()
        && !stripped.to_ascii_lowercase().starts_with("type ")
        && !stripped.is_empty()
    {
        if let Some(cmd) = match_instant(stripped) {
            return normalize(cmd);
        }
    }
    None
}

fn match_instant(trimmed: &str) -> Option<Command> {
    if let ParseOutcome::Command(cmd) = parse_line(trimmed) {
        return Some(cmd);
    }
    let lower = trimmed.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "scroll down" | "scroll downwards" => "scroll down",
        "scroll up" | "scroll upwards" => "scroll up",
        "scroll left" => "scroll left",
        "scroll right" => "scroll right",
        "next tab" => "press ctrl+tab",
        "previous tab" | "prev tab" => "press ctrl+shift+tab",
        "zoom in" => "press ctrl+=",
        "zoom out" => "press ctrl+-",
        "close tab" => "press ctrl+w",
        "new tab" => "press ctrl+t",
        "copy" => "press ctrl+c",
        "paste" => "press ctrl+v",
        "undo" => "press ctrl+z",
        "select all" => "press ctrl+a",
        "press enter" | "hit enter" => "press enter",
        "press escape" | "press esc" => "press esc",
        other => {
            if let Some(rest) = other.strip_prefix("type ") {
                return Some(Command::Type {
                    text: rest.to_string(),
                });
            }
            if let Some(rest) = other.strip_prefix("open ") {
                return Some(Command::Open {
                    target: trimmed[trimmed.len() - rest.len()..].to_string(),
                });
            }
            if let Some(rest) = other.strip_prefix("launch ") {
                return Some(Command::Open {
                    target: trimmed[trimmed.len() - rest.len()..].to_string(),
                });
            }
            if let Some(rest) = other.strip_prefix("press ") {
                return match parse_line(&format!("press {rest}")) {
                    ParseOutcome::Command(cmd) => Some(cmd),
                    _ => None,
                };
            }
            return None;
        }
    };
    match parse_line(mapped) {
        ParseOutcome::Command(cmd) => Some(cmd),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_target(text: &str) -> Option<String> {
        match instant_command(text) {
            Some(Command::Open { target }) => Some(target),
            _ => None,
        }
    }

    #[test]
    fn maps_common_phrases_without_a_model() {
        assert!(matches!(
            instant_command("scroll down"),
            Some(Command::Scroll { dy, .. }) if dy < 0
        ));
        assert!(matches!(
            instant_command("next tab"),
            Some(Command::Press { keys }) if keys == vec!["ctrl".to_string(), "tab".to_string()]
        ));
        assert!(matches!(
            instant_command("type hello"),
            Some(Command::Type { text }) if text == "hello"
        ));
        assert!(instant_command("please write a poem about rain").is_none());
    }

    #[test]
    fn strips_trailing_asr_punctuation_from_open_targets() {
        assert_eq!(open_target("Open notepad.").as_deref(), Some("notepad"));
        assert_eq!(
            open_target("Open Microsoft Teams.").as_deref(),
            Some("Microsoft Teams")
        );
        assert_eq!(open_target("open calculator!").as_deref(), Some("calculator"));
        assert_eq!(open_target("Open WhatsApp?").as_deref(), Some("WhatsApp"));
        assert_eq!(open_target("Launch Spotify.").as_deref(), Some("Spotify"));
        assert_eq!(
            open_target("open \"Visual Studio Code.\"").as_deref(),
            Some("Visual Studio Code")
        );
    }

    #[test]
    fn keeps_interior_dots_in_open_targets() {
        assert_eq!(open_target("Open calc.exe.").as_deref(), Some("calc.exe"));
        assert_eq!(open_target("Open calc.exe").as_deref(), Some("calc.exe"));
        assert_eq!(
            open_target("open google.com.").as_deref(),
            Some("google.com")
        );
        assert_eq!(
            open_target("open https://example.com/a.b").as_deref(),
            Some("https://example.com/a.b")
        );
    }

    #[test]
    fn strips_trailing_punctuation_from_spoken_phrases() {
        assert!(matches!(
            instant_command("Scroll down!"),
            Some(Command::Scroll { dy, .. }) if dy < 0
        ));
        assert!(matches!(
            instant_command("Scroll up."),
            Some(Command::Scroll { dy, .. }) if dy > 0
        ));
        assert!(matches!(
            instant_command("Next tab."),
            Some(Command::Press { keys }) if keys == vec!["ctrl".to_string(), "tab".to_string()]
        ));
        assert!(instant_command("Please write a poem.").is_none());
    }

    #[test]
    fn in_app_open_requests_route_to_the_brain() {
        for phrase in [
            "Open Vani Korivi chat.",
            "Open backend chat",
            "open first email",
            "open messages",
            "open profile",
            "open channel",
            "open thread",
            "open tab",
            "open inbox",
            "open meeting",
            "open call",
            "open the quarterly planning document folder",
        ] {
            assert!(instant_command(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn genuine_app_launches_stay_instant() {
        assert_eq!(open_target("Open notepad.").as_deref(), Some("notepad"));
        assert_eq!(
            open_target("Open Microsoft Teams.").as_deref(),
            Some("Microsoft Teams")
        );
        assert_eq!(open_target("Open calc.exe.").as_deref(), Some("calc.exe"));
        assert_eq!(
            open_target("Open Google Chrome.").as_deref(),
            Some("Google Chrome")
        );
        assert_eq!(
            open_target("Open https://example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            open_target("Launch Visual Studio Code").as_deref(),
            Some("Visual Studio Code")
        );
    }

    #[test]
    fn pane_scroll_requests_route_to_the_brain() {
        assert!(instant_command("scroll down chat window").is_none());
        assert!(instant_command("Scroll down the chat window.").is_none());
        assert!(instant_command(
            "go to calendar and check for the meeting which got scheduled for me today"
        )
        .is_none());
        assert!(matches!(
            instant_command("scroll down"),
            Some(Command::Scroll { .. })
        ));
    }

    #[test]
    fn typed_text_keeps_its_punctuation() {
        assert!(matches!(
            instant_command("type hello."),
            Some(Command::Type { text }) if text == "hello."
        ));
    }
}
