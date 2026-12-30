use super::*;
use crate::orchestration::HandlerScopeId;
use etas_host::execution::CancellationReason;
use std::collections::BTreeSet;

/// A lexical join owns the failure policy of a subset of started tasks.
/// The tasks retain their real scheduler scope, ready queue, completion
/// stream, admission limits, resource permits and continuation ownership.
#[derive(Default, Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct HandlerGroup {
    live: BTreeSet<TaskId>,
    primary: Option<TaskId>,
}

pub(crate) enum HandlerExit {
    Wait(TaskHandle),
    Raise(TaskId),
    Ready,
}

impl TaskScheduler {
    pub(crate) fn attach_handler_child(
        &mut self,
        child: TaskHandle,
        local: Option<HandlerScopeId>,
    ) {
        // A nested start inherits the parent's join. A resource body,
        // task.run or a parallel job group has a separate scope and its own
        // settlement protocol, even when it inherits the same Handler.
        if let Some(handler) = local.or_else(|| self.lexical_owner(child)) {
            let group = self.groups.get_mut(&child.owner).expect("start scope");
            group
                .handler_groups
                .entry(handler)
                .or_default()
                .live
                .insert(child.task);
        }
    }

    pub(super) fn lexical_owner(&self, child: TaskHandle) -> Option<HandlerScopeId> {
        let groups = &self.groups[&child.owner].handler_groups;
        if groups.is_empty() {
            return None;
        }
        self.tasks[&child.task]
            .local
            .inherited_handler_records()
            .iter()
            .rev()
            .find(|record| groups.contains_key(&record.id))
            .map(|record| record.id)
    }

    pub(super) fn lexical_raise(&mut self, handle: TaskHandle) -> bool {
        let Some(handler) = self.lexical_owner(handle) else {
            return false;
        };
        let group = self.groups.get_mut(&handle.owner).expect("start scope");
        // Stable TaskIds follow start order. Cancellation can never replace
        // an eligible error, even when a cancelled sibling wakes first.
        let join = group.handler_groups.get_mut(&handler).expect("live join");
        if join.primary.is_none_or(|id| handle.task < id) {
            join.primary = Some(handle.task);
        }
        true
    }

    /// An explicit await may be parked on a different child of the failed
    /// group. Deliver its primary error to the lexical owner. Independent
    /// cancellation, including cancellation of the owner, remains terminal.
    pub(crate) fn awaited_outcome(
        &self,
        local: &crate::eval::TaskLocalState,
        target: TaskHandle,
        outcome: TaskOutcome,
    ) -> TaskOutcome {
        if matches!(&outcome, TaskOutcome::Cancelled(cause) if cause.reason() == &CancellationReason::ChildFailed)
            && let Some(handler) = self.lexical_owner(target)
            && local.has_owned_handler(handler)
            && let Some(primary) = self.groups[&target.owner].handler_groups[&handler].primary
            && let Some(task) = self.tasks.get(&primary)
            && let Some(error @ TaskOutcome::Raised(_)) =
                task.outcome.as_ref().or(task.pending_outcome.as_ref())
        {
            return error.clone();
        }
        outcome
    }

    pub(super) fn cancel_join(
        &mut self,
        scope: TaskScopeId,
        handler: HandlerScopeId,
        except: Option<TaskId>,
        reason: CancellationReason,
    ) -> Result<(), SchedulerError> {
        let children = self.groups[&scope].handler_groups[&handler].live.clone();
        for task in children {
            if Some(task) != except {
                self.cancel(TaskHandle { owner: scope, task }, reason.clone())?;
            }
        }
        Ok(())
    }

    pub(super) fn settle_handler_child(&mut self, handle: TaskHandle) {
        if let Some(handler) = self.lexical_owner(handle) {
            let group = self.groups.get_mut(&handle.owner).expect("task scope");
            group
                .handler_groups
                .get_mut(&handler)
                .expect("live join")
                .live
                .remove(&handle.task);
        }
    }

    /// Leave the Handler installed while joining. An explicit await can
    /// already be unwinding the primary error; never dispatch it twice.
    pub(crate) fn handler_exit(
        &mut self,
        scope: TaskScopeId,
        handler: HandlerScopeId,
        abort: bool,
    ) -> Result<HandlerExit, SchedulerError> {
        if !self.groups[&scope].handler_groups.contains_key(&handler) {
            return Ok(HandlerExit::Ready);
        }
        if abort {
            self.cancel_join(scope, handler, None, CancellationReason::OwnerDropped)?;
        }
        let group = self.groups.get_mut(&scope).expect("handler scope");
        if let Some(&task) = group.handler_groups[&handler].live.first() {
            return Ok(HandlerExit::Wait(TaskHandle { owner: scope, task }));
        }
        let join = group.handler_groups.remove(&handler).expect("settled join");
        if !abort && let Some(id) = join.primary {
            return Ok(HandlerExit::Raise(id));
        }
        Ok(HandlerExit::Ready)
    }

    /// An implicit join has no await invocation to project the error back
    /// across a library boundary. Follow the checked links from start to the
    /// Handler's program, translating both the type and its payload.
    pub(crate) fn handler_error(
        &self,
        id: TaskId,
        owner: &crate::plan::RuntimeProgram,
    ) -> Result<crate::control::PendingPerform, String> {
        use crate::control::{Continuation, PendingPerform};
        use std::sync::Arc;
        let task = &self.tasks[&id];
        let Some(TaskOutcome::Raised(error)) = &task.outcome else {
            return Err("handler join has no primary error".into());
        };
        let mut source = task
            .program
            .as_ref()
            .ok_or("handler child has no checked program")?;
        let mut ty = error.error_type.ok_or("handler child has no typed error")?;
        let [payload] = error.args.as_slice() else {
            return Err("handler child has no single error payload".into());
        };
        let mut payload = payload.clone();
        while !Arc::ptr_eq(&source.checked, owner) {
            let edge = source
                .foreign
                .as_ref()
                .ok_or("handler child has no checked error projection")?;
            (ty, payload) = edge.projection.value(ty, payload, source)?;
            source = &edge.owner;
        }
        let mut projected =
            PendingPerform::typed_error(ty, payload, error.span, Continuation::BlockValue);
        projected.declined_boundary = error.declined_boundary;
        Ok(projected)
    }
}
