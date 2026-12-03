use etas_host::{
    HostError,
    execution::{CancellationReason, ExecutionScope, ScopeState, StopWait, TerminationReport},
};

/// Observation does not drive execution. The embedding caller owns the run future.
#[derive(Clone, Debug)]
pub struct RunControl {
    scope: ExecutionScope,
    inspection: tokio::sync::mpsc::Sender<super::inspection::SnapshotRequest>,
}

impl RunControl {
    pub(crate) fn new(
        scope: ExecutionScope,
        inspection: tokio::sync::mpsc::Sender<super::inspection::SnapshotRequest>,
    ) -> Self {
        Self { scope, inspection }
    }
    /// Query the next scheduler safe point, waking an idle coordinator if needed.
    /// Returns None when execution finishes or the owning invocation is dropped.
    pub async fn scheduler_snapshot(&self) -> Option<super::inspection::SchedulerSnapshot> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.inspection.send(reply).await.ok()?;
        response.await.ok()
    }

    pub fn status(&self) -> Result<ScopeState, HostError> {
        self.scope.state()
    }
    pub fn stop(&self, reason: CancellationReason) -> Result<(), HostError> {
        self.scope.cancel_source().stop(reason)
    }
    pub fn pending(&self) -> Result<etas_host::execution::PendingWork, HostError> {
        self.scope.pending()
    }
    pub async fn join(&self) -> Result<TerminationReport, HostError> {
        self.scope.join().await
    }
    pub async fn wait_stopped(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<StopWait, HostError> {
        self.scope.wait_stopped(deadline).await
    }
}
