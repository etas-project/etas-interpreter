use super::RunControl;
use crate::{
    api::{
        EntryPoint, InterpValue, InterpreterCheckpoint, RunInfrastructureError, RunOptions,
        RunResult,
    },
    driver::lifecycle,
    host::HostServices,
};
use etas_frontend::CheckedProject;
use etas_host::execution::{CancellationReason, ExecutionScope};

pub(crate) enum InvocationInput<'a> {
    Run {
        entry: EntryPoint,
        args: Vec<InterpValue>,
        prepared: Option<&'a std::sync::Arc<crate::api::code::RuntimeCodeRevision>>,
    },
    Resume {
        checkpoint: &'a InterpreterCheckpoint,
        prepared: Option<&'a std::sync::Arc<crate::api::code::RuntimeCodeRevision>>,
    },
    ResumeSource(&'a crate::api::codec::SourceCheckpoint),
}

/// Single-use execution ownership, established before any planning or polling.
pub struct RunInvocation<'a> {
    pub(crate) project: Option<&'a CheckedProject>,
    pub(crate) runtime_plan: Option<&'a crate::api::InterpreterPlan>,
    pub(crate) host: &'a dyn HostServices,
    pub(crate) options: RunOptions,
    pub(crate) input: InvocationInput<'a>,
    pub(crate) owner: InvocationOwner,
    control: RunControl,
    pub(crate) inspection: super::inspection::SnapshotInbox,
}

impl<'a> RunInvocation<'a> {
    pub(crate) fn run(
        project: &'a CheckedProject,
        entry: EntryPoint,
        args: Vec<InterpValue>,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        Self::new(
            project,
            host,
            options,
            InvocationInput::Run {
                entry,
                args,
                prepared: None,
            },
        )
    }
    pub(crate) fn prepared(
        revision: &'a std::sync::Arc<crate::api::code::RuntimeCodeRevision>,
        args: Vec<InterpValue>,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        let mut run = Self::runtime(revision.plan(), Vec::new(), host, options);
        run.input = InvocationInput::Run {
            entry: revision.entry(),
            args,
            prepared: Some(revision),
        };
        run
    }
    pub(crate) fn resume(
        project: &'a CheckedProject,
        checkpoint: &'a InterpreterCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        Self::new(
            project,
            host,
            options,
            InvocationInput::Resume {
                checkpoint,
                prepared: None,
            },
        )
    }
    pub(crate) fn resume_prepared(
        revision: &'a std::sync::Arc<crate::api::code::RuntimeCodeRevision>,
        checkpoint: &'a InterpreterCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        let mut run = Self::runtime_resume(revision.plan(), checkpoint, host, options);
        run.input = InvocationInput::Resume {
            checkpoint,
            prepared: Some(revision),
        };
        run
    }
    pub(crate) fn resume_source(
        project: &'a CheckedProject,
        checkpoint: &'a crate::api::codec::SourceCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        Self::new(
            project,
            host,
            options,
            InvocationInput::ResumeSource(checkpoint),
        )
    }
    fn new(
        project: &'a CheckedProject,
        host: &'a dyn HostServices,
        options: RunOptions,
        input: InvocationInput<'a>,
    ) -> Self {
        let scope = ExecutionScope::new_owned();
        let (requests, inspection) = tokio::sync::mpsc::channel(1);
        Self {
            control: RunControl::new(scope.clone(), requests),
            inspection,
            project: Some(project),
            runtime_plan: None,
            host,
            options,
            input,
            owner: InvocationOwner {
                scope,
                body_finished: false,
            },
        }
    }
    pub(crate) fn runtime(
        plan: &'a crate::api::InterpreterPlan,
        args: Vec<InterpValue>,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        let scope = ExecutionScope::new_owned();
        let (requests, inspection) = tokio::sync::mpsc::channel(1);
        Self {
            control: RunControl::new(scope.clone(), requests),
            inspection,
            project: None,
            runtime_plan: Some(plan),
            host,
            options,
            input: InvocationInput::Run {
                entry: plan.entry,
                args,
                prepared: None,
            },
            owner: InvocationOwner {
                scope,
                body_finished: false,
            },
        }
    }
    pub(crate) fn runtime_resume(
        plan: &'a crate::api::InterpreterPlan,
        checkpoint: &'a InterpreterCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        let mut invocation = Self::runtime(plan, Vec::new(), host, options);
        invocation.input = InvocationInput::Resume {
            checkpoint,
            prepared: None,
        };
        invocation
    }
    pub(crate) fn runtime_source_resume(
        plan: &'a crate::api::InterpreterPlan,
        checkpoint: &'a crate::api::codec::SourceCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> Self {
        let mut invocation = Self::runtime(plan, Vec::new(), host, options);
        invocation.input = InvocationInput::ResumeSource(checkpoint);
        invocation
    }
    pub fn control(&self) -> RunControl {
        self.control.clone()
    }

    pub fn execute(
        self,
    ) -> impl std::future::Future<Output = Result<RunResult, RunInfrastructureError>> + 'a {
        // Multiple runs can be composed in one caller future. Keep each
        // interpreter's state out of that caller's stack-sized async frame.
        Box::pin(async move {
            let result = self.execute_settled().await?;
            Ok(RunResult {
                termination: result.termination.materialize()?,
                outcome: result.outcome,
                diagnostics: result.diagnostics,
                events: result.events,
                checkpoints: result.checkpoints,
            })
        })
    }

    /// Complete execution while keeping operation history in its paged Host store.
    pub fn execute_settled(
        self,
    ) -> impl std::future::Future<
        Output = Result<crate::api::SettledRunResult, RunInfrastructureError>,
    > + 'a {
        Box::pin(lifecycle::drive_invocation(self))
    }
}

pub(crate) struct InvocationOwner {
    pub scope: ExecutionScope,
    pub body_finished: bool,
}

impl Drop for InvocationOwner {
    fn drop(&mut self) {
        if !matches!(
            self.scope.state(),
            Ok(etas_host::execution::ScopeState::Terminated)
        ) {
            let _ = self
                .scope
                .cancel_source()
                .stop(CancellationReason::OwnerDropped);
            if !self.body_finished {
                let _ = self.scope.finish_body(true);
            }
        }
    }
}
