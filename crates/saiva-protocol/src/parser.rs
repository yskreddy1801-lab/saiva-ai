use crate::command::{parse_element_id, Command, GuideShape, MouseButton, ParseOutcome, ScrollDir};
use crate::ProtocolError;

/// Incremental parser that yields complete command lines while a model is still
/// streaming. Bytes may arrive mid-line; only a newline (or `finish`) emits.
#[derive(Debug, Default, Clone)]
pub struct StreamingLineParser {
    buf: String,
}

impl StreamingLineParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &str) -> Vec<ParseOutcome> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(idx) = self.buf.find('\n') {
            let mut line = self.buf[..idx].to_string();
            if line.ends_with('\r') {
                line.pop();
            }
            self.buf.drain(..=idx);
            out.push(parse_line(&line));
        }
        out
    }

    pub fn finish(&mut self) -> Vec<ParseOutcome> {
        if self.buf.is_empty() {
            return Vec::new();
        }
        let line = std::mem::take(&mut self.buf);
        vec![parse_line(&line)]
    }

    pub fn pending(&self) -> &str {
        &self.buf
    }
}

/// Parse one complete line of the SaiVa command grammar.
pub fn parse_line(raw: &str) -> ParseOutcome {
    let cleaned = clean_line(raw);
    if cleaned.is_empty() {
        return ParseOutcome::Ignored;
    }
    match parse_cleaned(&cleaned) {
        Ok(Some(cmd)) => ParseOutcome::Command(cmd),
        Ok(None) => ParseOutcome::Ignored,
        Err(err) => {
            if looks_like_command(&cleaned) {
                ParseOutcome::Rejected {
                    line: cleaned,
                    error: err,
                }
            } else {
                ParseOutcome::Ignored
            }
        }
    }
}

fn clean_line(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    s = s.replace(['\u{201c}', '\u{201d}'], "\"");
    s = s.replace(['\u{2018}', '\u{2019}'], "'");
    while s.starts_with('`') && s.ends_with('`') && s.len() >= 2 {
        s = s[1..s.len() - 1].trim().to_string();
    }
    if let Some(rest) = s.strip_prefix("- ") {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_prefix("* ") {
        s = rest.to_string();
    }
    // Strip numbering like "1." or "1)"
    if let Some((num, rest)) = s.split_once(['.', ')']) {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            s = rest.trim().to_string();
        }
    }
    if let Some(inner) = strip_call_syntax(&s) {
        s = inner;
    }
    s
}

fn strip_call_syntax(s: &str) -> Option<String> {
    let open = s.find('(')?;
    if !s.ends_with(')') {
        return None;
    }
    let verb = s[..open].trim();
    if verb.is_empty() || !verb.chars().all(|c| c.is_ascii_alphabetic() || c == '_') {
        return None;
    }
    let args = s[open + 1..s.len() - 1].trim();
    Some(format!("{verb} {args}"))
}

fn looks_like_command(s: &str) -> bool {
    let verb = s
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        verb.as_str(),
        "click"
            | "double"
            | "double_click"
            | "doubleclick"
            | "move"
            | "hover"
            | "right_click"
            | "rightclick"
            | "swipe"
            | "type"
            | "press"
            | "hold"
            | "release"
            | "scroll"
            | "drag"
            | "focus"
            | "open"
            | "say"
            | "done"
            | "wait"
            | "guide"
            | "circle"
            | "box"
            | "arrow"
            | "label"
            | "clear"
            | "highlight"
    )
}

fn parse_cleaned(s: &str) -> Result<Option<Command>, ProtocolError> {
    let tokens = tokenize(s)?;
    if tokens.is_empty() {
        return Ok(None);
    }
    let verb = tokens[0].to_ascii_lowercase();
    let args = &tokens[1..];
    let cmd = match verb.as_str() {
        "click" => parse_click(args)?,
        "double" | "double_click" | "doubleclick" => {
            if args.len() == 1 && args[0].starts_with('#') {
                Command::ClickElement {
                    id: parse_element_id(&args[0])?,
                    button: MouseButton::Left,
                    count: 2,
                }
            } else {
                expect_len(args, 2, "double X Y or double #N")?;
                Command::Double {
                    x: parse_i32(&args[0])?,
                    y: parse_i32(&args[1])?,
                }
            }
        }
        "move" => {
            expect_len(args, 2, "move X Y")?;
            Command::Move {
                x: parse_i32(&args[0])?,
                y: parse_i32(&args[1])?,
            }
        }
        "hover" => {
            expect_len(args, 2, "hover X Y")?;
            Command::Hover {
                x: parse_i32(&args[0])?,
                y: parse_i32(&args[1])?,
            }
        }
        "right_click" | "rightclick" => {
            if args.len() == 1 && args[0].starts_with('#') {
                Command::ClickElement {
                    id: parse_element_id(&args[0])?,
                    button: MouseButton::Right,
                    count: 1,
                }
            } else {
                expect_len(args, 2, "right_click X Y or right_click #N")?;
                Command::Click {
                    x: parse_i32(&args[0])?,
                    y: parse_i32(&args[1])?,
                    button: MouseButton::Right,
                    count: 1,
                }
            }
        }
        "swipe" => parse_swipe(args)?,
        "type" => parse_type(args)?,
        "press" => parse_press(args)?,
        "hold" => {
            expect_len(args, 1, "hold KEY")?;
            Command::Hold {
                key: normalize_key(&args[0]),
            }
        }
        "release" => {
            expect_len(args, 1, "release KEY")?;
            Command::Release {
                key: normalize_key(&args[0]),
            }
        }
        "scroll" => parse_scroll(args)?,
        "drag" => {
            expect_len(args, 4, "drag X1 Y1 X2 Y2")?;
            Command::Drag {
                x1: parse_i32(&args[0])?,
                y1: parse_i32(&args[1])?,
                x2: parse_i32(&args[2])?,
                y2: parse_i32(&args[3])?,
            }
        }
        "focus" => {
            expect_len(args, 1, "focus #N")?;
            Command::FocusElement {
                id: parse_element_id(&args[0])?,
            }
        }
        "open" => parse_open(args)?,
        "say" => {
            if args.is_empty() {
                return Err(ProtocolError::Malformed("say TEXT".into()));
            }
            Command::Say {
                text: strip_trailing_done(&args.join(" ")),
            }
        }
        "done" => Command::Done {
            summary: if args.is_empty() {
                None
            } else {
                Some(args.join(" "))
            },
        },
        "wait" => {
            expect_len(args, 1, "wait MS")?;
            let ms = parse_i32(&args[0])?;
            if !(0..=10_000).contains(&ms) {
                return Err(ProtocolError::Malformed("wait MS must be 0..=10000".into()));
            }
            Command::Wait { ms: ms as u32 }
        }
        "guide" => parse_guide(args)?,
        "circle" => parse_guide_circle(args)?,
        "box" | "highlight" => parse_guide_box(args)?,
        "arrow" => parse_guide_arrow(args)?,
        "label" => parse_guide_label(args)?,
        "clear" => Command::Guide(GuideShape::Clear),
        _ => return Ok(None),
    };
    Ok(Some(cmd))
}

fn parse_open(args: &[String]) -> Result<Command, ProtocolError> {
    if args.is_empty() {
        return Err(ProtocolError::Malformed("open TARGET".into()));
    }
    if let Some(idx) = args.iter().rposition(|a| a.eq_ignore_ascii_case("in")) {
        if idx > 0 && idx + 1 < args.len() {
            let target = args[..idx].join(" ");
            let browser = args[idx + 1..].join(" ");
            crate::validate_browser_launch_url(&target).map_err(ProtocolError::Malformed)?;
            crate::validate_browser_name(&browser).map_err(ProtocolError::Malformed)?;
            return Ok(Command::Open {
                target,
                browser: Some(browser),
            });
        }
    }
    Ok(Command::Open {
        target: args.join(" "),
        browser: None,
    })
}

fn parse_click(args: &[String]) -> Result<Command, ProtocolError> {
    if !args.is_empty() && args[0].starts_with('#') {
        let id = parse_element_id(&args[0])?;
        let mut button = MouseButton::Left;
        let mut count = 1u8;
        for extra in &args[1..] {
            let lower = extra.to_ascii_lowercase();
            match lower.as_str() {
                "left" => button = MouseButton::Left,
                "right" => button = MouseButton::Right,
                "middle" => button = MouseButton::Middle,
                other if other.starts_with('x') => {
                    count = other[1..].parse().map_err(|_| {
                        ProtocolError::Malformed(format!("bad click count {extra}"))
                    })?;
                    if !(1..=3).contains(&count) {
                        return Err(ProtocolError::Malformed("click count must be 1..=3".into()));
                    }
                }
                _ => {
                    return Err(ProtocolError::Malformed(format!(
                        "unexpected click option {extra}"
                    )));
                }
            }
        }
        return Ok(Command::ClickElement { id, button, count });
    }
    if args.len() < 2 {
        return Err(ProtocolError::Malformed(
            "click X Y [left|right|middle] [xN] or click #N".into(),
        ));
    }
    let x = parse_i32(&args[0])?;
    let y = parse_i32(&args[1])?;
    let mut button = MouseButton::Left;
    let mut count = 1u8;
    for extra in &args[2..] {
        let lower = extra.to_ascii_lowercase();
        match lower.as_str() {
            "left" => button = MouseButton::Left,
            "right" => button = MouseButton::Right,
            "middle" => button = MouseButton::Middle,
            other if other.starts_with('x') => {
                count = other[1..]
                    .parse()
                    .map_err(|_| ProtocolError::Malformed(format!("bad click count `{extra}`")))?;
            }
            _ => {
                return Err(ProtocolError::Malformed(format!(
                    "unexpected click argument `{extra}`"
                )))
            }
        }
    }
    Ok(Command::Click {
        x,
        y,
        button,
        count,
    })
}

fn parse_type(args: &[String]) -> Result<Command, ProtocolError> {
    if args.is_empty() {
        return Err(ProtocolError::Malformed("type TEXT or type #N TEXT".into()));
    }
    if args[0].starts_with('#') {
        if args.len() < 2 {
            return Err(ProtocolError::Malformed("type #N TEXT".into()));
        }
        return Ok(Command::TypeElement {
            id: parse_element_id(&args[0])?,
            text: args[1..].join(" "),
        });
    }
    Ok(Command::Type {
        text: args.join(" "),
    })
}

fn parse_press(args: &[String]) -> Result<Command, ProtocolError> {
    if args.is_empty() {
        return Err(ProtocolError::Malformed("press KEY or press #N".into()));
    }
    if args.len() == 1 && args[0].starts_with('#') {
        return Ok(Command::PressElement {
            id: parse_element_id(&args[0])?,
        });
    }
    let joined = args.join("+");
    let keys: Vec<String> = joined
        .split('+')
        .filter(|k| !k.is_empty())
        .map(normalize_key)
        .collect();
    if keys.is_empty() {
        return Err(ProtocolError::Malformed("press KEY".into()));
    }
    Ok(Command::Press { keys })
}

fn parse_scroll(args: &[String]) -> Result<Command, ProtocolError> {
    if args.is_empty() {
        return Err(ProtocolError::Malformed(
            "scroll down|up|left|right [N] or scroll X Y DX DY".into(),
        ));
    }
    if let Some(dir) = parse_dir(&args[0]) {
        let amount = if args.len() >= 2 {
            parse_i32(&args[1])?
        } else {
            3
        };
        let (dx, dy) = match dir {
            ScrollDir::Up => (0, amount),
            ScrollDir::Down => (0, -amount),
            ScrollDir::Left => (-amount, 0),
            ScrollDir::Right => (amount, 0),
        };
        return Ok(Command::Scroll {
            x: None,
            y: None,
            dx,
            dy,
        });
    }
    if args.len() == 4 {
        return Ok(Command::Scroll {
            x: Some(parse_i32(&args[0])?),
            y: Some(parse_i32(&args[1])?),
            dx: parse_i32(&args[2])?,
            dy: parse_i32(&args[3])?,
        });
    }
    if args.len() == 2 {
        return Ok(Command::Scroll {
            x: None,
            y: None,
            dx: parse_i32(&args[0])?,
            dy: parse_i32(&args[1])?,
        });
    }
    Err(ProtocolError::Malformed("scroll arguments".into()))
}

fn parse_swipe(args: &[String]) -> Result<Command, ProtocolError> {
    if args.is_empty() || args.len() > 2 {
        return Err(ProtocolError::Malformed(
            "swipe up|down|left|right [N]".into(),
        ));
    }
    let dir = parse_dir(&args[0]).ok_or_else(|| {
        ProtocolError::Malformed(format!("unknown swipe direction `{}`", args[0]))
    })?;
    let amount = if args.len() == 2 {
        let n = parse_i32(&args[1])?;
        if !(1..=30).contains(&n) {
            return Err(ProtocolError::Malformed(
                "swipe amount must be 1..=30".into(),
            ));
        }
        n
    } else {
        5
    };
    Ok(Command::Swipe { dir, amount })
}

fn parse_dir(s: &str) -> Option<ScrollDir> {
    match s.to_ascii_lowercase().as_str() {
        "up" => Some(ScrollDir::Up),
        "down" => Some(ScrollDir::Down),
        "left" => Some(ScrollDir::Left),
        "right" => Some(ScrollDir::Right),
        _ => None,
    }
}

fn parse_guide(args: &[String]) -> Result<Command, ProtocolError> {
    if args.is_empty() {
        return Err(ProtocolError::Malformed("guide SHAPE ...".into()));
    }
    match args[0].to_ascii_lowercase().as_str() {
        "circle" => parse_guide_circle(&args[1..]),
        "box" | "highlight" => parse_guide_box(&args[1..]),
        "arrow" => parse_guide_arrow(&args[1..]),
        "label" => parse_guide_label(&args[1..]),
        "clear" => Ok(Command::Guide(GuideShape::Clear)),
        other => Err(ProtocolError::Malformed(format!(
            "unknown guide shape `{other}`"
        ))),
    }
}

fn parse_guide_circle(args: &[String]) -> Result<Command, ProtocolError> {
    expect_len(args, 3, "circle X Y R")?;
    Ok(Command::Guide(GuideShape::Circle {
        x: parse_i32(&args[0])?,
        y: parse_i32(&args[1])?,
        r: parse_i32(&args[2])?,
    }))
}

fn parse_guide_box(args: &[String]) -> Result<Command, ProtocolError> {
    expect_len(args, 4, "box X Y W H")?;
    Ok(Command::Guide(GuideShape::Box {
        x: parse_i32(&args[0])?,
        y: parse_i32(&args[1])?,
        w: parse_i32(&args[2])?,
        h: parse_i32(&args[3])?,
    }))
}

fn parse_guide_arrow(args: &[String]) -> Result<Command, ProtocolError> {
    expect_len(args, 4, "arrow X1 Y1 X2 Y2")?;
    Ok(Command::Guide(GuideShape::Arrow {
        x1: parse_i32(&args[0])?,
        y1: parse_i32(&args[1])?,
        x2: parse_i32(&args[2])?,
        y2: parse_i32(&args[3])?,
    }))
}

fn parse_guide_label(args: &[String]) -> Result<Command, ProtocolError> {
    if args.len() < 3 {
        return Err(ProtocolError::Malformed("label X Y TEXT".into()));
    }
    Ok(Command::Guide(GuideShape::Label {
        x: parse_i32(&args[0])?,
        y: parse_i32(&args[1])?,
        text: args[2..].join(" "),
    }))
}

fn normalize_key(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "control" => "ctrl".into(),
        "option" => "alt".into(),
        "command" | "cmd" | "meta" | "super" => "win".into(),
        "return" => "enter".into(),
        "escape" => "esc".into(),
        "del" | "forwarddelete" => "delete".into(),
        "bksp" => "backspace".into(),
        other => other.to_string(),
    }
}

fn parse_i32(token: &str) -> Result<i32, ProtocolError> {
    let trimmed = token.trim_end_matches(',');
    if let Ok(v) = trimmed.parse::<i32>() {
        return Ok(v);
    }
    if let Ok(v) = trimmed.parse::<f64>() {
        return Ok(v.round() as i32);
    }
    Err(ProtocolError::Malformed(format!(
        "expected number, got `{token}`"
    )))
}

fn expect_len(args: &[String], n: usize, usage: &str) -> Result<(), ProtocolError> {
    if args.len() != n {
        Err(ProtocolError::Malformed(usage.into()))
    } else {
        Ok(())
    }
}

/// Remove command syntax that a planner glued onto the end of a spoken reply,
/// e.g. say "How can I help? ; done" or say "How can I help?"; done, so the
/// user never hears "; done". Only a trailing "; done" marker is removed, so a
/// sentence that genuinely ends with the word "done" is kept.
fn strip_trailing_done(text: &str) -> String {
    let mut s = text.trim().to_string();
    loop {
        let t = s
            .trim_end()
            .trim_end_matches(['.', '!', '"', '\''])
            .trim_end()
            .to_string();
        let lower = t.to_ascii_lowercase();
        if !lower.ends_with("done") || t.len() < 4 {
            break;
        }
        let before = t[..t.len() - 4].trim_end();
        let Some(before) = before.strip_suffix(';') else {
            break;
        };
        let before = before.trim_end();
        if before.is_empty() {
            break;
        }
        s = before.to_string();
    }
    s
}

fn tokenize(s: &str) -> Result<Vec<String>, ProtocolError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    let mut in_quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = in_quote {
            if c == '\\' {
                // Keep UNC / Windows path backslashes. Only unescape quotes and
                // a doubled backslash so `\\server\share\tool.exe` stays intact.
                match chars.peek().copied() {
                    Some('"' | '\'') => {
                        cur.push(chars.next().unwrap());
                    }
                    _ => cur.push('\\'),
                }
            } else if c == q {
                in_quote = None;
                tokens.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                in_quote = Some(c);
            }
            ',' if cur.is_empty() => {}
            c if c.is_whitespace() || c == ',' => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if in_quote.is_some() {
        return Err(ProtocolError::UnterminatedQuote);
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(line: &str) -> Command {
        match parse_line(line) {
            ParseOutcome::Command(c) => c,
            other => panic!("expected command from `{line}`, got {other:?}"),
        }
    }

    #[test]
    fn say_strips_trailing_done_command_syntax() {
        let spoken = |line: &str| match cmd(line) {
            Command::Say { text } => text,
            other => panic!("expected say, got {other:?}"),
        };
        assert_eq!(
            spoken(r#"say "I'm just a desktop assistant. How can I assist you today? ; done""#),
            "I'm just a desktop assistant. How can I assist you today?"
        );
        assert_eq!(spoken(r#"say "Please specify."; done"#), "Please specify.");
        assert_eq!(spoken(r#"say "Please specify." ; done"#), "Please specify.");
        assert_eq!(
            spoken("say Let me know your request. ; done"),
            "Let me know your request."
        );
        assert_eq!(spoken("say \"స్పష్టంగా చెప్పండి. ; done\""), "స్పష్టంగా చెప్పండి.");
        // Genuine sentences ending in "done" are kept.
        assert_eq!(
            spoken(r#"say "The download is done""#),
            "The download is done"
        );
        assert_eq!(spoken(r#"say "All done.""#), "All done.");
        assert_eq!(spoken(r#"say "Done; done? No""#), "Done; done? No");
    }

    #[test]
    fn parses_core_grammar() {
        assert_eq!(
            cmd("click 10 20"),
            Command::Click {
                x: 10,
                y: 20,
                button: MouseButton::Left,
                count: 1
            }
        );
        assert_eq!(
            cmd(r#"type "hello world""#),
            Command::Type {
                text: "hello world".into()
            }
        );
        assert_eq!(
            cmd("press ctrl+t"),
            Command::Press {
                keys: vec!["ctrl".into(), "t".into()]
            }
        );
        assert_eq!(cmd("press #4"), Command::PressElement { id: 4 });
        assert_eq!(
            cmd(r#"type #2 "abc""#),
            Command::TypeElement {
                id: 2,
                text: "abc".into()
            }
        );
        assert_eq!(
            cmd(r#"open "Notepad""#),
            Command::Open {
                target: "Notepad".into(),
                browser: None,
            }
        );
        assert_eq!(
            cmd(r#"open "\\fileserver\share\tool.exe""#),
            Command::Open {
                target: r"\\fileserver\share\tool.exe".into(),
                browser: None,
            }
        );
        assert_eq!(cmd("done"), Command::Done { summary: None });
        assert_eq!(
            cmd("scroll down 5"),
            Command::Scroll {
                x: None,
                y: None,
                dx: 0,
                dy: -5
            }
        );
        assert_eq!(
            cmd("drag 1 2 3 4"),
            Command::Drag {
                x1: 1,
                y1: 2,
                x2: 3,
                y2: 4
            }
        );
        assert_eq!(
            cmd("guide circle 10 20 8"),
            Command::Guide(GuideShape::Circle { x: 10, y: 20, r: 8 })
        );
    }

    #[test]
    fn streaming_parser_emits_on_newline_only() {
        let mut p = StreamingLineParser::new();
        assert!(p.push("cli").is_empty());
        assert!(p.push("ck 1 ").is_empty());
        let first = p.push("2\npress enter\nsa");
        assert_eq!(first.len(), 2);
        assert!(matches!(
            first[0],
            ParseOutcome::Command(Command::Click { .. })
        ));
        assert!(matches!(
            first[1],
            ParseOutcome::Command(Command::Press { .. })
        ));
        let rest = p.finish();
        assert_eq!(rest.len(), 1);
        assert!(matches!(
            rest[0],
            ParseOutcome::Rejected { .. } | ParseOutcome::Ignored
        ));
    }

    #[test]
    fn prose_is_ignored_and_bad_commands_are_rejected() {
        assert_eq!(
            parse_line("I will click the button next."),
            ParseOutcome::Ignored
        );
        assert!(matches!(
            parse_line("click nope"),
            ParseOutcome::Rejected { .. }
        ));
        assert!(matches!(
            parse_line(r#"type "unterminated"#),
            ParseOutcome::Rejected { .. }
        ));
    }

    #[test]
    fn parses_click_element_id_variants() {
        assert_eq!(
            cmd("click #12"),
            Command::ClickElement {
                id: 12,
                button: MouseButton::Left,
                count: 1,
            }
        );
        assert_eq!(
            cmd("click #12 right"),
            Command::ClickElement {
                id: 12,
                button: MouseButton::Right,
                count: 1,
            }
        );
        assert_eq!(
            cmd("double_click #7"),
            Command::ClickElement {
                id: 7,
                button: MouseButton::Left,
                count: 2,
            }
        );
        assert_eq!(
            cmd("right_click #9"),
            Command::ClickElement {
                id: 9,
                button: MouseButton::Right,
                count: 1,
            }
        );
        assert_eq!(
            cmd("double_click 100 200"),
            Command::Double { x: 100, y: 200 }
        );
    }

    #[test]
    fn normalizes_windows_key_aliases() {
        assert_eq!(
            cmd("press cmd+space"),
            Command::Press {
                keys: vec!["win".into(), "space".into()]
            }
        );
        assert_eq!(
            cmd("press option+s"),
            Command::Press {
                keys: vec!["alt".into(), "s".into()]
            }
        );
    }
}

#[cfg(test)]
mod gesture_parser_tests {
    use super::*;

    fn cmd(line: &str) -> Command {
        match parse_line(line) {
            ParseOutcome::Command(c) => c,
            other => panic!("expected command from `{line}`, got {other:?}"),
        }
    }

    #[test]
    fn parses_hover_right_click_and_swipe() {
        assert_eq!(
            parse_line("hover 400 300"),
            ParseOutcome::Command(Command::Hover { x: 400, y: 300 })
        );
        assert_eq!(
            parse_line("right_click 520 180"),
            ParseOutcome::Command(Command::Click {
                x: 520,
                y: 180,
                button: MouseButton::Right,
                count: 1,
            })
        );
        assert_eq!(
            parse_line("swipe down"),
            ParseOutcome::Command(Command::Swipe {
                dir: ScrollDir::Down,
                amount: 5,
            })
        );
        assert_eq!(
            parse_line("swipe left 8"),
            ParseOutcome::Command(Command::Swipe {
                dir: ScrollDir::Left,
                amount: 8,
            })
        );
        assert!(matches!(
            parse_line("swipe diagonal 3"),
            ParseOutcome::Rejected { .. }
        ));
        assert!(matches!(
            parse_line("hover 10"),
            ParseOutcome::Rejected { .. }
        ));
    }

    #[test]
    fn bare_open_https_stays_backwards_compatible() {
        assert_eq!(
            cmd(r#"open "https://youtube.com""#),
            Command::Open {
                target: "https://youtube.com".into(),
                browser: None,
            }
        );
        assert_eq!(
            cmd(r#"open "Google Chrome""#),
            Command::Open {
                target: "Google Chrome".into(),
                browser: None,
            }
        );
    }

    #[test]
    fn browser_targeted_open_parses_and_roundtrips_display() {
        let parsed = cmd(r#"open "https://youtube.com" in "Google Chrome""#);
        assert_eq!(
            parsed,
            Command::Open {
                target: "https://youtube.com".into(),
                browser: Some("Google Chrome".into()),
            }
        );
        assert_eq!(
            parsed.summary(),
            r#"open "https://youtube.com" in "Google Chrome""#
        );
        assert_eq!(cmd(&parsed.summary()), parsed);
    }

    #[test]
    fn browser_targeted_open_rejects_unsafe_urls_and_flag_injection() {
        for line in [
            r#"open "file:///C:/Windows/notepad.exe" in "Chrome""#,
            r#"open "javascript:alert(1)" in "Chrome""#,
            r#"open "https://youtube.com/foo bar" in "Chrome""#,
            "open \"https://youtube.com/\u{0007}\" in \"Chrome\"",
            r#"open "-https://youtube.com" in "Chrome""#,
            r#"open "https://youtube.com" in "-chrome""#,
            r#"open "https://youtube.com" in "chr\"ome""#,
        ] {
            assert!(
                matches!(parse_line(line), ParseOutcome::Rejected { .. }),
                "expected rejection for {line}"
            );
        }
    }
}
