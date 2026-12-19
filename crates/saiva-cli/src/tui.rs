use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Terminal;
use saiva_core::{ExecutionMode, HudPill};
use saiva_daemon::Owner;

pub async fn run_tui() -> io::Result<()> {
    enable_raw_mode()?;
    io::stdout().execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    let mut owner = Owner::start(ExecutionMode::DryRun).map_err(io::Error::other)?;
    owner.session.listen();
    let result = loop {
        let pill = owner.pill();
        terminal.draw(|frame| draw(frame, pill, &owner))?;
        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.code == KeyCode::Char('q') || key.code == KeyCode::Esc {
                    break Ok(());
                }
            }
        }
        owner.poll_local().await;
    };
    disable_raw_mode()?;
    io::stdout().execute(LeaveAlternateScreen)?;
    result
}

fn draw(frame: &mut ratatui::Frame, pill: HudPill, owner: &Owner) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(3),
        ])
        .split(frame.area());
    frame.render_widget(
        Paragraph::new(format!(
            " SaiVa  [{}]  voice-first desktop agent",
            pill.label()
        ))
        .block(Block::default().borders(Borders::ALL).title("HUD")),
        chunks[0],
    );
    let status = owner.session.status();
    frame.render_widget(
        Paragraph::new(format!(
            "mode: {}\nstate: {:?}\nlast: {}\nspeech: free local parakeet:v3 (default)\nkeys: q quit",
            status.mode.as_str(),
            status.state,
            status.last_command.unwrap_or_else(|| "-".into())
        ))
        .block(Block::default().borders(Borders::ALL).title("Session")),
        chunks[1],
    );
    frame.render_widget(
        Paragraph::new("Speak or type. Instant commands skip the model. Esc twice stops.")
            .block(Block::default().borders(Borders::ALL).title("Hint")),
        chunks[2],
    );
}

/// Headless snapshot used by tests.
pub fn snapshot_lines(pill: HudPill) -> Vec<String> {
    vec![
        format!("HUD {}", pill.label()),
        "Listening / Thinking / Acting / Confirm / Paused".into(),
    ]
}
