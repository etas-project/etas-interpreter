use super::{
    ContinuationSnapshot, ExecutionProgramSnapshot, HandlerSnapshot, MachineSnapshot,
    ModelExecutionPolicySnapshot, RetrySnapshot, ValueSnapshot,
};
use crate::driver::scheduler::{
    RuntimeResourceKey, TaskId, TaskIdentity, TaskSchedulerMetadataSnapshot, TaskScopeId,
};
use etas_core::Span;
use etas_types::TypeId;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(crate) struct TaskSchedulerSnapshot {
    pub metadata: TaskSchedulerMetadataSnapshot,
    pub tasks: BTreeMap<TaskId, ScheduledTaskSnapshot>,
    pub counters: TaskRunCountersSnapshot,
    pub diagnostics: Vec<etas_core::Diagnostic>,
    pub root_wait: Option<RootTaskWaitSnapshot>,
    pub root_cancellation: Option<TaskCancellationSnapshot>,
}

#[derive(Clone, Debug)]
pub(crate) enum RootTaskWaitSnapshot {
    Completion {
        scope: TaskScopeId,
        continuation: u32,
        result_type: TypeId,
        span: Span,
    },
    /// The queued input is stored in the root machine's shared capture graph.
    Ready,
    Await {
        target: crate::driver::scheduler::TaskHandle,
        continuation: u32,
    },
    Run {
        scope: TaskScopeId,
    },
    Transfer {
        target: crate::driver::scheduler::TaskHandle,
        token: crate::value::ContinuationTokenValue,
        continuation: u32,
        output: TypeId,
        span: Span,
    },
    Settling(TaskOutcomeSnapshot),
}

impl TaskSchedulerSnapshot {
    pub(crate) fn logical_task_owners(&self) -> Result<BTreeMap<TaskId, TaskIdentity>, String> {
        let mut owners = BTreeMap::new();
        for (id, task) in &self.tasks {
            let parent = match task.local.parent {
                TaskIdentity::Root => TaskIdentity::Root,
                TaskIdentity::Scheduled(parent) => *owners
                    .get(&parent)
                    .ok_or("logical task parent is missing or does not precede its child")?,
            };
            let owner = if self.metadata.scope_owner(task.scope) == Some(*id) {
                if task.start.is_some() {
                    return Err("scope owner cannot be an independently started task".into());
                }
                parent
            } else {
                TaskIdentity::Scheduled(*id)
            };
            owners.insert(*id, owner);
        }
        Ok(owners)
    }

    pub(crate) fn root_continuation<'a>(
        &'a self,
        machine: &'a MachineSnapshot,
    ) -> Result<Option<&'a ContinuationSnapshot>, String> {
        let index = match self.root_wait {
            Some(
                RootTaskWaitSnapshot::Await { continuation, .. }
                | RootTaskWaitSnapshot::Completion { continuation, .. }
                | RootTaskWaitSnapshot::Transfer { continuation, .. },
            ) => Some(continuation),
            _ => None,
        };
        index
            .map(|index| {
                machine
                    .auxiliary
                    .get(index as usize)
                    .map(|entry| &entry.continuation)
                    .ok_or_else(|| "root wait refers to a missing continuation".to_owned())
            })
            .transpose()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct TaskRunCountersSnapshot {
    pub step: u32,
    pub retry: u32,
    pub handler_scope: u32,
    pub host_request: u32,
    pub message: u32,
    pub cpu_dispatch: u64,
    pub cpu_completion: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ScheduledTaskSnapshot {
    pub inherited_dynamic: (usize, usize),
    pub start: Option<super::CallTargetSnapshot>,
    pub scope: TaskScopeId,
    pub program: ExecutionProgramSnapshot,
    pub local: TaskLocalSnapshot,
    pub machine: Option<MachineSnapshot>,
    pub handler_floor: usize,
    pub state: ScheduledTaskStateSnapshot,
    pub outcome: Option<TaskOutcomeSnapshot>,
    pub waiters: Vec<TaskId>,
    pub waiting_continuation: Option<TaskResumeSnapshot>,
    pub source_index: usize,
    pub active_slot: bool,
    pub cpu_pending: bool,
    pub resource_keys: Vec<RuntimeResourceKey>,
}

#[derive(Clone, Debug)]
pub(crate) struct TaskLocalSnapshot {
    pub agent_context: Option<Box<super::AgentRequestContextSnapshot>>,
    pub parent: TaskIdentity,
    pub model_policy: ModelExecutionPolicySnapshot,
    pub handlers: HandlerSnapshot,
    pub retries: RetrySnapshot,
    pub cancellation: Option<TaskCancellationSnapshot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScheduledTaskStateSnapshot {
    Ready,
    WaitingHandler(super::HandlerScopeId),
    WaitingHandlerOwner(TaskId),
    WaitingTask(TaskId),
    WaitingScope(TaskScopeId),
    WaitingChannel(u64, bool),
    WaitingCompletion(TaskScopeId),
    WaitingResource(u64),
    // The body outcome is retained until its language children have joined.
    WaitingChildren,
    Completed,
    Raised,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug)]
pub(crate) enum TaskOutcomeSnapshot {
    Completed(ValueSnapshot),
    // Terminal task errors have already crossed the child execution boundary.
    // Await supplies its own continuation when re-raising this typed payload.
    Raised {
        declined_boundary: Option<crate::control::DeclinedBoundary>,
        error_type: TypeId,
        payload: ValueSnapshot,
        span: Span,
    },
    Failed(crate::api::RunFailure),
    Cancelled(TaskCancellationSnapshot),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum TaskResumeSnapshot {
    DeferredHandler {
        handler: super::HandlerScopeId,
    },
    Handler {
        continuation: u32,
        handler: super::HandlerScopeId,
    },
    Await(u32),
    Run(u32),
    Completion {
        continuation: u32,
        result_type: TypeId,
        span: Span,
    },
    Transfer {
        token: crate::value::ContinuationTokenValue,
        continuation: u32,
        output: TypeId,
        span: Span,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct AuxiliaryContinuationSnapshot {
    pub program: ExecutionProgramSnapshot,
    pub continuation: ContinuationSnapshot,
    pub projections: Option<super::ResultProjectionPathSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TaskCancellationSnapshot {
    pub source: TaskIdentity,
    pub reason: TaskCancellationReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskCancellationReason {
    Requested,
    Interrupt,
    Terminate,
    OwnerDropped,
    ChildFailed,
    Deadline,
}

impl From<&etas_host::execution::CancellationReason> for TaskCancellationReason {
    fn from(reason: &etas_host::execution::CancellationReason) -> Self {
        use etas_host::execution::CancellationReason as R;
        match reason {
            R::Requested => Self::Requested,
            R::Interrupt => Self::Interrupt,
            R::Terminate => Self::Terminate,
            R::OwnerDropped => Self::OwnerDropped,
            R::ChildFailed => Self::ChildFailed,
            R::Deadline => Self::Deadline,
        }
    }
}
impl From<TaskCancellationReason> for etas_host::execution::CancellationReason {
    fn from(reason: TaskCancellationReason) -> Self {
        match reason {
            TaskCancellationReason::Requested => Self::Requested,
            TaskCancellationReason::Interrupt => Self::Interrupt,
            TaskCancellationReason::Terminate => Self::Terminate,
            TaskCancellationReason::OwnerDropped => Self::OwnerDropped,
            TaskCancellationReason::ChildFailed => Self::ChildFailed,
            TaskCancellationReason::Deadline => Self::Deadline,
        }
    }
}
