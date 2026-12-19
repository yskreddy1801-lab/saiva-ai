use saiva_brain::{run_turn, AppConfig, RoutePlan};
use saiva_core::{ExecutionMode, FakeDesktop, Session};

#[tokio::test]
async fn instant_command_skips_the_llm() {
    let plan = RoutePlan::from_config(&AppConfig::default()).unwrap();
    let fake = FakeDesktop::default();
    let mut backends = fake.into_backends();
    let mut session = Session::new(ExecutionMode::DryRun);
    let log = run_turn(&plan, &mut session, &mut backends, "scroll down", None)
        .await
        .unwrap();
    assert!(log.skipped_llm);
    assert!(!log.reports.is_empty());
}

#[tokio::test]
async fn streaming_dispatcher_executes_demo_lines() {
    let plan = RoutePlan::from_config(&AppConfig::default()).unwrap();
    let fake = FakeDesktop::default();
    let mut backends = fake.into_backends();
    let mut session = Session::new(ExecutionMode::DryRun);
    let log = run_turn(
        &plan,
        &mut session,
        &mut backends,
        "please organize the desktop",
        None,
    )
    .await
    .unwrap();
    assert!(!log.skipped_llm);
    assert!(log.reports.iter().any(|r| r.detail.contains("click")
        || r.detail.contains("demo")
        || r.detail.contains("Planning")));
}
