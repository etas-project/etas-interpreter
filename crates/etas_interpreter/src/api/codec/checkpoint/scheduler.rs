use super::*;
use crate::driver::scheduler::{
    ContinuationArenaSnapshot, ContinuationEntrySnapshot, ContinuationId, ContinuationState,
    TaskIdentity, TaskSchedulerMetadataSnapshot, TaskScopeId,
};

pub(in crate::api::codec) fn scheduler_metadata_json(
    scheduler: &TaskSchedulerMetadataSnapshot,
    budget: &mut snapshot::EncodingBudget,
) -> Result<Value, InterpreterCodecError> {
    let mut value = json!({
        "next_channel":scheduler.next_channel,
        "channel_registrations":scheduler.channel_registrations,
        "next_scope": scheduler.next_scope,
        "task_types": scheduler.task_types,
        "next_task": scheduler.next_task,
        "groups": scheduler.groups,
        "ready": scheduler.ready,
        "enqueue_orders": scheduler.enqueue_orders,
        "next_enqueue_order": scheduler.next_enqueue_order,
        "wakeups": scheduler.wakeups,
        "resources": scheduler.resources,
        "continuations": null,
    });
    let mut pending = vec![&value];
    while let Some(node) = pending.pop() {
        let bytes = match node {
            Value::Object(object) => {
                pending.extend(object.values());
                object.keys().map(String::len).sum()
            }
            Value::Array(array) => {
                pending.extend(array);
                0
            }
            Value::String(text) => text.len(),
            _ => 0,
        };
        budget.metadata(1, bytes)?;
    }
    let policies = scheduler.policies.iter().map(|(scope, policy)| {
        let mut value = json!({"scope":scope,"program":policy.program,"entry":policy.entry,"span":span_json(policy.span)});
        budget.json_metadata(&value)?;
        value["instance"] = snapshot::value_json_with_budget(&policy.instance, budget)?;
        Ok(value)
    }).collect::<Result<Vec<_>, InterpreterCodecError>>()?;
    value["channels"] = scheduler
        .channels
        .iter()
        .map(|(id, cell)| {
            let mut entry = json!({"id":id,"info":cell.info,"ty":cell.ty,"program":cell.program});
            budget.json_metadata(&entry)?;
            entry["value"] = snapshot::value_json_with_budget(&cell.value, budget)?;
            Ok(entry)
        })
        .collect::<Result<Vec<_>, InterpreterCodecError>>()?
        .into();
    value["policies"] = policies.into();
    value["continuations"] = continuation_arena_json(&scheduler.continuations, budget)?;
    Ok(value)
}

pub(in crate::api::codec) fn scheduler_metadata_from_json(
    limits: &etas_host::StorageLimits,
    value: &Value,
    checked: &crate::plan::RuntimeProgram,
) -> Result<TaskSchedulerMetadataSnapshot, InterpreterCodecError> {
    fn field<T: serde::de::DeserializeOwned>(
        value: &Value,
        field: &'static str,
    ) -> Result<T, InterpreterCodecError> {
        serde_json::from_value(required_obj(value, field)?.clone()).map_err(|error| {
            InterpreterCodecError::new(format!("invalid checkpoint scheduler {field}: {error}"))
        })
    }
    let mut policies = std::collections::BTreeMap::new();
    for policy in required_array(value, "policies")? {
        let scope = field(policy, "scope")?;
        let saved = crate::driver::scheduler::SourcePolicySnapshot {
            program: field(policy, "program")?,
            entry: field(policy, "entry")?,
            span: span_from_json(required_obj(policy, "span")?)?,
            instance: super::super::value::snapshot_from_json_with_limits(
                limits,
                required_obj(policy, "instance")?,
            )?,
        };
        if policies.insert(scope, saved).is_some() {
            return Err(InterpreterCodecError::new(
                "duplicate source scheduling policy scope",
            ));
        }
    }
    let mut channels = std::collections::BTreeMap::new();
    if value.get("channels").is_some() {
        for entry in required_array(value, "channels")? {
            let channel = crate::driver::scheduler::channel::SavedChannel {
                info: field(entry, "info")?,
                ty: field(entry, "ty")?,
                program: field(entry, "program")?,
                value: super::super::value::snapshot_from_json_with_limits(
                    limits,
                    required_obj(entry, "value")?,
                )?,
            };
            if channels
                .insert(required_u64(entry, "id")?, channel)
                .is_some()
            {
                return Err(InterpreterCodecError::new("duplicate channel id"));
            }
        }
    }
    Ok(TaskSchedulerMetadataSnapshot {
        channels,
        next_channel: if value.get("next_channel").is_some() {
            required_u64(value, "next_channel")?
        } else {
            0
        },
        channel_registrations: if value.get("channel_registrations").is_some() {
            field(value, "channel_registrations")?
        } else {
            Default::default()
        },
        task_types: field(value, "task_types")?,
        next_scope: required_u64(value, "next_scope")?,
        next_task: required_u64(value, "next_task")?,
        groups: field(value, "groups")?,
        ready: field(value, "ready")?,
        enqueue_orders: field(value, "enqueue_orders")?,
        next_enqueue_order: field(value, "next_enqueue_order")?,
        policies,
        wakeups: field(value, "wakeups")?,
        resources: field(value, "resources")?,
        continuations: continuation_arena_from_json(
            limits,
            required_obj(value, "continuations")?,
            checked,
        )?,
    })
}

pub(in crate::api::codec) fn continuation_arena_json(
    arena: &ContinuationArenaSnapshot,
    budget: &mut snapshot::EncodingBudget,
) -> Result<Value, InterpreterCodecError> {
    arena.validate().map_err(InterpreterCodecError::new)?;
    let entries = arena
        .entries
        .iter()
        .map(|(id, entry)| {
            budget.metadata(7, 0)?;
            Ok(json!({
                "id": id.0,
                "owner": entry.owner.0,
                "origin": entry.origin,
                "output": entry.output.0,
                "state": entry.state,
                "continuation": entry.continuation,
                "program": entry.program,
                "binder": entry.binder,
            }))
        })
        .collect::<Result<Vec<_>, InterpreterCodecError>>()?;
    Ok(json!({ "next": arena.next, "entries": entries }))
}

pub(crate) fn continuation_arena_from_json(
    _limits: &etas_host::StorageLimits,
    value: &Value,
    _checked: &crate::plan::RuntimeProgram,
) -> Result<ContinuationArenaSnapshot, InterpreterCodecError> {
    let mut entries = std::collections::BTreeMap::new();
    for entry in required_array(value, "entries")? {
        let id = ContinuationId(required_u64(entry, "id")?);
        let origin: TaskIdentity = serde_json::from_value(required_obj(entry, "origin")?.clone())
            .map_err(|error| {
            InterpreterCodecError::new(format!("invalid continuation origin: {error}"))
        })?;
        let state: ContinuationState =
            serde_json::from_value(required_obj(entry, "state")?.clone()).map_err(|error| {
                InterpreterCodecError::new(format!("invalid continuation state: {error}"))
            })?;
        let saved = ContinuationEntrySnapshot {
            binder: optional_u32(entry, "binder")?.map(etas_hir::SymbolId),
            program: serde_json::from_value(required_obj(entry, "program")?.clone()).map_err(
                |error| {
                    InterpreterCodecError::new(format!("invalid continuation program: {error}"))
                },
            )?,
            owner: TaskScopeId(required_u64(entry, "owner")?),
            origin,
            output: etas_types::TypeId(required_u32(entry, "output")?),
            state,
            continuation: optional_u32(entry, "continuation")?,
        };
        if entries.insert(id, saved).is_some() {
            return Err(InterpreterCodecError::new(
                "duplicate checkpoint continuation token",
            ));
        }
    }
    let arena = ContinuationArenaSnapshot {
        next: required_u64(value, "next")?,
        entries,
    };
    arena.validate().map_err(InterpreterCodecError::new)?;
    Ok(arena)
}

#[cfg(test)]
pub(crate) fn roundtrip_continuation_arena(
    arena: &ContinuationArenaSnapshot,
    continuations: &[ContinuationSnapshot],
) -> (ContinuationArenaSnapshot, Vec<ContinuationSnapshot>) {
    let checked = crate::testing::project::checked_project(
        "module app.main; flow main() -> unit { return; }",
    );
    let value = continuation_arena_json(arena, &mut snapshot::EncodingBudget::default()).unwrap();
    let bytes = serde_json::to_vec(&value).unwrap();
    let value = serde_json::from_slice(&bytes).unwrap();
    let limits = etas_host::StorageLimits::default();
    let arena =
        continuation_arena_from_json(&limits, &value, &crate::testing::lowered(&checked).runtime)
            .unwrap();
    let continuations = continuations
        .iter()
        .map(|continuation| {
            let encoded = snapshot::continuation_json(continuation);
            let bytes = serde_json::to_vec(&encoded).unwrap();
            let encoded = serde_json::from_slice(&bytes).unwrap();
            machine::continuation_from_snapshot(
                &limits,
                &encoded,
                &crate::testing::lowered(&checked).runtime,
            )
            .unwrap()
        })
        .collect();
    (arena, continuations)
}

#[cfg(test)]
pub(crate) fn roundtrip_scheduler_metadata(
    scheduler: &TaskSchedulerMetadataSnapshot,
) -> TaskSchedulerMetadataSnapshot {
    let checked = crate::testing::project::checked_project(
        "module app.main; flow main() -> unit { return; }",
    );
    let value =
        scheduler_metadata_json(scheduler, &mut snapshot::EncodingBudget::default()).unwrap();
    let bytes = serde_json::to_vec(&value).unwrap();
    let value = serde_json::from_slice(&bytes).unwrap();
    scheduler_metadata_from_json(
        &etas_host::StorageLimits::default(),
        &value,
        &crate::testing::lowered(&checked).runtime,
    )
    .unwrap()
}
