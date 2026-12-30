use super::*;

impl EvalContext<'_> {
    pub(crate) fn take_terminal_task_events(
        &mut self,
    ) -> Vec<(
        crate::driver::scheduler::TaskHandle,
        crate::driver::scheduler::TaskState,
    )> {
        let cpu_jobs = &self.runtime.cpu_jobs;
        self.scheduler
            .take_terminal_events(|handle| !cpu_jobs.values().any(|job| job.task == handle))
    }

    pub(super) fn execute_source_scheduler_control(
        &mut self,
        item: HirItemId,
        role: etas_std::StdExecutionRole,
        args: &[InterpValue],
        bindings: &crate::control::GenericBindings,
        span: Span,
    ) -> ControlSignal {
        let Some(scheduler) = args.first().and_then(|value| {
            crate::value::task::source::scheduler(value, self.plan.dispatch.type_operands())
        }) else {
            return ControlSignal::missing_checked_fact(
                "scheduler control has no checked source Scheduler",
                span,
            );
        };
        let current = self.task.task_scope;
        if role == etas_std::StdExecutionRole::TaskNextCompletion {
            if !self
                .scheduler
                .scheduler_controls(scheduler.owner, current, current)
            {
                return ControlSignal::runtime_fault(
                    "scheduler control belongs to a different task scope",
                    span,
                );
            }
            let Some(signature) = self.plan.dispatch.entry_abi(item) else {
                unreachable!()
            };
            let result_type = match self.materialized_type(signature.output, bindings, span) {
                Ok(ty) => ty,
                Err(fault) => return ControlSignal::Fault(Box::new(fault)),
            };
            return ControlSignal::pending_task(
                crate::control::PendingTaskControl::NextCompletion {
                    scope: current,
                    result_type,
                    span,
                },
            );
        }
        let Some(task) = args.get(1).and_then(|value| {
            crate::value::task::source::task(value, self.plan.dispatch.type_operands())
        }) else {
            return ControlSignal::missing_checked_fact(
                "cancellation has no checked source Task",
                span,
            );
        };
        if !self
            .scheduler
            .scheduler_controls(scheduler.owner, current, task.handle.owner)
        {
            return ControlSignal::runtime_fault(
                "cancelled task belongs to a different scope",
                span,
            );
        }
        match self.scheduler.cancel(
            task.handle,
            etas_host::execution::CancellationReason::Requested,
        ) {
            Ok(()) => ControlSignal::Value(InterpValue::Unit),
            Err(error) => ControlSignal::runtime_fault(error.to_string(), span),
        }
    }
}

impl EvalContext<'_> {
    pub(super) fn execute_channel(
        &mut self,
        item: HirItemId,
        role: etas_std::StdExecutionRole,
        bindings: &crate::control::GenericBindings,
        args: &[InterpValue],
        span: Span,
    ) -> ControlSignal {
        use crate::value::{InterpValue as V, NumericValue as N};
        use etas_std::StdExecutionRole as R;
        let invalid =
            || ControlSignal::missing_checked_fact("invalid scoped channel operation", span);
        let Some((owner, rest)) = args.split_first() else {
            return invalid();
        };
        let Some(owner) =
            crate::value::task::source::scheduler(owner, self.plan.dispatch.type_operands())
        else {
            return invalid();
        };
        if !self
            .scheduler
            .channel_valid(self.task.task_scope, owner.owner)
        {
            return ControlSignal::runtime_fault("channel belongs to another task scope", span);
        }
        let crate::driver::scheduler::TaskIdentity::Scheduled(task) = self.task.identity else {
            return ControlSignal::runtime_fault("channel requires a scheduled task", span);
        };
        if role == R::ChannelCreate {
            let [initial, V::Number(cap)] = rest else {
                return invalid();
            };
            let Some(capacity) = cap.as_usize().filter(|c| *c > 0) else {
                return invalid();
            };
            let Some(signature) = self.plan.dispatch.entry_abi(item) else {
                return invalid();
            };
            let ty = match self.materialized_type(signature.params[1], bindings, span) {
                Ok(ty) => ty,
                Err(fault) => return ControlSignal::Fault(Box::new(fault)),
            };
            let program = self.checked_execution_program();
            return ControlSignal::Value(V::u64(self.scheduler.create_channel(
                owner.owner,
                capacity,
                initial.clone(),
                program,
                ty,
            )));
        }
        let [V::Number(N::U64(id)), rest @ ..] = rest else {
            return invalid();
        };
        let Some(cell) = self
            .scheduler
            .channels
            .cells
            .get(id)
            .filter(|c| c.info.owner == owner.owner)
        else {
            return ControlSignal::runtime_fault("channel is outside its owning scope", span);
        };
        match (role, rest) {
            (R::ChannelLoad, []) => {
                let busy = cell.info.reader.is_some_and(|r| r != task);
                let output = V::Tuple(
                    vec![V::u64(cell.info.version), cell.value.clone(), V::Bool(busy)].into(),
                );
                if cell.info.closed {
                    let drained = cell.info.length == 0;
                    self.scheduler.unregister_channel(task, *id, false);
                    if drained {
                        self.scheduler.unregister_channel(task, *id, true);
                    }
                }
                ControlSignal::Value(output)
            }
            (
                R::ChannelCommit,
                [
                    V::Number(N::U64(version)),
                    value,
                    V::Number(len),
                    V::Bool(closed),
                    V::Bool(reader),
                ],
            ) => {
                let Some(len) = len.as_usize().filter(|n| *n <= cell.info.capacity) else {
                    return invalid();
                };
                ControlSignal::Value(V::Bool(self.scheduler.commit_channel(
                    task,
                    *id,
                    *version,
                    value.clone(),
                    len,
                    *closed,
                    *reader,
                )))
            }
            (R::ChannelWait, [V::Number(N::U64(version)), V::Bool(reader)]) => {
                ControlSignal::pending_task(crate::control::PendingTaskControl::ChannelWait {
                    id: *id,
                    version: *version,
                    reader: *reader,
                    span,
                })
            }
            _ => invalid(),
        }
    }
}
