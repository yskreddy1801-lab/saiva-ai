use saiva_protocol::{parse_line, Command, ParseOutcome};

/// Instant local commands skip the LLM. They still pass through the safety gate.
pub fn instant_command(text: &str) -> Option<Command> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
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
                    target: rest.to_string(),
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
}
