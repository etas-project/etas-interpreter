use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::NonZeroUsize,
};

use super::{TaskId, TaskScopeId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskGroupPolicy {
    Run,
    JoinTuple,
    JoinArray,
    TryJoin,
    Collect,
    Race,
    Map,
    MapCollect,
}

impl TaskGroupPolicy {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::JoinTuple => "join_tuple",
            Self::JoinArray => "join_array",
            Self::TryJoin => "try_join",
            Self::Collect => "collect",
            Self::Race => "race",
            Self::Map => "map_concurrent",
            Self::MapCollect => "map_concurrent_collect",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct TaskGroup {
    pub(super) parent: Option<TaskScopeId>,
    pub(super) concurrency: NonZeroUsize,
    pub(super) serialize_host_actions: bool,
    pub(super) guard_resources: bool,
    pub(super) serial_task_admission: bool,
    pub(super) policy: TaskGroupPolicy,
    pub(super) active: usize,
    #[serde(skip)]
    pub(super) unfinished: usize,
    #[serde(skip)]
    pub(super) child_scopes: usize,
    pub(super) tasks: BTreeSet<TaskId>,
    #[serde(default)]
    pub(super) handler_groups:
        BTreeMap<crate::orchestration::HandlerScopeId, super::handler_group::HandlerGroup>,
    pub(super) owner: Option<TaskId>,
    #[serde(skip)]
    pub(super) failed_cleanup_scope: Option<etas_host::execution::ScopeId>,
    pub(super) resource_report: Option<(etas_types::TypeId, etas_core::Span)>,
    pub(super) waiters: Vec<TaskId>,
    pub(super) primary_failure: Option<TaskId>,
    pub(super) winner: Option<TaskId>,
    pub(super) completions: VecDeque<super::TaskCompletion>,
    pub(super) completion_waiter: Option<TaskId>,
    pub(super) next_completion_order: u64,
}

/// Scope state contains only stable task/scope IDs and admission counters.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct TaskScopeSnapshot(pub(super) TaskGroup);

impl TaskGroup {
    pub(super) fn new(
        parent: Option<TaskScopeId>,
        concurrency: NonZeroUsize,
        policy: TaskGroupPolicy,
    ) -> Self {
        Self {
            parent,
            concurrency,
            serialize_host_actions: false,
            guard_resources: false,
            serial_task_admission: false,
            policy,
            active: 0,
            unfinished: 0,
            child_scopes: 0,
            tasks: BTreeSet::new(),
            handler_groups: BTreeMap::new(),
            owner: None,
            failed_cleanup_scope: None,
            resource_report: None,
            waiters: Vec::new(),
            primary_failure: None,
            winner: None,
            completions: VecDeque::new(),
            completion_waiter: None,
            next_completion_order: 0,
        }
    }
}
