use super::{RootTaskWait, TaskHostReactor, TaskScheduler, TaskState, TaskWait};
use crate::{
    api::lifecycle::inspection::{
        SchedulerSnapshot, SchedulerTask, SchedulerTaskState as State, SchedulerWait as Wait,
        SnapshotRequest,
    },
    eval::{EvalContext, machine::EvalMachine},
};

pub(in crate::driver) fn serve_pending(
    eval: &mut EvalContext<'_>,
    reactor: &TaskHostReactor<'_>,
    root: Option<&EvalMachine>,
) {
    if let Some(inbox) = &mut eval.inspection
        && !inbox.is_empty()
        && let Ok(request) = inbox.try_recv()
    {
        reply(request, eval.scheduler, reactor, root);
    }
}

pub(in crate::driver) fn reply(
    request: SnapshotRequest,
    scheduler: &TaskScheduler,
    reactor: &TaskHostReactor<'_>,
    root: Option<&EvalMachine>,
) {
    if request.is_closed() {
        return;
    }
    let ready_queue = scheduler
        .ready
        .iter()
        .filter(|id| {
            scheduler
                .tasks
                .get(id)
                .is_some_and(|task| task.state == TaskState::Ready)
        })
        .map(|id| id.0)
        .collect();
    let tasks = scheduler
        .live
        .iter()
        .filter_map(|id| {
            let task = scheduler.tasks.get(id)?;
            let state = match task.state {
                TaskState::Ready => State::Ready,
                TaskState::Running => State::Running,
                TaskState::Waiting(wait) => State::Waiting {
                    reason: match wait {
                        TaskWait::AgentAdmission(id) => Wait::AgentAdmission(id),
                        TaskWait::Agent(id) => Wait::Agent(id),
                        TaskWait::Task(id) => Wait::Task(id.0),
                        TaskWait::Scope(id) => Wait::Scope(id.0),
                        TaskWait::Channel(id, receive) => {
                            let info = &scheduler.channels.cells[&id].info;
                            Wait::Channel {
                                id,
                                receive,
                                queued: info.length,
                                capacity: info.capacity,
                            }
                        }
                        TaskWait::Completion(id) => Wait::Completion(id.0),
                        TaskWait::Host(id) => Wait::Host(id.as_u64()),
                        TaskWait::HostDrain => Wait::HostDrain,
                        TaskWait::ResourceChildren => Wait::ResourceChildren,
                        TaskWait::Cpu(id) => Wait::Cpu(id.0),
                        TaskWait::Resource(id) => Wait::Resource(id.0),
                        TaskWait::Handler(id) => Wait::Handler(id.0),
                        TaskWait::HandlerOwner(id) => Wait::HandlerOwner(id.0),
                    },
                },
                TaskState::Completed
                | TaskState::Raised
                | TaskState::Failed
                | TaskState::Cancelled => return None,
            };
            Some(SchedulerTask {
                id: id.0,
                scope: task.scope.0,
                state,
            })
        })
        .collect();
    let root = root.map(|machine| {
        let Some(wait) = &machine.root_wait else {
            return State::Running;
        };
        let reason = match wait {
            RootTaskWait::Ready(_) => return State::Ready,
            RootTaskWait::Settling(_) => return State::Settling,
            RootTaskWait::Completion { scope, .. } => Wait::Completion(scope.0),
            RootTaskWait::Await { target, .. } => Wait::Task(target.task.0),
            RootTaskWait::Transfer { target, .. } => Wait::Transfer(target.task.0),
            RootTaskWait::Run { scope } => Wait::Scope(scope.0),
            RootTaskWait::Host(wait) => Wait::Host(wait.operation_id().as_u64()),
        };
        State::Waiting { reason }
    });
    let _ = request.send(SchedulerSnapshot {
        root,
        ready_queue,
        tasks,
        channels: scheduler
            .channels
            .cells
            .iter()
            .map(|(id, cell)| {
                let info = &cell.info;
                crate::api::lifecycle::inspection::SchedulerChannel {
                    id: *id,
                    scope: info.owner.0,
                    capacity: info.capacity,
                    queued: info.length,
                    closed: info.closed,
                    waiting_reader: info.reader.map(|id| id.0),
                    blocked_senders: info.writers.len(),
                }
            })
            .collect(),
        host_operations: reactor.snapshot(),
    });
}
