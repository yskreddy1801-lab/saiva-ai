use saiva_protocol::Command;

/// Characters that speech-to-text engines append as sentence punctuation.
/// They are never part of a spoken command, so they are trimmed before matching.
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

/// Trim whitespace and trailing sentence punctuation from a spoken phrase,
/// e.g. `"Copy."`, `"Press enter!"` -> `"Copy"`, `"Press enter"`.
/// Interior dots (`calc.exe`, `google.com`) are preserved because only the
/// end of the string is trimmed.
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

/// Unambiguous local session-control reflexes that never need an LLM call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionReflex {
    Stop,
    Pause,
    Resume,
    Confirm,
    Cancel,
}

/// Match strictly unambiguous session-control reflexes (`stop`, `pause`,
/// `resume`, `confirm`, `cancel`). Everything else goes to the AI brain.
pub fn session_reflex(text: &str) -> Option<SessionReflex> {
    let stripped = trim_spoken(text);
    if stripped.is_empty() {
        return None;
    }
    match stripped.to_ascii_lowercase().as_str() {
        "stop" => Some(SessionReflex::Stop),
        "pause" => Some(SessionReflex::Pause),
        "resume" => Some(SessionReflex::Resume),
        "confirm" => Some(SessionReflex::Confirm),
        "cancel" => Some(SessionReflex::Cancel),
        _ => None,
    }
}

/// Instant local desktop reflexes skip the LLM. They still pass through the
/// safety gate. Only unambiguous keyboard reflexes belong here; all natural
/// language requests (including `open ...`, `launch ...`, `go to ...`,
/// `scroll ...`) go directly to the AI brain.
pub fn instant_command(text: &str) -> Option<Command> {
    let stripped = trim_spoken(text);
    if stripped.is_empty() {
        return None;
    }
    let keys: &[&str] = match stripped.to_ascii_lowercase().as_str() {
        "copy" => &["ctrl", "c"],
        "paste" => &["ctrl", "v"],
        "undo" => &["ctrl", "z"],
        "redo" => &["ctrl", "y"],
        "press enter" | "hit enter" => &["enter"],
        "press escape" | "press esc" => &["esc"],
        _ => return None,
    };
    Some(Command::Press {
        keys: keys.iter().map(|k| (*k).to_string()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_only_unambiguous_local_reflexes() {
        assert_eq!(
            instant_command("copy"),
            Some(Command::Press {
                keys: vec!["ctrl".into(), "c".into()]
            })
        );
        assert_eq!(
            instant_command("Paste."),
            Some(Command::Press {
                keys: vec!["ctrl".into(), "v".into()]
            })
        );
        assert_eq!(
            instant_command("undo!"),
            Some(Command::Press {
                keys: vec!["ctrl".into(), "z".into()]
            })
        );
        assert_eq!(
            instant_command("Redo"),
            Some(Command::Press {
                keys: vec!["ctrl".into(), "y".into()]
            })
        );
        assert_eq!(
            instant_command("press enter"),
            Some(Command::Press {
                keys: vec!["enter".into()]
            })
        );
        assert_eq!(
            instant_command("Press escape."),
            Some(Command::Press {
                keys: vec!["esc".into()]
            })
        );
    }

    #[test]
    fn maps_session_control_reflexes() {
        assert_eq!(session_reflex("stop"), Some(SessionReflex::Stop));
        assert_eq!(session_reflex("Pause."), Some(SessionReflex::Pause));
        assert_eq!(session_reflex("resume!"), Some(SessionReflex::Resume));
        assert_eq!(session_reflex("confirm"), Some(SessionReflex::Confirm));
        assert_eq!(session_reflex("Cancel."), Some(SessionReflex::Cancel));
        assert_eq!(session_reflex("stop the music"), None);
        assert_eq!(session_reflex("open notepad"), None);
    }

    #[test]
    fn routes_all_open_scroll_and_natural_language_to_brain() {
        for phrase in [
            "open notepad",
            "Open Microsoft Edge.",
            "open website outlook.com",
            "open outlook",
            "open Vani Korivi chat",
            "launch spotify",
            "go to outlook.com",
            "go to calendar and check today's meetings",
            "scroll down",
            "scroll down chat window",
            "next tab",
            "type hello",
            "please write a poem about rain",
        ] {
            assert!(
                instant_command(phrase).is_none(),
                "expected '{phrase}' to route to AI brain"
            );
            assert!(
                session_reflex(phrase).is_none(),
                "expected '{phrase}' not to match session_reflex"
            );
        }
    }

    #[test]
    fn clean_open_target_trims_quotes_and_trailing_punct() {
        assert_eq!(clean_open_target("notepad."), "notepad");
        assert_eq!(clean_open_target("\"Microsoft Teams.\""), "Microsoft Teams");
        assert_eq!(clean_open_target("outlook.com."), "outlook.com");
    }
}
