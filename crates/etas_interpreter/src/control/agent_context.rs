use crate::{eval::limit::ScopedPolicy, value::CheckedExecutionProgram};

/// Engine-owned invocation context, never reconstructed from protocol records.
#[derive(Clone, Debug)]
pub struct AgentRequestContext {
    pub(crate) program: CheckedExecutionProgram,
    pub(crate) method: etas_hir::SymbolId,
    pub(crate) request: etas_host::HostRequestId,
    pub(crate) selected_model: Option<etas_host::ModelName>,
    pub(crate) timeout_millis: Option<u64>,
    pub(crate) policy: ScopedPolicy,
}

#[derive(Clone, Debug)]
pub struct AgentExecutionState {
    pub(crate) request: Option<Box<AgentRequestContext>>,
    pub(crate) policy: ScopedPolicy,
}
