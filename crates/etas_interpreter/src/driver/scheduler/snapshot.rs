use super::*;
use std::collections::BTreeSet;

/// The scheduling half of a checkpoint. Machine/local payloads are captured and
/// restored by the evaluator, which owns checked programs and frame graphs.
#[derive(Clone, Debug)]
pub(crate) struct TaskSchedulerMetadataSnapshot {
    pub(crate) next_channel: u64,
    pub(crate) channels: BTreeMap<u64, channel::SavedChannel>,
    pub(crate) channel_registrations: BTreeSet<(TaskId, u64, bool)>,
    pub(crate) task_types: BTreeMap<TaskId, TaskTypeSnapshot>,
    pub(crate) next_scope: u64,
    pub(crate) next_task: u64,
    pub(crate) groups: BTreeMap<TaskScopeId, TaskScopeSnapshot>,
    pub(crate) ready: VecDeque<TaskId>,
    pub(crate) enqueue_orders: BTreeMap<TaskId, u64>,
    pub(crate) next_enqueue_order: BTreeMap<TaskScopeId, u64>,
    pub(crate) policies: BTreeMap<TaskScopeId, SourcePolicySnapshot>,
    pub(crate) wakeups: BTreeMap<TaskId, VecDeque<TaskWakeupSnapshot>>,
    pub(crate) continuations: ContinuationArenaSnapshot,
    pub(crate) resources: ResourceGuardsSnapshot,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct TaskTypeSnapshot {
    pub(crate) program: crate::orchestration::CheckpointProgramReference,
    pub(crate) ty: etas_types::TypeId,
}

// Outcomes are already stored by the completed task/scope. Save their stable
// reference so wakeups share the restored outcome and its captured values.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum TaskWakeupSnapshot {
    Task {
        completed: TaskHandle,
    },
    Scope {
        scope: TaskScopeId,
    },
    Completion {
        scope: TaskScopeId,
        event: TaskCompletion,
    },
}

impl TaskScheduler {
    /// Language-child joins can be rebuilt from the saved task ancestry. Native
    /// operations and scopes owned outside that ancestry still require draining.
    pub(crate) fn checkpoint_waiting_for_children(
        task: &ScheduledTask,
        tasks: &BTreeMap<TaskId, Box<ScheduledTask>>,
    ) -> Result<bool, String> {
        if task.state != TaskState::Waiting(TaskWait::HostDrain)
            || !task.body_finished
            || task.pending_outcome.is_none()
        {
            return Ok(false);
        }
        let pending = task
            .local
            .execution
            .pending()
            .map_err(|error| error.to_string())?;
        Ok(pending.operations().is_empty()
            && pending.scopes().iter().all(|scope| {
                tasks
                    .values()
                    .any(|child| child.local.execution.id() == *scope)
            }))
    }

    pub(crate) fn checkpoint_tasks(&self) -> &BTreeMap<TaskId, Box<ScheduledTask>> {
        assert!(
            self.checkpoint_barrier,
            "task capture requires a checkpoint barrier"
        );
        &self.tasks
    }

    pub(crate) fn install_restored_machine(&mut self, id: TaskId, machine: EvalMachine) {
        self.tasks
            .get_mut(&id)
            .expect("restored task belongs to scheduler")
            .machine = machine;
    }

    pub(crate) fn capture_metadata(
        &self,
        continuations: ContinuationArenaSnapshot,
        policies: BTreeMap<TaskScopeId, SourcePolicySnapshot>,
        context: &mut crate::eval::machine::snapshot::CaptureContext,
    ) -> Result<TaskSchedulerMetadataSnapshot, String> {
        if self.has_agent_instances() {
            return Err("checkpoint capture of active Agent instances is not supported".into());
        }
        if self
            .tasks
            .values()
            .any(|task| !task.state.is_terminal() && task.local.resource_owner.is_some())
        {
            return Err(
                "checkpoint capture of an active managed resource owner is not supported".into(),
            );
        }
        assert!(
            self.checkpoint_barrier,
            "scheduler capture requires a checkpoint barrier"
        );
        assert!(
            self.cancellation_events.is_empty(),
            "cancellation events must be committed before capture"
        );
        assert!(
            self.terminal_events.is_empty(),
            "terminal events must be committed before capture"
        );
        let snapshot = TaskSchedulerMetadataSnapshot {
            next_channel: self.channels.next,
            channels: self
                .channels
                .cells
                .iter()
                .map(|(id, cell)| {
                    Ok((
                        *id,
                        channel::SavedChannel {
                            info: cell.info.clone(),
                            program: context.execution_identity(&cell.program)?,
                            value: context.value(&cell.value)?,
                            ty: cell.ty,
                        },
                    ))
                })
                .collect::<Result<_, String>>()?,
            channel_registrations: self.channels.registrations.clone(),
            task_types: self
                .tasks
                .iter()
                .filter_map(|(id, task)| {
                    task.start.as_ref().map(|call| {
                        Ok((
                            *id,
                            TaskTypeSnapshot {
                                program: context
                                    .execution_identity(
                                        task.program
                                            .as_ref()
                                            .expect("started task has a checked program"),
                                    )?
                                    .program,
                                ty: call.result_type,
                            },
                        ))
                    })
                })
                .collect::<Result<_, String>>()?,
            next_scope: self.next_scope,
            next_task: self.next_task,
            groups: self
                .groups
                .iter()
                .map(|(id, group)| (*id, TaskScopeSnapshot(group.clone())))
                .collect(),
            ready: self.ready.clone(),
            enqueue_orders: self.enqueue_orders.clone(),
            next_enqueue_order: self.next_enqueue_order.clone(),
            policies,
            wakeups: self
                .wakeups
                .iter()
                .map(|(id, wakeups)| {
                    (
                        *id,
                        wakeups
                            .iter()
                            .map(|wakeup| match wakeup {
                                TaskWakeup::Task { completed, .. } => TaskWakeupSnapshot::Task {
                                    completed: *completed,
                                },
                                TaskWakeup::Scope { scope, .. } => {
                                    TaskWakeupSnapshot::Scope { scope: *scope }
                                }
                                TaskWakeup::Completion { scope, event } => {
                                    TaskWakeupSnapshot::Completion {
                                        scope: *scope,
                                        event: *event,
                                    }
                                }
                            })
                            .collect(),
                    )
                })
                .collect(),
            continuations,
            resources: self.resources.capture(),
        };
        snapshot.validate(&self.tasks)?;
        Ok(snapshot)
    }

    pub(crate) fn restore_metadata(
        snapshot: TaskSchedulerMetadataSnapshot,
        mut tasks: BTreeMap<TaskId, Box<ScheduledTask>>,
        restore: impl FnMut(
            TaskIdentity,
            Option<&crate::orchestration::ExecutionProgramSnapshot>,
            Option<u32>,
        ) -> Result<
            (
                Option<crate::control::Continuation>,
                Option<crate::value::CheckedExecutionProgram>,
            ),
            String,
        >,
    ) -> Result<Self, String> {
        snapshot.validate(&tasks)?;
        let deferred_handlers = tasks
            .iter()
            .filter_map(|(id, task)| match task.state {
                TaskState::Waiting(TaskWait::HandlerOwner(owner)) => Some((*id, owner)),
                _ => None,
            })
            .collect();
        let live = tasks
            .iter()
            .filter_map(|(id, t)| (!t.state.is_terminal()).then_some(*id))
            .collect();
        let cancellations = tasks
            .values()
            .next()
            .map(|task| task.local.execution.subscribe_cancellations())
            .transpose()
            .map_err(|e| e.to_string())?;
        let scope_tasks = tasks
            .iter()
            .filter(|(_, t)| !t.state.is_terminal())
            .map(|(id, t)| (t.local.execution.id(), *id))
            .collect();
        let mut live_children = BTreeMap::<TaskId, BTreeSet<TaskId>>::new();
        for (id, task) in &tasks {
            if task.state.is_terminal() {
                continue;
            }
            let mut child = *id;
            while let Some(TaskIdentity::Scheduled(parent)) = tasks[&child].local.parent {
                if !live_children.entry(parent).or_default().insert(child) {
                    break;
                }
                child = parent;
            }
        }
        let pending_resource_drains = tasks
            .iter_mut()
            .filter_map(|(id, task)| {
                if task.state != TaskState::Waiting(TaskWait::HostDrain) || !task.body_finished {
                    return None;
                }
                task.cleanup_registered = true;
                Some((
                    TaskHandle {
                        owner: task.scope,
                        task: *id,
                    },
                    task.local.execution.clone(),
                ))
            })
            .collect();
        let mut scheduler = Self {
            profile: None,
            live,
            cancellations,
            pending_cancellation: None,
            scope_tasks,
            handler_watches: Default::default(),
            live_children,
            pending_resource_drains,
            finished_operations: Default::default(),
            channels: channel::Channels {
                next: snapshot.next_channel,
                registrations: snapshot.channel_registrations,
                ..Default::default()
            },
            agents: Default::default(),
            pending_finishes: Default::default(),
            scope_cleanups: Default::default(),
            next_scope: snapshot.next_scope,
            next_task: snapshot.next_task,
            groups: snapshot
                .groups
                .into_iter()
                .map(|(id, group)| (id, group.0))
                .collect(),
            tasks,
            ready: snapshot.ready,
            deferred_handlers,
            enqueue_orders: snapshot.enqueue_orders,
            next_enqueue_order: snapshot.next_enqueue_order,
            policies: BTreeMap::new(),
            wakeups: BTreeMap::new(),
            cancellation_events: Vec::new(),
            terminal_events: Vec::new(),
            continuations: continuation::ContinuationArena::restore(
                snapshot.continuations,
                restore,
            )?,
            resources: resource::ResourceGuards::restore(snapshot.resources),
            checkpoint_barrier: false,
        };
        for group in scheduler.groups.values_mut() {
            group.child_scopes = 0;
        }
        let parents: Vec<_> = scheduler
            .groups
            .values()
            .filter_map(|group| group.parent)
            .collect();
        for parent in parents {
            scheduler
                .groups
                .get_mut(&parent)
                .expect("validated parent scope")
                .child_scopes += 1;
        }
        for group in scheduler.groups.values_mut() {
            group.unfinished = group
                .tasks
                .iter()
                .filter(|id| scheduler.live.contains(id))
                .count();
        }
        for (id, wakeups) in snapshot.wakeups {
            let restored = wakeups
                .into_iter()
                .map(|wakeup| {
                    Ok(match wakeup {
                        TaskWakeupSnapshot::Task { completed } => TaskWakeup::Task {
                            completed,
                            outcome: scheduler
                                .outcome(completed)
                                .map_err(|error| error.to_string())?
                                .cloned()
                                .ok_or("checkpoint wakeup refers to an unfinished task")?,
                        },
                        TaskWakeupSnapshot::Scope { scope } => TaskWakeup::Scope {
                            scope,
                            outcome: scheduler
                                .scope_outcome(scope)
                                .map_err(|error| error.to_string())?
                                .ok_or("checkpoint wakeup refers to an unfinished scope")?,
                        },
                        TaskWakeupSnapshot::Completion { scope, event } => {
                            TaskWakeup::Completion { scope, event }
                        }
                    })
                })
                .collect::<Result<_, String>>()?;
            scheduler.wakeups.insert(id, restored);
        }
        Ok(scheduler)
    }
}

impl TaskSchedulerMetadataSnapshot {
    pub(crate) fn scope_owner(&self, scope: TaskScopeId) -> Option<TaskId> {
        self.groups.get(&scope).and_then(|scope| scope.0.owner)
    }

    pub(crate) fn validate_value(
        &self,
        value: crate::orchestration::TaskValueSnapshot,
    ) -> Result<(), String> {
        use crate::orchestration::TaskValueSnapshot as T;
        let valid = match value {
            T::Scheduler { owner } => self.groups.contains_key(&TaskScopeId(owner)),
            T::Task { owner, task } => self
                .groups
                .get(&TaskScopeId(owner))
                .is_some_and(|group| group.0.tasks.contains(&TaskId(task))),
            T::Continuation {
                owner,
                continuation,
            } => self
                .continuations
                .entries
                .get(&ContinuationId(continuation))
                .is_some_and(|entry| entry.owner == TaskScopeId(owner)),
        };
        if valid {
            Ok(())
        } else {
            Err("checkpoint task value has no matching scheduler owner".into())
        }
    }

    pub(crate) fn validate_deferred(
        &self,
        token: crate::value::ContinuationTokenValue,
        origin: TaskIdentity,
    ) -> Result<(), String> {
        self.validate_value(crate::orchestration::TaskValueSnapshot::Continuation {
            owner: token.owner.0,
            continuation: token.continuation.0,
        })?;
        if self.continuations.entries[&token.continuation].origin != origin {
            return Err("checkpoint deferred continuation belongs to another task".into());
        }
        Ok(())
    }

    fn validate(&self, tasks: &BTreeMap<TaskId, Box<ScheduledTask>>) -> Result<(), String> {
        self.continuations.validate()?;
        for (&channel, cell) in &self.channels {
            let info = &cell.info;
            if channel >= self.next_channel
                || !self.groups.contains_key(&info.owner)
                || info.capacity == 0
                || info.length > info.capacity
            {
                return Err("invalid checkpoint channel metadata".into());
            }
            let mut waiters = BTreeSet::new();
            if let Some(reader) = info.reader
                && !self
                    .channel_registrations
                    .contains(&(reader, channel, true))
            {
                return Err("invalid checkpoint channel receiver".into());
            }
            for &writer in &info.writers {
                if !waiters.insert(writer)
                    || !tasks.get(&writer).is_some_and(|task| {
                        task.state == TaskState::Waiting(TaskWait::Channel(channel, false))
                    })
                {
                    return Err("invalid checkpoint channel sender queue".into());
                }
            }
        }
        for (task, channel, reader) in &self.channel_registrations {
            if !tasks.get(task).is_some_and(|t| !t.state.is_terminal())
                || !self
                    .channels
                    .get(channel)
                    .is_some_and(|c| !*reader || c.info.reader == Some(*task))
            {
                return Err("invalid checkpoint channel registration".into());
            }
        }
        if self
            .policies
            .keys()
            .any(|scope| !self.groups.contains_key(scope))
            || self
                .next_enqueue_order
                .keys()
                .any(|scope| !self.groups.contains_key(scope))
            || self
                .enqueue_orders
                .keys()
                .any(|task| !tasks.contains_key(task))
            || self.ready.iter().any(|task| {
                tasks
                    .get(task)
                    .is_some_and(|task| task.state == TaskState::Ready)
                    && !self.enqueue_orders.contains_key(task)
            })
        {
            return Err(
                "checkpoint ready sequence or source policy has no owning scope/task".into(),
            );
        }
        for (id, order) in &self.enqueue_orders {
            let mut scope = tasks[id].scope;
            let mut owner = None;
            loop {
                if self.policies.contains_key(&scope) {
                    owner = Some(scope);
                    break;
                }
                let Some(parent) = self.groups[&scope].0.parent else {
                    break;
                };
                scope = parent;
            }
            let owner = owner.unwrap_or(tasks[id].scope);
            if self
                .next_enqueue_order
                .get(&owner)
                .is_none_or(|next| order >= next)
            {
                return Err("checkpoint enqueue order exceeds its scope sequence".into());
            }
        }

        if self.task_types.keys().any(|id| !tasks.contains_key(id)) {
            return Err("Task type snapshot has no scheduler owner".into());
        }
        let mut active: BTreeMap<_, usize> = self.groups.keys().map(|id| (*id, 0)).collect();
        for (id, saved) in &self.groups {
            let group = &saved.0;
            if id.0 >= self.next_scope
                || group
                    .parent
                    .is_some_and(|parent| parent >= *id || !self.groups.contains_key(&parent))
            {
                return Err("checkpoint scope ancestry/counter is inconsistent".into());
            }
            if group
                .tasks
                .iter()
                .any(|task| tasks.get(task).is_none_or(|task| task.scope != *id))
                || [group.owner, group.primary_failure, group.winner]
                    .into_iter()
                    .flatten()
                    .any(|task| !group.tasks.contains(&task))
                || group.waiters.iter().any(|task| !tasks.contains_key(task))
            {
                return Err("checkpoint scope refers to a task with a different owner".into());
            }
            if let Some(waiter) = group.completion_waiter {
                if group.owner != Some(waiter)
                    || !group.completions.is_empty()
                    || tasks[&waiter].state != TaskState::Waiting(TaskWait::Completion(*id))
                {
                    return Err("checkpoint completion waiter differs from its scope owner".into());
                }
            }
            let mut previous = None;
            let mut completed = BTreeSet::new();
            for event in &group.completions {
                self.validate_completion(*id, *event, tasks)?;
                if previous.is_some_and(|order| order >= event.order)
                    || !completed.insert(event.task)
                {
                    return Err("checkpoint completion queue repeats or reorders a receipt".into());
                }
                previous = Some(event.order);
            }
        }
        for (id, task) in tasks {
            if task.start.is_some() != self.task_types.contains_key(id) {
                return Err("Task output type differs from its checked start origin".into());
            }
            let group = self
                .groups
                .get(&task.scope)
                .ok_or("checkpoint task has no owning scope")?;
            if id.0 >= self.next_task || !group.0.tasks.contains(id) {
                return Err("checkpoint task identity/counter is inconsistent".into());
            }
            if let TaskState::Waiting(TaskWait::HandlerOwner(owner)) = task.state {
                let Some(TaskResume::DeferredHandler { handler }) = task.waiting_continuation
                else {
                    return Err("checkpoint deferred handler wait has no selected scope".into());
                };
                let mut ancestor = task.local.parent;
                for _ in 0..tasks.len() {
                    let Some(TaskIdentity::Scheduled(parent)) = ancestor else {
                        break;
                    };
                    if parent == owner {
                        break;
                    }
                    ancestor = tasks.get(&parent).and_then(|task| task.local.parent);
                }
                if !tasks.contains_key(&owner)
                    || ancestor != Some(TaskIdentity::Scheduled(owner))
                    || !task
                        .local
                        .inherited_handler_records()
                        .iter()
                        .any(|record| record.id == handler)
                {
                    return Err("checkpoint deferred handler wait has no lexical owner".into());
                }
            }
            if let TaskState::Waiting(TaskWait::Channel(channel, reader)) = task.state {
                let info = &self
                    .channels
                    .get(&channel)
                    .ok_or("checkpoint channel waiter has no channel")?
                    .info;
                if !self.channel_registrations.contains(&(*id, channel, reader))
                    || (if reader {
                        info.reader != Some(*id)
                    } else {
                        !info.writers.contains(id)
                    })
                {
                    return Err("checkpoint channel wait registration mismatch".into());
                }
            }
            if let TaskState::Waiting(TaskWait::Completion(scope)) = task.state {
                if scope != task.scope || group.0.completion_waiter != Some(*id) {
                    return Err("checkpoint completion wait has no registered consumer".into());
                }
            }
            if matches!(
                task.state,
                TaskState::Running
                    | TaskState::Waiting(
                        TaskWait::Cpu(_)
                            | TaskWait::Host(_)
                            | TaskWait::HostDrain
                            | TaskWait::ResourceChildren
                    )
            ) && !TaskScheduler::checkpoint_waiting_for_children(task, tasks)?
            {
                return Err(
                    "checkpoint task is still running outside the coordinator barrier".into(),
                );
            }
            if task.active_slot {
                let mut scope = task.scope;
                loop {
                    *active.get_mut(&scope).expect("validated scope ancestry") += 1;
                    let Some(parent) = self.groups[&scope].0.parent else {
                        break;
                    };
                    scope = parent;
                }
            }
        }
        if self
            .groups
            .iter()
            .any(|(id, group)| group.0.active != active[id])
        {
            return Err("checkpoint scope active slots differ from admitted tasks".into());
        }
        if self
            .ready
            .iter()
            .chain(self.wakeups.keys())
            .chain(self.resources.waiting.iter())
            .any(|id| !tasks.contains_key(id))
        {
            return Err("checkpoint queue refers to an unknown task".into());
        }
        for (id, keys) in &self.resources.holders {
            if tasks
                .get(id)
                .is_none_or(|task| task.state.is_terminal() || task.resource_keys != *keys)
            {
                return Err("checkpoint resource permits differ from their admitted task".into());
            }
        }
        for entry in self.continuations.entries.values() {
            if !self.groups.contains_key(&entry.owner)
                || matches!(entry.origin,
                TaskIdentity::Scheduled(id) if !tasks.contains_key(&id))
            {
                return Err("checkpoint continuation has no owning task/scope".into());
            }
        }
        for (id, wakeups) in &self.wakeups {
            for wakeup in wakeups {
                if let TaskWakeupSnapshot::Completion { scope, event } = wakeup {
                    self.validate_completion(*scope, *event, tasks)?;
                    let task = &tasks[id];
                    if self.groups[scope].0.owner != Some(*id)
                        || task.state != TaskState::Ready
                        || !matches!(
                            task.waiting_continuation,
                            Some(TaskResume::Completion { .. })
                        )
                    {
                        return Err(
                            "checkpoint completion wakeup has no waiting scope owner".into()
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_completion(
        &self,
        scope: TaskScopeId,
        event: TaskCompletion,
        tasks: &BTreeMap<TaskId, Box<ScheduledTask>>,
    ) -> Result<(), String> {
        let group = self
            .groups
            .get(&scope)
            .ok_or("completion receipt has no scope")?;
        let task = tasks
            .get(&event.task)
            .ok_or("completion receipt has no task")?;
        if task.scope != scope
            || task.start.is_none()
            || !task.state.is_terminal()
            || event.order >= group.0.next_completion_order
        {
            return Err("completion receipt differs from its settled task".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{root_local, spawn};
    use super::*;

    #[test]
    fn metadata_roundtrip_restores_nested_scope_waiters_fifo_and_resource_permits() {
        let root_scope = TaskScopeId(7);
        let root = root_local(root_scope);
        let mut scheduler = TaskScheduler::new(root_scope, NonZeroUsize::new(2).unwrap());
        let parent = spawn(&mut scheduler, &root, 0);
        scheduler
            .set_scope_owner(
                root_scope,
                parent,
                crate::driver::scheduler::TaskIdentity::Root,
            )
            .unwrap();
        let scope = scheduler.create_scope_with_policy(
            root_scope,
            NonZeroUsize::new(2).unwrap(),
            TaskGroupPolicy::JoinArray,
        );
        let mut tasks = Vec::new();
        for (index, key) in ["a", "a", "b"].into_iter().enumerate() {
            let handle = scheduler
                .spawn_in_scope(&root, scope, EvalMachine::new(), None, 0, index)
                .unwrap();
            scheduler
                .attach_resources(
                    handle,
                    vec![RuntimeResourceKey {
                        effect: EffectIdentity::Memory,
                        selector: FrozenSelector {
                            region: "test".into(),
                            path: Vec::new(),
                            key: Some(key.into()),
                        },
                    }],
                )
                .unwrap();
            tasks.push(handle);
        }
        assert_eq!(scheduler.dispatch_ready(), Some(parent));
        assert!(matches!(
            scheduler.await_scope(parent, scope).unwrap(),
            ScopeDecision::Parked
        ));
        assert_eq!(scheduler.dispatch_ready(), Some(tasks[0]));
        scheduler.requeue(tasks[0]).unwrap();
        assert_eq!(scheduler.dispatch_ready(), Some(tasks[2]));
        scheduler.requeue(tasks[2]).unwrap();
        assert!(matches!(
            scheduler.state(tasks[1]).unwrap(),
            TaskState::Waiting(TaskWait::Resource(_))
        ));
        scheduler.take_resource_events();
        scheduler.begin_checkpoint_barrier();
        let metadata = scheduler
            .capture_metadata(
                Default::default(),
                Default::default(),
                &mut Default::default(),
            )
            .unwrap();
        let metadata =
            crate::api::codec::checkpoint::scheduler::roundtrip_scheduler_metadata(&metadata);
        let payloads = std::mem::take(&mut scheduler.tasks);
        let mut restored = TaskScheduler::restore_metadata(metadata, payloads, |_, _, index| {
            assert!(index.is_none());
            Ok((None, None))
        })
        .unwrap();
        assert_eq!(
            restored.state(parent).unwrap(),
            TaskState::Waiting(TaskWait::Scope(scope))
        );
        assert_eq!(restored.dispatch_ready(), Some(tasks[0]));
        restored.complete(tasks[0], InterpValue::i32(42)).unwrap();
        assert_eq!(restored.dispatch_ready(), Some(tasks[2]));
        restored.complete(tasks[2], InterpValue::i32(43)).unwrap();
        assert_eq!(restored.dispatch_ready(), Some(tasks[1]));
        restored.complete(tasks[1], InterpValue::i32(44)).unwrap();
        let acquired = restored
            .take_resource_events()
            .into_iter()
            .filter(|event| matches!(event, ResourceEvent::Acquired(..)))
            .count();
        assert_eq!(
            acquired, 1,
            "only the blocked task takes a new permit after restore"
        );
        restored.take_terminal_events(|_| true);
        restored.begin_checkpoint_barrier();
        let metadata = restored
            .capture_metadata(
                Default::default(),
                Default::default(),
                &mut Default::default(),
            )
            .unwrap();
        let metadata =
            crate::api::codec::checkpoint::scheduler::roundtrip_scheduler_metadata(&metadata);
        let payloads = std::mem::take(&mut restored.tasks);
        let mut restored = TaskScheduler::restore_metadata(metadata, payloads, |_, _, index| {
            assert!(index.is_none());
            Ok((None, None))
        })
        .unwrap();
        assert_eq!(restored.dispatch_ready(), Some(parent));
        assert!(
            matches!(restored.take_wakeup(parent).unwrap(), Some(TaskWakeup::Scope {
            scope: resumed_scope, outcome: TaskOutcome::Completed(value),
        }) if resumed_scope == scope && value == InterpValue::Array(vec![
            InterpValue::i32(42), InterpValue::i32(44), InterpValue::i32(43)
        ].into()))
        );
        assert_eq!(
            restored.create_scope(root_scope, NonZeroUsize::new(1).unwrap()),
            TaskScopeId(scope.0 + 1)
        );
    }
}
