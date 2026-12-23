use saiva_core::{
    execute_command, load_rules_file, save_rules_file, scrub_command, scrub_secrets,
    AppPolicyEngine, AuditEntry, AuditEventType, AuditLogger, AuditOutcome, Command, ExecOutcome,
    ExecutionMode, FakeDesktop, Origin, PolicyAction, PolicyDecisionKind, PolicyMatchTarget,
    PolicyRule, Session,
};

#[test]
fn app_and_title_matching_precedence_and_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let json_path = dir.path().join("app_policy.json");

    let mut engine = AppPolicyEngine::new(true, Some(json_path.clone()), Vec::new());
    // Built-ins work out of the box
    assert_eq!(
        engine
            .evaluate(Some("KeePassXC.exe"), Some("Personal.kdbx"))
            .decision,
        PolicyDecisionKind::Block
    );
    assert_eq!(
        engine
            .evaluate(Some("msedge.exe"), Some("Azure Portal - Subscriptions"))
            .decision,
        PolicyDecisionKind::NoCloudVision
    );
    assert_eq!(
        engine
            .evaluate(
                Some("code.exe"),
                Some(".env - saiva-ai - Visual Studio Code")
            )
            .decision,
        PolicyDecisionKind::NoCloudVision
    );
    assert_eq!(
        engine
            .evaluate(Some("notepad.exe"), Some("readme.txt"))
            .decision,
        PolicyDecisionKind::Allow
    );

    // Custom rule save & reload (JSON)
    engine
        .set_rule(
            "slack*",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::App,
        )
        .unwrap();
    engine
        .set_rule("payroll", PolicyAction::Block, PolicyMatchTarget::Title)
        .unwrap();
    // Exact override of a built-in rule: allow "bank" title if user explicitly overrides
    engine
        .set_rule("bank", PolicyAction::Allow, PolicyMatchTarget::Title)
        .unwrap();

    let reloaded_rules = load_rules_file(&json_path).unwrap();
    let reloaded = AppPolicyEngine::new(true, Some(json_path.clone()), reloaded_rules);
    assert_eq!(
        reloaded
            .evaluate(Some("slack.exe"), Some("General"))
            .decision,
        PolicyDecisionKind::NoCloudVision
    );
    // Precedence: block ("payroll" title) > no_cloud_vision ("slack*" app)
    assert_eq!(
        reloaded
            .evaluate(Some("slack.exe"), Some("Q4 Payroll"))
            .decision,
        PolicyDecisionKind::Block
    );
    // Exact override of built-in "bank" -> allow
    assert_eq!(
        reloaded
            .evaluate(Some("chrome.exe"), Some("Bank Home"))
            .decision,
        PolicyDecisionKind::Allow
    );

    // Remove custom rule restores built-in behavior
    let mut mutable = reloaded;
    assert!(mutable.remove_rule("bank").unwrap());
    assert_eq!(
        mutable
            .evaluate(Some("chrome.exe"), Some("Bank Home"))
            .decision,
        PolicyDecisionKind::NoCloudVision
    );

    // TOML save & load round-trip
    let toml_path = dir.path().join("app_policy.toml");
    let rules = vec![PolicyRule::custom(
        "bitwarden*",
        PolicyAction::Block,
        PolicyMatchTarget::App,
    )];
    save_rules_file(&toml_path, &rules).unwrap();
    let loaded_toml = load_rules_file(&toml_path).unwrap();
    assert_eq!(loaded_toml.len(), 1);
    assert_eq!(loaded_toml[0].pattern, "bitwarden*");
    assert_eq!(loaded_toml[0].action, PolicyAction::Block);
}

#[test]
fn executor_hard_blocks_desktop_commands_before_input_driver() {
    let mut fake = FakeDesktop::default();
    fake.accessibility.foreground_app = Some("Bitwarden.exe".into());
    fake.accessibility.foreground_title = Some("Bitwarden Vault".into());
    let input_log = fake.input.log.clone();
    let mut backends = fake.into_backends();

    let dir = tempfile::tempdir().unwrap();
    let audit_path = dir.path().join("audit.jsonl");
    let policy = AppPolicyEngine::new(true, None, Vec::new());
    let audit = AuditLogger::new(true, audit_path.clone());
    let mut session = Session::with_runtime_controls(ExecutionMode::Drive, policy, audit);

    let cmd = Command::Type {
        text: "SuperSecretVaultPassword!".into(),
    };
    let report = execute_command(&mut session, &mut backends, &cmd, Origin::Model).unwrap();
    assert_eq!(report.outcome, ExecOutcome::Denied);
    assert!(report.detail.contains("blocked by app policy"));
    assert!(
        input_log.lock().unwrap().is_empty(),
        "InputDriver must never be called when policy blocks"
    );

    let entries = AuditLogger::tail(&audit_path, 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].event_type, AuditEventType::PolicyBlock);
    assert_eq!(entries[0].policy_decision, PolicyDecisionKind::Block);
    assert_eq!(entries[0].outcome, AuditOutcome::Denied);
    assert_eq!(entries[0].window_title.as_deref(), Some("[REDACTED]"));
    assert_eq!(entries[0].command.as_deref(), Some("type [REDACTED]"));
    assert!(
        !serde_json::to_string(&entries[0])
            .unwrap()
            .contains("SuperSecretVaultPassword"),
        "plaintext secret must never appear in audit log"
    );
}

#[test]
fn audit_jsonl_schema_scrubbing_and_tail_limit() {
    let dir = tempfile::tempdir().unwrap();
    let audit_path = dir.path().join("audit.jsonl");
    let mut logger = AuditLogger::new(true, audit_path.clone());

    for i in 0..5 {
        let entry = AuditEntry::sanitized(
            AuditEventType::Turn,
            Some("chrome.exe".into()),
            Some("AWS Console - IAM".into()),
            Some("owner".into()),
            Some(&format!(
                "turn {i} key sk-proj-abc1234567890xyz token ghp_1234567890abcdef123456 Bearer secret_jwt_val password=hunter2"
            )),
            Some(scrub_command(
                &Command::Type {
                    text: "github_pat_11ABCDEF0123456789_secret".into(),
                },
                false,
            )),
            PolicyDecisionKind::NoCloudVision,
            AuditOutcome::Ok,
            Some("ok"),
        );
        logger.record(entry).unwrap();
    }

    assert_eq!(logger.entry_count(), 5);
    let raw = std::fs::read_to_string(&audit_path).unwrap();
    assert!(!raw.contains("sk-proj-abc1234567890xyz"));
    assert!(!raw.contains("ghp_1234567890abcdef123456"));
    assert!(!raw.contains("github_pat_11ABCDEF0123456789_secret"));
    assert!(!raw.contains("secret_jwt_val"));
    assert!(!raw.contains("hunter2"));
    assert!(!raw.contains("AWS Console - IAM"));

    // Verify every line is valid JSON with expected fields
    for line in raw.lines() {
        let val: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(val["ts_utc"].as_str().unwrap().ends_with('Z'));
        assert_eq!(val["event_type"], "turn");
        assert_eq!(val["policy_decision"], "no_cloud_vision");
        assert_eq!(val["window_title"], "[REDACTED]");
        assert_eq!(val["outcome"], "ok");
    }

    let tailed = AuditLogger::tail(&audit_path, 2).unwrap();
    assert_eq!(tailed.len(), 2);
    assert!(tailed[0].utterance.as_deref().unwrap().contains("turn 3"));
    assert!(tailed[1].utterance.as_deref().unwrap().contains("turn 4"));

    // Direct scrubber verification
    assert_eq!(scrub_secrets("Bearer abc.def.ghi"), "Bearer [REDACTED]");
}
