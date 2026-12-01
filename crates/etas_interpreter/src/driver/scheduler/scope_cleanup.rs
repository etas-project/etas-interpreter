use super::*;
use crate::control::{CallPurity, CallTarget, Continuation, ControlSignal, PendingCall};
use crate::value::HostHandleValue;
use etas_host::{execution::ExecutionScope, session::SessionLeaseScope};

pub(super) struct ScheduledCleanup {
    owner: ExecutionScope,
    cleanup: ExecutionScope,
    release: CallTarget,
    span: etas_core::Span,
    current: Option<(SessionLeaseScope, HostHandleValue)>,
    terminal: Option<TerminalRestore>,
    body_outcome: Option<TaskOutcome>,
    terminal_trace: Option<etas_host::TraceContext>,
}

impl ScheduledCleanup {
    pub(super) fn running(&self) -> bool {
        self.body_outcome.is_some()
    }

    pub(super) fn owner_execution(&self) -> &ExecutionScope {
        &self.owner
    }
}

impl Drop for ScheduledCleanup {
    fn drop(&mut self) {
        // Releasing the reserved body allows the native supervisor to fence any
        // generation whose release was not confirmed, including a lost handoff.
        let _ = self.cleanup.finish_body(true);
    }
}

impl TaskScheduler {
    pub(crate) fn configure_resource_cleanup(
        &mut self,
        owner: TaskHandle,
        callback: ScopeCleanup,
        trace: etas_host::TraceContext,
        span: etas_core::Span,
    ) -> Result<(), SchedulerError> {
        let (release, terminal) = match callback {
            ScopeCleanup::Lease(release) => (release, None),
            ScopeCleanup::Terminal(restore, prior) => (restore, Some(prior)),
        };
        let execution = self.tasks[&owner.task].local.execution.clone();
        let cleanup = execution.reserve_cleanup_body()?;
        self.scope_cleanups.insert(
            owner.task,
            ScheduledCleanup {
                owner: execution,
                cleanup,
                release,
                span,
                current: None,
                terminal_trace: terminal.as_ref().map(|_| trace),
                terminal,
                body_outcome: None,
            },
        );
        Ok(())
    }

    pub(crate) fn confirm_lease_generation(
        &mut self,
        acquisition_owner: Option<TaskHandle>,
        scope: &SessionLeaseScope,
        handle: &HostHandleValue,
    ) {
        if let Some(owner) = acquisition_owner {
            if let Some(cleanup) = self.scope_cleanups.get_mut(&owner.task)
                && cleanup.terminal.is_none()
                && cleanup.current.is_none()
            {
                cleanup.current = Some((scope.clone(), handle.clone()));
            }
            return;
        }
        // Handoff can run in a different Agent or a nested resource scope.
        // The original acquisition still owns the chain and the callback ABI.
        for cleanup in self.scope_cleanups.values_mut() {
            if let Some((chain, current)) = &mut cleanup.current
                && chain == scope
            {
                *current = handle.clone().into_revision_type(current.nominal_type());
                break;
            }
        }
    }

    pub(super) fn process_scope_cleanup(
        &mut self,
        handle: TaskHandle,
        outcome: &mut TaskOutcome,
    ) -> Result<bool, SchedulerError> {
        let Some(cleanup) = self.scope_cleanups.get_mut(&handle.task) else {
            return Ok(false);
        };
        let task = self.tasks.get_mut(&handle.task).expect("lease owner");
        if task.local.host_operations.get() != 0 {
            return Ok(false);
        }
        if let Some(body_outcome) = cleanup.body_outcome.take() {
            if let Some(trace) = cleanup.terminal_trace.take()
                && !matches!(outcome, TaskOutcome::Completed(_))
                && !matches!(body_outcome, TaskOutcome::Completed(_))
            {
                let operation = cleanup.cleanup.register(None, None, trace)?;
                operation.begin_dispatch()?;
                operation.complete(
                    etas_host::execution::ExternalOutcome::Unknown,
                    vec![etas_host::HostError::new(
                        etas_host::HostErrorCode::IoFailure,
                        "terminal mode restoration failed",
                    )],
                )?;
            }
            self.scope_tasks.remove(&task.local.execution.id());
            self.scope_tasks.insert(cleanup.owner.id(), handle.task);
            task.local.execution = cleanup.owner.clone();
            task.local.cancellation = task.local.execution.signal();
            if matches!(outcome, TaskOutcome::Completed(_))
                || !matches!(body_outcome, TaskOutcome::Completed(_))
            {
                *outcome = body_outcome;
            }
            self.scope_cleanups.remove(&handle.task);
            return Ok(false);
        }
        let argument = if let Some((terminal, modes)) = cleanup.terminal.take() {
            terminal.is_live().then_some(modes)
        } else {
            cleanup
                .current
                .take()
                .filter(|(_, lease)| lease.live_session_lease())
                .map(|(_, lease)| InterpValue::HostHandle(lease))
        };
        let Some(argument) = argument else {
            self.scope_cleanups.remove(&handle.task);
            return Ok(false);
        };
        cleanup.body_outcome = Some(outcome.clone());
        self.scope_tasks.remove(&task.local.execution.id());
        self.scope_tasks.insert(cleanup.cleanup.id(), handle.task);
        task.local.execution = cleanup.cleanup.clone();
        task.local.cancellation = cleanup.cleanup.signal();
        task.machine = EvalMachine::new();
        task.machine
            .resume(ControlSignal::pending_call(PendingCall {
                target: cleanup.release.clone(),
                purity: CallPurity::Ordinary,
                site: None,
                args: vec![argument],
                span: cleanup.span,
                continuation: Continuation::BlockValue,
            }));
        task.waiting_continuation = None;
        self.wakeups.remove(&handle.task);
        if task.state != TaskState::Ready {
            task.state = TaskState::Ready;
            self.enqueue(handle.task);
        }
        Ok(true)
    }
}
