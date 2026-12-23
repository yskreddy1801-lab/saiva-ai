use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Terminal;
use saiva_core::HudPill;
use saiva_daemon::client_call;
use saiva_protocol::{IpcMethod, IpcRequest};
use serde_json::{json, Value};

struct UiState {
    connected: bool,
    pill: String,
    mode: String,
    brain: String,
    stt: String,
    last_transcript: String,
    last_command: String,
    input_mode: bool,
    input: String,
    logs: Vec<String>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            connected: false,
            pill: "Offline".into(),
            mode: "dry_run".into(),
            brain: "fake:demo".into(),
            stt: "parakeet:v3".into(),
            last_transcript: "-".into(),
            last_command: "-".into(),
            input_mode: false,
            input: String::new(),
            logs: vec!["Connecting to SaiVa daemon...".into()],
        }
    }
}

impl UiState {
    fn push_log(&mut self, line: impl Into<String>) {
        self.logs.push(line.into());
        if self.logs.len() > 8 {
            self.logs.remove(0);
        }
    }

    fn apply_status(&mut self, val: &Value) {
        self.connected = true;
        if let Some(p) = val["pill"].as_str() {
            self.pill = p.to_string();
        }
        if let Some(b) = val["brain"].as_str() {
            self.brain = b.to_string();
        }
        if let Some(s) = val["stt"].as_str() {
            self.stt = s.to_string();
        }
        if let Some(m) = val["session"]["mode"].as_str() {
            self.mode = m.to_string();
        }
        if let Some(t) = val["session"]["last_transcript"].as_str() {
            if !t.is_empty() {
                self.last_transcript = t.to_string();
            }
        }
        if let Some(c) = val["session"]["last_command"].as_str() {
            if !c.is_empty() {
                self.last_command = c.to_string();
            }
        }
    }
}

pub async fn run_tui() -> io::Result<()> {
    enable_raw_mode()?;
    io::stdout().execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    let mut state = UiState::default();
    let mut last_poll = Instant::now() - Duration::from_secs(5);

    let result = loop {
        if last_poll.elapsed() >= Duration::from_millis(400) {
            match client_call(IpcRequest::new("ui-status", IpcMethod::Status, json!({}))).await {
                Ok(resp) if resp.ok => {
                    let was_connected = state.connected;
                    if let Some(val) = resp.result {
                        state.apply_status(&val);
                    }
                    if !was_connected {
                        state.push_log(format!(
                            "Connected to daemon (brain: {}, stt: {})",
                            state.brain, state.stt
                        ));
                    }
                }
                _ => {
                    if state.connected {
                        state.push_log("Daemon disconnected. Start with: saiva daemon");
                    }
                    state.connected = false;
                    state.pill = "Offline".into();
                }
            }
            last_poll = Instant::now();
        }

        terminal.draw(|frame| draw(frame, &state))?;

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if state.input_mode {
                    match key.code {
                        KeyCode::Esc => {
                            state.input_mode = false;
                            state.input.clear();
                        }
                        KeyCode::Backspace => {
                            state.input.pop();
                        }
                        KeyCode::Enter => {
                            let cmd = state.input.trim().to_string();
                            state.input_mode = false;
                            state.input.clear();
                            if !cmd.is_empty() {
                                state.push_log(format!("> {cmd}"));
                                let mode = state.mode.clone();
                                match client_call(IpcRequest::new(
                                    "ui-run",
                                    IpcMethod::Run,
                                    json!({"text": cmd, "mode": mode}),
                                ))
                                .await
                                {
                                    Ok(resp) if resp.ok => {
                                        let reports = resp
                                            .result
                                            .as_ref()
                                            .and_then(|v| v["reports"].as_array())
                                            .map(|arr| {
                                                arr.iter()
                                                    .filter_map(|v| v.as_str())
                                                    .collect::<Vec<_>>()
                                                    .join(" | ")
                                            })
                                            .unwrap_or_else(|| "ok".into());
                                        state.push_log(format!("  -> {reports}"));
                                    }
                                    Ok(resp) => {
                                        state.push_log(format!(
                                            "  ! {}",
                                            resp.error.unwrap_or_else(|| "command failed".into())
                                        ));
                                    }
                                    Err(err) => state.push_log(format!("  ! {err}")),
                                }
                                last_poll = Instant::now() - Duration::from_secs(5);
                            }
                        }
                        KeyCode::Char(ch) => state.input.push(ch),
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Char('Q') => break Ok(()),
                        KeyCode::Char('/') | KeyCode::Enter => {
                            state.input_mode = true;
                            state.input.clear();
                        }
                        KeyCode::Char('l') | KeyCode::Char('L') => {
                            let _ = client_call(IpcRequest::new(
                                "ui-listen",
                                IpcMethod::Listen,
                                json!({}),
                            ))
                            .await;
                            state.push_log("Switched to Listening");
                            last_poll = Instant::now() - Duration::from_secs(5);
                        }
                        KeyCode::Char('p') | KeyCode::Char('P') => {
                            let _ = client_call(IpcRequest::new(
                                "ui-pause",
                                IpcMethod::Pause,
                                json!({}),
                            ))
                            .await;
                            state.push_log("Paused");
                            last_poll = Instant::now() - Duration::from_secs(5);
                        }
                        KeyCode::Char('s') | KeyCode::Char('S') => {
                            let _ =
                                client_call(IpcRequest::new("ui-stop", IpcMethod::Stop, json!({})))
                                    .await;
                            state.push_log("Stopped session");
                            last_poll = Instant::now() - Duration::from_secs(5);
                        }
                        _ => {}
                    }
                }
            }
        }
    };
    disable_raw_mode()?;
    io::stdout().execute(LeaveAlternateScreen)?;
    result
}

fn pill_color(pill: &str) -> Color {
    match pill {
        "Listening" => Color::Green,
        "Thinking" => Color::Cyan,
        "Acting" => Color::Magenta,
        "Confirm" => Color::Yellow,
        "Paused" => Color::Gray,
        "Offline" => Color::Red,
        _ => Color::DarkGray,
    }
}

fn draw(frame: &mut ratatui::Frame, state: &UiState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(6),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(frame.area());

    let dot_style = Style::default()
        .fg(pill_color(&state.pill))
        .add_modifier(Modifier::BOLD);
    let header = Line::from(vec![
        Span::styled(" \u{25CF} ", dot_style),
        Span::styled(
            format!("SaiVa \u{00B7} {}", state.pill),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "   |   mode: {}   |   brain: {}   |   stt: {}",
            state.mode, state.brain, state.stt
        )),
    ]);
    frame.render_widget(
        Paragraph::new(header).block(
            Block::default()
                .borders(Borders::ALL)
                .title("SaiVa Live HUD"),
        ),
        chunks[0],
    );

    let session_lines = vec![
        Line::from(format!(" Live transcript : {}", state.last_transcript)),
        Line::from(format!(" Last action     : {}", state.last_command)),
        Line::from(format!(
            " Daemon IPC      : {}",
            if state.connected {
                "connected (\\\\.\\pipe\\saiva)"
            } else {
                "offline - run saiva daemon"
            }
        )),
    ];
    frame.render_widget(
        Paragraph::new(session_lines)
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title("Session")),
        chunks[1],
    );

    let log_lines: Vec<Line> = state
        .logs
        .iter()
        .map(|l| Line::from(format!(" {l}")))
        .collect();
    frame.render_widget(
        Paragraph::new(log_lines)
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title("Activity")),
        chunks[2],
    );

    let footer_widget = if state.input_mode {
        Paragraph::new(format!(" > {}_", state.input)).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Run Command (Enter to send · Esc to cancel)")
                .border_style(Style::default().fg(Color::Cyan)),
        )
    } else {
        Paragraph::new(
            " [L] Listen/Resume   [P] Pause   [/] or [Enter] Run Command   [S] Stop   [Q] Quit",
        )
        .block(Block::default().borders(Borders::ALL).title("Controls"))
    };
    frame.render_widget(footer_widget, chunks[3]);
}

/// Headless snapshot used by tests.
pub fn snapshot_lines(pill: HudPill) -> Vec<String> {
    vec![
        format!("HUD {}", pill.label()),
        "Listening / Thinking / Acting / Confirm / Paused".into(),
    ]
}
