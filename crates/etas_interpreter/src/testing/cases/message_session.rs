use super::super::*;

#[tokio::test(flavor = "current_thread")]
async fn chained_message_constructors_and_checked_casts_preserve_option_results_after_resume() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;
import std.crypto.sha256;
import std.runtime.checkpoint;
flow main(raw: bytes) -> (bytes, bytes, bool, bool) {
    let original = Message.new(raw).cast<bytes>();
    let hashed = Message.new(sha256(raw)).cast<bytes>();
    let rejected = Message.new("not an integer").cast<i32>();
    checkpoint("cast-chain");
    return (
        match original { Some(message) => message.body, None => raw },
        match hashed { Some(message) => message.body, None => raw },
        match rejected { None => true, Some(_) => false },
        match original { Some(_) => true, None => false },
    );
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Checkpoint]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![InterpValue::Bytes(b"abc".to_vec().into())],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let expected = InterpValue::Tuple(
        vec![
            InterpValue::Bytes(b"abc".to_vec().into()),
            InterpValue::Bytes(
                vec![
                    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d,
                    0xae, 0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10,
                    0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
                ]
                .into(),
            ),
            InterpValue::Bool(true),
            InterpValue::Bool(true),
        ]
        .into(),
    );
    assert_eq!(result.value(), Some(&expected));
    assert_eq!(result.checkpoints.len(), 1);
    let artifact =
        api::codec::checkpoint_artifact_json(&[], "main", &result.checkpoints[0]).unwrap();
    let saved =
        api::codec::checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
            .unwrap();
    let resumed = Interpreter
        .resume_checkpoint(&checked, &saved, &host, RunOptions::default())
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), Some(&expected));
    assert!(host.stdout_text().is_empty());
    assert_eq!(host.command_call_count(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn message_payload_aliases_preserve_value_semantics_across_checkpoint_resume() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;
import std.runtime.checkpoint;

flow main(input: Array<i32>) -> (i32, i32, i32, i32) {
    let original = Message.new(input);
    let alias = original;
    var changed = alias.body;
    checkpoint("shared-message");
    changed[0] = 42;
    return (input[0], original.body[0], alias.body[0], changed[0]);
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Checkpoint]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![value::InterpValue::Array(
                vec![value::InterpValue::i32(7); 1000].into(),
            )],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let expected = value::InterpValue::Tuple(
        vec![
            value::InterpValue::i32(7),
            value::InterpValue::i32(7),
            value::InterpValue::i32(7),
            value::InterpValue::i32(42),
        ]
        .into(),
    );
    assert_eq!(result.value(), Some(&expected));
    assert_eq!(result.checkpoints.len(), 1);
    let resumed = Interpreter
        .resume_checkpoint(
            &checked,
            &result.checkpoints[0],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), Some(&expected));
    let artifact =
        api::codec::checkpoint_artifact_json(&[], "main", &result.checkpoints[0]).unwrap();
    let bytes =
        api::codec::checkpoint_file_to_bytes(artifact, api::codec::CheckpointFileLimits::default())
            .unwrap();
    let document =
        api::codec::checkpoint_file_from_bytes(&bytes, api::codec::CheckpointFileLimits::default())
            .unwrap();
    let checkpoint =
        api::codec::checkpoint_from_json(&document, &crate::testing::lowered(&checked).runtime)
            .unwrap();
    let resumed = Interpreter
        .resume_checkpoint(&checked, &checkpoint, &host, RunOptions::default())
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), Some(&expected));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_executes_message_new_and_checked_cast_without_host() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(input: string) -> Option<Message<string>> {
  let message = Message.new(input);
  return message.cast<string>();
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("hello".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let Some(value::InterpValue::OptionSome(message)) = result.value().cloned() else {
        panic!("expected cast message, got {:?}", result.value().cloned());
    };
    let value::InterpValue::Message(ref message) = *message else {
        panic!("expected message value, got {message:?}");
    };
    assert_eq!(message.id, "msg-0");
    assert_eq!(message.from, None);
    assert_eq!(message.to, None);
    assert_eq!(message.role, value::MessageRoleValue::User);
    assert_eq!(message.session, None);
    assert!(is_unix_timestamp(&message.created_at), "{message:?}");
    assert_eq!(
        *message.payload,
        value::InterpValue::String("hello".to_owned().into())
    );
    assert_eq!(
        message.provenance,
        Some(value::ProvenanceValue {
            trace_id: Some("TraceId(0)".to_owned()),
            source: Some("Message.new".to_owned()),
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_message_payload_mismatch_before_cast() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(input: Message<string>) -> Option<Message<string>> {
  return input.cast<string>();
}
"#,
    );

    let corrupted_message = value::InterpValue::Message(value::MessageValue {
        id: "external-message".to_owned(),
        from: None,
        to: None,
        role: value::MessageRoleValue::User,
        session: None,
        created_at: "external-boundary".to_owned(),
        payload: value::InterpValue::i32(42).into(),
        provenance: None,
    });

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![corrupted_message],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.value().is_none());
    assert!(
        result.diagnostics.iter().any(|diagnostic| diagnostic.code
            == DiagnosticCode::Analysis(AnalysisDiagnosticCode::InvalidArguments)),
        "{:?}",
        result.diagnostics
    );
    assert!(result.events.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_message_new_links_current_runtime_session() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(input: string) -> Message<string> {
  return Message.new(input);
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("hello".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions {
                current_session: Some("session-42".to_owned()),
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let Some(value::InterpValue::Message(message)) = result.value().cloned() else {
        panic!("expected message value, got {:?}", result.value().cloned());
    };
    assert_eq!(message.session.as_deref(), Some("session-42"));
    assert_eq!(
        message.provenance,
        Some(value::ProvenanceValue {
            trace_id: Some("TraceId(0)".to_owned()),
            source: Some("Message.new".to_owned()),
        })
    );
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::MessageCreated {
                id,
                session: Some(session),
                role,
                created_at,
                payload,
                provenance: Some(provenance),
                ..
            } if id == "msg-0"
                && session == "session-42"
                && role == "user"
                && is_unix_timestamp(created_at)
                && payload.as_ref() == &value::InterpValue::String("hello".to_owned().into())
                && provenance.trace_id.as_deref() == Some("TraceId(0)")
                && provenance.source.as_deref() == Some("Message.new")
        )
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_reads_message_body_payload() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(input: string) -> string {
  let message = Message.new(input);
  return message.body;
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("hello".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::String("hello".to_owned().into()))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_reads_message_content_and_metadata_fields() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.{Message, MessageId, Provenance, Role};
import std.agent.session.SessionId;
import std.runtime.time.Time;

flow main(input: string) -> (string, MessageId, Option<SessionId>, Role, Time, Option<Provenance>) {
  let message = Message.new(input);
  return (
    message.content,
    message.id,
    message.session,
    message.role,
    message.created_at,
    message.provenance
  );
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("hello".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions {
                current_session: Some("session-42".to_owned()),
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let Some(value::InterpValue::Tuple(values)) = result.value().cloned() else {
        panic!("expected metadata tuple, got {:?}", result.value().cloned());
    };
    assert_eq!(values.len(), 6);
    assert_eq!(
        values[0],
        value::InterpValue::String("hello".to_owned().into())
    );
    assert_eq!(
        values[1],
        value::InterpValue::String("msg-0".to_owned().into())
    );
    assert_eq!(
        values[2],
        value::InterpValue::OptionSome(session_id(&checked, "session-42").into())
    );
    assert_eq!(
        values[3],
        value::InterpValue::String("user".to_owned().into())
    );
    let value::InterpValue::String(created_at) = &values[4] else {
        panic!("expected timestamp string, got {:?}", values[4]);
    };
    assert!(is_unix_timestamp(created_at));
    assert_eq!(
        values[5],
        value::InterpValue::OptionSome(crate::value::SharedValue::new(
            value::InterpValue::Provenance(value::ProvenanceValue {
                trace_id: Some("TraceId(0)".to_owned()),
                source: Some("Message.new".to_owned()),
            })
        ))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_executes_session_policy_constructors_without_host() {
    let checked = checked_project(
        r#"
module app.main;

flow main(limit: Limit) -> (ContextPolicy, ContextPolicy, RetentionPolicy) {
  return (LastTurns(8), SummaryPlusRecent(4), Days(90));
}
"#,
    );
    let limit = std_value(
        &checked,
        etas_std::RuntimeTypeRole::Limit,
        value::InterpValue::Variant {
            name: "ContextTokens".to_owned().into(),
            fields: vec![value::InterpValue::usize(24_000)].into(),
        },
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![limit.clone()],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::Tuple(
            vec![
                std_value(
                    &checked,
                    etas_std::RuntimeTypeRole::ContextPolicy,
                    value::InterpValue::Variant {
                        name: "LastTurns".to_owned().into(),
                        fields: vec![value::InterpValue::usize(8)].into(),
                    }
                ),
                std_value(
                    &checked,
                    etas_std::RuntimeTypeRole::ContextPolicy,
                    value::InterpValue::Variant {
                        name: "SummaryPlusRecent".to_owned().into(),
                        fields: vec![value::InterpValue::usize(4)].into(),
                    }
                ),
                std_value(
                    &checked,
                    etas_std::RuntimeTypeRole::RetentionPolicy,
                    value::InterpValue::Variant {
                        name: "Days".to_owned().into(),
                        fields: vec![value::InterpValue::usize(90)].into(),
                    }
                ),
            ]
            .into()
        ))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_executes_session_config_continue_or_new_without_host() {
    let checked = checked_project(
        r#"
module app.main;

flow main(ticket: string) -> SessionConfig {
  return SessionConfig.continue_or_new(ticket);
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("ticket-42".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(std_value(
            &checked,
            etas_std::RuntimeTypeRole::SessionConfig,
            value::InterpValue::Record(
                vec![
                    (
                        "id".into(),
                        session_id(&checked, "continue_or_new:ticket-42")
                    ),
                    (
                        "context".into(),
                        std_value(
                            &checked,
                            etas_std::RuntimeTypeRole::ContextPolicy,
                            value::InterpValue::Variant {
                                name: "All".into(),
                                fields: vec![].into()
                            }
                        )
                    ),
                    (
                        "retention".into(),
                        std_value(
                            &checked,
                            etas_std::RuntimeTypeRole::RetentionPolicy,
                            value::InterpValue::Variant {
                                name: "Forever".into(),
                                fields: vec![].into()
                            }
                        )
                    ),
                ]
                .into()
            )
        ))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_reads_session_config_continue_or_new_id() {
    let checked = checked_project(
        r#"
module app.main;

flow main(ticket: string) -> SessionId {
  let session = SessionConfig.continue_or_new(ticket);
  return session.id;
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("ticket-42".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(session_id(&checked, "continue_or_new:ticket-42"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_materializes_default_session_config_policy_field() {
    let checked = checked_project(
        r#"
module app.main;

flow main(ticket: string) -> ContextPolicy {
  let session = SessionConfig.continue_or_new(ticket);
  return session.context;
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("ticket-42".to_owned().into())],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value(),
        Some(&std_value(
            &checked,
            etas_std::RuntimeTypeRole::ContextPolicy,
            value::InterpValue::Variant {
                name: "All".into(),
                fields: vec![].into()
            }
        ))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_reads_current_runtime_session() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.session.current_session;

flow main() -> SessionId ![Memory.read<SessionId>] {
  return current_session();
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &FakeHost::new(availability(&[HostRequirementKind::DurableMemory])),
            RunOptions {
                current_session: Some("session-42".to_owned()),
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(session_id(&checked, "session-42"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_current_session_without_runtime_session() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.session.current_session;

flow main() -> SessionId ![Memory.read<SessionId>] {
  return current_session();
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &FakeHost::new(availability(&[HostRequirementKind::DurableMemory])),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert_eq!(result.value().cloned(), None);
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("current_session requires an active runtime session")
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_attaches_session_config_to_runtime_session_state() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(ticket: string, input: string) -> Message<string> {
  let message = Message.new(input);
  let session = SessionConfig.continue_or_new(ticket);
  return Message.with_session(message, session);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::DurableMemory]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                value::InterpValue::String("ticket-42".to_owned().into()),
                value::InterpValue::String("hello".to_owned().into()),
            ],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.session_call_count(), 2);
    let Some(value::InterpValue::Message(message)) = result.value().cloned() else {
        panic!("expected message value, got {:?}", result.value().cloned());
    };
    assert_eq!(message.id, "msg-0");
    assert_eq!(message.role, value::MessageRoleValue::User);
    assert_eq!(
        message.session.as_deref(),
        Some("continue_or_new:ticket-42")
    );
    assert_eq!(
        *message.payload,
        value::InterpValue::String("hello".to_owned().into())
    );
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::MessageCreated {
                id,
                session: None,
                role,
                payload,
                ..
            } if id == "msg-0"
                && role == "user"
                && payload.as_ref() == &value::InterpValue::String("hello".to_owned().into())
        )
    }));
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::MessageSessionAttached {
                id,
                session,
                session_config,
            } if id == "msg-0"
                && session == "continue_or_new:ticket-42"
                && session_config.id == "continue_or_new:ticket-42"
                && session_config.context.as_deref() == Some(&std_value(&checked, etas_std::RuntimeTypeRole::ContextPolicy, InterpValue::Variant {name: "All".into(), fields: vec![].into()}))
                && session_config.retention.as_deref() == Some(&std_value(&checked, etas_std::RuntimeTypeRole::RetentionPolicy, InterpValue::Variant {name: "Forever".into(), fields: vec![].into()}))
        )
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn resume_checkpoint_replays_completed_session_append_without_rewriting_history() {
    replay_session_append(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn resume_checkpoint_rejects_session_replay_when_message_envelope_changed() {
    replay_session_append(true).await;
}

async fn replay_session_append(before_message: bool) {
    let checkpoint = "checkpoint(\"before-session\");";
    let message = "let message = Message.new(input);";
    let before = if before_message {
        format!("{checkpoint}\n{message}")
    } else {
        format!("{message}\n{checkpoint}")
    };
    let checked = checked_project(
        &r#"
module app.main;
import std.agent.message.Message;
import std.runtime.{checkpoint};

flow main(ticket: string, input: string) -> Message<string> {
  BEFORE_SESSION
  let session = SessionConfig.continue_or_new(ticket);
  let scoped = Message.with_session(message, session);
  checkpoint("after-session");
  return scoped;
}
"#
        .replace("BEFORE_SESSION", &before),
    );

    let first_host = FakeHost::new(availability(&[
        HostRequirementKind::Checkpoint,
        HostRequirementKind::DurableMemory,
    ]));
    let first = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                value::InterpValue::String("ticket-42".to_owned().into()),
                value::InterpValue::String("hello".to_owned().into()),
            ],
            &first_host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);
    assert_eq!(first_host.session_call_count(), 2);
    assert_eq!(first.checkpoints.len(), 2);
    assert!(
        first.checkpoints[1]
            .completed_host_boundaries
            .completed
            .iter()
            .any(|boundary| boundary.kind == "session"),
        "{:?}",
        first.checkpoints[1].completed_host_boundaries.completed
    );

    let mut replay_checkpoint = first.checkpoints[0].clone();
    replay_checkpoint.completed_host_boundaries =
        first.checkpoints[1].completed_host_boundaries.clone();

    let replay_host = FakeHost::new(availability(&[
        HostRequirementKind::Checkpoint,
        HostRequirementKind::DurableMemory,
    ]));
    let resumed = Interpreter
        .resume_checkpoint(
            &checked,
            &replay_checkpoint,
            &replay_host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    if before_message {
        assert!(resumed.value().is_none());
        assert!(
            resumed
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("fingerprint does not match")),
            "{:?}",
            resumed.diagnostics
        );
        assert_eq!(
            replay_host.session_call_count(),
            1,
            "mismatched append must not reach the host"
        );
        return;
    }
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(replay_host.session_call_count(), 1);
    let Some(value::InterpValue::Message(message)) = resumed.value().cloned() else {
        panic!("expected message value, got {:?}", resumed.value().cloned());
    };
    assert_eq!(
        message.session.as_deref(),
        Some("continue_or_new:ticket-42")
    );
    assert_eq!(
        *message.payload,
        value::InterpValue::String("hello".to_owned().into())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_attaches_session_config_record_to_runtime_session_state() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(ticket: SessionId, input: string, limit: Limit) -> Message<string> {
  let message = Message.new(input);
  let session = SessionConfig {
    id = ticket,
    context = SummaryPlusRecent(8),
    retention = Days(90),
  };
  return Message.with_session(message, session);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::DurableMemory]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                session_id(&checked, "session-record-42"),
                value::InterpValue::String("hello".to_owned().into()),
                std_value(
                    &checked,
                    etas_std::RuntimeTypeRole::Limit,
                    value::InterpValue::Variant {
                        name: "ContextTokens".to_owned().into(),
                        fields: vec![value::InterpValue::usize(24_000)].into(),
                    },
                ),
            ],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.session_call_count(), 2);
    let Some(value::InterpValue::Message(message)) = result.value().cloned() else {
        panic!("expected message value, got {:?}", result.value().cloned());
    };
    assert_eq!(message.session.as_deref(), Some("session-record-42"));
    assert_eq!(
        *message.payload,
        value::InterpValue::String("hello".to_owned().into())
    );
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::MessageSessionAttached {
                id,
                session,
                session_config,
            } if id == "msg-0"
                && session == "session-record-42"
                && session_config.id == "session-record-42"
                && session_config.context.is_some()
                && session_config.retention.is_some()
        )
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_loads_runtime_conversation_history() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;
import std.agent.session.Conversation;

flow main(ticket: string) -> usize ![Memory.read<SessionId>, Memory.write<SessionId>] {
  let session = SessionConfig.continue_or_new(ticket);
  let _first = Message.with_session(Message.new("hello"), session);
  let _second = Message.with_session(Message.new("again"), session);
  let conversation = Conversation.load(session);
  return conversation.messages.len();
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::DurableMemory]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![value::InterpValue::String("ticket-load".to_owned().into())],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.session_call_count(), 6);
    assert_eq!(result.value().cloned(), Some(value::InterpValue::usize(2)));
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::SessionMessageAppended {
                session,
                message,
                deduplicated: false,
            } if session == "continue_or_new:ticket-load" && message == "msg-0"
        )
    }));
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::SessionHistoryLoaded {
                session,
                message_count: 2,
                ..
            } if session == "continue_or_new:ticket-load"
        )
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_loads_retained_runtime_conversation_history() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;
import std.agent.session.Conversation;

flow main(ticket: SessionId, limit: Limit) -> usize ![Memory.read<SessionId>, Memory.write<SessionId>] {
  let session = SessionConfig {
    id = ticket,
    context = SummaryPlusRecent(4),
    retention = Days(1),
  };
  let _message = Message.with_session(Message.new("hello"), session);
  let conversation = Conversation.load(session);
  return conversation.messages.len();
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::DurableMemory]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                session_id(&checked, "ticket-retention"),
                std_value(
                    &checked,
                    etas_std::RuntimeTypeRole::Limit,
                    value::InterpValue::Variant {
                        name: "ContextTokens".to_owned().into(),
                        fields: vec![value::InterpValue::usize(100)].into(),
                    },
                ),
            ],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.session_call_count(), 4);
    assert_eq!(result.value().cloned(), Some(value::InterpValue::usize(1)));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_loads_conversation_across_all_host_pages() {
    check_paged_history(None).await;
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_loads_sqlite_conversation_across_all_host_pages() {
    let workspace = etas_host::TestWorkspace::create("interpreter-session-pages").unwrap();
    let client = etas_host::SqliteSessionClient::open(workspace.path().join("session.db")).unwrap();
    check_paged_history(Some(client)).await;
}

async fn check_paged_history(persistent_session: Option<etas_host::SqliteSessionClient>) {
    let mut source = String::from(
        r#"
module app.main;
import std.agent.message.Message;
import std.agent.session.Conversation;
flow main(ticket: SessionId, limit: Limit) -> usize ![Memory.read<SessionId>, Memory.write<SessionId>] {
  let session = SessionConfig {
    id = ticket,
    context = SummaryPlusRecent(100),
    retention = Days(90),
  };
"#,
    );
    for index in 0..101 {
        source.push_str(&format!("  let message_{index} = Message.with_session(Message.new(\"message {index}\"), session);\n"));
    }
    source.push_str("  return Conversation.load(session).messages.len();\n}\n");
    let checked = checked_project(&source);
    let mut host = FakeHost::new(availability(&[HostRequirementKind::DurableMemory]));
    host.persistent_session = persistent_session;
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                session_id(&checked, "paged-history"),
                std_value(
                    &checked,
                    etas_std::RuntimeTypeRole::Limit,
                    value::InterpValue::Variant {
                        name: "ContextTokens".to_owned().into(),
                        fields: vec![value::InterpValue::usize(1000)].into(),
                    },
                ),
            ],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::usize(101))
    );
    assert_eq!(host.session_call_count(), 205);
}
#[tokio::test(flavor = "current_thread")]
async fn run_checked_records_message_handoff_to_agent_stage() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;
import std.agent.prompt.Prompt;

agent Writer(input: Message<string>) -> string {
  return perform infer(Prompt.new().user(Public(input.content)));
}

flow main(ticket: string, input: string) -> string {
  let message = Message.with_session(
    Message.new(input),
    SessionConfig.continue_or_new(ticket)
  );
  return message ~> Writer;
}
"#,
    );

    let host = FakeHost::new(availability(&[
        HostRequirementKind::Agentic,
        HostRequirementKind::DurableMemory,
    ]));
    host.seed_model_response_text("handoff-ok");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                value::InterpValue::String("ticket-42".to_owned().into()),
                value::InterpValue::String("hello".to_owned().into()),
            ],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.session_call_count(), 2);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::String("handoff-ok".to_owned().into()))
    );
    assert!(result.events.iter().any(|event| {
        matches!(
            event,
            WorkflowEvent::MessageHandoff {
                id,
                session: Some(session),
                ..
            } if id == "msg-0"
                && session == "continue_or_new:ticket-42"
        )
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_raw_string_as_session_config_value() {
    let checked = checked_project(
        r#"
module app.main;
import std.agent.message.Message;

flow main(input: string, session: SessionConfig) -> Message<string> {
  let message = Message.new(input);
  return Message.with_session(message, session);
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                value::InterpValue::String("hello".to_owned().into()),
                value::InterpValue::String("session-should-not-be-accepted".to_owned().into()),
            ],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert_eq!(result.value().cloned(), None);
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::Analysis(AnalysisDiagnosticCode::InvalidArguments)
    }));
    assert!(result.events.is_empty());
}

fn is_unix_timestamp(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|timestamp| timestamp > 0)
}
