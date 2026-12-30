use super::*;

impl TaskScheduler {
    /// A resource body starts a child group so its cleanup can join its users,
    /// but inherits the enclosing Async handler. Only walk such groups: a
    /// nested task.run is a distinct scheduler, even with the same policy.
    pub(crate) fn scheduler_controls(
        &self,
        scheduler: TaskScopeId,
        mut current: TaskScopeId,
        target: TaskScopeId,
    ) -> bool {
        let mut visible = false;
        loop {
            visible |= current == target;
            if current == scheduler {
                return visible;
            }
            let Some(group) = self.groups.get(&current) else {
                return false;
            };
            let Some(parent) = group.parent.filter(|_| group.resource_report.is_some()) else {
                return false;
            };
            current = parent;
        }
    }

    pub(crate) fn can_park(
        &self,
        scheduler: TaskScopeId,
        current: TaskScopeId,
        target: TaskScopeId,
        token: crate::value::ContinuationTokenValue,
    ) -> bool {
        if token.owner != current || !self.scheduler_controls(scheduler, current, current) {
            return false;
        }
        self.scheduler_controls(scheduler, current, target)
            || self
                .continuations
                .requester(token)
                .is_some_and(|requester| self.scheduler_controls(current, requester, target))
    }

    pub(crate) fn configure_resource_scope(
        &mut self,
        scope: TaskScopeId,
        report_type: etas_types::TypeId,
        span: etas_core::Span,
    ) {
        let group = self.groups.get_mut(&scope).expect("new resource scope");
        group.resource_report = Some((report_type, span));
        let owner = group.owner.expect("resource scope has its body owner");
        let task = self.tasks.get_mut(&owner).expect("resource scope body");
        task.local.resource_owner = Some((
            TaskHandle {
                owner: scope,
                task: owner,
            },
            task.local.execution.clone(),
        ));
    }

    pub(super) fn wait_for_resource_children(
        &mut self,
        handle: TaskHandle,
        outcome: &TaskOutcome,
    ) -> Result<bool, SchedulerError> {
        let group = &self.groups[&handle.owner];
        if group.resource_report.is_none()
            || group.owner != Some(handle.task)
            || group.unfinished <= 1
        {
            return Ok(false);
        }
        let task = self.tasks.get_mut(&handle.task).expect("resource owner");
        task.pending_outcome = Some(outcome.clone());
        task.state = TaskState::Waiting(TaskWait::ResourceChildren);
        task.machine = EvalMachine::new();
        task.waiting_continuation = None;
        let active = std::mem::replace(&mut task.active_slot, false);
        if active {
            self.change_active(handle.owner, false);
        }
        self.release_task_resources(handle.task);
        Ok(true)
    }

    pub(super) fn finish_resource_owner(
        &mut self,
        scope: TaskScopeId,
    ) -> Result<(), SchedulerError> {
        let group = &self.groups[&scope];
        let Some(owner) = group.owner else {
            return Ok(());
        };
        if group.resource_report.is_none()
            || self.tasks[&owner].state != TaskState::Waiting(TaskWait::ResourceChildren)
            || group.unfinished > 1
        {
            return Ok(());
        }
        let outcome = self
            .tasks
            .get_mut(&owner)
            .unwrap()
            .pending_outcome
            .take()
            .expect("resource owner has body outcome");
        self.terminal(
            TaskHandle {
                owner: scope,
                task: owner,
            },
            outcome,
        )
    }
}

pub(super) fn cleanup_events(
    operations: &[etas_host::execution::OperationReport],
) -> impl Iterator<Item = crate::orchestration::WorkflowEvent> + '_ {
    use etas_host::execution::{ExternalOutcome, ResourceCleanup};
    operations.iter().filter_map(|op| {
        let ResourceCleanup::RevokeSessionLease(session) = op.cleanup()?;
        Some(crate::orchestration::WorkflowEvent::SessionLeaseCleanup {
            acquisition: op.request(),
            scope: op.scope().as_u64(),
            operation: op.id().as_u64(),
            session: session.id.clone(),
            confirmed: matches!(op.outcome(), Some(ExternalOutcome::Confirmed)),
        })
    })
}

pub(super) fn completion(
    (report_type, _span): (etas_types::TypeId, etas_core::Span),
    operations: &[etas_host::execution::OperationReport],
    program: &crate::value::CheckedExecutionProgram,
    outcome: TaskOutcome,
) -> Result<TaskOutcome, SchedulerError> {
    let TaskOutcome::Completed(value) = outcome else {
        return Ok(outcome);
    };
    let failures = operations
        .iter()
        .flat_map(|operation| operation.cleanup_errors())
        .map(|error| {
            etas_host::HostValue::Record(vec![
                (
                    "resource_kind".into(),
                    etas_host::HostValue::String("native".into()),
                ),
                (
                    "code".into(),
                    etas_host::HostValue::String(error.code.as_str().into()),
                ),
                (
                    "message".into(),
                    etas_host::HostValue::String("resource cleanup failed".into()),
                ),
            ])
        })
        .collect::<Vec<_>>();
    let invalid = |reason: String| {
        SchedulerError::Host(etas_host::HostError::new(
            etas_host::HostErrorCode::InvalidResponse,
            reason,
        ))
    };
    let failure_type = program
        .plan
        .dispatch
        .host_codecs()
        .field_type(report_type, "failures")
        .ok_or_else(|| invalid("resource scope report has no lowered failures field".into()))?;
    let failures = program
        .plan
        .dispatch
        .host_codecs()
        .decode(etas_host::HostValue::List(failures), failure_type)
        .map_err(invalid)?;
    Ok(TaskOutcome::Completed(InterpValue::Nominal {
        ty: report_type,
        value: InterpValue::Record(crate::value::RecordValue::new(vec![
            ("value".into(), value),
            ("failures".into(), failures),
        ]))
        .into(),
    }))
}
