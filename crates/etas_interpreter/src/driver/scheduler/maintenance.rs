use super::{SchedulerError, TaskScheduler, host::TaskHostReactor};
use etas_utils::ProfileHandle;
use std::time::{Duration, Instant};

use super::{TaskId, TaskIdentity};
use etas_host::execution::ScopeId;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub(super) type HandlerWatches = Rc<RefCell<HashMap<ScopeId, Vec<TaskId>>>>;

#[derive(Debug)]
pub(crate) struct HandlerCancellationWatch {
    watches: HandlerWatches,
    scope: ScopeId,
    owner: TaskId,
}

impl Drop for HandlerCancellationWatch {
    fn drop(&mut self) {
        let mut watches = self.watches.borrow_mut();
        let owners = watches
            .get_mut(&self.scope)
            .expect("borrowed handler scope");
        let position = owners
            .iter()
            .position(|task| *task == self.owner)
            .expect("handler owner");
        owners.swap_remove(position);
        if owners.is_empty() {
            watches.remove(&self.scope);
        }
    }
}

pub(in crate::driver) enum Phase {
    Maintenance,
    ReadySelection,
    MachinePoll,
    AgentReap,
    Cancellation,
    HandlerWake,
    HostDrain,
    ResourceDrain,
}

#[derive(Clone, Copy, Default)]
struct Timing {
    calls: u64,
    total: Duration,
    longest: Duration,
}

impl Timing {
    fn observe(&mut self, elapsed: Duration) {
        self.calls += 1;
        self.total += elapsed;
        self.longest = self.longest.max(elapsed);
    }
}

#[derive(Default)]
pub(crate) struct SchedulerProfile {
    sink: ProfileHandle,
    phases: [Timing; 8],
    pub(super) peak_live: usize,
    pub(super) closed_agents: u64,
    pub(super) cancel_candidates: u64,
    pub(super) handler_wakes: u64,
    pub(super) resource_drains: u64,
    pub(super) host_drains: u64,
}

impl Drop for SchedulerProfile {
    fn drop(&mut self) {
        for (label, timing) in [
            "maintenance",
            "ready_selection",
            "machine_poll",
            "agent_reap",
            "cancellation",
            "handler_wake",
            "host_drain",
            "resource_drain",
        ]
        .iter()
        .zip(&self.phases)
        {
            let prefix = format!("scheduler.{label}");
            self.sink.counter(format!("{prefix}.calls"), timing.calls);
            self.sink
                .counter(format!("{prefix}.total_ns"), timing.total.as_nanos() as u64);
            self.sink
                .counter(format!("{prefix}.max_ns"), timing.longest.as_nanos() as u64);
        }
        for (name, value) in [
            ("peak_live_tasks", self.peak_live as u64),
            ("closed_agent_notifications", self.closed_agents),
            ("cancellation_candidates", self.cancel_candidates),
            ("cancelled_handler_wakeups", self.handler_wakes),
            ("native_resource_drains", self.resource_drains),
            ("host_operation_drains", self.host_drains),
        ] {
            self.sink.counter(format!("scheduler.{name}"), value);
        }
    }
}

impl TaskScheduler {
    pub(crate) fn enable_profile(&mut self, sink: &ProfileHandle) {
        if sink.is_enabled() && self.profile.is_none() {
            self.profile = Some(Box::new(SchedulerProfile {
                sink: sink.clone(),
                peak_live: self.live.len(),
                ..SchedulerProfile::default()
            }));
        }
    }
    pub(in crate::driver) fn profile_start(&self) -> Option<Instant> {
        self.profile.as_ref().map(|_| Instant::now())
    }
    pub(in crate::driver) fn profile_finish(&mut self, phase: Phase, start: Option<Instant>) {
        if let (Some(profile), Some(start)) = (&mut self.profile, start) {
            profile.phases[phase as usize].observe(start.elapsed());
        }
    }
    pub(crate) fn watch_handler_cancellation(
        &self,
        scope: ScopeId,
        task: TaskIdentity,
    ) -> Option<HandlerCancellationWatch> {
        let TaskIdentity::Scheduled(owner) = task else {
            return None;
        };
        self.handler_watches
            .borrow_mut()
            .entry(scope)
            .or_default()
            .push(owner);
        Some(HandlerCancellationWatch {
            watches: self.handler_watches.clone(),
            scope,
            owner,
        })
    }

    pub(in crate::driver) async fn wait_for_cancellation_change(&mut self) {
        if let Some(changes) = &mut self.cancellations
            && let Some(batch) = changes.recv().await
        {
            self.pending_cancellation = Some(batch);
            return;
        }
        std::future::pending::<()>().await;
    }

    pub(in crate::driver) fn has_pending_maintenance(&self) -> bool {
        !self.agents.closed.borrow().is_empty()
            || !self.pending_resource_drains.is_empty()
            || !self.finished_operations.borrow().is_empty()
            || self.pending_cancellation.is_some()
            || self
                .cancellations
                .as_ref()
                .is_some_and(|changes| !changes.is_empty())
    }
    pub(in crate::driver) fn maintain(
        &mut self,
        reactor: &mut TaskHostReactor<'_>,
    ) -> Result<(), SchedulerError> {
        if !self.agents.closed.borrow().is_empty() {
            let start = self.profile_start();
            self.reap_closed_agents()?;
            self.profile_finish(Phase::AgentReap, start);
        }
        self.process_cancellations()?;
        if !self.finished_operations.borrow().is_empty() {
            let start = self.profile_start();
            self.finish_available_host_drains()?;
            self.profile_finish(Phase::HostDrain, start);
        }
        if !self.pending_resource_drains.is_empty() {
            let start = self.profile_start();
            for (handle, scope) in self.take_resource_drains() {
                reactor.drain_resources(handle, scope);
            }
            self.profile_finish(Phase::ResourceDrain, start);
        }
        Ok(())
    }
}
