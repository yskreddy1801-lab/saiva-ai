use futures_util::StreamExt;
use saiva_core::{
    execute_command, instant_command, CoreError, DesktopBackends, ExecReport, Session,
};
use saiva_protocol::{Origin, ParseOutcome, StreamingLineParser};

use crate::error::BrainError;
use crate::provider::BrainStream;
use crate::router::{local_decide_addressed, RoutePlan};

#[derive(Debug, Default)]
pub struct TurnLog {
    pub reports: Vec<ExecReport>,
    pub rejected: Vec<String>,
    pub skipped_llm: bool,
}

/// Instant local commands skip the LLM. Everything else streams line-by-line
/// through parse → safety → execute while the model is still writing.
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
    let mut stream = match stream {
        Some(s) => s,
        None => {
            let hint = screen_labels_hint(backends);
            crate::provider::stream_brain(&plan.brain, user_text, &hint).await?
        }
    };
    let mut parser = StreamingLineParser::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        for outcome in parser.push(&chunk) {
            apply_outcome(session, backends, outcome, &mut log)?;
            if log
                .reports
                .last()
                .is_some_and(|r| r.outcome == saiva_core::ExecOutcome::Done)
            {
                return Ok(log);
            }
        }
    }
    for outcome in parser.finish() {
        apply_outcome(session, backends, outcome, &mut log)?;
    }
    Ok(log)
}

/// Summarize visible accessibility labels so the planner can fuzzy-match
/// spoken names (e.g. "Vani Korivi") against what is on screen. Password
/// fields are never included.
fn screen_labels_hint(backends: &mut DesktopBackends) -> String {
    let Ok(nodes) = backends.accessibility.refresh() else {
        return String::new();
    };
    let mut labels: Vec<String> = Vec::new();
    for node in nodes {
        if node.is_password {
            continue;
        }
        let name = node.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            continue;
        }
        let entry = if node.role.trim().is_empty() {
            format!("#{} {}", node.id, name)
        } else {
            format!("#{} {} ({})", node.id, name, node.role.trim())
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
            "Visible accessibility elements on screen (#id name (role)):\n{}",
            labels.join("\n")
        )
    }
}

fn apply_outcome(
    session: &mut Session,
    backends: &mut DesktopBackends,
    outcome: ParseOutcome,
    log: &mut TurnLog,
) -> Result<(), BrainError> {
    match outcome {
        ParseOutcome::Ignored => Ok(()),
        ParseOutcome::Rejected { line, error } => {
            log.rejected.push(format!("{line}: {error}"));
            Ok(())
        }
        ParseOutcome::Command(cmd) => {
            match execute_command(session, backends, &cmd, Origin::Model) {
                Ok(report) => {
                    log.reports.push(report);
                    Ok(())
                }
                Err(CoreError::Stopped | CoreError::Paused) => Ok(()),
                Err(err) => Err(err.into()),
            }
        }
    }
}
