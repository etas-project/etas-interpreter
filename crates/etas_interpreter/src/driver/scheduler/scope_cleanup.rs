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
    ui: bool,
    app: Option<InterpValue>,
    terminal: Option<TerminalRestore>,
    body_outcome: Option<TaskOutcome>,
    release_edges: Vec<crate::plan::code::RevisionProjection>,
    cleanup_trace: Option<etas_host::TraceContext>,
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
    /// A reserved finalizer can already be using the task's machine while
    /// a reply to the cancelled body is in flight.
    pub(crate) fn handler_request_cancelled(
        &self,
        handle: TaskHandle,
        handler: crate::orchestration::HandlerScopeId,
    ) -> bool {
        let Ok(id) = self.resolve_id(handle) else {
            return false;
        };
        let task = &self.tasks[&id];
        task.state != TaskState::Waiting(TaskWait::Handler(handler))
            && matches!(
                task.outcome
                    .as_ref()
                    .or(task.pending_outcome.as_ref())
                    .or_else(|| self.scope_cleanups.get(&id)?.body_outcome.as_ref()),
                Some(TaskOutcome::Cancelled(_))
            )
    }

    pub(crate) fn configure_resource_cleanup(
        &mut self,
        owner: TaskHandle,
        callback: ScopeCleanup,
        trace: etas_host::TraceContext,
        span: etas_core::Span,
    ) -> Result<(), SchedulerError> {
        let ui = matches!(callback, ScopeCleanup::Ui(_));
        let (release, terminal) = match callback {
            ScopeCleanup::Ui(release) | ScopeCleanup::Lease(release) => (release, None),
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
                ui,
                app: None,
                cleanup_trace: (ui || terminal.is_some()).then_some(trace),
                terminal,
                body_outcome: None,
                release_edges: Vec::new(),
            },
        );
        Ok(())
    }

    pub(crate) fn confirm_app(&mut self, owner: TaskHandle, app: Option<InterpValue>) {
        if let Some(cleanup) = self.scope_cleanups.get_mut(&owner.task)
            && cleanup.ui
        {
            cleanup.app = app;
        }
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
                && !cleanup.ui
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

    // The suspended SDK call normally carries the checked program edges
    // back to its caller. A non-resuming arm drops that continuation before
    // invoking release. Keep the projection, never the abandoned frames.
    pub(crate) fn retain_release_edges(
        &mut self,
        child: TaskHandle,
        edges: Vec<crate::plan::code::RevisionProjection>,
    ) {
        if let Some(cleanup) = self.scope_cleanups.get_mut(&child.task)
            && !cleanup.running()
        {
            cleanup.release_edges = edges;
        }
    }

    pub(crate) fn append_release_edges(
        &self,
        child: TaskHandle,
        edges: &mut Vec<crate::plan::code::RevisionProjection>,
    ) {
        if self.pending_finishes.contains_key(&child.owner)
            && let Some(cleanup) = self.scope_cleanups.get(&child.task)
            && cleanup.running()
        {
            edges.extend_from_slice(&cleanup.release_edges);
        }
    }

    // A handler can finish a request relayed from a resource body. Cancel
    // that body, but keep its lexical handler available until the release
    // callback has run. In particular, release may itself perform an action
    // handled by another arm on the same boundary.
    pub(crate) fn drain_before_finish(
        &mut self,
        handler: crate::orchestration::HandlerScopeId,
        value: &InterpValue,
    ) -> Result<Option<TaskScopeId>, SchedulerError> {
        let pending = self.scope_cleanups.iter().find_map(|(id, cleanup)| {
            let task = self.tasks.get(id)?;
            (!cleanup.running() && task.state == TaskState::Waiting(TaskWait::Handler(handler)))
                .then_some(task.scope)
        });
        if let Some(scope) = pending {
            self.close_handler(handler)?;
            self.pending_finishes.insert(scope, value.clone());
        }
        Ok(pending)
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
            if cleanup.ui {
                // The callback had a chance to run, including a user Handler.
                // A declined or failed close must still retire native resources.
                task.local.ui_owner.take();
            }
            if let Some(trace) = cleanup.cleanup_trace.take()
                && !matches!(outcome, TaskOutcome::Completed(_))
                && (cleanup.ui || !matches!(body_outcome, TaskOutcome::Completed(_)))
            {
                // The reserved child remains writable even when the owner is
                // cancelled. Keep only its ID for the owner's source report.
                self.groups
                    .get_mut(&handle.owner)
                    .expect("resource scope")
                    .failed_cleanup_scope = Some(cleanup.cleanup.id());
                let operation = cleanup.cleanup.register(None, None, trace)?;
                operation.begin_dispatch()?;
                operation.complete(
                    etas_host::execution::ExternalOutcome::Unknown,
                    vec![etas_host::HostError::new(
                        etas_host::HostErrorCode::IoFailure,
                        if cleanup.ui {
                            "UI application cleanup failed"
                        } else {
                            "terminal mode restoration failed"
                        },
                    )],
                )?;
            }
            self.scope_tasks.remove(&task.local.execution.id());
            self.scope_tasks.insert(cleanup.owner.id(), handle.task);
            task.local.execution = cleanup.owner.clone();
            task.local.cancellation = task.local.execution.signal();
            if cleanup.ui
                || matches!(outcome, TaskOutcome::Completed(_))
                || !matches!(body_outcome, TaskOutcome::Completed(_))
            {
                *outcome = body_outcome;
            }
            self.scope_cleanups.remove(&handle.task);
            return Ok(false);
        }
        let argument = if cleanup.ui {
            cleanup.app.take()
        } else if let Some((terminal, modes)) = cleanup.terminal.take() {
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
