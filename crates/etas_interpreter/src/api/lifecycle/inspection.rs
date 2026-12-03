use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

/// Point-in-time view of the coordinator. IDs are local to the running invocation.
#[derive(Debug, Serialize)]
pub struct SchedulerSnapshot {
    pub root: Option<SchedulerTaskState>,
    /// Current queue order, before dispatch policy and concurrency admission.
    pub ready_queue: Vec<u64>,
    pub tasks: Vec<SchedulerTask>,
    pub channels: Vec<SchedulerChannel>,
    pub host_operations: Vec<SchedulerHostOperation>,
}

#[derive(Debug, Serialize)]
pub struct SchedulerChannel {
    pub id: u64,
    pub scope: u64,
    pub capacity: usize,
    pub queued: usize,
    pub closed: bool,
    pub waiting_reader: Option<u64>,
    pub blocked_senders: usize,
}

#[derive(Debug, Serialize)]
pub struct SchedulerTask {
    pub id: u64,
    pub scope: u64,
    #[serde(flatten)]
    pub state: SchedulerTaskState,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SchedulerTaskState {
    Ready,
    Running,
    Waiting { reason: SchedulerWait },
    Settling,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case")]
pub enum SchedulerWait {
    AgentAdmission(u64),
    Agent(u64),
    Task(u64),
    Scope(u64),
    Channel {
        id: u64,
        receive: bool,
        queued: usize,
        capacity: usize,
    },
    Completion(u64),
    Transfer(u64),
    Host(u64),
    HostDrain,
    ResourceChildren,
    Cpu(u64),
    Resource(u64),
    Handler(u32),
    HandlerOwner(u64),
}

#[derive(Debug, Serialize)]
pub struct SchedulerHostOperation {
    pub id: u64,
    /// None denotes the root.
    pub task: Option<u64>,
    pub kind: &'static str,
}

pub(crate) type SnapshotRequest = oneshot::Sender<SchedulerSnapshot>;
pub(crate) type SnapshotInbox = mpsc::Receiver<SnapshotRequest>;

/// A run without an observer must still park until real work is available.
pub(crate) async fn next_request(inbox: &mut Option<SnapshotInbox>) -> SnapshotRequest {
    if let Some(rx) = inbox
        && let Some(request) = rx.recv().await
    {
        return request;
    }
    std::future::pending().await
}
