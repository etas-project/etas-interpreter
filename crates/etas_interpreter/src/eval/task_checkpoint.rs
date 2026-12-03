use std::{collections::BTreeMap, sync::Arc};

use crate::{
    control::{Continuation, PendingPerform},
    driver::scheduler::{
        RootTaskWait, TaskIdentity, TaskOutcome, TaskResume, TaskScheduler, TaskState, TaskWait,
        TaskWaiter,
    },
    eval::machine::{
        EvalMachine,
        snapshot::{CaptureContext, CapturedMachineSnapshot, CheckpointRoot, SharedFrameCapture},
    },
    orchestration::{
        AuxiliaryContinuationSnapshot, HandlerSnapshot, RetrySnapshot, RootTaskWaitSnapshot,
        ScheduledTaskSnapshot, ScheduledTaskStateSnapshot, TaskCancellationSnapshot,
        TaskLocalSnapshot, TaskOutcomeSnapshot, TaskResumeSnapshot, TaskSchedulerSnapshot,
    },
    value::CheckedExecutionProgram,
};

pub(crate) struct CapturedTaskCheckpoint {
    pub root: CapturedMachineSnapshot,
    pub scheduler: TaskSchedulerSnapshot,
}

#[derive(Default)]
struct TaskCapture {
    context: CaptureContext,
    auxiliary: Vec<AuxiliaryContinuationSnapshot>,
}

#[derive(Default)]
struct RestoringTaskBodies(Option<Vec<etas_host::execution::ExecutionScope>>);

impl Drop for RestoringTaskBodies {
    fn drop(&mut self) {
        if let Some(scopes) = self.0.take() {
            for scope in scopes {
                // Restoration did not publish these bodies to the scheduler.
                // Already terminal scopes are finished; the rest must drain.
                let _ = scope.finish_body(false);
            }
        }
    }
}

impl TaskCapture {
    fn outcome(
        &mut self,
        outcome: &TaskOutcome,
        cancellation: &impl Fn(&etas_host::execution::CancellationCause) -> TaskCancellationSnapshot,
    ) -> Result<TaskOutcomeSnapshot, String> {
        Ok(match outcome {
            TaskOutcome::Completed(value) => {
                TaskOutcomeSnapshot::Completed(self.context.value(value)?)
            }
            TaskOutcome::Raised(perform) => TaskOutcomeSnapshot::Raised {
                declined_boundary: perform.declined_boundary,
                error_type: perform
                    .error_type
                    .ok_or("terminal task error has no checked error type")?,
                payload: self.context.value(
                    perform
                        .args
                        .first()
                        .ok_or("terminal task error has no payload")?,
                )?,
                span: perform.span,
            },
            TaskOutcome::Failed(failure) => TaskOutcomeSnapshot::Failed(failure.clone()),
            TaskOutcome::Cancelled(cause) => TaskOutcomeSnapshot::Cancelled(cancellation(cause)),
        })
    }

    fn continuation(
        &mut self,
        program: &CheckedExecutionProgram,
        continuation: &Continuation,
    ) -> Result<u32, String> {
        self.continuation_entry(program, continuation, None)
    }

    fn continuation_entry(
        &mut self,
        program: &CheckedExecutionProgram,
        continuation: &Continuation,
        projections: Option<crate::orchestration::ResultProjectionPathSnapshot>,
    ) -> Result<u32, String> {
        let index =
            u32::try_from(self.auxiliary.len()).map_err(|_| "too many task continuations")?;
        let program = self.context.execution_identity(program)?;
        let continuation = self.context.continuation(continuation)?;
        self.auxiliary.push(AuxiliaryContinuationSnapshot {
            program,
            continuation,
            projections,
        });
        Ok(index)
    }

    fn transferred_continuation(
        &mut self,
        scheduler: &crate::driver::scheduler::TaskScheduler,
        token: crate::value::ContinuationTokenValue,
        active: &CheckedExecutionProgram,
        parked: &crate::eval::machine::ParkedContinuation,
    ) -> Result<u32, String> {
        if parked.projections.is_some() {
            let projections = parked.checkpoint_projections(&mut self.context)?;
            return self.continuation_entry(active, &parked.continuation, projections);
        }
        let owner = scheduler
            .continuation_program(token)
            .map_err(|error| error.to_string())?
            .ok_or("transferred continuation has no checked execution program")?;
        self.continuation(&owner, &parked.continuation)
    }

    fn resume(
        &mut self,
        scheduler: &crate::driver::scheduler::TaskScheduler,
        program: &CheckedExecutionProgram,
        resume: &TaskResume,
    ) -> Result<TaskResumeSnapshot, String> {
        Ok(match resume {
            TaskResume::DeferredHandler { handler } => {
                TaskResumeSnapshot::DeferredHandler { handler: *handler }
            }
            TaskResume::Handler {
                continuation,
                handler,
            } => TaskResumeSnapshot::Handler {
                continuation: self.continuation(program, continuation)?,
                handler: *handler,
            },
            TaskResume::Await(continuation) => {
                TaskResumeSnapshot::Await(self.continuation(program, continuation)?)
            }
            TaskResume::Run(continuation) => {
                TaskResumeSnapshot::Run(self.continuation(program, continuation)?)
            }
            TaskResume::Completion {
                continuation,
                result_type,
                span,
            } => TaskResumeSnapshot::Completion {
                continuation: self.continuation(program, continuation)?,
                result_type: *result_type,
                span: *span,
            },
            TaskResume::Transfer {
                token,
                continuation,
                output,
                span,
            } => TaskResumeSnapshot::Transfer {
                token: *token,
                continuation: self.transferred_continuation(
                    scheduler,
                    *token,
                    program,
                    continuation,
                )?,
                output: *output,
                span: *span,
            },
        })
    }
}

impl super::EvalContext<'_> {
    /// Capture only after the coordinator has committed all admitted work.
    /// The shared frame table preserves aliases across tasks and their handles.
    pub(crate) fn capture_task_checkpoint(
        &self,
        machine: &EvalMachine,
    ) -> Result<CapturedTaskCheckpoint, String> {
        assert!(
            self.cpu_jobs.is_empty(),
            "CPU completions must be committed before capture"
        );
        let tasks = self.scheduler.checkpoint_tasks();
        let frames = SharedFrameCapture::default();
        let mut root_capture = TaskCapture {
            context: CaptureContext::for_tasks(&frames),
            ..Default::default()
        };
        let root = machine
            .checkpoint_root()
            .cloned()
            .unwrap_or_else(|| CheckpointRoot {
                program: self.checked_execution_program(),
                args: self.entry_args.to_vec(),
            });
        let mut captures = tasks
            .keys()
            .map(|id| {
                (
                    *id,
                    TaskCapture {
                        context: CaptureContext::for_tasks(&frames),
                        ..Default::default()
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        root_capture.context.bind_program(&root.program);
        for capture in captures.values_mut() {
            capture.context.bind_program(&root.program);
        }
        let mut revisions = BTreeMap::new();
        let mut identity_context = CaptureContext::default();
        identity_context.bind_program(&root.program);
        for task in tasks.values() {
            if let Some(program) = &task.program {
                identity_context.bind_program(program);
            }
        }
        let continuations = self.scheduler.capture_continuations(
            &mut identity_context,
            |origin, program, continuation| {
                let program =
                    program.ok_or("task continuation has no checked execution program")?;
                match origin {
                    TaskIdentity::Root => root_capture.continuation(program, continuation),
                    TaskIdentity::Scheduled(id) => captures
                        .get_mut(&id)
                        .ok_or("task continuation has no origin machine")?
                        .continuation(program, continuation),
                }
            },
        )?;
        revisions.extend(identity_context.revisions);
        let mut scope_owners = BTreeMap::new();
        scope_owners.insert(self.task.execution.id().as_u64(), TaskIdentity::Root);
        for (id, task) in tasks {
            scope_owners.insert(
                task.local.execution.id().as_u64(),
                TaskIdentity::Scheduled(*id),
            );
        }
        let cancellation =
            |cause: &etas_host::execution::CancellationCause| TaskCancellationSnapshot {
                source: scope_owners
                    .get(&cause.origin().as_u64())
                    .copied()
                    .unwrap_or(TaskIdentity::Root),
                reason: cause.reason().into(),
            };
        let mut saved_tasks = BTreeMap::new();
        for (id, task) in tasks {
            let mut capture = captures
                .remove(id)
                .expect("capture context exists for every task");
            let program = task
                .program
                .as_ref()
                .ok_or("scheduled task has no checked execution program")?;
            let active = task
                .machine
                .program_scope()
                .map_or_else(|| program.clone(), |scope| scope.program);
            let waiting_continuation = task
                .waiting_continuation
                .as_ref()
                .map(|resume| capture.resume(&self.scheduler, &active, resume))
                .transpose()?;
            let waiting_children = TaskScheduler::checkpoint_waiting_for_children(task, tasks)?;
            let outcome = if waiting_children {
                &task.pending_outcome
            } else {
                &task.outcome
            }
            .as_ref()
            .map(|outcome| capture.outcome(outcome, &cancellation))
            .transpose()?;
            let saved_machine = if task.state.is_terminal() || waiting_children {
                if !capture.auxiliary.is_empty() {
                    return Err("terminal task still owns an executable continuation".into());
                }
                None
            } else {
                let mut saved = task.machine.capture_machine_in_program(
                    &mut capture.context,
                    task.local.residual.counters(),
                    Some(program),
                )?;
                saved.auxiliary = capture.auxiliary;
                saved.residual.exits = task.local.residual.log.snapshot(&program.plan.residual)?;
                saved.residual.validate_counters()?;
                Some(saved)
            };
            let state = match task.state {
                TaskState::Waiting(TaskWait::Agent(_) | TaskWait::AgentAdmission(_)) => {
                    return Err(
                        "checkpoint capture of queued Agent requests is not supported".into(),
                    );
                }
                TaskState::Ready => ScheduledTaskStateSnapshot::Ready,
                TaskState::Waiting(TaskWait::HandlerOwner(owner)) => {
                    ScheduledTaskStateSnapshot::WaitingHandlerOwner(owner)
                }
                TaskState::Waiting(TaskWait::Handler(handler)) => {
                    ScheduledTaskStateSnapshot::WaitingHandler(handler)
                }
                TaskState::Waiting(TaskWait::Task(id)) => {
                    ScheduledTaskStateSnapshot::WaitingTask(id)
                }
                TaskState::Waiting(TaskWait::Scope(scope)) => {
                    ScheduledTaskStateSnapshot::WaitingScope(scope)
                }
                TaskState::Waiting(TaskWait::Channel(id, read)) => {
                    ScheduledTaskStateSnapshot::WaitingChannel(id, read)
                }
                TaskState::Waiting(TaskWait::Completion(scope)) => {
                    ScheduledTaskStateSnapshot::WaitingCompletion(scope)
                }
                TaskState::Waiting(TaskWait::Resource(id)) => {
                    ScheduledTaskStateSnapshot::WaitingResource(id.0)
                }
                TaskState::Completed => ScheduledTaskStateSnapshot::Completed,
                TaskState::Raised => ScheduledTaskStateSnapshot::Raised,
                TaskState::Failed => ScheduledTaskStateSnapshot::Failed,
                TaskState::Cancelled => ScheduledTaskStateSnapshot::Cancelled,
                TaskState::Waiting(TaskWait::HostDrain) if waiting_children => {
                    ScheduledTaskStateSnapshot::WaitingChildren
                }
                TaskState::Running
                | TaskState::Waiting(
                    TaskWait::Host(_)
                    | TaskWait::Cpu(_)
                    | TaskWait::HostDrain
                    | TaskWait::ResourceChildren,
                ) => {
                    return Err("task has not reached the coordinator checkpoint barrier".into());
                }
            };
            let cause = task
                .local
                .cancellation
                .as_ref()
                .map_err(ToString::to_string)?
                .cause()
                .map_err(|error| error.to_string())?;
            saved_tasks.insert(
                *id,
                ScheduledTaskSnapshot {
                    inherited_dynamic: task.inherited_dynamic,
                    start: task
                        .start
                        .as_ref()
                        .map(|call| capture.context.call_target(&call.target))
                        .transpose()?,
                    scope: task.scope,
                    program: capture.context.execution_identity(program)?,
                    local: TaskLocalSnapshot {
                        agent_context: task.local.agent_context.as_ref().map(|request| {
                            Box::new(super::machine::snapshot::capture_agent_context(
                                request,
                                &mut capture.context.revisions,
                            ))
                        }),
                        parent: task
                            .local
                            .parent
                            .ok_or("scheduled task has no logical parent")?,
                        model_policy: super::machine::snapshot::capture_model_policy(
                            &task.local.model_policy,
                        ),
                        handlers: HandlerSnapshot {
                            handlers: task.local.handler_stack.clone(),
                        },
                        retries: RetrySnapshot {
                            attempts: task.local.retry_stack.clone(),
                        },
                        cancellation: cause.as_ref().map(cancellation),
                    },
                    machine: saved_machine,
                    handler_floor: task.handler_floor,
                    state,
                    outcome,
                    waiters: task
                        .waiters
                        .iter()
                        .map(|TaskWaiter::Task(id)| *id)
                        .collect(),
                    waiting_continuation,
                    source_index: task.source_index,
                    active_slot: task.active_slot,
                    cpu_pending: task.cpu_capsule.is_some(),
                    resource_keys: task.resource_keys.clone(),
                },
            );
            revisions.extend(capture.context.revisions);
        }
        let active = machine
            .program_scope()
            .map_or_else(|| root.program.clone(), |scope| scope.program);
        let root_wait = machine
            .root_wait
            .as_ref()
            .map(|wait| {
                Ok::<_, String>(match wait {
                    RootTaskWait::Completion {
                        scope,
                        continuation,
                        result_type,
                        span,
                    } => RootTaskWaitSnapshot::Completion {
                        scope: *scope,
                        continuation: root_capture.continuation(&active, continuation)?,
                        result_type: *result_type,
                        span: *span,
                    },
                    RootTaskWait::Await {
                        target,
                        continuation,
                    } => RootTaskWaitSnapshot::Await {
                        target: *target,
                        continuation: root_capture.continuation(&active, continuation)?,
                    },
                    RootTaskWait::Ready(_) => RootTaskWaitSnapshot::Ready,
                    RootTaskWait::Run { scope } => RootTaskWaitSnapshot::Run { scope: *scope },
                    RootTaskWait::Transfer {
                        target,
                        token,
                        continuation,
                        output,
                        span,
                    } => RootTaskWaitSnapshot::Transfer {
                        target: *target,
                        token: *token,
                        continuation: root_capture.transferred_continuation(
                            &self.scheduler,
                            *token,
                            &active,
                            continuation,
                        )?,
                        output: *output,
                        span: *span,
                    },
                    RootTaskWait::Settling(outcome) => RootTaskWaitSnapshot::Settling(
                        root_capture.outcome(outcome, &cancellation)?,
                    ),
                    RootTaskWait::Host(_) => {
                        return Err("root Host work has not reached the checkpoint barrier".into());
                    }
                })
            })
            .transpose()?;
        let root_cancellation = self
            .task
            .cancellation
            .as_ref()
            .map_err(ToString::to_string)?
            .cause()
            .map_err(|error| error.to_string())?
            .as_ref()
            .map(cancellation);
        let args = root
            .args
            .iter()
            .map(|arg| root_capture.context.value(arg))
            .collect::<Result<_, _>>()?;
        let ready_input = match machine.root_wait.as_ref() {
            Some(RootTaskWait::Ready(input)) => {
                if machine.has_input() {
                    return Err("ready root wait also has an active machine input".into());
                }
                Some(machine.capture_pending_input(
                    input,
                    &mut root_capture.context,
                    Some(&active),
                )?)
            }
            _ => None,
        };
        let policies = self.scheduler.capture_policies(&mut root_capture.context)?;
        let mut saved = machine.capture_machine_in_program(
            &mut root_capture.context,
            self.task.residual.counters(),
            Some(&root.program),
        )?;
        if let Some(input) = ready_input {
            saved.input = Some(Box::new(input));
        }
        saved.auxiliary = root_capture.auxiliary;
        saved.residual.exits = self
            .task
            .residual
            .log
            .snapshot(&root.program.plan.residual)?;
        saved.residual.validate_counters()?;
        root.program.checkpoint_identity(&mut revisions);
        let metadata =
            self.scheduler
                .capture_metadata(continuations, policies, &mut root_capture.context)?;
        revisions.extend(root_capture.context.revisions);
        Ok(CapturedTaskCheckpoint {
            root: CapturedMachineSnapshot {
                root: Some(root),
                args,
                machine: saved,
                revisions,
            },
            scheduler: TaskSchedulerSnapshot {
                metadata,
                tasks: saved_tasks,
                counters: crate::orchestration::TaskRunCountersSnapshot {
                    step: self.next_step,
                    retry: self.next_retry,
                    handler_scope: self.next_handler_scope,
                    host_request: self.next_host_request,
                    message: self.next_message,
                    cpu_dispatch: self.next_cpu_dispatch,
                    cpu_completion: self.next_cpu_completion,
                },
                diagnostics: self.diagnostics.clone(),
                root_wait,
                root_cancellation,
            },
        })
    }

    pub(crate) fn restore_task_checkpoint(
        &mut self,
        saved: &TaskSchedulerSnapshot,
        root_snapshot: &crate::orchestration::MachineSnapshot,
        root: CheckpointRoot,
        revisions: Option<Arc<crate::api::code::PreparedRevisionSet>>,
        ordering: Option<super::machine::snapshot::ordering::OrderedRestoreChecks>,
    ) -> Result<EvalMachine, String> {
        use super::machine::snapshot::{
            RestoreContext, RestoredMachineSnapshot, SharedFrameRestore, SnapshotRestoreResources,
            TaskSnapshotRestoreResources,
        };
        use crate::driver::scheduler::{ResourceGuardId, ScheduledTask, TaskScheduler};

        let logical_owners = saved.logical_task_owners()?;
        // Parents always precede their children in the monotonic task ID space.
        // Build the entire execution tree before finishing any terminal body.
        let mut locals = BTreeMap::new();
        let mut bodies = RestoringTaskBodies(Some(Vec::with_capacity(saved.tasks.len())));
        for (id, task) in &saved.tasks {
            let parent = match task.local.parent {
                TaskIdentity::Root => &*self.task,
                TaskIdentity::Scheduled(parent) => locals
                    .get(&parent)
                    .ok_or("checkpoint task parent is missing or does not precede its child")?,
            };
            let mut local = parent
                .child_in_scope(task.scope, *id)
                .map_err(|error| error.to_string())?;
            local.logical_identity = logical_owners[id];
            bodies
                .0
                .as_mut()
                .expect("restore owns unpublished bodies")
                .push(local.execution.clone());
            local.model_policy =
                super::machine::snapshot::restore_model_policy(task.local.model_policy.clone());
            local.agent_context = task
                .local
                .agent_context
                .as_ref()
                .map(|request| {
                    super::machine::snapshot::restore_agent_context(
                        request,
                        &root.program,
                        revisions.as_deref(),
                    )
                })
                .transpose()?;
            local.handler_stack = task.local.handlers.handlers.clone();
            local.inherited_handlers = task.inherited_dynamic.0;
            local.retry_stack = task.local.retries.attempts.clone();
            locals.insert(*id, local);
        }
        let execution = |identity| match identity {
            TaskIdentity::Root => Ok(self.task.execution.clone()),
            TaskIdentity::Scheduled(id) => locals
                .get(&id)
                .map(|local| local.execution.clone())
                .ok_or("checkpoint cancellation origin has no task"),
        };
        if let Some(cause) = &saved.root_cancellation {
            execution(cause.source)?
                .cancel_source()
                .stop(cause.reason.into())
                .map_err(|error| error.to_string())?;
        }
        for task in saved.tasks.values() {
            if let Some(cause) = &task.local.cancellation {
                execution(cause.source)?
                    .cancel_source()
                    .stop(cause.reason.into())
                    .map_err(|error| error.to_string())?;
            }
        }
        for (id, task) in &saved.tasks {
            if matches!(
                task.state,
                ScheduledTaskStateSnapshot::Completed
                    | ScheduledTaskStateSnapshot::WaitingChildren
                    | ScheduledTaskStateSnapshot::Raised
                    | ScheduledTaskStateSnapshot::Failed
                    | ScheduledTaskStateSnapshot::Cancelled
            ) {
                locals[id]
                    .execution
                    .finish_body(!matches!(
                        task.outcome,
                        Some(TaskOutcomeSnapshot::Raised { .. } | TaskOutcomeSnapshot::Failed(_))
                    ))
                    .map_err(|error| error.to_string())?;
            }
        }
        let frames = SharedFrameRestore::for_tasks(logical_owners);
        let current = self.task.host_context().clone();
        let locked_model = self.locked_model.clone();
        let limits = self.storage_limits.clone();
        let mut root_restored = restore_machine(
            root_snapshot,
            self.task,
            &current,
            SnapshotRestoreResources {
                root: Some(root.clone()),
                task: Some(TaskSnapshotRestoreResources {
                    identity: TaskIdentity::Root,
                    inherited_handlers: 0,
                    scheduler: &saved.metadata,
                    frames: frames.clone(),
                }),
                locked_model: locked_model.clone(),
                limits: &limits,
                revisions: revisions.clone(),
                ordering: ordering.clone(),
                residual: None,
            },
        )?;
        let mut restored = BTreeMap::new();
        let mut tasks = BTreeMap::new();
        for (id, task) in &saved.tasks {
            let program = CheckedExecutionProgram::restore_identity(
                &task.program,
                &root.program,
                revisions.as_deref(),
            )?;
            let mut local = locals
                .remove(id)
                .expect("execution scope was rebuilt for every task");
            let validator = super::machine::snapshot::SnapshotValidator::new(
                &program.checked,
                &program.plan.slots,
                &program.plan.dispatch,
                &program.plan.closures,
                &limits,
            )
            .with_execution_revision(program.revision.as_deref())
            .with_revisions(revisions.as_deref())
            .with_tasks(Some(&saved.metadata), Some(TaskIdentity::Scheduled(*id)))
            .with_shared_frames(&frames);
            validator.validate_task_local(task)?;
            let mut machine = match &task.machine {
                Some(snapshot) => restore_machine(
                    snapshot,
                    &mut local,
                    &self.task.host_context(),
                    SnapshotRestoreResources {
                        root: Some(CheckpointRoot {
                            program: program.clone(),
                            args: Vec::new(),
                        }),
                        task: Some(TaskSnapshotRestoreResources {
                            identity: TaskIdentity::Scheduled(*id),
                            inherited_handlers: task.inherited_dynamic.0,
                            scheduler: &saved.metadata,
                            frames: frames.clone(),
                        }),
                        locked_model: self.locked_model.clone(),
                        limits: &self.storage_limits,
                        revisions: revisions.clone(),
                        ordering: ordering.clone(),
                        residual: None,
                    },
                )?,
                None => {
                    let context = RestoreContext::for_task(
                        program.clone(),
                        &self.task.host_context(),
                        self.locked_model.clone(),
                        revisions.clone(),
                        ordering.clone(),
                        frames.clone(),
                    );
                    RestoredMachineSnapshot {
                        machine: EvalMachine::for_entry(program.clone(), Vec::new()),
                        contexts: [(Arc::as_ptr(&program.checked) as usize, context)].into(),
                    }
                }
            };
            let start = task
                .start
                .as_ref()
                .map(|call| -> Result<_, String> {
                    let result_type = validator.validate_task_start(call)?;
                    let context = machine
                        .contexts
                        .get_mut(&(Arc::as_ptr(&program.checked) as usize))
                        .expect("task root program has a restore context");
                    let target = context.restore_call_target(call.clone())?;
                    let saved_type = saved
                        .metadata
                        .task_types
                        .get(id)
                        .ok_or("started task has no output type snapshot")?;
                    if result_type != saved_type.ty || saved_type.program != task.program.program {
                        return Err(
                            "task start origin differs from its scheduler output type".into()
                        );
                    }
                    if let Some(outcome) = &task.outcome {
                        validator.validate_task_outcome(outcome, result_type)?;
                    }
                    Ok(Arc::new(crate::driver::scheduler::CheckedTaskStart {
                        target,
                        result_type,
                    }))
                })
                .transpose()?;
            let waiting_continuation = task
                .waiting_continuation
                .as_ref()
                .map(|resume| {
                    let snapshot = task
                        .machine
                        .as_ref()
                        .ok_or("waiting task has no machine snapshot")?;
                    let mut continuation = |index| {
                        machine.restore_auxiliary(
                            snapshot,
                            index,
                            &root.program,
                            revisions.as_deref(),
                        )
                    };
                    Ok::<_, String>(match resume {
                        TaskResumeSnapshot::DeferredHandler { handler } => {
                            TaskResume::DeferredHandler { handler: *handler }
                        }
                        TaskResumeSnapshot::Handler {
                            continuation: index,
                            handler,
                        } => TaskResume::Handler {
                            continuation: continuation(*index)?,
                            handler: *handler,
                        },
                        TaskResumeSnapshot::Await(index) => {
                            TaskResume::Await(continuation(*index)?)
                        }
                        TaskResumeSnapshot::Run(index) => TaskResume::Run(continuation(*index)?),
                        TaskResumeSnapshot::Completion {
                            continuation: index,
                            result_type,
                            span,
                        } => TaskResume::Completion {
                            continuation: continuation(*index)?,
                            result_type: *result_type,
                            span: *span,
                        },
                        TaskResumeSnapshot::Transfer {
                            token,
                            continuation: index,
                            output,
                            span,
                        } => TaskResume::Transfer {
                            token: *token,
                            continuation: machine.restore_parked_auxiliary(
                                snapshot,
                                *index,
                                &root.program,
                                revisions.as_deref(),
                            )?,
                            output: *output,
                            span: *span,
                        },
                    })
                })
                .transpose()?;
            let outcome = task
                .outcome
                .as_ref()
                .map(|outcome| {
                    Ok::<_, String>(match outcome {
                        TaskOutcomeSnapshot::Completed(value) => TaskOutcome::Completed(
                            value.clone().restore_with(machine.active_context())?,
                        ),
                        TaskOutcomeSnapshot::Raised {
                            declined_boundary,
                            error_type,
                            payload,
                            span,
                        } => {
                            let mut perform = PendingPerform::typed_error(
                                *error_type,
                                payload.clone().restore_with(machine.active_context())?,
                                *span,
                                Continuation::BlockValue,
                            );
                            perform.declined_boundary = *declined_boundary;
                            TaskOutcome::Raised(Box::new(perform))
                        }
                        TaskOutcomeSnapshot::Failed(failure) => {
                            TaskOutcome::Failed(failure.clone())
                        }
                        TaskOutcomeSnapshot::Cancelled(_) => TaskOutcome::Cancelled(
                            local
                                .cancellation
                                .as_ref()
                                .map_err(ToString::to_string)?
                                .cause()
                                .map_err(|error| error.to_string())?
                                .ok_or(
                                    "cancelled checkpoint task has no restored cancellation cause",
                                )?,
                        ),
                    })
                })
                .transpose()?;
            let state = match task.state {
                ScheduledTaskStateSnapshot::WaitingHandlerOwner(owner) => {
                    TaskState::Waiting(TaskWait::HandlerOwner(owner))
                }
                ScheduledTaskStateSnapshot::WaitingHandler(handler) => {
                    TaskState::Waiting(TaskWait::Handler(handler))
                }
                ScheduledTaskStateSnapshot::Ready => TaskState::Ready,
                ScheduledTaskStateSnapshot::WaitingTask(id) => {
                    TaskState::Waiting(TaskWait::Task(id))
                }
                ScheduledTaskStateSnapshot::WaitingScope(scope) => {
                    TaskState::Waiting(TaskWait::Scope(scope))
                }
                ScheduledTaskStateSnapshot::WaitingChannel(id, read) => {
                    TaskState::Waiting(TaskWait::Channel(id, read))
                }
                ScheduledTaskStateSnapshot::WaitingCompletion(scope) => {
                    TaskState::Waiting(TaskWait::Completion(scope))
                }
                ScheduledTaskStateSnapshot::WaitingResource(id) => {
                    TaskState::Waiting(TaskWait::Resource(ResourceGuardId(id)))
                }
                ScheduledTaskStateSnapshot::WaitingChildren => {
                    TaskState::Waiting(TaskWait::HostDrain)
                }
                ScheduledTaskStateSnapshot::Completed => TaskState::Completed,
                ScheduledTaskStateSnapshot::Raised => TaskState::Raised,
                ScheduledTaskStateSnapshot::Failed => TaskState::Failed,
                ScheduledTaskStateSnapshot::Cancelled => TaskState::Cancelled,
            };
            let cpu_capsule = if task.cpu_pending {
                if state != TaskState::Ready {
                    return Err("pending CPU task is not ready".into());
                }
                let call = machine
                    .machine
                    .pending_cpu_call()
                    .ok_or("pending CPU task lost its pure call entry")?;
                let mut child =
                    self.scheduled_task_context(&program, &mut local, *id, task.handler_floor);
                child.cpu_task_capsule(&call.target, &call.args, call.span)
            } else {
                None
            };
            let cleanup_report = local
                .execution
                .settled()
                .map_err(|error| error.to_string())?;
            let waiting_children = task.state == ScheduledTaskStateSnapshot::WaitingChildren;
            let (outcome, pending_outcome) = if waiting_children {
                (None, outcome)
            } else {
                (outcome, None)
            };
            tasks.insert(
                *id,
                Box::new(ScheduledTask {
                    inherited_dynamic: task.inherited_dynamic,
                    start,
                    scope: task.scope,
                    machine: EvalMachine::new(),
                    local,
                    program: Some(program),
                    handler_floor: task.handler_floor,
                    state,
                    outcome,
                    waiters: task.waiters.iter().copied().map(TaskWaiter::Task).collect(),
                    waiting_continuation,
                    host_wait: None,
                    pending_outcome,
                    body_finished: state.is_terminal() || waiting_children,
                    cleanup_registered: false,
                    cleanup_report,
                    source_index: task.source_index,
                    cpu_capsule,
                    active_slot: task.active_slot,
                    resource_keys: task.resource_keys.clone(),
                }),
            );
            restored.insert(*id, machine);
        }
        let mut scheduler = TaskScheduler::restore_metadata(
            saved.metadata.clone(),
            tasks,
            |origin, program, index| {
                let program = program
                    .map(|program| {
                        CheckedExecutionProgram::restore_identity(
                            program,
                            &root.program,
                            revisions.as_deref(),
                        )
                    })
                    .transpose()?;
                let continuation = index
                    .map(|index| match origin {
                        TaskIdentity::Root => root_restored.restore_auxiliary(
                            root_snapshot,
                            index,
                            &root.program,
                            revisions.as_deref(),
                        ),
                        TaskIdentity::Scheduled(id) => {
                            let snapshot = saved
                                .tasks
                                .get(&id)
                                .and_then(|task| task.machine.as_ref())
                                .ok_or("continuation origin has no live task snapshot")?;
                            restored
                                .get_mut(&id)
                                .ok_or("continuation origin task was not restored")?
                                .restore_auxiliary(
                                    snapshot,
                                    index,
                                    &root.program,
                                    revisions.as_deref(),
                                )
                        }
                    })
                    .transpose()?;
                Ok((continuation, program))
            },
        )?;
        for (id, cell) in &saved.metadata.channels {
            let program = CheckedExecutionProgram::restore_identity(
                &cell.program,
                &root.program,
                revisions.as_deref(),
            )?;
            super::machine::snapshot::SnapshotValidator::new(
                &program.checked,
                &program.plan.slots,
                &program.plan.dispatch,
                &program.plan.closures,
                &limits,
            )
            .with_execution_revision(program.revision.as_deref())
            .with_revisions(revisions.as_deref())
            .with_tasks(
                Some(&saved.metadata),
                saved
                    .metadata
                    .scope_owner(cell.info.owner)
                    .map(TaskIdentity::Scheduled),
            )
            .with_shared_frames(&frames)
            .validate_channel_state(&cell.value, cell.ty)?;
            let mut context = RestoreContext::for_task(
                program.clone(),
                &self.task.host_context(),
                self.locked_model.clone(),
                revisions.clone(),
                ordering.clone(),
                frames.clone(),
            );
            let value = cell.value.clone().restore_with(&mut context)?;
            scheduler
                .channels
                .by_scope
                .entry(cell.info.owner)
                .or_default()
                .push(*id);
            scheduler.channels.cells.insert(
                *id,
                crate::driver::scheduler::channel::ChannelCell {
                    info: cell.info.clone(),
                    program,
                    ty: cell.ty,
                    value,
                },
            );
        }
        for (scope, policy) in &saved.metadata.policies {
            let program = CheckedExecutionProgram::restore_identity(
                &policy.program,
                &root.program,
                revisions.as_deref(),
            )?;
            let validator = super::machine::snapshot::SnapshotValidator::new(
                &program.checked,
                &program.plan.slots,
                &program.plan.dispatch,
                &program.plan.closures,
                &limits,
            )
            .with_execution_revision(program.revision.as_deref())
            .with_revisions(revisions.as_deref());
            let policy_owner = saved
                .metadata
                .scope_owner(*scope)
                .map(TaskIdentity::Scheduled)
                .unwrap_or(TaskIdentity::Root);
            let validator = validator
                .with_tasks(Some(&saved.metadata), Some(policy_owner))
                .with_shared_frames(&frames);
            validator.validate_policy_value(policy.entry, &policy.instance)?;
            let mut context = RestoreContext::for_task(
                program.clone(),
                &self.task.host_context(),
                self.locked_model.clone(),
                revisions.clone(),
                ordering.clone(),
                frames.clone(),
            );
            let crate::value::InterpValue::Existential(instance) =
                policy.instance.clone().restore_with(&mut context)?
            else {
                return Err("checkpoint source policy is not an existential implementation".into());
            };
            let policy = crate::driver::scheduler::SourceSchedulingPolicy {
                program,
                instance,
                entry: policy.entry,
                span: policy.span,
            };
            policy.validate(&limits)?;
            scheduler.install_source_policy(*scope, policy);
        }
        root_restored.machine.root_wait = saved
            .root_wait
            .as_ref()
            .map(|wait| {
                Ok::<_, String>(match wait {
                    RootTaskWaitSnapshot::Completion {
                        scope,
                        continuation,
                        result_type,
                        span,
                    } => RootTaskWait::Completion {
                        scope: *scope,
                        continuation: root_restored.restore_auxiliary(
                            root_snapshot,
                            *continuation,
                            &root.program,
                            revisions.as_deref(),
                        )?,
                        result_type: *result_type,
                        span: *span,
                    },
                    RootTaskWaitSnapshot::Await {
                        target,
                        continuation,
                    } => RootTaskWait::Await {
                        target: *target,
                        continuation: root_restored.restore_auxiliary(
                            root_snapshot,
                            *continuation,
                            &root.program,
                            revisions.as_deref(),
                        )?,
                    },
                    RootTaskWaitSnapshot::Ready => RootTaskWait::Ready(Box::new(
                        root_restored
                            .machine
                            .take_task_input()
                            .ok_or("ready root wait has no queued input")?,
                    )),
                    RootTaskWaitSnapshot::Run { scope } => RootTaskWait::Run { scope: *scope },
                    RootTaskWaitSnapshot::Transfer {
                        target,
                        token,
                        continuation,
                        output,
                        span,
                    } => RootTaskWait::Transfer {
                        target: *target,
                        token: *token,
                        output: *output,
                        span: *span,
                        continuation: root_restored.restore_parked_auxiliary(
                            root_snapshot,
                            *continuation,
                            &root.program,
                            revisions.as_deref(),
                        )?,
                    },
                    RootTaskWaitSnapshot::Settling(outcome) => {
                        RootTaskWait::Settling(match outcome {
                            TaskOutcomeSnapshot::Completed(value) => {
                                super::machine::snapshot::SnapshotValidator::new(
                                    &root.program.checked,
                                    &root.program.plan.slots,
                                    &root.program.plan.dispatch,
                                    &root.program.plan.closures,
                                    &self.storage_limits,
                                )
                                .with_revisions(revisions.as_deref())
                                .with_execution_revision(root.program.revision.as_deref())
                                .with_tasks(Some(&saved.metadata), Some(TaskIdentity::Root))
                                .with_shared_frames(&frames)
                                .validate_retained_value(value)?;
                                TaskOutcome::Completed(
                                    value.clone().restore_with(root_restored.active_context())?,
                                )
                            }
                            TaskOutcomeSnapshot::Failed(failure) => {
                                TaskOutcome::Failed(failure.clone())
                            }
                            TaskOutcomeSnapshot::Cancelled(_) => TaskOutcome::Cancelled(
                                self.task
                                    .cancellation
                                    .as_ref()
                                    .map_err(ToString::to_string)?
                                    .cause()
                                    .map_err(|error| error.to_string())?
                                    .ok_or("cancelled checkpoint root has no cancellation cause")?,
                            ),
                            TaskOutcomeSnapshot::Raised { .. } => {
                                return Err(
                                    "settled root cannot retain an unhandled task error".into()
                                );
                            }
                        })
                    }
                })
            })
            .transpose()?;
        frames.validate_bindings()?;
        let guards = frames.record_constructions();
        self.task.record_constructions = guards.iter().map(std::rc::Rc::downgrade).collect();
        let record_contexts = frames.record_contexts();
        self.task.borrowed_record_contexts = record_contexts
            .iter()
            .filter(|weak| {
                weak.upgrade()
                    .is_some_and(|context| context.owner == TaskIdentity::Root)
            })
            .cloned()
            .collect();
        scheduler.restore_record_contexts(&guards, &record_contexts, self.task);
        scheduler.profile = self.scheduler.profile.take();
        *self.scheduler = scheduler;
        bodies.0 = None;
        // The scheduler owns machines only after its continuation arena and all
        // shared frame references have been restored successfully.
        for (id, machine) in restored {
            self.scheduler.install_restored_machine(id, machine.machine);
        }
        let counters = &saved.counters;
        self.next_step = self.next_step.max(counters.step);
        self.next_retry = self.next_retry.max(counters.retry);
        self.next_handler_scope = self.next_handler_scope.max(counters.handler_scope);
        self.next_host_request = self.next_host_request.max(counters.host_request);
        self.next_message = self.next_message.max(counters.message);
        self.next_cpu_dispatch = self.next_cpu_dispatch.max(counters.cpu_dispatch);
        self.next_cpu_completion = self.next_cpu_completion.max(counters.cpu_completion);
        self.diagnostics.extend(saved.diagnostics.clone());
        Ok(root_restored.machine)
    }
}

fn restore_machine(
    snapshot: &crate::orchestration::MachineSnapshot,
    local: &mut super::TaskLocalState,
    current: &crate::api::HostExecutionContext,
    mut resources: super::machine::snapshot::SnapshotRestoreResources<'_>,
) -> Result<super::machine::snapshot::RestoredMachineSnapshot, String> {
    let program = resources
        .root
        .as_ref()
        .ok_or("restored task machine has no checked root")?
        .program
        .clone();
    resources.residual = Some(super::machine::snapshot::ResidualRestoreInput {
        prepared: program.plan.residual.clone(),
        log: local.residual.log.clone(),
        limits: local.residual.limits,
    });
    let restored = EvalMachine::from_snapshot_with_contexts(
        snapshot,
        &program.checked,
        program.plan.slots.clone(),
        &program.plan.dispatch,
        &program.plan.closures,
        current,
        resources,
    )?;
    local.residual.restore_counters((
        snapshot.residual.next_cursor,
        snapshot.residual.next_attempt,
        snapshot.residual.next_invocation,
    ));
    Ok(restored)
}
