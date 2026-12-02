use crate::api::WorkflowEvent;
use std::sync::Arc;

/// Per-task CPU boundary costs, excluded from durable workflow events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuTaskTimings {
    pub input_freeze: std::time::Duration,
    pub program_prepare: std::time::Duration,
    pub queue_wait: std::time::Duration,
    pub input_thaw: std::time::Duration,
    pub bootstrap: std::time::Duration,
    pub execution: std::time::Duration,
    pub output_freeze: std::time::Duration,
    pub output_thaw: std::time::Duration,
    pub return_wait: std::time::Duration,
}

/// Process-local evidence for profiling. This data is never part of replay or
/// checkpoint workflow events.
#[derive(Clone, Debug)]
pub struct CpuTaskTelemetry {
    pub job: u64,
    pub worker: crate::orchestration::CpuWorkerId,
    pub dispatch_sequence: u64,
    pub completion_sequence: u64,
    pub thread: Option<std::thread::ThreadId>,
    pub elapsed: std::time::Duration,
    pub consumed_steps: u64,
    pub timings: CpuTaskTimings,
}

/// Receives each event in execution order. Observers must not re-enter the interpreter.
/// A streaming observer can take responsibility for retention instead of also
/// accumulating the same history in the final run result.
pub trait RunEventObserver: std::fmt::Debug + Send + Sync {
    fn retain_in_result(&self) -> bool {
        true
    }
    /// Called once when the entry plan is available, before evaluation starts.
    fn plan_ready(&self, _plan: &crate::api::InterpreterPlan) -> Result<(), String> {
        Ok(())
    }
    fn observe(&self, event: &WorkflowEvent);
    fn observe_cpu(&self, _telemetry: &CpuTaskTelemetry) {}
}

pub(crate) struct EventLog {
    events: Vec<WorkflowEvent>,
    count: usize,
    retain: bool,
    observer: Option<Arc<dyn RunEventObserver>>,
}

impl EventLog {
    pub(crate) fn new(observer: Option<Arc<dyn RunEventObserver>>) -> Self {
        Self {
            events: Vec::new(),
            count: 0,
            retain: observer
                .as_ref()
                .is_none_or(|observer| observer.retain_in_result()),
            observer,
        }
    }
    pub(crate) fn push(&mut self, event: WorkflowEvent) {
        if let Some(observer) = &self.observer {
            observer.observe(&event);
        }
        self.count += 1;
        if self.retain {
            self.events.push(event);
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.count
    }
    pub(crate) fn cpu_telemetry(&self, telemetry: &CpuTaskTelemetry) {
        if let Some(observer) = &self.observer {
            observer.observe_cpu(telemetry);
        }
    }
    pub(crate) fn into_events(self) -> Vec<WorkflowEvent> {
        self.events
    }
}
