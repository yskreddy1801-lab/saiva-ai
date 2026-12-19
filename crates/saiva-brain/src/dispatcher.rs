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
        None => crate::provider::stream_brain(&plan.brain, user_text, "").await?,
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
