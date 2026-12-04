use super::{ContinuationTokenValue, SchedulerHandleValue, TaskHandleValue};
use crate::plan::type_operands::TypeOperands;
use crate::value::{InterpValue as V, RecordValue};
use etas_types::TypeId;

fn record(ty: TypeId, fields: Vec<(&str, V)>) -> V {
    V::Nominal {
        ty,
        value: V::Record(RecordValue::new(
            fields
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
        ))
        .into(),
    }
}

pub(crate) fn completion_value(
    ty: TypeId,
    event: crate::driver::scheduler::TaskCompletion,
    scheduler: &crate::driver::scheduler::TaskScheduler,
) -> V {
    let handle = crate::driver::scheduler::TaskHandle {
        owner: scheduler.task_scope(event.task),
        task: event.task,
    };
    let completed = matches!(
        scheduler
            .outcome(handle)
            .expect("completion event refers to its retained task"),
        Some(crate::driver::scheduler::TaskOutcome::Completed(_))
    );
    record(
        ty,
        vec![
            ("task", V::u64(event.task.0)),
            ("order", V::u64(event.order)),
            ("completed", V::Bool(completed)),
        ],
    )
}

pub(crate) fn task_value(
    operands: &TypeOperands,
    ty: TypeId,
    handle: TaskHandleValue,
) -> Result<V, &'static str> {
    if !operands.source_values && !operands.source_task(ty) && operands.task(ty).is_some() {
        return Ok(V::Task(handle));
    }
    if !operands.source_task(ty) || operands.task(ty).is_none() {
        return Err("task start result differs from the selected source Task declaration");
    }
    Ok(record(
        ty,
        vec![
            ("handle", V::Task(handle)),
            ("id", V::u64(handle.handle.task.0)),
        ],
    ))
}

pub(crate) fn scheduler_value(
    operands: &TypeOperands,
    handle: SchedulerHandleValue,
) -> Result<V, &'static str> {
    if !operands.source_values {
        return Ok(V::Scheduler(handle));
    }
    let ty = operands
        .execution
        .scheduler
        .ok_or("scope has no selected source Scheduler declaration")?;
    Ok(record(ty, vec![("state", V::Scheduler(handle))]))
}

pub(crate) fn continuation_value(
    operands: &TypeOperands,
    ty: TypeId,
    token: ContinuationTokenValue,
) -> Result<V, &'static str> {
    match operands.continuation(ty) {
        Some((_, false)) if !operands.source_values => return Ok(V::Continuation(token)),
        Some((_, true)) => {}
        _ => {
            return Err("handler result differs from the selected source Continuation declaration");
        }
    }
    Ok(record(ty, vec![("state", V::Continuation(token))]))
}

fn field(value: &V, name: &str) -> Option<V> {
    let V::Nominal { value, .. } = value else {
        return None;
    };
    let V::Record(fields) = value.as_ref() else {
        return None;
    };
    fields.get(name)
}

pub(crate) fn task(value: &V, operands: &TypeOperands) -> Option<TaskHandleValue> {
    if !operands.source_values {
        return match value {
            V::Task(handle) => Some(*handle),
            _ => None,
        };
    }
    let V::Nominal { ty, .. } = value else {
        return None;
    };
    operands.task(*ty)?;
    match field(value, "handle")? {
        V::Task(handle) => Some(handle),
        _ => None,
    }
}

pub(crate) fn scheduler(value: &V, operands: &TypeOperands) -> Option<SchedulerHandleValue> {
    if !operands.source_values {
        return match value {
            V::Scheduler(handle) => Some(*handle),
            _ => None,
        };
    }
    let V::Nominal { ty, .. } = value else {
        return None;
    };
    if operands.execution.scheduler != Some(*ty) {
        return None;
    }
    match field(value, "state")? {
        V::Scheduler(handle) => Some(handle),
        _ => None,
    }
}

pub(crate) fn continuation(value: &V, operands: &TypeOperands) -> Option<ContinuationTokenValue> {
    if !operands.source_values {
        return match value {
            V::Continuation(token) => Some(*token),
            _ => None,
        };
    }
    let V::Nominal { ty, .. } = value else {
        return None;
    };
    operands.continuation(*ty)?;
    match field(value, "state")? {
        V::Continuation(token) => Some(token),
        _ => None,
    }
}
