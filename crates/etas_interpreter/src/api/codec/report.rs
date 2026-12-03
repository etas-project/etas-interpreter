use super::*;

pub const INTERPRETER_REPORT_SCHEMA: &str = "etas.cli.interpreter-report.v3";

pub fn run_report_json(
    command: &'static str,
    sources: &[PathBuf],
    flow: &str,
    result: &RunResult,
) -> Result<JsonDocument, InterpreterCodecError> {
    let mut report = report_fields(command, sources, flow, result, result.termination.scope())?;
    report["termination"]["operations"] = Value::Array(
        result
            .termination
            .operations()
            .iter()
            .map(operation_json)
            .collect(),
    );
    Ok(report)
}

pub fn settled_report_fields(
    command: &'static str,
    sources: &[PathBuf],
    flow: &str,
    result: &crate::api::SettledRunResult,
) -> Result<JsonDocument, InterpreterCodecError> {
    report_fields(command, sources, flow, result, result.termination.scope())
}

fn report_fields<T>(
    command: &'static str,
    sources: &[PathBuf],
    flow: &str,
    result: &RunResult<T>,
    scope: etas_host::execution::ScopeId,
) -> Result<JsonDocument, InterpreterCodecError> {
    let mut report = CheckpointDocument::from_value(json!({
        "schema": INTERPRETER_REPORT_SCHEMA,
        "command": command,
        "sources": sources,
        "flow": flow,
        "outcome": match &result.outcome {
            crate::api::RunOutcome::Completed(_) => json!({"kind": "completed"}),
            crate::api::RunOutcome::Failed(failure) => json!({"kind": "failed", "failure": failure_json(failure)}),
            crate::api::RunOutcome::Cancelled(cause) => json!({
                "kind": "cancelled", "origin_scope": cause.origin().as_u64(),
                "reason": format!("{:?}", cause.reason()),
            }),
        },
        "termination": {
            "scope": scope.as_u64(),
            "local_work_settled": true,
            "operations": [],
        },
        "value": null,
        "events": [],
        "checkpoints": [],
        "diagnostics": result.diagnostics.iter().map(diagnostic_summary_json).collect::<Vec<_>>(),
    }));
    if let Some(value) = result.value() {
        report.value_mut()["value"] = value::report_value_json(value)?.into_value();
    }
    for event in &result.events {
        let event = event_json(event)?;
        report["events"]
            .as_array_mut()
            .ok_or_else(|| InterpreterCodecError::new("report event array is missing"))?
            .push(event.into_value());
    }
    report["checkpoints"] = Value::Array(
        result
            .checkpoints
            .iter()
            .map(|checkpoint| {
                json!({"kind":"checkpoint_summary", "resumable":false,
            "id":checkpoint.id.0, "label":checkpoint.label, "entry_item":checkpoint.entry_item.0})
            })
            .collect(),
    );
    Ok(report)
}

pub fn operation_json(operation: &etas_host::execution::OperationReport) -> Value {
    json!({
        "id": operation.id().as_u64(),
        "scope": operation.scope().as_u64(),
        "parent_operation": operation.parent().map(|id| id.as_u64()),
        "completed_units": operation.completed_units(),
        "request_id": operation.request().map(|id| id.0),
        "dispatched": operation.dispatched(),
        "external_outcome": match operation.outcome() {
            Some(etas_host::execution::ExternalOutcome::NotDispatched) => json!({"kind": "not_dispatched"}),
            Some(etas_host::execution::ExternalOutcome::Confirmed) => json!({"kind": "confirmed"}),
            Some(etas_host::execution::ExternalOutcome::Partial { completed_units }) => json!({"kind": "partial", "completed_units": completed_units}),
            Some(etas_host::execution::ExternalOutcome::Failed(error)) => json!({"kind": "failed", "code": format!("{:?}", error.code)}),
            Some(etas_host::execution::ExternalOutcome::Unknown) => json!({"kind": "unknown"}),
            Some(etas_host::execution::ExternalOutcome::StorageWrite(evidence)) => json!({"kind": "storage_write", "evidence": evidence}),
            None => json!({"kind": "pending"}),
        },
        "cleanup_errors": operation.cleanup_errors().iter().map(|error| format!("{:?}", error.code)).collect::<Vec<_>>(),
    })
}

fn failure_json(failure: &crate::api::RunFailure) -> Value {
    use crate::api::RunFailure;
    match failure {
        RunFailure::PreparationRejected { origin } => {
            json!({"kind": "preparation_rejected", "origin": origin})
        }
        RunFailure::RestoreRejected { origin } => {
            json!({"kind": "restore_rejected", "origin": origin})
        }
        RunFailure::Language(diagnostic) => {
            json!({"kind": "language", "diagnostic": diagnostic_summary_json(diagnostic)})
        }
        RunFailure::ExecutionFault(fault) => {
            json!({"kind": "execution_fault", "diagnostic": diagnostic_summary_json(&fault.clone().into_diagnostic())})
        }
        RunFailure::CpuInfrastructure { worker, message } => {
            json!({"kind": "infrastructure", "component": "cpu", "worker": worker.0, "message": message})
        }
    }
}

#[cfg(test)]
mod tests;
