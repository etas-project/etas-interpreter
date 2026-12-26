use super::*;

#[test]
fn checkpoint_rejects_v73_before_decoding_process_local_cpu_trace_data() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v73"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v61_with_restorable_approval_flags() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v61"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v62_without_invocation_ownership() {
    let checked = crate::testing::project::checked_project(
        "module app.main; flow main() -> unit { return; }",
    );
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v62"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v60_without_durable_residual_exits() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v60"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v59_without_correlated_outcome_cursor() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v59"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v50_before_decoding_ordered_comparisons() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v50"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema")
    );
}

#[test]
fn checkpoint_codec_rejects_v49_before_decoding_priority_comparisons() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v49"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema")
    );
}
use crate::orchestration::{
    ActiveHandlerArmRecord, BoundaryOccurrenceId, CheckpointHostState, HandlerSnapshot,
    HostBoundaryLedger, LocalsSnapshot, ResourceVersionSnapshot,
};
use etas_host::{AuthorityContext, HostActionGrant};

fn test_span(start: u32, end: u32) -> Span {
    Span::new(SourceId(7), TextRange::new(TextSize(start), TextSize(end)))
}

#[test]
fn checkpoint_codec_rejects_v48_before_decoding_identity_metadata() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v48"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v31_without_checked_construction_expression() {
    let value = json!({"schema": "etas.cli.interpreter-checkpoint.v31"});
    let error = checkpoint_from_json(&value, &crate::testing::lowered(&checked_project()).runtime)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema")
    );
}

#[test]
fn checkpoint_codec_rejects_v30_without_named_constructor_identity() {
    let value = json!({"schema": "etas.cli.interpreter-checkpoint.v30"});
    let error = checkpoint_from_json(&value, &crate::testing::lowered(&checked_project()).runtime)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema")
    );
}

#[test]
fn checkpoint_codec_rejects_v18_saved_invocation_authority() {
    let value = json!({"schema": "etas.cli.interpreter-checkpoint.v18"});
    let error = checkpoint_from_json(&value, &crate::testing::lowered(&checked_project()).runtime)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .to_string()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn command_trace_reports_trusted_execution_as_unconfined() {
    let event = WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestFinished {
        model_timing: None,
        pty: None,
        id: HostRequestId(1),
        outcome: etas_host::HostOutcome::Succeeded,
        finished_at_unix_micros: 12,
        duration_micros: 2,
        command_isolation: Some(etas_host::CommandIsolationReport::trusted_unconfined()),
    });
    let value = event_json(&event).unwrap();
    assert!(value["command_isolation"]["backend"].is_null());
    for guarantee in ["filesystem", "network", "process"] {
        assert_eq!(value["command_isolation"]["requested"][guarantee], false);
        assert_eq!(value["command_isolation"]["active"][guarantee], false);
    }
}

#[test]
fn model_snapshot_does_not_reopen_saved_workspace_or_restore_authority() {
    let fixture = etas_host::TestWorkspace::create("model-snapshot-binding").unwrap();
    let root = fixture.root().unwrap();
    let mut original = crate::api::HostExecutionContext::default();
    original
        .authority
        .grants
        .push(HostActionGrant::allow("Command", "run"));
    original.authority.sandbox.filesystem =
        etas_host::FilesystemPolicy::allow_workspace(root.clone());
    let request = etas_host::ModelRequest {
        action: etas_host::ModelAction::Infer,
        id: HostRequestId(42),
        provider: None,
        model: ModelName("fixture".into()),
        messages: vec![],
        tools: vec![],
        tool_choice: etas_host::ModelToolChoice::Auto,
        response_schema: None,
        policy_ref: None,
        options: etas_host::ModelOptions::default(),
        authority: original.authority.clone(),
        trace: original.trace.clone(),
        budget: original.budget.clone(),
    };
    let snapshot = crate::orchestration::ModelRequestSnapshot::capture(&request);
    let mut encoded = checkpoint::model_request_json(&snapshot).unwrap();
    assert!(encoded.get("authority").is_none());
    assert!(
        !encoded
            .to_string()
            .contains(&fixture.path().display().to_string())
    );
    let decoded = checkpoint::model_request_from_json(&encoded).unwrap();
    let current = crate::api::HostExecutionContext::default();
    let restored = decoded.restore(&current, None).unwrap();
    assert_eq!(restored.authority, current.authority);
    assert!(restored.authority.sandbox.filesystem.read_roots.is_empty());
    let new_root = etas_host::WorkspaceRoot::new(fixture.path()).unwrap();
    assert_ne!(new_root, root);
    let mut reauthorized = current.clone();
    reauthorized.authority.sandbox.filesystem =
        etas_host::FilesystemPolicy::allow_workspace(new_root.clone());
    let restored = checkpoint::model_request_from_json(&encoded)
        .unwrap()
        .restore(&reauthorized, None)
        .unwrap();
    assert_eq!(
        restored.authority.sandbox.filesystem.read_roots,
        vec![new_root]
    );
    assert!(
        !restored
            .authority
            .sandbox
            .filesystem
            .read_roots
            .contains(&root)
    );
    encoded["authority"] =
        json!({"sandbox":{"filesystem":{"read_roots":[{"canonical_root":"/does/not/exist"}]}}});
    let error = checkpoint::model_request_from_json(&encoded).unwrap_err();
    assert!(error.to_string().contains("cannot restore `authority`"));
}

fn checked_project() -> etas_frontend::CheckedProject {
    crate::testing::project::checked_project("module app.main; flow main() -> unit { return; }")
}

fn minimal_checkpoint_artifact(checked: &etas_frontend::CheckedProject) -> CheckpointDocument {
    let entry = checked.entry.expect("test entry");
    let checkpoint = InterpreterCheckpoint {
        agent_context: None,
        tasks: None,
        replay_key_id: etas_host::replay::ReplayKeyId::from_bytes([1; 32]),
        retained_code: None,
        model_policy: crate::eval::machine::snapshot::capture_model_policy(&Default::default()),
        code_revision: None,
        storage: crate::orchestration::StorageSnapshot {
            identity: etas_host::StorageOperationKey::new(std::time::Duration::from_secs(3600))
                .unwrap(),
            writes: Vec::new(),
            operations: Default::default(),
        },
        id: CheckpointId(0),
        label: None,
        compilation: CheckpointCompilationIdentity::for_project(checked, entry)
            .expect("test compilation identity"),
        entry_item: entry,
        args: Vec::new(),
        machine: MachineSnapshot::default(),
        handlers: HandlerSnapshot::default(),
        retry_state: RetrySnapshot::default(),
        trace: TraceSnapshot::default(),
        execution_progress: ExecutionProgressSnapshot {
            consumed_steps: 0,
            original_limits: crate::api::ExecutionLimits::default(),
        },
        host_state: CheckpointHostState {
            trace: TraceContext::root(TraceId(0)),
            budget: CheckpointBudgetSnapshot::capture(&etas_host::ExecutionBudget::default())
                .expect("default budget snapshot"),
        },
        current_session: None,
        resource_versions: ResourceVersionSnapshot::default(),
        completed_host_boundaries: HostBoundaryLedger::default(),
    };
    checkpoint_artifact_json(&[PathBuf::from("main.es")], "main", &checkpoint)
        .expect("minimal checkpoint artifact should encode")
}

#[test]
fn approval_trace_json_redacts_sensitive_request_fields() {
    let request = etas_host::ApprovalRequest {
        id: etas_host::HostRequestId(41),
        reason: "do not persist this approval reason".to_owned(),
        requested_grants: vec![HostActionGrant::allow("Console", "stdout_write")],
        trace: TraceContext::root(TraceId(42)),
    };
    let payload = etas_host::HostTraceRequest::trace_payload(&request);
    let metadata = etas_host::HostTraceMetadata::from_payload(
        &payload,
        &etas_host::HostTraceDigestKey::from_bytes([7; 32]),
    )
    .expect("approval trace metadata should materialize");
    let event = WorkflowEvent::HostTrace(etas_host::TraceEvent::ApprovalRequested {
        id: request.id,
        metadata,
        trace: request.trace,
    });

    let encoded = event_json(&event).unwrap();
    let encoded_text = encoded.to_string();
    assert!(!encoded_text.contains("do not persist this approval reason"));
    assert_eq!(encoded["payload"][0]["name"], "reason");
    assert_eq!(encoded["payload"][0]["sensitivity"], "sensitive");
    assert!(encoded["payload"][0]["value"].is_null());
    assert!(
        encoded["payload_digest"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
}

#[test]
fn value_codec_round_trips_every_numeric_width_and_nominal_identity() {
    use crate::value::NumericValue;

    let values = vec![
        NumericValue::I8(i8::MIN),
        NumericValue::I16(i16::MIN),
        NumericValue::I32(i32::MIN),
        NumericValue::I64(i64::MIN),
        NumericValue::I128(i128::MIN),
        NumericValue::ISize(i64::MIN),
        NumericValue::U8(u8::MAX),
        NumericValue::U16(u16::MAX),
        NumericValue::U32(u32::MAX),
        NumericValue::U64(u64::MAX),
        NumericValue::U128(u128::MAX),
        NumericValue::USize(u64::MAX),
        NumericValue::F32((-0.0_f32).to_bits()),
        NumericValue::F64(f64::NAN.to_bits()),
    ]
    .into_iter()
    .map(InterpValue::Number)
    .collect::<Vec<_>>();
    let expected = InterpValue::Nominal {
        ty: etas_types::TypeId(27),
        value: crate::value::SharedValue::new(InterpValue::Tuple(values.into())),
    };

    let encoded = value_json(&expected).unwrap();
    let restored = value_from_json(&encoded).expect("numeric value codec must be lossless");
    assert_eq!(restored, expected);
}

#[test]
fn value_codec_round_trips_workspace_path_by_canonical_region_identity() {
    let expected = InterpValue::WorkspacePath(
        etas_host::WorkspacePathRef::new(
            etas_host::WorkspaceRegionId::new("app.workspace.ProjectRoot")
                .expect("valid region identity"),
            "src/main.es",
        )
        .expect("valid workspace path"),
    );

    let encoded = value_json(&expected).unwrap();
    assert_eq!(encoded["region"], "app.workspace.ProjectRoot");
    assert_eq!(encoded["relative"], "src/main.es");
    assert!(encoded.get("ty").is_none());
    assert_eq!(
        value_from_json(&encoded).expect("workspace path codec must be lossless"),
        expected
    );
}

#[test]
fn value_codec_round_trips_command_working_directory_identity() {
    let expected = InterpValue::Command {
        argv: vec!["tool".into()],
        env: Vec::new(),
        cwd: Some(
            etas_host::WorkspacePathRef::new(
                etas_host::WorkspaceRegionId::new("app.workspace.ProjectRoot")
                    .expect("valid region"),
                "tools",
            )
            .expect("valid relative path"),
        ),
        stdin: None,
    };

    let encoded = value_json(&expected).unwrap();
    let restored = value_from_json(&encoded).expect("command cwd codec must be lossless");

    assert_eq!(restored, expected);
}

#[test]
fn value_codec_rejects_noncanonical_workspace_region_identity() {
    let encoded = serde_json::json!({
        "kind": "workspace_path",
        "region": "app.1Root",
        "relative": "src/main.es",
    });

    let error = value_from_json(&encoded).expect_err("invalid region identity must fail closed");
    assert!(error.to_string().contains("canonical type path"));
}

#[test]
fn value_codec_redacts_and_rejects_sealed_host_capabilities() {
    let value = InterpValue::HostHandle(crate::value::HostHandleValue::tcp_stream(
        etas_types::TypeId(42),
        etas_host::TcpStreamRef::issued(
            etas_host::StreamHandleRef::issued("private-stream-id", 0),
            etas_host::ByteStreamOrigin::Tcp {
                host: "example.test".to_owned(),
                port: 443,
            },
        ),
    ));

    let encoded = value_json(&value).unwrap();
    assert_eq!(encoded["kind"], "host_handle");
    assert_eq!(encoded["handle_kind"], "tcp_stream");
    assert!(!encoded.to_string().contains("private-stream-id"));

    let error = value_from_json(&encoded)
        .expect_err("serialized data must not mint a live host capability");
    assert!(error.message().contains("cannot be restored"), "{error:?}");
}

#[test]
fn checkpoint_codec_round_trips_handlers_and_resource_versions() {
    let checked = crate::testing::project::checked_project(
        r#"
module app.main;

effect Gate {
  action request(value: string) -> string;
}

flow main(seed: i32) -> unit {
  let value = perform Gate::request("value") with {
    Gate::request(value) => resume value;
  };
  return;
}
"#,
    );
    let (arm, hir_arm) = checked
        .hir
        .handler_arms
        .iter()
        .next()
        .expect("test project should contain a handler arm");
    let action_symbol = match hir_arm.action.action_symbol {
        etas_hir::ResolveResult::Resolved(symbol) => Some(symbol),
        ref other => panic!("test handler action should resolve, got {other:?}"),
    };
    let scope_id = crate::orchestration::HandlerScopeId(0);
    let handler_arm = ActiveHandlerArmRecord {
        arm,
        effect_segments: vec!["Gate".to_owned()],
        action: hir_arm.action.action.clone(),
        action_symbol,
        patterns: hir_arm.patterns.clone(),
        continuation: None,
        body: hir_arm.body,
        scope: hir_arm.scope,
        span: hir_arm.span,
    };
    let checkpoint = InterpreterCheckpoint {
        agent_context: None,
        tasks: None,
        replay_key_id: etas_host::replay::ReplayKeyId::from_bytes([1; 32]),
        retained_code: None,
        model_policy: crate::eval::machine::snapshot::capture_model_policy(&Default::default()),
        code_revision: None,
        storage: crate::orchestration::StorageSnapshot {
            identity: etas_host::StorageOperationKey::new(std::time::Duration::from_secs(3600))
                .unwrap(),
            writes: Vec::new(),
            operations: Default::default(),
        },
        id: CheckpointId(3),
        label: Some("inside handler".to_owned()),
        compilation: CheckpointCompilationIdentity::for_project(
            &checked,
            checked.entry.expect("test entry item"),
        )
        .expect("test project identity"),
        entry_item: checked.entry.expect("test entry item"),
        args: vec![crate::orchestration::ValueSnapshot::capture(&InterpValue::i32(42)).unwrap()],
        machine: MachineSnapshot {
            auxiliary: Vec::new(),
            input: None,
            program_owners: Default::default(),
            suspended_programs: Vec::new(),
            frames: vec![MachineFrameSnapshot::Handler {
                continuation: ContinuationSnapshot::HandleBoundary {
                    scope_id,
                    inner: ContinuationSnapshot::BlockValue.into(),
                    handlers: vec![handler_arm.clone()],
                    span: test_span(1, 10),
                    frame: LocalsSnapshot {
                        reference: false,
                        shared_bindings: Default::default(),
                        parent: None,
                        handler_activations: Default::default(),
                        residual_invocation: None,
                        effect_row_bindings: Vec::new(),
                        id: 1,
                        locals: Default::default(),
                        type_parameter_bindings: Vec::new(),
                        type_bindings: Vec::new(),
                    },
                },
            }],
            residual: Default::default(),
        },
        handlers: HandlerSnapshot {
            handlers: vec![ActiveHandlerRecord {
                id: scope_id,
                handled_actions: vec!["Gate.request".to_owned()],
                handlers: vec![handler_arm],
                span: test_span(1, 10),
            }],
        },
        retry_state: RetrySnapshot::default(),
        trace: TraceSnapshot {
            events_recorded: 4,
            next_message: 2,
            next_host_request: 8,
        },
        execution_progress: ExecutionProgressSnapshot {
            consumed_steps: 123,
            original_limits: crate::api::ExecutionLimits::new(
                std::num::NonZeroU32::new(64).expect("non-zero test call depth"),
                Some(std::num::NonZeroU64::new(900).expect("non-zero test step limit")),
            )
            .expect("valid test execution limits"),
        },
        host_state: CheckpointHostState {
            trace: TraceContext {
                trace_id: TraceId(55),
                parent_trace: None,
                parent_span: Some(TraceSpanId(56)),
            },
            budget: CheckpointBudgetSnapshot::capture(&etas_host::ExecutionBudget::start(Budget {
                tokens: Some(TokenBudget { max_tokens: 4096 }),
                time: Some(TimeBudget { max_millis: 10_000 }),
                cost: Some(CostBudget {
                    max_micros: 250,
                    currency: "USD".to_owned(),
                }),
            }))
            .expect("test budget snapshot"),
        },
        current_session: Some("session-42".to_owned()),
        resource_versions: ResourceVersionSnapshot {
            versions: vec![ResourceVersionRecord {
                resource: "memory:main".to_owned(),
                version: "v2".to_owned(),
            }],
        },
        completed_host_boundaries: HostBoundaryLedger {
            completed: vec![CompletedHostBoundary {
                occurrence: BoundaryOccurrenceId::HostRequest(HostRequestId(7)),
                kind: "console".to_owned(),
                key: etas_host::replay::ReplayFingerprint::from_bytes([1; 32]),
                result: CompletedHostBoundaryResult::Runtime(InterpValue::String(
                    "ok".to_owned().into(),
                )),
            }],
        },
    };

    let artifact = checkpoint_artifact_json(&[PathBuf::from("main.es")], "main", &checkpoint)
        .expect("checkpoint artifact should encode");
    assert!(artifact["checkpoint"].get("host_context").is_none());
    assert!(
        artifact["checkpoint"]["host_state"]
            .get("authority")
            .is_none()
    );
    let restored = checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
        .expect("checkpoint codec should restore");
    let mut wrong_arity = artifact.clone();
    wrong_arity["checkpoint"]["args"] = json!([]);
    assert!(
        checkpoint_from_json(&wrong_arity, &crate::testing::lowered(&checked).runtime)
            .unwrap_err()
            .message()
            .contains("checked entry arity")
    );
    let mut orphaned_retry = artifact.clone();
    orphaned_retry["checkpoint"]["retry_state"] = json!([{"id":41,"ordinal":1}]);
    assert!(
        checkpoint_from_json(&orphaned_retry, &crate::testing::lowered(&checked).runtime)
            .unwrap_err()
            .to_string()
            .contains("retry scope topology mismatch")
    );

    assert_eq!(restored.handlers, checkpoint.handlers);
    assert_eq!(restored.host_state, checkpoint.host_state);
    assert_eq!(restored.current_session, checkpoint.current_session);
    assert_eq!(restored.trace, checkpoint.trace);
    assert_eq!(restored.execution_progress, checkpoint.execution_progress);
    assert_eq!(restored.resource_versions, checkpoint.resource_versions);
    assert_eq!(
        restored.completed_host_boundaries,
        checkpoint.completed_host_boundaries
    );

    let changed_checked = crate::testing::project::checked_project(
        r#"
module app.main;

effect Gate {
  action request(value: string) -> string;
}

flow main() -> unit {
  let value = perform Gate::request("changed") with {
    Gate::request(value) => resume value;
  };
  return;
}
"#,
    );
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&changed_checked).runtime,
    )
    .expect_err("checkpoint from changed source must fail closed");
    assert!(error.message().contains("project fingerprint"));

    for (field, expected_message) in [
        ("compiler_version", "compiler version"),
        ("checked_hir_fingerprint", "checked-HIR fingerprint"),
        (
            "dependency_metadata_fingerprints",
            "dependency metadata fingerprints",
        ),
        ("entry_semantic_identity", "entry semantic identity"),
    ] {
        let mut invalid_identity = artifact.clone();
        invalid_identity["checkpoint"]["compilation"][field] =
            if field == "dependency_metadata_fingerprints" {
                json!([{"package": "dep", "fingerprint": "changed"}])
            } else {
                json!("changed")
            };
        let error = checkpoint_from_json(
            &invalid_identity,
            &crate::testing::lowered(&checked).runtime,
        )
        .expect_err("checkpoint with mismatched compilation identity must fail closed");
        assert!(
            error.message().contains(expected_message),
            "unexpected identity error for {field}: {}",
            error.message()
        );
    }

    let mut invalid_item = artifact.clone();
    invalid_item["checkpoint"]["entry_item"] = json!(u32::MAX);
    let error = checkpoint_from_json(&invalid_item, &crate::testing::lowered(&checked).runtime)
        .expect_err("checkpoint with an invalid HIR item must fail closed");
    assert!(
        error
            .message()
            .contains("does not exist in the checked HIR")
    );

    let mut mismatched_scope = artifact.clone();
    mismatched_scope["checkpoint"]["handlers"][0]["id"] = json!(1);
    let error = checkpoint_from_json(
        &mismatched_scope,
        &crate::testing::lowered(&checked).runtime,
    )
    .expect_err("handler stack and boundary scope mismatch must fail closed");
    assert!(error.message().contains("handler scope topology mismatch"));

    let mut duplicate_scope = artifact.clone();
    let handler = duplicate_scope["checkpoint"]["handlers"][0].clone();
    duplicate_scope["checkpoint"]["handlers"] = json!([handler.clone(), handler]);
    let error = checkpoint_from_json(&duplicate_scope, &crate::testing::lowered(&checked).runtime)
        .expect_err("duplicate active handler scope must fail closed");
    assert!(error.message().contains("handler scope 0 is duplicated"));

    let mut reversed_scopes = artifact.clone();
    let mut outer = reversed_scopes["checkpoint"]["handlers"][0].clone();
    outer["id"] = json!(2);
    let mut inner = reversed_scopes["checkpoint"]["handlers"][0].clone();
    inner["id"] = json!(1);
    reversed_scopes["checkpoint"]["handlers"] = json!([outer, inner]);
    let error = checkpoint_from_json(&reversed_scopes, &crate::testing::lowered(&checked).runtime)
        .expect_err("reversed active handler scope order must fail closed");
    assert!(error.message().contains("handler scope order is invalid"));

    let mut duplicate_boundary = artifact.clone();
    let boundary = duplicate_boundary["checkpoint"]["machine"]["frames"][0].clone();
    duplicate_boundary["checkpoint"]["machine"]["frames"] = json!([boundary.clone(), boundary]);
    let error = checkpoint_from_json(
        &duplicate_boundary,
        &crate::testing::lowered(&checked).runtime,
    )
    .expect_err("duplicate handler boundaries must fail closed");
    assert!(
        error
            .message()
            .contains("duplicate handle boundary scope 0")
    );

    let mut wrong_boundary_order = artifact.clone();
    let mut handler_zero = wrong_boundary_order["checkpoint"]["handlers"][0].clone();
    handler_zero["id"] = json!(0);
    let mut handler_one = handler_zero.clone();
    handler_one["id"] = json!(1);
    wrong_boundary_order["checkpoint"]["handlers"] = json!([handler_zero, handler_one]);
    let mut boundary_zero = wrong_boundary_order["checkpoint"]["machine"]["frames"][0].clone();
    boundary_zero["continuation"]["scope_id"] = json!(0);
    let mut boundary_one = boundary_zero.clone();
    boundary_one["continuation"]["scope_id"] = json!(1);
    wrong_boundary_order["checkpoint"]["machine"]["frames"] = json!([boundary_one, boundary_zero]);
    let error = checkpoint_from_json(
        &wrong_boundary_order,
        &crate::testing::lowered(&checked).runtime,
    )
    .expect_err("same handler IDs in the wrong unwind order must fail closed");
    assert!(error.message().contains("expected unwind order"));

    let mut invalid_handler = artifact;
    invalid_handler["checkpoint"]["machine"]["frames"] = json!([{
        "kind": "handler",
        "program_owner": 0,
        "continuation": { "kind": "block_value" },
    }]);
    let error = checkpoint_from_json(&invalid_handler, &crate::testing::lowered(&checked).runtime)
        .expect_err("checkpoint with mismatched handler frame nesting must fail closed");
    assert!(
        error
            .message()
            .contains("does not contain a handler boundary")
    );
}

#[test]
fn checkpoint_codec_rejects_legacy_artifact_without_machine_stack() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v1",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("legacy checkpoint must fail closed");
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v4_artifact_after_handler_scope_schema_change() {
    let checked = checked_project();
    let entry = checked.entry.expect("test entry");
    let compilation = CheckpointCompilationIdentity::for_project(&checked, entry)
        .expect("test compilation identity");
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v4",
        "checkpoint": {
            "id": 0,
            "label": null,
            "compilation": compilation_identity_json(&compilation),
            "entry_item": entry.0,
            "args": [],
            "continuation": { "kind": "block_value" },
        },
    });
    let error = checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
        .expect_err("v4 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v4`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v5_artifact_after_lossless_host_ledger_schema_change() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v5",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v5 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v5`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v6_artifact_after_canonical_message_schema_change() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v6",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v6 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v6`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v7_artifact_without_checked_intrinsic_abi() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v7",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v7 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v7`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v8_artifact_with_executable_std_callable_payloads() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v8",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v8 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v8`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v9_artifact_without_run_owned_budget_state() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v9",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v9 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v9`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v10_artifact_without_execution_progress() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v10",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v10 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v10`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v11_artifact_without_trace_parent_identity() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v11",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v11 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v11`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v12_artifact_with_32_bit_trace_identity() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v12",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v12 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v12`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v13_artifact_with_persisted_invocation_authority() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v13",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v13 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v13`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v14_artifact_with_live_budget_ledger() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v14",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v14 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v14`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v15_artifact_without_runtime_generic_bindings() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v15",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v15 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v15`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v16_artifact_without_boundary_occurrences() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v16",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v16 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v16`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_v17_artifact_without_region_indexed_command_cwd() {
    let artifact = json!({
        "schema": "etas.cli.interpreter-checkpoint.v17",
        "checkpoint": {},
    });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .expect_err("v17 checkpoint must be rejected by schema version");
    assert!(
        error.message().contains(
            &format!("unsupported checkpoint artifact schema `etas.cli.interpreter-checkpoint.v17`; expected `{}`", crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
        ),
        "{}",
        error.message()
    );
}

#[test]
fn checkpoint_codec_rejects_unimported_and_unknown_std_intrinsics() {
    let checked = checked_project();
    for (intrinsic, dispatch) in [
        (etas_std::intrinsic::runtime::FS_READ_BYTES, "host"),
        (etas_std::intrinsic::runtime::NET_TCP_CONNECT, "host"),
        (u32::MAX, "runtime"),
    ] {
        let mut artifact = minimal_checkpoint_artifact(&checked);
        artifact["checkpoint"]["args"] = json!([{
            "kind": "callable",
            "target": {
                "kind": "std_intrinsic",
                "origin": 0,
                "substitutions": [],
                "intrinsic": intrinsic,
                "dispatch": dispatch,
                "parameter_types": [],
                "result_type": 0,
            },
        }]);
        let error = checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
            .expect_err("checkpoint must not inject an intrinsic outside the current plan");
        let bytes = checkpoint_file_to_bytes(artifact, CheckpointFileLimits::default()).unwrap();
        let document = checkpoint_file_from_bytes(&bytes, CheckpointFileLimits::default()).unwrap();
        let file_error =
            checkpoint_from_json(&document, &crate::testing::lowered(&checked).runtime)
                .expect_err("file decoding must retain checked intrinsic validation");
        assert_eq!(file_error.message(), error.message());
        assert!(
            error.message().contains("is not imported"),
            "unexpected error for intrinsic {intrinsic}: {}",
            error.message()
        );
    }
}

#[test]
fn checkpoint_codec_rejects_v24_without_published_context_contract() {
    let checked = checked_project();
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v24"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v33_with_copied_aggregate_descriptors() {
    let checked = checked_project();
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v33"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v26_without_explicit_storage_operation_bindings() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v26"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
}

#[test]
fn checkpoint_codec_rejects_v34_without_checked_inference_and_handler_identity() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v34"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v35_without_intrinsic_call_origin() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v35"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v36_before_stream_enum_abi() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v36"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v37_before_stream_reducer_continuations() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v37"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v38_before_pinned_code_revision_identity() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v38"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v39_before_checked_agent_reference_restoration() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v39"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_v40_before_program_frame_restoration() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v40"});
    let checked = checked_project();
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v41_before_scoped_callable_restoration() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v41"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v42_before_suspended_program_restoration() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v42"});
    let checked = crate::testing::project::checked_project(
        "module app.main; flow main() -> unit { return; }",
    );
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v43_before_decoding_pending_calls_without_checked_sites() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v43"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v45_before_decoding_a_missing_active_model_policy() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v45"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_requires_the_active_model_policy_in_v49() {
    let checked = checked_project();
    let mut artifact = minimal_checkpoint_artifact(&checked);
    artifact["checkpoint"]
        .as_object_mut()
        .unwrap()
        .remove("model_policy");
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(error.message().contains("model_policy"), "{error}");
}

#[test]
fn checkpoint_codec_rejects_v46_before_decoding_compositions_without_invocation_evidence() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v46"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v47_before_decoding_missing_effect_row_bindings() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v47"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v44_before_decoding_operands_without_type_context() {
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v44"});
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v23_before_decoding_history_without_fence() {
    let checked = checked_project();
    let artifact = json!({"schema": "etas.cli.interpreter-checkpoint.v23"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(error.message().contains(&format!(
        "expected `{}`",
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
    )));
}

#[test]
fn checkpoint_codec_rejects_imported_intrinsic_dispatch_category_tampering() {
    let checked = crate::testing::project::checked_project(
        r#"
module app.main;

import std.io.println;

flow main() -> unit ![Console::stdout_write, Error<IOError>] {
  println("ok");
  return;
}
"#,
    );
    let mut artifact = minimal_checkpoint_artifact(&checked);
    artifact["checkpoint"]["args"] = json!([{
        "kind": "callable",
        "target": {
            "kind": "std_intrinsic",
            "origin": 0,
            "substitutions": [],
            "intrinsic": etas_std::intrinsic::runtime::IO_PRINTLN,
            "dispatch": "host",
            "parameter_types": [],
            "result_type": 0,
        },
    }]);
    let error = checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
        .expect_err("checkpoint dispatch category tampering must fail closed");
    assert!(error.message().contains("dispatch mismatch"), "{error:?}");
}

#[test]
fn checkpoint_codec_rejects_pure_kernel_encoded_as_runtime_std_target() {
    let checked = crate::testing::project::checked_project(
        r#"
module app.main;

import std.option.unwrap as option_unwrap;

flow main() -> i32 {
  let value: Option<i32> = Some(7);
  return option_unwrap(value);
}
"#,
    );
    let mut artifact = minimal_checkpoint_artifact(&checked);
    artifact["checkpoint"]["args"] = json!([{
        "kind": "callable",
        "target": {
            "kind": "std_intrinsic",
            "origin": 0,
            "substitutions": [],
            "intrinsic": etas_std::intrinsic::pure::OPTION_UNWRAP,
            "dispatch": "pure_kernel",
            "parameter_types": [],
            "result_type": 0,
        },
    }]);
    let error = checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
        .expect_err("pure kernels must use the checked pure intrinsic checkpoint ABI");
    assert!(
        error
            .message()
            .contains("is a pure kernel and requires checked ABI facts"),
        "{error:?}"
    );
}

#[test]
fn run_report_json_includes_message_session_trace_events() {
    let scope = etas_host::execution::ExecutionScope::new_owned();
    scope.finish_body(false).unwrap();
    let report = run_report_json(
        "run",
        &[PathBuf::from("main.es")],
        "main",
        &RunResult {
            outcome: crate::api::RunOutcome::Failed(crate::api::RunFailure::PreparationRejected {
                origin: etas_core::Span::empty(etas_core::SourceId(1), etas_core::TextSize::ZERO),
            }),
            termination: scope.termination().unwrap().unwrap(),
            diagnostics: Vec::new(),
            events: vec![
                WorkflowEvent::MessageCreated {
                    id: "msg-0".to_owned(),
                    from: None,
                    to: None,
                    session: Some("session-42".to_owned()),
                    role: "user".to_owned(),
                    created_at: "step-1".to_owned(),
                    payload: Box::new(InterpValue::String("hello".to_owned().into())),
                    provenance: Some(crate::value::ProvenanceValue {
                        trace_id: Some("TraceId(0)".to_owned()),
                        source: Some("Message.new".to_owned()),
                    }),
                },
                WorkflowEvent::MessageSessionAttached {
                    id: "msg-0".to_owned(),
                    session: "session-43".to_owned(),
                    session_config: crate::value::SessionConfigValue {
                        id: "session-43".to_owned(),
                        context: Some(Box::new(InterpValue::Variant {
                            name: "LastTurns".to_owned().into(),
                            fields: vec![InterpValue::i32(4)].into(),
                        })),
                        retention: None,
                    },
                },
                WorkflowEvent::MessageHandoff {
                    id: "msg-0".to_owned(),
                    from: Some("customer".to_owned()),
                    to: Some("triage".to_owned()),
                    session: Some("session-43".to_owned()),
                    target_item: 7,
                },
                WorkflowEvent::SessionResolved {
                    session: "session-43".to_owned(),
                    created: true,
                },
                WorkflowEvent::SessionMessageAppended {
                    session: "session-43".to_owned(),
                    message: "msg-0".to_owned(),
                    deduplicated: false,
                },
                WorkflowEvent::SessionHistoryLoaded {
                    session: "session-43".to_owned(),
                    message_count: 1,
                    has_summary: true,
                    cursor: Some("1".to_owned()),
                },
            ],
            checkpoints: Vec::new(),
        },
    )
    .expect("run report should encode");
    assert_eq!(
        report["events"][0],
        json!({
            "kind": "message_created",
            "id": "msg-0",
            "from": null,
            "to": null,
            "session": "session-42",
            "role": "user",
            "created_at": "step-1",
            "payload": {
                "kind": "string",
                "value": "hello",
            },
            "provenance": {
                "trace_id": "TraceId(0)",
                "source": "Message.new",
            },
        })
    );
    assert_eq!(
        report["events"][1],
        json!({
            "kind": "message_session_attached",
            "id": "msg-0",
            "session": "session-43",
            "session_config": {
                "id": "session-43",
                "context": {
                    "kind": "variant",
                    "name": "LastTurns",
                    "fields": [
                        {
                            "kind": "number",
                            "type": "i32",
                            "value": "4",
                        },
                    ],
                },
                "retention": null,
            },
        })
    );
    assert_eq!(
        report["events"][2],
        json!({
            "kind": "message_handoff",
            "id": "msg-0",
            "from": "customer",
            "to": "triage",
            "session": "session-43",
            "target_item": 7,
        })
    );
    assert_eq!(
        report["events"][3],
        json!({
            "kind": "session_resolved",
            "session": "session-43",
            "created": true,
        })
    );
    assert_eq!(
        report["events"][4],
        json!({
            "kind": "session_message_appended",
            "session": "session-43",
            "message": "msg-0",
            "deduplicated": false,
        })
    );
    assert_eq!(
        report["events"][5],
        json!({
            "kind": "session_history_loaded",
            "session": "session-43",
            "message_count": 1,
            "has_summary": true,
            "cursor": "1",
        })
    );
}

#[test]
fn run_report_json_preserves_structured_host_trace_events() {
    let metadata = etas_host::HostTraceMetadata::for_action(
        "memory",
        "Memory.get",
        &etas_host::HostTraceDigestKey::from_bytes([7; 32]),
    )
    .expect("trace metadata should be valid");
    let payload_digest = metadata.payload_digest.clone();
    let scope = etas_host::execution::ExecutionScope::new_owned();
    scope.finish_body(false).unwrap();
    let report = run_report_json(
        "run",
        &[PathBuf::from("main.es")],
        "main",
        &RunResult {
            outcome: crate::api::RunOutcome::Failed(crate::api::RunFailure::PreparationRejected {
                origin: etas_core::Span::empty(etas_core::SourceId(1), etas_core::TextSize::ZERO),
            }),
            termination: scope.termination().unwrap().unwrap(),
            diagnostics: Vec::new(),
            events: vec![
                WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestStarted {
                    id: HostRequestId(7),
                    kind: etas_host::HostRequestKind::Memory,
                    metadata,
                    authority: Box::new(AuthorityContext::deny_all()),
                    trace: TraceContext {
                        trace_id: TraceId(11),
                        parent_trace: None,
                        parent_span: Some(TraceSpanId(12)),
                    },
                    started_at_unix_micros: 100,
                }),
                WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestFinished {
                    model_timing: None,
                    pty: None,
                    command_isolation: None,
                    id: HostRequestId(7),
                    outcome: etas_host::HostOutcome::Failed(etas_host::HostError::new(
                        etas_host::HostErrorCode::ProviderUnavailable,
                        "memory offline",
                    )),
                    finished_at_unix_micros: 125,
                    duration_micros: 25,
                }),
            ],
            checkpoints: Vec::new(),
        },
    )
    .expect("structured host trace should encode");

    assert_eq!(
        report["events"][0],
        json!({
            "kind": "host_request_started",
            "id": 7,
            "request_kind": "memory",
            "qualified_action": "Memory.get",
            "subject_kind": "memory",
            "payload": [],
            "payload_digest": payload_digest,
            "started_at_unix_micros": 100,
            "trace": {
                "trace_id": "0000000000000000000000000000000b",
                "parent_trace": null,
                "parent_span": 12
            },
            "authority": {
                "grant_count": 0,
                "approval_count": 0,
                "active_trace_specs": [],
            },
        })
    );
    assert_eq!(
        report["events"][1],
        json!({
            "kind": "host_request_finished",
            "id": 7,
            "finished_at_unix_micros": 125,
            "duration_micros": 25,
            "outcome": {
                "kind": "failed",
                "code": "ProviderUnavailable",
                "message": "memory offline",
                "details": [],
            },
        })
    );
}

#[test]
fn value_codec_round_trips_canonical_message_contract() {
    let expected = InterpValue::Message(crate::value::MessageValue {
        id: "msg-7".to_owned(),
        from: Some("user".to_owned()),
        to: Some("agent".to_owned()),
        role: crate::value::MessageRoleValue::User,
        session: Some("session-7".to_owned()),
        created_at: "step-4".to_owned(),
        payload: InterpValue::String("hello".to_owned().into()).into(),
        provenance: Some(crate::value::ProvenanceValue {
            trace_id: Some("trace-7".to_owned()),
            source: Some("test".to_owned()),
        }),
    });

    let encoded = value_json(&expected).unwrap();
    let restored = value_from_json(&encoded).expect("message codec should restore");

    assert_eq!(restored, expected);
}

#[test]
fn value_codec_rejects_v7_message_missing_or_unknown_contract_fields() {
    let base = json!({
        "kind": "message",
        "id": "msg-1",
        "from": null,
        "to": null,
        "role": "user",
        "session": null,
        "created_at": "step-1",
        "payload": { "kind": "string", "value": "hello" },
        "provenance": null,
    });

    for field in [
        "id",
        "from",
        "to",
        "role",
        "session",
        "created_at",
        "payload",
        "provenance",
    ] {
        let mut damaged = base.clone();
        damaged
            .as_object_mut()
            .expect("message fixture should be an object")
            .remove(field);
        let error = value_from_json(&damaged).expect_err("missing message field must fail closed");
        assert!(error.message().contains(field), "{error:?}");
    }

    let mut damaged = base;
    damaged
        .as_object_mut()
        .expect("message fixture should be an object")
        .insert("session_config".to_owned(), serde_json::Value::Null);
    let error = value_from_json(&damaged).expect_err("unknown message field must fail closed");
    assert!(error.message().contains("session_config"), "{error:?}");
}

#[test]
fn value_codec_rejects_missing_v6_collection_payloads() {
    for damaged in [
        json!({ "kind": "map" }),
        json!({ "kind": "record" }),
        json!({ "kind": "prompt" }),
        json!({ "kind": "handler", "fact_expr": 0 }),
    ] {
        value_from_json(&damaged)
            .expect_err("missing checkpoint collection payload must fail closed");
    }

    for damaged in [json!({ "kind": "map" }), json!({ "kind": "record" })] {
        host_value_from_json(&damaged)
            .expect_err("missing lossless host ledger payload must fail closed");
    }
}

#[test]
fn checkpoint_codec_rejects_v51_without_checked_collection_descriptors() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v51"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v52_with_agent_only_definition_sources() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v52"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
    assert!(
        error.to_string().contains(&format!(
            "expected `{}`",
            crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
        )),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v58_without_residual_monitor_state() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v58"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v57_without_external_projection_identity() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v57"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v56_before_intrinsic_effect_rows() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v56"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v55_before_function_reflection() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v55"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v27_with_automatic_compaction_contract() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v27"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .to_string()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v29_without_selected_context_contract() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v29"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v52_without_checked_enum_owner_envelopes() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v52"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v53_without_canonical_std_support_values() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v53"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v54_without_checked_standard_constant_identity() {
    let checked = checked_project();
    let artifact = json!({"schema":"etas.cli.interpreter-checkpoint.v54"});
    let error =
        checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v65_without_bounded_directory_continuations() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v65", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v66_before_combined_residual_and_directory_schema() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v66", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v68_before_checked_method_continuations() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v68", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v69_before_existential_witness_packages() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v69", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema"),
        "{error}"
    );
}

#[test]
fn checkpoint_codec_rejects_v70_without_scoped_owner_bindings() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v70", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v71_without_scoped_action_origins() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v71", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}

#[test]
fn checkpoint_codec_rejects_v72_without_lazy_text_cursor_state() {
    let artifact = json!({ "schema": "etas.cli.interpreter-checkpoint.v72", "checkpoint": {} });
    let error = checkpoint_from_json(
        &artifact,
        &crate::testing::lowered(&checked_project()).runtime,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("unsupported checkpoint artifact schema")
    );
    assert!(
        error
            .message()
            .contains(crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA)
    );
}
