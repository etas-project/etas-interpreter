use super::*;
use crate::orchestration::BoundaryOccurrenceId;
use std::num::{NonZeroU32, NonZeroU64};

pub(crate) mod input;
pub(crate) mod scheduler;
mod source;
pub(crate) mod suspension;
pub(crate) mod task;
pub(crate) use source::ResumeHeader;
pub use source::SourceCheckpoint;
#[cfg(test)]
mod tests;

pub fn checkpoint_artifact_json(
    sources: &[PathBuf],
    flow: &str,
    checkpoint: &InterpreterCheckpoint,
) -> Result<CheckpointDocument, InterpreterCodecError> {
    let mut artifact = CheckpointDocument::from_value(json!({
        "schema": crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA,
        "sources": sources,
        "flow": flow,
        "checkpoint": null,
    }));
    artifact.value_mut()["checkpoint"] = checkpoint_json(checkpoint)?;
    Ok(artifact)
}

pub(super) fn readable_schema(value: &Value) -> Result<&str, InterpreterCodecError> {
    let schema = required_str(value, "schema")?;
    match schema {
        crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
        | "etas.cli.interpreter-checkpoint.v128"
        | "etas.cli.interpreter-checkpoint.v127"
        | "etas.cli.interpreter-checkpoint.v102"
        | "etas.cli.interpreter-checkpoint.v101"
        | "etas.cli.interpreter-checkpoint.v100" => Ok(schema),
        _ => Err(InterpreterCodecError::new(format!(
            "unsupported checkpoint artifact schema `{schema}`; expected `{}`",
            crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA
        ))),
    }
}

pub fn checkpoint_id(checkpoint: &InterpreterCheckpoint) -> u32 {
    checkpoint.id.0
}

pub fn checkpoint_from_json_with_limits(
    limits: &etas_host::StorageLimits,
    value: &Value,
    checked: &etas_frontend::CheckedProject,
) -> Result<InterpreterCheckpoint, InterpreterCodecError> {
    checkpoint_from_json_with_revisions(limits, value, checked, None)
}

/// Resolves stored references through already rechecked native revisions, not
/// through executable data or producer authority embedded in the artifact.
pub fn checkpoint_from_json_with_revisions(
    limits: &etas_host::StorageLimits,
    value: &Value,
    checked: &etas_frontend::CheckedProject,
    revisions: Option<&std::sync::Arc<crate::api::code::PreparedRevisionSet>>,
) -> Result<InterpreterCheckpoint, InterpreterCodecError> {
    let standard_revisions;
    let revisions = if revisions.is_none() {
        standard_revisions =
            std::sync::Arc::new(crate::api::code::PreparedRevisionSet::new(checked.clone()));
        Some(&standard_revisions)
    } else {
        revisions
    };
    limits
        .validate()
        .map_err(|e| InterpreterCodecError::new(e.message))?;
    let schema = readable_schema(value)?;
    let mut legacy;
    let value = if schema != crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA {
        legacy = value.clone();
        let mut pending = vec![&mut legacy];
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(fields) => {
                    // Stored JSON is application data, not continuation syntax.
                    if fields.get("kind").and_then(Value::as_str) == Some("json") {
                        continue;
                    }
                    let field = match fields.get("kind").and_then(Value::as_str) {
                        Some("for_loop" | "source_for_loop") => Some("max_iterations"),
                        Some("while_loop") => Some("iteration_budget"),
                        Some("retry_attempt") => Some("max_attempts"),
                        _ => None,
                    };
                    if let Some(field) = field {
                        fields.entry(field).or_insert(Value::Null);
                    }
                    pending.extend(fields.values_mut());
                }
                Value::Array(values) => pending.extend(values),
                _ => {}
            }
        }
        &legacy
    } else {
        value
    };
    let checkpoint = value
        .get("checkpoint")
        .ok_or_else(|| InterpreterCodecError::new("checkpoint artifact is missing `checkpoint`"))?;
    let entry_item = HirItemId(required_u32(checkpoint, "entry_item")?);
    if checked.hir.items.get(entry_item).is_none() {
        return Err(InterpreterCodecError::new(format!(
            "checkpoint entry item {} does not exist in the checked HIR",
            entry_item.0
        )));
    }
    let compilation =
        compilation_identity_from_json(schema, required_obj(checkpoint, "compilation")?)?;
    compilation
        .validate_for_project(checked, entry_item)
        .map_err(InterpreterCodecError::new)?;
    let host_state = checkpoint_host_state_from_json(required_obj(checkpoint, "host_state")?)?;
    host_state
        .budget
        .restore()
        .map_err(|error| InterpreterCodecError::new(error.to_string()))?;
    let machine = machine_from_json_with_revisions(
        limits,
        required_obj(checkpoint, "machine")?,
        checked,
        revisions.map(|set| set.as_ref()),
    )?;
    let slots = crate::plan::SlotLayoutTable::for_project(checked);
    let dispatch = crate::plan::IntrinsicDispatchTable::for_project(checked)
        .map_err(|errors| InterpreterCodecError::new(errors.join("; ")))?;
    let closures =
        crate::plan::ClosureLayoutTable::build(checked).map_err(InterpreterCodecError::new)?;
    let tasks = match required_obj(checkpoint, "tasks")? {
        Value::Null => None,
        value => Some(Box::new(task::decode(
            limits,
            value,
            checked,
            revisions.map(|set| set.as_ref()),
        )?)),
    };
    let validator = crate::eval::machine::snapshot::SnapshotValidator::new(
        checked, &slots, &dispatch, &closures, limits,
    )
    .with_revisions(revisions.map(|set| set.as_ref()));
    let mut boundary_restore = crate::eval::machine::snapshot::RestoreContext::for_program(
        checked.clone(),
        revisions.cloned(),
    );
    let arguments = required_array(checkpoint, "args")?
        .iter()
        .map(|value| value::snapshot_from_json_with_limits(limits, value))
        .collect::<Result<Vec<_>, _>>()?;
    validator
        .validate_arguments(entry_item, &arguments)
        .map_err(InterpreterCodecError::new)?;
    let checkpoint = InterpreterCheckpoint {
        agent_context: machine::agent_context::request_from_json(required_obj(
            checkpoint,
            "agent_context",
        )?)
        .map_err(InterpreterCodecError::new)?,
        tasks,
        replay_key_id: required_str(checkpoint, "replay_key_id")?.parse().map_err(
            |error: etas_host::replay::ReplayKeyError| {
                InterpreterCodecError::new(error.to_string())
            },
        )?,
        retained_code: None,
        storage: serde_json::from_value(required_obj(checkpoint, "storage")?.clone()).map_err(
            |error| {
                InterpreterCodecError::new(format!("invalid checkpoint storage state: {error}"))
            },
        )?,
        id: CheckpointId(required_u32(checkpoint, "id")?),
        label: required_optional_string(checkpoint, "label")?,
        compilation,
        code_revision: {
            let raw = required_obj(checkpoint, "code_revision")?;
            if raw.is_null() {
                None
            } else {
                let revision: crate::orchestration::CheckpointCodeRevision =
                    serde_json::from_value(raw.clone()).map_err(|error| {
                        InterpreterCodecError::new(format!(
                            "invalid checkpoint code revision: {error}"
                        ))
                    })?;
                revision.validate().map_err(InterpreterCodecError::new)?;
                Some(revision)
            }
        },
        entry_item,
        args: arguments,
        machine,
        model_policy: machine::model_policy_from_snapshot(required_obj(
            checkpoint,
            "model_policy",
        )?)
        .map_err(InterpreterCodecError::new)?,
        handlers: HandlerSnapshot {
            handlers: required_array(checkpoint, "handlers")?
                .iter()
                .map(active_handler_from_json)
                .collect::<Result<Vec<_>, InterpreterCodecError>>()?,
        },
        retry_state: RetrySnapshot {
            attempts: required_array(checkpoint, "retry_state")?
                .iter()
                .map(|attempt| {
                    Ok(RetryAttemptRecord {
                        id: RetryAttemptId(required_u32(attempt, "id")?),
                        ordinal: required_u32(attempt, "ordinal")?,
                    })
                })
                .collect::<Result<Vec<_>, InterpreterCodecError>>()?,
        },
        trace: {
            let trace = required_obj(checkpoint, "trace")?;
            TraceSnapshot {
                events_recorded: required_usize(trace, "events_recorded")?,
                next_message: required_u32(trace, "next_message")?,
                next_host_request: required_u32(trace, "next_host_request")?,
            }
        },
        execution_progress: execution_progress_from_json(required_obj(
            checkpoint,
            "execution_progress",
        )?)?,
        host_state,
        current_session: required_optional_string(checkpoint, "current_session")?,
        resource_versions: ResourceVersionSnapshot {
            versions: required_array(checkpoint, "resource_versions")?
                .iter()
                .map(resource_version_from_json)
                .collect::<Result<Vec<_>, InterpreterCodecError>>()?,
        },
        completed_host_boundaries: HostBoundaryLedger {
            completed: required_array(checkpoint, "completed_host_boundaries")?
                .iter()
                .map(|boundary| {
                    Ok(CompletedHostBoundary {
                        occurrence: boundary_occurrence_from_json(required_obj(
                            boundary,
                            "occurrence",
                        )?)?,
                        kind: required_str(boundary, "kind")?.to_owned(),
                        key: required_str(boundary, "key")?.parse().map_err(
                            |error: etas_host::replay::ReplayKeyError| {
                                InterpreterCodecError::new(error.to_string())
                            },
                        )?,
                        result: completed_host_boundary_result_from_json(
                            limits,
                            required_obj(boundary, "result")?,
                            &validator,
                            &mut boundary_restore,
                        )?,
                    })
                })
                .collect::<Result<Vec<_>, InterpreterCodecError>>()?,
        },
    };
    let execution_revision = checkpoint
        .code_revision
        .as_ref()
        .map(|identity| {
            revisions
                .ok_or_else(|| {
                    InterpreterCodecError::new("native checkpoint requires prepared revisions")
                })?
                .checked_revision(identity)
                .cloned()
                .map_err(InterpreterCodecError::new)
        })
        .transpose()?;
    validator
        .with_execution_revision(execution_revision.as_deref())
        .with_tasks(
            checkpoint.tasks.as_deref().map(|tasks| &tasks.metadata),
            Some(crate::driver::scheduler::TaskIdentity::Root),
        )
        .validate_checkpoint(&checkpoint)
        .map_err(InterpreterCodecError::new)?;
    Ok(checkpoint)
}

pub fn sources_and_flow_from_checkpoint_json(
    value: &Value,
) -> Result<(Vec<PathBuf>, String), InterpreterCodecError> {
    let sources = value
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| InterpreterCodecError::new("checkpoint artifact is missing `sources`"))?
        .iter()
        .map(|source| {
            source.as_str().map(PathBuf::from).ok_or_else(|| {
                InterpreterCodecError::new("checkpoint artifact contains a non-string source path")
            })
        })
        .collect::<Result<Vec<_>, InterpreterCodecError>>()?;
    if sources.is_empty() {
        return Err(InterpreterCodecError::new(
            "checkpoint artifact does not contain any source paths",
        ));
    }
    let flow = required_str(value, "flow")?.to_owned();
    Ok((sources, flow))
}

pub fn event_json(event: &WorkflowEvent) -> Result<JsonDocument, InterpreterCodecError> {
    let layer = event.layer();
    let mut event = match event {
        WorkflowEvent::StepStarted(id) => json!({ "kind": "step_started", "id": id.0 }),
        WorkflowEvent::StepCompleted(id) => json!({ "kind": "step_completed", "id": id.0 }),
        WorkflowEvent::ScopeEntered {
            scope,
            parent,
            concurrency,
        } => json!({
            "kind": "task_scope_entered",
            "scope": scope,
            "parent": parent,
            "concurrency": concurrency,
        }),
        WorkflowEvent::ScopeExited { scope, outcome } => json!({
            "kind": "task_scope_exited",
            "scope": scope,
            "outcome": outcome,
        }),
        WorkflowEvent::ScopePolicy { scope, policy } => json!({
            "kind": "task_scope_policy",
            "scope": scope,
            "policy": policy,
        }),
        WorkflowEvent::ScopeSerialized { scope, reason } => json!({
            "kind": "task_scope_serialized",
            "scope": scope,
            "reason": reason,
        }),
        WorkflowEvent::ScopeResolved {
            scope,
            decision,
            task,
        } => json!({
            "kind": "task_scope_resolved",
            "scope": scope,
            "decision": decision,
            "task": task,
        }),
        WorkflowEvent::ScopeBudgetObserved {
            scope,
            consumed_tokens,
            consumed_cost_micros,
        } => json!({
            "kind": "task_scope_budget_observed",
            "scope": scope,
            "consumed_tokens": consumed_tokens,
            "consumed_cost_micros": consumed_cost_micros.to_string(),
        }),
        WorkflowEvent::AgentBoundary {
            action,
            resource,
            request,
            parent_request,
            instance,
            method,
            source,
            revision,
        } => {
            json!({"kind":"agent_boundary", "action":action, "resource":resource, "request":request,
                "parent_request":parent_request, "instance":instance, "method_symbol":method, "source_id":source, "revision":revision})
        }
        WorkflowEvent::AgentCreated { instance, scope } => {
            json!({"kind":"agent_created", "instance":instance, "scope":scope})
        }
        WorkflowEvent::AgentRequestQueued {
            instance,
            request,
            updating,
        } => {
            json!({"kind":"agent_request_queued", "instance":instance, "request":request, "updating":updating})
        }
        WorkflowEvent::AgentRequestAdmitted {
            instance,
            request,
            updating,
            version,
        } => {
            json!({"kind":"agent_request_admitted", "instance":instance, "request":request, "updating":updating, "version":version})
        }
        WorkflowEvent::AgentRequestSettled {
            instance,
            request,
            committed,
            version,
        } => {
            json!({"kind":"agent_request_settled", "instance":instance, "request":request, "committed":committed, "version":version})
        }
        WorkflowEvent::TaskStarted {
            scope,
            task,
            source_index,
        } => json!({
            "kind": "task_started",
            "scope": scope,
            "task": task,
            "source_index": source_index,
        }),
        WorkflowEvent::TaskResourcesAcquired {
            scope,
            task,
            permits,
        } => json!({
            "kind": "task_resources_acquired", "scope": scope, "task": task, "permits": permits,
        }),
        WorkflowEvent::TaskWaitingResource { scope, task, guard } => json!({
            "kind": "task_waiting_resource", "scope": scope, "task": task, "guard": guard,
        }),
        WorkflowEvent::TaskResourcesReleased {
            scope,
            task,
            permits,
        } => json!({
            "kind": "task_resources_released", "scope": scope, "task": task, "permits": permits,
        }),
        WorkflowEvent::CpuWorkerFailed {
            worker,
            live_workers,
            message,
        } => json!({
            "kind": "cpu_worker_failed", "worker": worker.0, "live_workers": live_workers, "message": message,
        }),
        WorkflowEvent::CpuExecutorFallback { task, message } => json!({
            "kind": "cpu_executor_fallback", "task": task, "message": message,
        }),
        WorkflowEvent::TaskDispatched {
            scope,
            task,
            job,
            dispatch_sequence,
        } => json!({
            "kind": "task_dispatched",
            "scope": scope,
            "task": task,
            "cpu_job": job,
            "dispatch_sequence": dispatch_sequence,
        }),
        WorkflowEvent::TaskWaitingCpu { scope, task, job } => json!({
            "kind": "task_waiting_cpu",
            "scope": scope,
            "task": task,
            "cpu_job": job,
        }),
        WorkflowEvent::TaskCpuCompleted {
            scope,
            task,
            job,
            worker,
            dispatch_sequence,
            completion_sequence,
        } => json!({
            "kind": "task_cpu_completed",
            "scope": scope,
            "task": task,
            "cpu_job": job,
            "worker": worker.0,
            "dispatch_sequence": dispatch_sequence,
            "completion_sequence": completion_sequence,
        }),
        WorkflowEvent::TaskSettled {
            scope,
            task,
            outcome,
        } => json!({
            "kind": "task_settled",
            "scope": scope,
            "task": task,
            "outcome": outcome,
        }),
        WorkflowEvent::TaskParked {
            scope,
            task,
            waiting_on,
        } => json!({
            "kind": "task_parked",
            "scope": scope,
            "task": task,
            "waiting_on": waiting_on,
        }),
        WorkflowEvent::TaskReady { scope, task } => json!({
            "kind": "task_ready",
            "scope": scope,
            "task": task,
        }),
        WorkflowEvent::TaskCancellationRequested {
            scope,
            task,
            reason,
        } => json!({
            "kind": "task_cancellation_requested",
            "scope": scope,
            "task": task,
            "reason": reason,
        }),
        WorkflowEvent::TaskCleanupCompleted { scope, task } => json!({
            "kind": "task_cleanup_completed",
            "scope": scope,
            "task": task,
        }),
        WorkflowEvent::ContinuationConsumed {
            scope,
            continuation,
            task,
            kind,
        } => json!({
            "kind": "continuation_consumed",
            "scope": scope,
            "continuation": continuation,
            "task": task,
            "consume_kind": kind,
        }),
        WorkflowEvent::ContinuationTransferred {
            scope,
            continuation,
            task,
            kind,
        } => json!({
            "kind": "continuation_transferred",
            "scope": scope,
            "continuation": continuation,
            "task": task,
            "transfer_kind": kind,
        }),
        WorkflowEvent::HostTrace(event) => host_trace_event_json(event),
        WorkflowEvent::StorageWrite { request, evidence } => {
            json!({ "kind": "storage_write", "request": request.0, "evidence": evidence })
        }
        WorkflowEvent::CheckpointCreated(id) => json!({ "kind": "checkpoint_created", "id": id.0 }),
        WorkflowEvent::MessageCreated {
            id,
            from,
            to,
            session,
            role,
            created_at,
            payload,
            provenance,
        } => {
            let mut event = JsonDocument::from(json!({
            "kind": "message_created",
            "id": id,
            "from": from,
            "to": to,
            "session": session,
            "role": role,
            "created_at": created_at,
            "payload": null,
            "provenance": provenance.as_ref().map(provenance_json),
            }));
            event["payload"] = value::report_value_json(payload)?.into_value();
            return Ok(event);
        }
        WorkflowEvent::MessageSessionAttached {
            id,
            session,
            session_config,
        } => {
            let mut event = JsonDocument::from(
                json!({"kind":"message_session_attached","id":id,"session":session,"session_config":null}),
            );
            event["session_config"] = session_config_json(session_config)?.into_value();
            return Ok(event);
        }
        WorkflowEvent::MessageHandoff {
            id,
            from,
            to,
            session,
            target_item,
        } => json!({
            "kind": "message_handoff",
            "id": id,
            "from": from,
            "to": to,
            "session": session,
            "target_item": target_item,
        }),
        WorkflowEvent::AgentTracePlan { item, trace } => json!({
            "kind": "agent_trace_plan",
            "item": item,
            "trace": trace,
        }),
        WorkflowEvent::SessionHandoff {
            handoff,
            source_request,
            session,
            generation,
        } => json!({
            "kind": "session_handoff", "handoff": handoff.0, "source_request": source_request,
            "session": session, "generation": generation,
        }),
        WorkflowEvent::SessionHandoffReceived {
            handoff,
            target_request,
        } => json!({
            "kind": "session_handoff_received", "handoff": handoff.0, "target_request": target_request,
        }),
        WorkflowEvent::SessionLeaseCleanup {
            acquisition,
            scope,
            operation,
            session,
            confirmed,
        } => json!({
            "kind": "session_lease_cleanup", "qualified_action": "Session.release", "mode": "revoke",
            "acquisition": acquisition.map(|id| id.0), "scope": scope, "operation": operation,
            "session": session, "outcome": if *confirmed { "confirmed" } else { "unknown" },
        }),
        WorkflowEvent::SessionResolved { session, created } => json!({
            "kind": "session_resolved",
            "session": session,
            "created": created,
        }),
        WorkflowEvent::SessionMessageAppended {
            session,
            message,
            deduplicated,
        } => json!({
            "kind": "session_message_appended",
            "session": session,
            "message": message,
            "deduplicated": deduplicated,
        }),
        WorkflowEvent::SessionHistoryLoaded {
            session,
            message_count,
            has_summary,
            cursor,
        } => json!({
            "kind": "session_history_loaded",
            "session": session,
            "message_count": message_count,
            "has_summary": has_summary,
            "cursor": cursor,
        }),
        WorkflowEvent::RetryAttemptStarted(id) => {
            json!({ "kind": "retry_attempt_started", "id": id.0 })
        }
        WorkflowEvent::RetryAttemptSucceeded(id) => {
            json!({ "kind": "retry_attempt_succeeded", "id": id.0 })
        }
        WorkflowEvent::RetryAttemptFailed(id) => {
            json!({ "kind": "retry_attempt_failed", "id": id.0 })
        }
        WorkflowEvent::RetryExhausted => json!({ "kind": "retry_exhausted" }),
        WorkflowEvent::ModelRepairAttempted {
            kind,
            attempt,
            reason,
        } => json!({
            "kind": "model_repair_attempted",
            "repair_kind": kind,
            "attempt": attempt,
            "reason": reason,
        }),
        WorkflowEvent::ModelRepairExhausted {
            kind,
            attempts,
            reason,
        } => json!({
            "kind": "model_repair_exhausted",
            "repair_kind": kind,
            "attempts": attempts,
            "reason": reason,
        }),
    };
    if layer == crate::orchestration::WorkflowEventLayer::CpuScheduling {
        event["layer"] = "cpu_scheduling".into();
    }
    Ok(JsonDocument::from(event))
}

fn host_trace_event_json(event: &etas_host::TraceEvent) -> Value {
    let mut output = JsonDocument::from(match event {
        etas_host::TraceEvent::HostRequestStarted {
            id,
            kind,
            metadata,
            authority,
            trace,
            started_at_unix_micros,
        } => json!({
            "kind": "host_request_started",
            "id": id.0,
            "request_kind": host_request_kind_name(*kind),
            "qualified_action": metadata.qualified_action,
            "subject_kind": metadata.subject_kind,
            "payload": null,
            "payload_digest": metadata.payload_digest,
            "started_at_unix_micros": started_at_unix_micros,
            "trace": {
                "trace_id": trace.trace_id.to_hex(),
                "parent_trace": trace.parent_trace.map(TraceId::to_hex),
                "parent_span": trace.parent_span.map(|span| span.0),
            },
            "authority": {
                "grant_count": authority.grants.len(),
                "approval_count": authority.approvals.len(),
                "active_trace_specs": authority.policy.active_trace_specs,
            },
        }),
        etas_host::TraceEvent::HostRequestFinished {
            model_timing,
            pty,
            command_isolation,
            id,
            outcome,
            finished_at_unix_micros,
            duration_micros,
        } => {
            let mut value = json!({
            "kind": "host_request_finished",
            "id": id.0,
            "outcome": host_outcome_json(outcome),
            "finished_at_unix_micros": finished_at_unix_micros,
            "duration_micros": duration_micros,
            });
            if let Some(timing) = model_timing {
                value["model_timing"] = json!(timing);
            }
            if let Some(pty) = pty {
                value["pty"] = json!(pty);
            }
            if let Some(report) = command_isolation {
                let guarantees = |value: etas_host::IsolationRequirements| {
                    json!({
                        "filesystem": value.filesystem, "network": value.network, "process": value.process,
                    })
                };
                value["command_isolation"] = json!({
                    "platform": report.platform(),
                    "backend": report.backend().map(|backend| backend.name()),
                    "requested": guarantees(report.requested()),
                    "active": guarantees(report.active()),
                });
            }
            value
        }
        etas_host::TraceEvent::ApprovalRequested {
            id,
            metadata,
            trace,
        } => json!({
            "kind": "approval_requested",
            "id": id.0,
            "qualified_action": metadata.qualified_action,
            "subject_kind": metadata.subject_kind,
            "payload": null,
            "payload_digest": metadata.payload_digest,
            "trace": {
                "trace_id": trace.trace_id.to_hex(),
                "parent_trace": trace.parent_trace.map(TraceId::to_hex),
                "parent_span": trace.parent_span.map(|span| span.0),
            },
        }),
    });
    let fields = match event {
        etas_host::TraceEvent::HostRequestStarted { metadata, .. }
        | etas_host::TraceEvent::ApprovalRequested { metadata, .. } => Some(&metadata.fields),
        etas_host::TraceEvent::HostRequestFinished { .. } => None,
    };
    if let Some(fields) = fields {
        output["payload"] = Value::Array(fields.iter().map(|field| {
            let mut value = json!({"name":field.name,"sensitivity":host_trace_field_sensitivity_name(field.sensitivity),"value":null});
            if let Some(payload) = &field.value { value["value"] = host_value_json(payload); }
            value
        }).collect());
    }
    output.into_value()
}

fn host_trace_field_sensitivity_name(
    sensitivity: etas_host::HostTraceFieldSensitivity,
) -> &'static str {
    match sensitivity {
        etas_host::HostTraceFieldSensitivity::Public => "public",
        etas_host::HostTraceFieldSensitivity::Sensitive => "sensitive",
        etas_host::HostTraceFieldSensitivity::Secret => "secret",
    }
}

fn host_outcome_json(outcome: &etas_host::HostOutcome) -> Value {
    match outcome {
        etas_host::HostOutcome::Succeeded => json!({ "kind": "succeeded" }),
        etas_host::HostOutcome::Failed(error) => json!({
            "kind": "failed",
            "code": error.code.as_str(),
            "message": error.message,
            "details": error.details.iter().map(|detail| json!({
                "key": detail.key,
                "value": detail.value,
            })).collect::<Vec<_>>(),
        }),
        etas_host::HostOutcome::Cancelled { reason } => {
            json!({ "kind": "cancelled", "reason": reason })
        }
    }
}

fn host_request_kind_name(kind: etas_host::HostRequestKind) -> &'static str {
    match kind {
        etas_host::HostRequestKind::Compiler => "compiler",
        etas_host::HostRequestKind::Model => "model",
        etas_host::HostRequestKind::Tool => "tool",
        etas_host::HostRequestKind::Approval => "approval",
        etas_host::HostRequestKind::Memory => "memory",
        etas_host::HostRequestKind::Session => "session",
        etas_host::HostRequestKind::Console => "console",
        etas_host::HostRequestKind::Tcp => "tcp",
        etas_host::HostRequestKind::Stream => "stream",
        etas_host::HostRequestKind::Tls => "tls",
        etas_host::HostRequestKind::Filesystem => "filesystem",
        etas_host::HostRequestKind::Secret => "secret",
        etas_host::HostRequestKind::Random => "random",
        etas_host::HostRequestKind::Clock => "clock",
        etas_host::HostRequestKind::Clipboard => "clipboard",
        etas_host::HostRequestKind::Browser => "browser",
        etas_host::HostRequestKind::Command => "command",
        etas_host::HostRequestKind::Policy => "policy",
    }
}

pub(super) fn checkpoint_json(
    checkpoint: &InterpreterCheckpoint,
) -> Result<Value, InterpreterCodecError> {
    let host_state = checkpoint_host_state_json(&checkpoint.host_state)?;
    let mut artifact = CheckpointDocument::from_value(json!({
        "id": checkpoint.id.0,
        "replay_key_id": checkpoint.replay_key_id.to_hex(),
        "label": checkpoint.label,
        "compilation": compilation_identity_json(&checkpoint.compilation),
        "code_revision": checkpoint.code_revision,
        "entry_item": checkpoint.entry_item.0,
        "args": null,
        "machine": null,
        "model_policy": machine::model_policy_snapshot(&checkpoint.model_policy),
        "agent_context": machine::agent_context::request_json(checkpoint.agent_context.as_deref()),
        "handlers": checkpoint.handlers.handlers.iter().map(|handler| {
            json!({
                "id": handler.id.0,
                "handled_actions": handler.handled_actions,
                "span": span_json(handler.span),
                "handlers": handler.handlers.iter().map(handler_arm_json).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
        "retry_state": checkpoint.retry_state.attempts.iter().map(|attempt| {
            json!({ "id": attempt.id.0, "ordinal": attempt.ordinal })
        }).collect::<Vec<_>>(),
        "trace": {
            "events_recorded": checkpoint.trace.events_recorded,
            "next_message": checkpoint.trace.next_message,
            "next_host_request": checkpoint.trace.next_host_request,
        },
        "execution_progress": execution_progress_json(checkpoint.execution_progress),
        "host_state": host_state,
        "storage": checkpoint.storage,
        "current_session": checkpoint.current_session,
        "resource_versions": checkpoint.resource_versions.versions.iter().map(|version| {
            json!({ "resource": version.resource, "version": version.version })
        }).collect::<Vec<_>>(),
        "completed_host_boundaries": [],
    }));
    let mut budget = snapshot::EncodingBudget::default();
    for boundary in &checkpoint.completed_host_boundaries.completed {
        let mut row = JsonDocument::from(json!({
            "occurrence": boundary_occurrence_json(&boundary.occurrence),
            "kind":boundary.kind,"key":boundary.key.to_hex(),"result":null,
        }));
        row["result"] =
            completed_host_boundary_result_json(&boundary.result, &mut budget)?.into_value();
        artifact["completed_host_boundaries"]
            .as_array_mut()
            .ok_or_else(|| InterpreterCodecError::new("checkpoint boundary array is missing"))?
            .push(row.into_value());
    }
    artifact.value_mut()["args"] = Value::Array(
        checkpoint
            .args
            .iter()
            .map(|value| snapshot::value_json_with_budget(value, &mut budget))
            .collect::<Result<Vec<_>, _>>()?,
    );
    artifact.value_mut()["machine"] = machine_json_with_budget(&checkpoint.machine, &mut budget)?;
    artifact.value_mut()["tasks"] = checkpoint
        .tasks
        .as_deref()
        .map(|tasks| task::encode(tasks, &mut budget))
        .transpose()?
        .unwrap_or(Value::Null);
    Ok(artifact.into_value())
}

fn boundary_occurrence_json(occurrence: &BoundaryOccurrenceId) -> Value {
    match occurrence {
        BoundaryOccurrenceId::HostRequest(id) => json!({
            "kind": "host_request",
            "request_id": id.0,
        }),
        BoundaryOccurrenceId::SourceToolCall {
            model_request,
            call_id,
        } => json!({
            "kind": "source_tool_call",
            "model_request_id": model_request.0,
            "call_id": call_id,
        }),
    }
}

fn boundary_occurrence_from_json(
    value: &Value,
) -> Result<BoundaryOccurrenceId, InterpreterCodecError> {
    match required_str(value, "kind")? {
        "host_request" => Ok(BoundaryOccurrenceId::HostRequest(etas_host::HostRequestId(
            required_u32(value, "request_id")?,
        ))),
        "source_tool_call" => Ok(BoundaryOccurrenceId::SourceToolCall {
            model_request: etas_host::HostRequestId(required_u32(value, "model_request_id")?),
            call_id: required_str(value, "call_id")?.to_owned(),
        }),
        other => Err(InterpreterCodecError::new(format!(
            "unknown completed host boundary occurrence kind `{other}`"
        ))),
    }
}

fn execution_progress_json(progress: ExecutionProgressSnapshot) -> Value {
    json!({
        "consumed_steps": progress.consumed_steps,
        "original_limits": {
            "max_call_depth": progress.original_limits.max_call_depth.get(),
            "max_steps": progress.original_limits.max_steps.map(NonZeroU64::get),
        },
    })
}

fn execution_progress_from_json(
    value: &Value,
) -> Result<ExecutionProgressSnapshot, InterpreterCodecError> {
    let limits = required_obj(value, "original_limits")?;
    let max_call_depth = NonZeroU32::new(required_u32(limits, "max_call_depth")?)
        .ok_or_else(|| InterpreterCodecError::new("checkpoint max_call_depth must be non-zero"))?;
    let max_steps = match limits.get("max_steps") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().and_then(NonZeroU64::new).ok_or_else(|| {
            InterpreterCodecError::new("checkpoint max_steps must be a non-zero u64")
        })?),
    };
    let original_limits = crate::api::ExecutionLimits::new(max_call_depth, max_steps)
        .map_err(InterpreterCodecError::new)?;
    Ok(ExecutionProgressSnapshot {
        consumed_steps: required_u64(value, "consumed_steps")?,
        original_limits,
    })
}

fn completed_host_boundary_result_json(
    result: &CompletedHostBoundaryResult,
    budget: &mut snapshot::EncodingBudget,
) -> Result<JsonDocument, InterpreterCodecError> {
    let (kind, value) = match result {
        CompletedHostBoundaryResult::Runtime(value) => {
            let saved = crate::orchestration::ValueSnapshot::capture(value)
                .map_err(InterpreterCodecError::new)?;
            (
                "runtime_snapshot",
                snapshot::value_json_with_budget(&saved, budget)?,
            )
        }
        CompletedHostBoundaryResult::Host(value) => ("host", host_value_json(value)),
    };
    let mut output = JsonDocument::from(json!({"kind":kind,"value":null}));
    output["value"] = value;
    Ok(output)
}

fn completed_host_boundary_result_from_json(
    limits: &etas_host::StorageLimits,
    value: &Value,
    validator: &crate::eval::machine::snapshot::SnapshotValidator<'_>,
    restore: &mut crate::eval::machine::snapshot::RestoreContext,
) -> Result<CompletedHostBoundaryResult, InterpreterCodecError> {
    match required_str(value, "kind")? {
        "runtime_snapshot" => {
            let saved =
                value::snapshot_from_json_with_limits(limits, required_obj(value, "value")?)?;
            validator
                .snapshot_value(&saved)
                .map_err(InterpreterCodecError::new)?;
            Ok(CompletedHostBoundaryResult::Runtime(
                saved
                    .restore_with(restore)
                    .map_err(InterpreterCodecError::new)?,
            ))
        }
        "runtime" => Ok(CompletedHostBoundaryResult::Runtime(
            value_from_json_with_limits(limits, required_obj(value, "value")?)?,
        )),
        "host" => Ok(CompletedHostBoundaryResult::Host(host_value_from_json(
            required_obj(value, "value")?,
        )?)),
        other => Err(InterpreterCodecError::new(format!(
            "unsupported completed host boundary result kind `{other}`"
        ))),
    }
}

pub(super) fn compilation_identity_json(identity: &CheckpointCompilationIdentity) -> Value {
    json!({
        "schema_version": identity.schema_version,
        "compiler_version": identity.compiler_version,
        "project_fingerprint": identity.project_fingerprint,
        "checked_hir_fingerprint": identity.checked_hir_fingerprint,
        "dependency_metadata_fingerprints": identity
            .dependency_metadata_fingerprints
            .iter()
            .map(|(package, fingerprint)| json!({
                "package": package,
                "fingerprint": fingerprint,
            }))
            .collect::<Vec<_>>(),
        "entry_semantic_identity": identity.entry_semantic_identity,
    })
}

pub(super) fn compilation_identity_from_json(
    artifact_schema: &str,
    value: &Value,
) -> Result<CheckpointCompilationIdentity, InterpreterCodecError> {
    let schema = required_str(value, "schema_version")?;
    if schema != artifact_schema {
        return Err(InterpreterCodecError::new(format!(
            "checkpoint schema identity `{schema}` does not match artifact schema `{artifact_schema}`"
        )));
    }
    Ok(CheckpointCompilationIdentity {
        schema_version: crate::orchestration::CHECKPOINT_ARTIFACT_SCHEMA.to_owned(),
        compiler_version: required_str(value, "compiler_version")?.to_owned(),
        project_fingerprint: required_str(value, "project_fingerprint")?.to_owned(),
        checked_hir_fingerprint: required_str(value, "checked_hir_fingerprint")?.to_owned(),
        dependency_metadata_fingerprints: required_array(
            value,
            "dependency_metadata_fingerprints",
        )?
        .iter()
        .map(|record| {
            Ok((
                required_str(record, "package")?.to_owned(),
                required_str(record, "fingerprint")?.to_owned(),
            ))
        })
        .collect::<Result<Vec<_>, InterpreterCodecError>>()?,
        entry_semantic_identity: required_str(value, "entry_semantic_identity")?.to_owned(),
    })
}

#[cfg(test)]
pub(super) fn machine_json(machine: &MachineSnapshot) -> Result<Value, InterpreterCodecError> {
    machine_json_with_budget(machine, &mut snapshot::EncodingBudget::default())
}

fn machine_json_with_budget(
    machine: &MachineSnapshot,
    budget: &mut snapshot::EncodingBudget,
) -> Result<Value, InterpreterCodecError> {
    machine
        .validate_program_owners()
        .map_err(InterpreterCodecError::new)?;
    if !machine.suspended_programs.is_empty() {
        machine
            .suspension_order()
            .map_err(InterpreterCodecError::new)?;
    }
    budget.register_suspensions(machine.suspended_programs.len());
    let mut object = CheckpointDocument::from_value(
        json!({"frames":[], "suspended_programs":[], "auxiliary":[], "residual": null, "input":null}),
    );
    object.value_mut()["residual"] = serde_json::to_value(&machine.residual).map_err(|error| {
        InterpreterCodecError::new(format!("residual monitor state cannot be encoded: {error}"))
    })?;
    for (index, frame) in machine.frames.iter().enumerate() {
        let mut frame = machine_frame_json(frame, budget)?;
        frame["program_owner"] = json!(machine.program_owner(index));
        object.value_mut()["frames"]
            .as_array_mut()
            .expect("machine frame array was initialized above")
            .push(frame);
    }
    for suspended in &machine.suspended_programs {
        let node = suspension::encode_execution(suspended, budget)?;
        object.value_mut()["suspended_programs"]
            .as_array_mut()
            .ok_or_else(|| InterpreterCodecError::new("suspended program array is missing"))?
            .push(node);
    }
    object.value_mut()["input"] = machine
        .input
        .as_deref()
        .map(|input| input::encode(input, budget))
        .transpose()?
        .unwrap_or(Value::Null);
    object.value_mut()["auxiliary"] = machine.auxiliary.iter().map(|entry| {
        budget.metadata(2, 0)?;
        let mut value = json!({
            "program": entry.program,
            "continuation": snapshot::continuation_json_with_budget(&entry.continuation, budget)?,
        });
        if let Some(path) = &entry.projections {
            value["result_projections"] = suspension::task_handler::encode_result_path(path, budget)?;
        }
        Ok(value)
    }).collect::<Result<Vec<_>, InterpreterCodecError>>()?.into();
    Ok(object.into_value())
}

fn machine_frame_json(
    frame: &MachineFrameSnapshot,
    budget: &mut snapshot::EncodingBudget,
) -> Result<Value, InterpreterCodecError> {
    let (mut object, continuation) = match frame {
        MachineFrameSnapshot::ProgramReturn(frame) => {
            return machine::program_return_json(frame, budget);
        }
        MachineFrameSnapshot::Block { continuation } => {
            (json!({"kind":"block","continuation":null}), continuation)
        }
        MachineFrameSnapshot::Expr { continuation } => {
            (json!({"kind":"expr","continuation":null}), continuation)
        }
        MachineFrameSnapshot::Call {
            caller,
            continuation,
            span,
        } => {
            let frame =
                json!({"kind":"call","span":span_json(*span),"continuation":null,"caller":caller});
            (frame, continuation)
        }
        MachineFrameSnapshot::Continuation { continuation } => (
            json!({"kind":"continuation","continuation":null}),
            continuation,
        ),
        MachineFrameSnapshot::Handler { continuation } => {
            (json!({"kind":"handler","continuation":null}), continuation)
        }
        MachineFrameSnapshot::Retry { continuation } => {
            (json!({"kind":"retry","continuation":null}), continuation)
        }
        MachineFrameSnapshot::ModelRequest(frame) => {
            let mut object = json!({"kind":"model_request","model":null});
            object["model"] = model_request_frame_json(frame, budget)?;
            return Ok(object);
        }
        MachineFrameSnapshot::ResidualScope { scope } => {
            return Ok(json!({"kind":"residual_scope","scope":scope}));
        }
    };
    object["continuation"] = snapshot::continuation_json_with_budget(continuation, budget)?;
    Ok(object)
}

fn machine_from_json_with_revisions(
    limits: &etas_host::StorageLimits,
    value: &Value,
    root: &etas_frontend::CheckedProject,
    revisions: Option<&crate::api::code::PreparedRevisionSet>,
) -> Result<MachineSnapshot, InterpreterCodecError> {
    let mut machine = machine_frames_from_json(limits, value, root, revisions)?;
    let nodes = required_array(value, "suspended_programs")?;
    if nodes.len() > limits.max_nodes {
        return Err(InterpreterCodecError::new(
            "suspended program graph exceeds resource limits",
        ));
    }
    machine.suspended_programs = nodes
        .iter()
        .map(|node| suspension::decode_execution(limits, node, revisions))
        .collect::<Result<_, _>>()?;
    machine.residual = residual_snapshot_from_json(limits, value)?;
    machine.input = match required_obj(value, "input")? {
        Value::Null => None,
        value => Some(Box::new(input::decode(limits, value, root)?)),
    };
    machine.auxiliary = required_array(value, "auxiliary")?
        .iter()
        .map(|entry| {
            let program: crate::orchestration::ExecutionProgramSnapshot = serde_json::from_value(
                required_obj(entry, "program")?.clone(),
            )
            .map_err(|error| {
                InterpreterCodecError::new(format!(
                    "invalid auxiliary continuation program: {error}"
                ))
            })?;
            let checked = match revisions {
                Some(revisions) => Some(
                    revisions
                        .checked_program(&program.program)
                        .map_err(InterpreterCodecError::new)?,
                ),
                None if matches!(
                    program.program,
                    crate::orchestration::CheckpointProgramReference::Source
                ) =>
                {
                    None
                }
                None => {
                    return Err(InterpreterCodecError::new(
                        "auxiliary continuation requires prepared revisions",
                    ));
                }
            };
            let continuation = machine::continuation_from_snapshot(
                limits,
                required_obj(entry, "continuation")?,
                checked.as_ref().unwrap_or(root),
            )
            .map_err(InterpreterCodecError::new)?;
            Ok(crate::orchestration::AuxiliaryContinuationSnapshot {
                program,
                continuation,
                projections: suspension::task_handler::decode_result_path(limits, entry)?,
            })
        })
        .collect::<Result<_, InterpreterCodecError>>()?;
    machine
        .suspension_order()
        .map_err(InterpreterCodecError::new)?;
    Ok(machine)
}

/// Decodes the residual section with explicit size bounds. The decoded data
/// stays untrusted until restored through freshly prepared plans.
fn residual_snapshot_from_json(
    limits: &etas_host::StorageLimits,
    value: &Value,
) -> Result<crate::orchestration::ResidualMachineSnapshot, InterpreterCodecError> {
    let residual = value.get("residual").ok_or_else(|| {
        InterpreterCodecError::new("checkpoint machine is missing residual state")
    })?;
    let count = |key: &str| {
        residual
            .get(key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let exits = residual
        .get("exits")
        .and_then(|exits| exits.get("records"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if exits > crate::orchestration::MAX_CHECKPOINT_RESIDUAL_EXITS
        || count("scopes") > crate::orchestration::MAX_CHECKPOINT_RESIDUAL_SCOPES
        || count("attempts") > crate::orchestration::MAX_CHECKPOINT_RESIDUAL_ATTEMPTS
        || count("scopes")
            .saturating_add(count("attempts"))
            .saturating_add(exits)
            > limits.max_nodes
    {
        return Err(InterpreterCodecError::new(
            "checkpoint residual state exceeds resource limits",
        ));
    }
    serde_json::from_value(residual.clone()).map_err(|error| {
        InterpreterCodecError::new(format!("checkpoint residual state is invalid: {error}"))
    })
}

fn machine_frames_from_json(
    limits: &etas_host::StorageLimits,
    value: &Value,
    root: &etas_frontend::CheckedProject,
    revisions: Option<&crate::api::code::PreparedRevisionSet>,
) -> Result<MachineSnapshot, InterpreterCodecError> {
    let mut active = root.clone();
    let mut owner = 0usize;
    let mut program_owners: Option<Vec<usize>> = None;
    let frames = value
        .get("frames")
        .and_then(Value::as_array)
        .ok_or_else(|| InterpreterCodecError::new("checkpoint machine is missing frame array"))?
        .iter()
        .enumerate()
        .map(|(index, frame)| {
            let saved = required_usize(frame, "program_owner")?;
            if saved != owner {
                return Err(InterpreterCodecError::new(
                    "checkpoint frame program owner does not match its active boundary",
                ));
            }
            if let Some(owners) = &mut program_owners {
                owners.push(saved);
            }
            let checked = &active;
            match required_str(frame, "kind")? {
                "program_return" => {
                    let frame = machine::program_return_from_json(limits, frame, checked)
                        .map_err(InterpreterCodecError::new)?;
                    let destination = crate::eval::machine::snapshot::program::resolve_destination(
                        &frame, checked, revisions,
                    )
                    .map_err(InterpreterCodecError::new)?;
                    active = destination.checked;
                    if program_owners.is_none() {
                        program_owners = Some(vec![0; index + 1]);
                    }
                    owner += 1;
                    return Ok(MachineFrameSnapshot::ProgramReturn(Box::new(frame)));
                }
                "model_request" => {
                    let frame = model_request_frame_from_json(
                        limits,
                        required_obj(frame, "model")?,
                        checked,
                    )?;
                    return Ok(MachineFrameSnapshot::ModelRequest(Box::new(frame)));
                }
                "residual_scope" => {
                    return Ok(MachineFrameSnapshot::ResidualScope {
                        scope: required_u32(frame, "scope")?,
                    });
                }
                _ => {}
            }
            let continuation = machine::continuation_from_snapshot(
                limits,
                required_obj(frame, "continuation")?,
                checked,
            )
            .map_err(InterpreterCodecError::new)?;
            let kind = required_str(frame, "kind")?;
            if kind == "handler"
                && !matches!(continuation, ContinuationSnapshot::HandleBoundary { .. })
            {
                return Err(InterpreterCodecError::new(
                    "checkpoint handler frame does not contain a handler boundary",
                ));
            }
            if kind == "retry" && !matches!(continuation, ContinuationSnapshot::RetryAttempt { .. })
            {
                return Err(InterpreterCodecError::new(
                    "checkpoint retry frame does not contain a retry attempt",
                ));
            }
            match kind {
                "block" => Ok(MachineFrameSnapshot::Block { continuation }),
                "expr" => Ok(MachineFrameSnapshot::Expr { continuation }),
                "call" => Ok(MachineFrameSnapshot::Call {
                    caller: serde::Deserialize::deserialize(required_obj(frame, "caller")?)
                        .map_err(|error| {
                            InterpreterCodecError::new(format!("invalid call origin: {error}"))
                        })?,
                    continuation,
                    span: span_from_json(required_obj(frame, "span")?)?,
                }),
                "continuation" => Ok(MachineFrameSnapshot::Continuation { continuation }),
                "handler" => Ok(MachineFrameSnapshot::Handler { continuation }),
                "retry" => Ok(MachineFrameSnapshot::Retry { continuation }),
                other => Err(InterpreterCodecError::new(format!(
                    "unsupported checkpoint machine frame `{other}`"
                ))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(MachineSnapshot {
        auxiliary: Vec::new(),
        input: None,
        frames,
        suspended_programs: Vec::new(),
        residual: Default::default(),
        program_owners: program_owners.map_or(
            crate::orchestration::FrameProgramOwners::Root,
            crate::orchestration::FrameProgramOwners::Scoped,
        ),
    })
}

pub(super) fn model_request_frame_json(
    frame: &crate::orchestration::ModelRequestFrameSnapshot,
    budget: &mut snapshot::EncodingBudget,
) -> Result<Value, InterpreterCodecError> {
    let mut object = CheckpointDocument::from_value(json!({
        "boundary_request_id": frame.boundary_request_id.0,
        "pending": null,
        "boundary_key": frame.boundary_key.to_hex(),
        "outer_continuation": null,
    }));
    object.value_mut()["pending"] = pending_model_json(&frame.pending, budget)?;
    object.value_mut()["outer_continuation"] =
        snapshot::continuation_json_with_budget(&frame.outer_continuation, budget)?;
    Ok(object.into_value())
}

pub(super) fn model_request_frame_from_json(
    limits: &etas_host::StorageLimits,
    value: &Value,
    checked: &etas_frontend::CheckedProject,
) -> Result<crate::orchestration::ModelRequestFrameSnapshot, InterpreterCodecError> {
    Ok(crate::orchestration::ModelRequestFrameSnapshot {
        boundary_request_id: etas_host::HostRequestId(required_u32(value, "boundary_request_id")?),
        pending: pending_model_from_json(limits, required_obj(value, "pending")?, checked)?,
        boundary_key: required_str(value, "boundary_key")?.parse().map_err(
            |error: etas_host::replay::ReplayKeyError| {
                InterpreterCodecError::new(error.to_string())
            },
        )?,
        outer_continuation: machine::continuation_from_snapshot(
            limits,
            required_obj(value, "outer_continuation")?,
            checked,
        )
        .map_err(InterpreterCodecError::new)?,
    })
}

pub(super) fn pending_model_json(
    pending: &crate::orchestration::PendingModelSnapshot,
    budget: &mut snapshot::EncodingBudget,
) -> Result<Value, InterpreterCodecError> {
    let mut object = CheckpointDocument::from_value(json!({
        "request": model_request_json(&pending.request)?,
        "decode": match pending.decode {
            crate::orchestration::ModelDecodeSnapshot::String => json!({"kind": "string"}),
            crate::orchestration::ModelDecodeSnapshot::ModelResponse => json!({"kind": "model_response"}),
            crate::orchestration::ModelDecodeSnapshot::Typed(ty) => json!({"kind": "typed", "type": ty.0}),
            crate::orchestration::ModelDecodeSnapshot::Step { result, output } => json!({"kind": "step", "result": result.0, "output": output.0}),
        },
        "span": span_json(pending.span),
        "continuation": null,
    }));
    object.value_mut()["continuation"] =
        snapshot::continuation_json_with_budget(&pending.continuation, budget)?;
    Ok(object.into_value())
}

pub(super) fn pending_model_from_json(
    limits: &etas_host::StorageLimits,
    value: &Value,
    checked: &etas_frontend::CheckedProject,
) -> Result<crate::orchestration::PendingModelSnapshot, InterpreterCodecError> {
    let decode = required_obj(value, "decode")?;
    let decode = match required_str(decode, "kind")? {
        "string" => crate::orchestration::ModelDecodeSnapshot::String,
        "model_response" => crate::orchestration::ModelDecodeSnapshot::ModelResponse,
        "step" => crate::orchestration::ModelDecodeSnapshot::Step {
            result: TypeId(required_u32(decode, "result")?),
            output: TypeId(required_u32(decode, "output")?),
        },
        "typed" => {
            crate::orchestration::ModelDecodeSnapshot::Typed(TypeId(required_u32(decode, "type")?))
        }
        other => {
            return Err(InterpreterCodecError::new(format!(
                "unsupported checkpoint model decode `{other}`"
            )));
        }
    };
    Ok(crate::orchestration::PendingModelSnapshot {
        request: model_request_from_json(required_obj(value, "request")?)?,
        decode,
        span: span_from_json(required_obj(value, "span")?)?,
        continuation: machine::continuation_from_snapshot(
            limits,
            required_obj(value, "continuation")?,
            checked,
        )
        .map_err(InterpreterCodecError::new)?,
    })
}

pub(super) fn model_request_json(
    request: &crate::orchestration::ModelRequestSnapshot,
) -> Result<Value, InterpreterCodecError> {
    Ok(json!({
        "action": request.action.qualified_name(),
        "id": request.id.0,
        "provider": request.provider.as_ref().map(|provider| provider.0.as_str()),
        "model": request.model.0,
        "messages": request.messages.iter().map(model_host_message_json).collect::<Vec<_>>(),
        "tools": request.tools.iter().map(machine::tool_schema_snapshot).collect::<Vec<_>>(),
        "tool_choice": machine::model_tool_choice_snapshot(&request.tool_choice),
        "response_schema": request.response_schema.as_ref().map(machine::host_schema_snapshot),
        "policy_ref": request.policy_ref.as_ref().map(host_value_json),
        "options": machine::model_options_snapshot(&request.options),
        "budget_limits": budget_json(&request.budget_limits),
    }))
}

pub(super) fn model_request_from_json(
    value: &Value,
) -> Result<crate::orchestration::ModelRequestSnapshot, InterpreterCodecError> {
    for forbidden in ["authority", "trace", "budget"] {
        if value.get(forbidden).is_some() {
            return Err(InterpreterCodecError::new(format!(
                "model request snapshot cannot restore `{forbidden}`; invocation state must be supplied by the current host"
            )));
        }
    }
    Ok(crate::orchestration::ModelRequestSnapshot {
        action: match required_str(value, "action")? {
            "Agentic.infer" => etas_host::ModelAction::Infer,
            "Agentic.step" => etas_host::ModelAction::Step,
            _ => return Err(InterpreterCodecError::new("invalid model request action")),
        },
        id: HostRequestId(required_u32(value, "id")?),
        provider: required_optional_string(value, "provider")?.map(ModelProviderId),
        model: ModelName(required_str(value, "model")?.to_owned()),
        messages: required_array(value, "messages")?
            .iter()
            .map(model_host_message_from_json)
            .collect::<Result<Vec<_>, _>>()?,
        tools: required_array(value, "tools")?
            .iter()
            .map(|tool| {
                machine::tool_schema_from_snapshot(tool).map_err(InterpreterCodecError::new)
            })
            .collect::<Result<Vec<_>, _>>()?,
        tool_choice: machine::model_tool_choice_from_snapshot(required_obj(value, "tool_choice")?)
            .map_err(InterpreterCodecError::new)?,
        response_schema: value
            .get("response_schema")
            .filter(|value| !value.is_null())
            .map(|schema| {
                machine::host_schema_from_snapshot(schema).map_err(InterpreterCodecError::new)
            })
            .transpose()?,
        policy_ref: value
            .get("policy_ref")
            .filter(|value| !value.is_null())
            .map(host_value_from_json)
            .transpose()?,
        options: machine::model_options_from_snapshot(required_obj(value, "options")?)
            .map_err(InterpreterCodecError::new)?,
        budget_limits: budget_from_json(required_obj(value, "budget_limits")?)?,
    })
}

pub(super) fn model_host_message_json(message: &ModelMessage) -> Value {
    json!({
        "provider_data": host_value_json(&HostValue::Record(message.provider_data.clone())),
        "role": match message.role {
            ModelRole::System => "system",
            ModelRole::User => "user",
            ModelRole::Assistant => "assistant",
            ModelRole::Tool => "tool",
        },
        "content": message.content.iter().map(|content| match content {
            ModelContent::Text(text) => json!({"kind": "text", "text": text}),
            ModelContent::Value(value) => json!({"kind": "value", "value": host_value_json(value)}),
        }).collect::<Vec<_>>(),
        "tool_call_id": message.tool_call_id,
        "tool_calls": message.tool_calls.iter().map(model_host_tool_call_json).collect::<Vec<_>>(),
    })
}

pub(super) fn model_host_message_from_json(
    value: &Value,
) -> Result<ModelMessage, InterpreterCodecError> {
    let role = match required_str(value, "role")? {
        "system" => ModelRole::System,
        "user" => ModelRole::User,
        "assistant" => ModelRole::Assistant,
        "tool" => ModelRole::Tool,
        other => {
            return Err(InterpreterCodecError::new(format!(
                "invalid model role `{other}`"
            )));
        }
    };
    let HostValue::Record(provider_data) =
        host_value_from_json(required_obj(value, "provider_data")?)?
    else {
        return Err(InterpreterCodecError::new(
            "model provider data must be a record",
        ));
    };
    Ok(ModelMessage {
        provider_data,
        role,
        content: required_array(value, "content")?
            .iter()
            .map(|content| match required_str(content, "kind")? {
                "text" => Ok(ModelContent::Text(
                    required_str(content, "text")?.to_owned(),
                )),
                "value" => Ok(ModelContent::Value(host_value_from_json(required_obj(
                    content, "value",
                )?)?)),
                other => Err(InterpreterCodecError::new(format!(
                    "invalid model content `{other}`"
                ))),
            })
            .collect::<Result<Vec<_>, _>>()?,
        tool_call_id: required_optional_string(value, "tool_call_id")?,
        tool_calls: required_array(value, "tool_calls")?
            .iter()
            .map(model_host_tool_call_from_json)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

pub(super) fn model_host_tool_call_json(call: &ModelToolCall) -> Value {
    json!({"id": call.id, "tool": call.tool, "args": host_value_json(&call.args)})
}

pub(super) fn model_host_tool_call_from_json(
    value: &Value,
) -> Result<ModelToolCall, InterpreterCodecError> {
    Ok(ModelToolCall {
        id: required_str(value, "id")?.to_owned(),
        tool: required_str(value, "tool")?.to_owned(),
        args: host_value_from_json(required_obj(value, "args")?)?,
    })
}

pub(super) fn handler_arm_json(handler: &ActiveHandlerArmRecord) -> Value {
    json!({
        "arm": handler.arm.0,
        "effect_segments": handler.effect_segments,
        "action": handler.action,
        "action_symbol": handler.action_symbol.map(|symbol| symbol.0),
        "patterns": handler.patterns.iter().map(|pat| pat.0).collect::<Vec<_>>(),
        "continuation": handler.continuation.map(|symbol| symbol.0),
        "body": handler.body.0,
        "scope": handler.scope.0,
        "span": span_json(handler.span),
    })
}

pub(super) fn active_handler_from_json(
    value: &Value,
) -> Result<ActiveHandlerRecord, InterpreterCodecError> {
    Ok(ActiveHandlerRecord {
        id: HandlerScopeId(required_u32(value, "id")?),
        handled_actions: string_array(value, "handled_actions")?,
        handlers: required_array(value, "handlers")?
            .iter()
            .map(handler_arm_from_json)
            .collect::<Result<Vec<_>, InterpreterCodecError>>()?,
        span: span_from_json(required_obj(value, "span")?)?,
    })
}

pub(super) fn handler_arm_from_json(
    value: &Value,
) -> Result<ActiveHandlerArmRecord, InterpreterCodecError> {
    Ok(ActiveHandlerArmRecord {
        arm: etas_hir::HirHandlerArmId(required_u32(value, "arm")?),
        effect_segments: string_array(value, "effect_segments")?,
        action: required_str(value, "action")?.to_owned(),
        action_symbol: optional_u32(value, "action_symbol")?.map(SymbolId),
        patterns: u32_array(value, "patterns")?
            .into_iter()
            .map(HirPatId)
            .collect(),
        continuation: optional_u32(value, "continuation")?.map(SymbolId),
        body: HirBlockId(required_u32(value, "body")?),
        scope: ScopeId(required_u32(value, "scope")?),
        span: span_from_json(required_obj(value, "span")?)?,
    })
}

pub(super) fn resource_version_from_json(
    value: &Value,
) -> Result<ResourceVersionRecord, InterpreterCodecError> {
    Ok(ResourceVersionRecord {
        resource: required_str(value, "resource")?.to_owned(),
        version: required_str(value, "version")?.to_owned(),
    })
}

fn checkpoint_host_state_json(state: &CheckpointHostState) -> Result<Value, InterpreterCodecError> {
    Ok(json!({
        "trace": trace_context_json(&state.trace),
        "budget": checkpoint_budget_snapshot_json(&state.budget),
    }))
}

fn checkpoint_host_state_from_json(
    value: &Value,
) -> Result<CheckpointHostState, InterpreterCodecError> {
    Ok(CheckpointHostState {
        trace: trace_context_from_json(required_obj(value, "trace")?)?,
        budget: checkpoint_budget_snapshot_from_json(required_obj(value, "budget")?)?,
    })
}

pub(super) fn trace_context_json(trace: &TraceContext) -> Value {
    json!({
        "trace_id": trace.trace_id.to_hex(),
        "parent_trace": trace.parent_trace.map(TraceId::to_hex),
        "parent_span": trace.parent_span.map(|span| span.0),
    })
}

pub(super) fn trace_context_from_json(
    value: &Value,
) -> Result<TraceContext, InterpreterCodecError> {
    Ok(TraceContext {
        trace_id: trace_id_from_json(value, "trace_id")?,
        parent_trace: optional_trace_id_from_json(value, "parent_trace")?,
        parent_span: optional_u32(value, "parent_span")?.map(TraceSpanId),
    })
}

fn trace_id_from_json(
    value: &Value,
    field: &'static str,
) -> Result<TraceId, InterpreterCodecError> {
    let encoded = required_str(value, field)?;
    TraceId::from_hex(encoded)
        .map_err(|reason| InterpreterCodecError::new(format!("invalid `{field}`: {reason}")))
}

fn optional_trace_id_from_json(
    value: &Value,
    field: &'static str,
) -> Result<Option<TraceId>, InterpreterCodecError> {
    match value.get(field) {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(encoded)) => TraceId::from_hex(encoded)
            .map(Some)
            .map_err(|reason| InterpreterCodecError::new(format!("invalid `{field}`: {reason}"))),
        Some(_) => Err(InterpreterCodecError::new(format!(
            "invalid `{field}`: expected a string or null"
        ))),
    }
}

pub(crate) fn budget_json(budget: &Budget) -> Value {
    json!({
        "tokens": budget.tokens.map(|tokens| json!({ "max_tokens": tokens.max_tokens })),
        "time": budget.time.map(|time| json!({ "max_millis": time.max_millis })),
        "cost": budget.cost.as_ref().map(|cost| {
            json!({ "max_micros": cost.max_micros.to_string(), "currency": cost.currency })
        }),
    })
}

pub(crate) fn budget_from_json(value: &Value) -> Result<Budget, InterpreterCodecError> {
    Ok(Budget {
        tokens: match value.get("tokens") {
            Some(Value::Null) | None => None,
            Some(value) => Some(TokenBudget {
                max_tokens: required_u64(value, "max_tokens")?,
            }),
        },
        time: match value.get("time") {
            Some(Value::Null) | None => None,
            Some(value) => Some(TimeBudget {
                max_millis: required_u64(value, "max_millis")?,
            }),
        },
        cost: match value.get("cost") {
            Some(Value::Null) | None => None,
            Some(value) => {
                Some(CostBudget {
                    max_micros: required_str(value, "max_micros")?.parse::<u128>().map_err(
                        |_| InterpreterCodecError::new("`max_micros` must be a u128 string"),
                    )?,
                    currency: required_str(value, "currency")?.to_owned(),
                })
            }
        },
    })
}

fn checkpoint_budget_snapshot_json(snapshot: &CheckpointBudgetSnapshot) -> Value {
    json!({
        "limits": budget_json(&snapshot.limits),
        "state": {
            "deadline_unix_millis": snapshot.state.deadline_unix_millis.map(|value| value.to_string()),
            "reserved_tokens": snapshot.state.reserved_tokens,
            "consumed_tokens": snapshot.state.consumed_tokens,
            "reserved_cost_micros": snapshot.state.reserved_cost_micros.to_string(),
            "consumed_cost_micros": snapshot.state.consumed_cost_micros.to_string(),
        },
    })
}

fn checkpoint_budget_snapshot_from_json(
    value: &Value,
) -> Result<CheckpointBudgetSnapshot, InterpreterCodecError> {
    let limits = budget_from_json(required_obj(value, "limits")?)?;
    let state = required_obj(value, "state")?;
    let deadline_unix_millis = match state.get("deadline_unix_millis") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| {
                    InterpreterCodecError::new(
                        "execution budget deadline must be encoded as a u128 string",
                    )
                })?
                .parse::<u128>()
                .map_err(|_| {
                    InterpreterCodecError::new(
                        "execution budget deadline must be encoded as a u128 string",
                    )
                })?,
        ),
    };
    let parse_u128 = |name: &'static str| -> Result<u128, InterpreterCodecError> {
        required_str(state, name)?.parse::<u128>().map_err(|_| {
            InterpreterCodecError::new(format!(
                "execution budget `{name}` must be encoded as a u128 string"
            ))
        })
    };
    Ok(CheckpointBudgetSnapshot {
        limits,
        state: ExecutionBudgetSnapshot {
            deadline_unix_millis,
            reserved_tokens: required_u64(state, "reserved_tokens")?,
            consumed_tokens: required_u64(state, "consumed_tokens")?,
            reserved_cost_micros: parse_u128("reserved_cost_micros")?,
            consumed_cost_micros: parse_u128("consumed_cost_micros")?,
        },
    })
}

pub(super) fn span_json(span: Span) -> Value {
    json!({
        "source": span.source.0,
        "start": span.range.start.0,
        "end": span.range.end.0,
    })
}

pub(super) fn diagnostic_summary_json(diagnostic: &Diagnostic) -> Value {
    json!({
        "severity": format!("{:?}", diagnostic.severity).to_lowercase(),
        "phase": format!("{:?}", diagnostic.phase).to_lowercase(),
        "code": format!("{:?}", diagnostic.code),
        "message": diagnostic.message,
    })
}

pub(super) fn span_from_json(value: &Value) -> Result<Span, InterpreterCodecError> {
    Ok(Span::new(
        SourceId(required_u32(value, "source")?),
        TextRange::new(
            TextSize(required_u32(value, "start")?),
            TextSize(required_u32(value, "end")?),
        ),
    ))
}

pub fn checkpoint_from_json(
    value: &Value,
    checked: &etas_frontend::CheckedProject,
) -> Result<InterpreterCheckpoint, InterpreterCodecError> {
    checkpoint_from_json_with_limits(&etas_host::StorageLimits::default(), value, checked)
}
