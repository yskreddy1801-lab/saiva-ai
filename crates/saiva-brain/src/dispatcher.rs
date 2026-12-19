use futures_util::StreamExt;
use saiva_core::{
    execute_command, instant_command, CoreError, DesktopBackends, ExecOutcome, ExecReport,
    ExecutionMode, Session, SessionState,
};
use saiva_protocol::{Command, Origin, ParseOutcome, StreamingLineParser};

use crate::error::BrainError;
use crate::provider::BrainStream;
use crate::router::{local_decide_addressed, RoutePlan};

/// Maximum observe -> act -> re-observe iterations per user request.
pub const MAX_STEPS: usize = 6;
/// Time for the UI to settle after actions before the next observation.
const SETTLE_MS: u64 = 600;

#[derive(Debug, Default)]
pub struct TurnLog {
    pub reports: Vec<ExecReport>,
    pub rejected: Vec<String>,
    pub skipped_llm: bool,
}

/// What one planner step produced.
#[derive(Debug, Default)]
struct StepResult {
    acted: bool,
    done: bool,
    interrupted: bool,
    commands: usize,
}

/// Instant local commands skip the LLM. Everything else runs a multi-step
/// observe -> act -> re-observe loop: each step sends a fresh screenshot plus
/// accessibility labels (with #id and screen coordinates) to the planner,
/// executes the returned commands, and re-observes unless the planner said
/// done or performed no UI actions.
pub async fn run_turn(
    plan: &RoutePlan,
    session: &mut Session,
    backends: &mut DesktopBackends,
    user_text: &str,
    stream: Option<BrainStream>,
) -> Result<TurnLog, BrainError> {
    let mut log = TurnLog::default();
    if !local_decide_addressed(user_text) {
        return Ok(log);
    }
    if let Some(cmd) = instant_command(user_text) {
        log.skipped_llm = true;
        session.think();
        match execute_command(session, backends, &cmd, Origin::LocalUser) {
            Ok(report) => log.reports.push(report),
            Err(CoreError::Stopped | CoreError::Paused) => {}
            Err(err) => return Err(err.into()),
        }
        return Ok(log);
    }

    session.think();
    // A caller-supplied stream (tests, replays) is a single planner response.
    if let Some(stream) = stream {
        run_planner_stream(session, backends, stream, &mut log).await?;
        return Ok(log);
    }

    run_observed_loop(session, backends, user_text, &mut log, |prompt, hint, jpeg| {
        let binding = plan.brain.clone();
        async move { crate::provider::stream_brain_observed(&binding, &prompt, &hint, jpeg).await }
    })
    .await?;
    Ok(log)
}

async fn run_observed_loop<F, Fut>(
    session: &mut Session,
    backends: &mut DesktopBackends,
    user_text: &str,
    log: &mut TurnLog,
    mut planner: F,
) -> Result<(), BrainError>
where
    F: FnMut(String, String, Option<Vec<u8>>) -> Fut,
    Fut: std::future::Future<Output = Result<BrainStream, BrainError>>,
{
    let mut history: Vec<String> = Vec::new();
    for step in 1..=MAX_STEPS {
        if matches!(session.state, SessionState::Stopped | SessionState::Paused) {
            break;
        }
        let observation = observe_screen(backends);
        let prompt = step_prompt(user_text, step, &history);
        let before = log.reports.len();
        let stream = planner(prompt, observation.hint, observation.jpeg).await?;
        let result = run_planner_stream(session, backends, stream, log).await?;
        for report in &log.reports[before..] {
            history.push(format!("Step {step} executed: {}", report.detail));
        }
        if result.interrupted || result.done || !result.acted {
            break;
        }
        // Dry-run never changes the screen, so further observation adds nothing.
        if session.mode == ExecutionMode::DryRun || step == MAX_STEPS {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(SETTLE_MS)).await;
    }
    Ok(())
}

fn step_prompt(user_text: &str, step: usize, history: &[String]) -> String {
    if history.is_empty() && step == 1 {
        return user_text.to_string();
    }
    format!(
        "{user_text}\n\nThis is observation step {step} of {MAX_STEPS} for the same request. Actions already taken:\n{}\nLook at the fresh screenshot and elements, continue the task, and emit done only when the entire request is complete.",
        if history.is_empty() {
            "(none)".to_string()
        } else {
            history.join("\n")
        }
    )
}

async fn run_planner_stream(
    session: &mut Session,
    backends: &mut DesktopBackends,
    mut stream: BrainStream,
    log: &mut TurnLog,
) -> Result<StepResult, BrainError> {
    let mut result = StepResult::default();
    let before = log.reports.len();
    let mut parser = StreamingLineParser::new();
    let mut finished = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        for outcome in parser.push(&chunk) {
            if finished {
                continue;
            }
            if apply_outcome(session, backends, outcome, log, &mut result)? {
                finished = true;
            }
        }
    }
    if !finished {
        for outcome in parser.finish() {
            if finished {
                continue;
            }
            if apply_outcome(session, backends, outcome, log, &mut result)? {
                finished = true;
            }
        }
    }
    result.commands = log.reports.len() - before;
    Ok(result)
}

struct Observation {
    hint: String,
    jpeg: Option<Vec<u8>>,
}

fn observe_screen(backends: &mut DesktopBackends) -> Observation {
    let mut hint = screen_labels_hint(backends);
    let mut jpeg = None;
    if let Ok(frame) = backends.capture.capture() {
        let dims = format!(
            "Screen size: {}x{} pixels. Coordinates below and in click/move commands are screen pixels.",
            frame.width, frame.height
        );
        hint = if hint.is_empty() {
            dims
        } else {
            format!("{dims}\n{hint}")
        };
        if !frame.private_mode && !frame.jpeg.is_empty() {
            jpeg = Some(frame.jpeg);
        }
    }
    Observation { hint, jpeg }
}

/// Summarize visible accessibility labels so the planner can fuzzy-match
/// spoken names (e.g. "Vani Korivi") against what is on screen. Password
/// fields are never included. Each line carries the #id and the element's
/// center coordinates: "#12 Calendar (Button) @ (24,195)".
pub fn screen_labels_hint(backends: &mut DesktopBackends) -> String {
    let Ok(nodes) = backends.accessibility.refresh() else {
        return String::new();
    };
    format_labels(&nodes)
}

pub fn format_labels(nodes: &[saiva_core::AccessibilityNode]) -> String {
    let mut labels: Vec<String> = Vec::new();
    for node in nodes {
        if node.is_password {
            continue;
        }
        let name = node.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            continue;
        }
        let (bx, by, bw, bh) = node.bounds;
        let (cx, cy) = (bx + bw / 2, by + bh / 2);
        let entry = if node.role.trim().is_empty() {
            format!("#{} {} @ ({cx},{cy})", node.id, name)
        } else {
            format!("#{} {} ({}) @ ({cx},{cy})", node.id, name, node.role.trim())
        };
        if !labels.iter().any(|l| l == &entry) {
            labels.push(entry);
        }
        if labels.len() >= 120 {
            break;
        }
    }
    if labels.is_empty() {
        String::new()
    } else {
        format!(
            "Visible accessibility elements on screen (#id name (role) @ (x,y) center):\n{}",
            labels.join("\n")
        )
    }
}

fn is_ui_action(cmd: &Command) -> bool {
    !matches!(
        cmd,
        Command::Say { .. } | Command::Done { .. } | Command::Wait { .. } | Command::Guide(_)
    )
}

/// Apply one parsed line. Returns true when the planner emitted done.
fn apply_outcome(
    session: &mut Session,
    backends: &mut DesktopBackends,
    outcome: ParseOutcome,
    log: &mut TurnLog,
    result: &mut StepResult,
) -> Result<bool, BrainError> {
    match outcome {
        ParseOutcome::Ignored => Ok(false),
        ParseOutcome::Rejected { line, error } => {
            log.rejected.push(format!("{line}: {error}"));
            Ok(false)
        }
        ParseOutcome::Command(cmd) => {
            let action = is_ui_action(&cmd);
            let is_done = matches!(cmd, Command::Done { .. });
            match execute_command(session, backends, &cmd, Origin::Model) {
                Ok(report) => {
                    if report.outcome == ExecOutcome::Done {
                        result.done = true;
                    }
                    if action {
                        result.acted = true;
                    }
                    if report.outcome == ExecOutcome::WaitingConfirm {
                        result.interrupted = true;
                    }
                    log.reports.push(report);
                }
                Err(CoreError::Stopped | CoreError::Paused) => {
                    result.interrupted = true;
                    return Ok(true);
                }
                Err(err) => return Err(err.into()),
            }
            if is_done {
                result.done = true;
            }
            Ok(result.done)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_core::AccessibilityNode;

    #[test]
    fn labels_include_ids_roles_and_center_coordinates() {
        let nodes = vec![
            AccessibilityNode {
                id: 12,
                name: "Calendar".into(),
                role: "Button".into(),
                is_password: false,
                enabled: true,
                bounds: (10, 180, 28, 30),
            },
            AccessibilityNode {
                id: 13,
                name: "secret".into(),
                role: "Edit".into(),
                is_password: true,
                enabled: true,
                bounds: (0, 0, 10, 10),
            },
        ];
        let hint = format_labels(&nodes);
        assert!(hint.contains("#12 Calendar (Button) @ (24,195)"), "{hint}");
        assert!(!hint.contains("secret"));
    }

    fn stream_of(lines: &str) -> BrainStream {
        let owned = lines.to_string();
        Box::pin(futures_util::stream::iter(vec![Ok(owned)]))
    }

    #[tokio::test]
    async fn multistep_loop_reobserves_until_done() {
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        let mut log = TurnLog::default();
        let mut calls: Vec<String> = Vec::new();
        let responses = [
            "click 100 100\n",
            "say \"You have 2 meetings today\"\ndone \"checked calendar\"\n",
        ];
        run_observed_loop(
            &mut session,
            &mut backends,
            "go to calendar and check for the meeting which got scheduled for me today",
            &mut log,
            |prompt, _hint, _jpeg| {
                let idx = calls.len();
                calls.push(prompt);
                let body = responses[idx.min(responses.len() - 1)];
                async move { Ok(stream_of(body)) }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[1].contains("observation step 2"));
        assert!(calls[1].contains("Step 1 executed"));
        assert!(log.reports.iter().any(|r| r.detail.contains("2 meetings")));
        assert!(log.reports.iter().any(|r| r.outcome == ExecOutcome::Done));
    }

    #[tokio::test]
    async fn multistep_loop_stops_at_max_steps() {
        let fake = saiva_core::FakeDesktop::default();
        let mut backends = fake.into_backends();
        let mut session = Session::new(ExecutionMode::Drive);
        let mut log = TurnLog::default();
        let mut calls = 0usize;
        run_observed_loop(
            &mut session,
            &mut backends,
            "keep going",
            &mut log,
            |_p, _h, _j| {
                calls += 1;
                async move { Ok(stream_of("scroll down\n")) }
            },
        )
        .await
        .unwrap();
        assert_eq!(calls, MAX_STEPS);
    }

    #[test]
    fn step_prompt_carries_history() {
        let p = step_prompt("go to calendar", 2, &["Step 1 executed: press #12".into()]);
        assert!(p.contains("observation step 2"));
        assert!(p.contains("Step 1 executed: press #12"));
        assert_eq!(step_prompt("hello", 1, &[]), "hello");
    }
}
