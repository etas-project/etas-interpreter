use etas_host::{HostRequestId, StorageOperationRef};

use crate::{
    api::{ExecutionLimits, HostExecutionContext, ModelExecutionPolicy},
    orchestration::{
        ActiveHandlerRecord, InterpreterCheckpoint, ResourceVersionRecord, RetryAttemptRecord,
        StorageWriteRecord,
    },
};

#[cfg(test)]
mod tests;

/// One invocation owns this state. Program/revision evaluation scopes borrow it;
/// changing checked code must not create fresh fuel, grants, IDs, or ledgers.
pub(crate) struct EvalRunState {
    pub(crate) shared: EvalSharedState,
    pub(crate) root_task: TaskLocalState,
    pub(crate) scheduler: crate::driver::scheduler::TaskScheduler,
}

/// State shared by every task in one invocation.
pub(crate) struct EvalSharedState {
    pub(crate) ui: Option<etas_host::ui::Service>,
    pub(crate) inspection: Option<crate::api::lifecycle::inspection::SnapshotInbox>,
    pub(crate) pty_recording: Option<crate::api::PtyRecording>,
    /// Resumed runs always retain and verify their clock receipts.
    pub(crate) retain_clock_receipts: bool,
    pub(crate) replay_keys: super::replay::RunReplayKeys,
    pub(super) consumed_approvals: Vec<HostRequestId>,
    pub storage_limits: etas_host::StorageLimits,
    pub(crate) locked_model: Option<etas_host::ModelName>,
    pub execution_limits: ExecutionLimits,
    // Shared budgets report the invocation site, independent of which task
    // happens to observe exhaustion first.
    pub(crate) limit_span: etas_core::Span,
    pub(crate) cpu_executor: std::sync::Arc<dyn crate::driver::cpu::CpuExecutor>,
    pub(crate) cpu_min_work: u64,
    pub(crate) cpu_programs: std::collections::HashMap<
        (usize, etas_hir::HirItemId),
        std::sync::Arc<crate::driver::cpu::PreparedCpuProgram>,
    >,
    pub(crate) cpu_jobs: std::collections::BTreeMap<crate::driver::cpu::CpuJobId, CpuJobRecord>,
    pub(super) constant_tables: super::const_expr::ConstantTables,
    pub(super) library_targets: std::cell::RefCell<crate::plan::LibraryTargets>,
    pub(super) map_indexes: super::array_storage::MapIndexes,
    pub(super) schema_fingerprints: super::source_memory::SchemaFingerprints,
    pub(crate) next_cpu_dispatch: u64,
    pub(crate) next_cpu_completion: u64,
    pub current_session: Option<String>,
    pub diagnostics: Vec<etas_core::Diagnostic>,
    pub events: crate::api::lifecycle::EventLog,
    pub checkpoints: Vec<InterpreterCheckpoint>,
    pub(super) next_step: u32,
    pub(super) next_checkpoint: u32,
    pub(super) next_retry: u32,
    pub(super) next_handler_scope: u32,
    pub(super) next_host_request: u32,
    pub(super) next_message: u32,
    pub(super) safe_points: super::safe_point::ExecutionSafePointScheduler,
    pub(super) host_trace_digest_key: Result<etas_host::HostTraceDigestKey, etas_host::HostError>,
    pub(super) completed_host_boundaries: super::boundary_ledger::ReplayLedger,
    pub(super) resource_versions: Vec<ResourceVersionRecord>,
    pub(crate) storage_identity: Result<etas_host::StorageOperationKey, etas_host::HostError>,
    pub(crate) storage_writes: Vec<StorageWriteRecord>,
    pub(crate) storage_operations: std::collections::BTreeMap<u32, StorageOperationRef>,
}

pub(crate) struct CpuJobRecord {
    pub(crate) task: crate::driver::scheduler::TaskHandle,
    pub(crate) cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Native backstop when admission succeeds but no guest cleanup can run
/// (e.g. cancellation between completion and delivery to the scope).
pub(crate) struct UiOwner {
    pub(super) service: etas_host::ui::Service,
    pub(super) owner: u64,
    pub(super) admitted: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Drop for UiOwner {
    fn drop(&mut self) {
        if self.admitted.get() {
            self.service.close_owner(self.owner);
        }
    }
}

/// Execution stacks owned by one cooperatively scheduled task.
pub(crate) struct TaskLocalState {
    pub(crate) ui_owner: Option<UiOwner>,
    // Authority is inherited at task creation; later approvals stay local.
    // ExecutionBudget::clone retains the same live accounting state.
    pub(crate) approvals: super::request_context::ApprovalLedger,
    pub(crate) agent_request_root: Option<crate::driver::scheduler::TaskIdentity>,
    pub(crate) borrowed_host_contexts:
        Vec<std::rc::Weak<super::request_context::BorrowedAgentHostContext>>,
    pub(crate) host_context: HostExecutionContext,
    pub(crate) authority_constraints: Vec<etas_host::AuthorityContext>,
    pub(crate) model_restrictions: Vec<super::model_restrictions::AgentModelRestrictions>,
    pub(crate) agent_turn: Option<crate::driver::scheduler::AgentTurn>,
    pub(crate) agent_binding: Option<crate::value::AgentReference>,
    pub(crate) agent_initializations: Vec<std::rc::Weak<crate::control::AgentInitialization>>,
    pub(crate) record_constructions: Vec<std::rc::Weak<crate::control::RecordConstruction>>,
    pub(crate) borrowed_record_contexts: Vec<std::rc::Weak<crate::control::RecordContext>>,
    pub(crate) inherited_record_constructions:
        Vec<std::rc::Weak<crate::control::RecordConstruction>>,
    pub(crate) agent_initialization_owner: Option<std::rc::Rc<crate::control::AgentLifetime>>,
    pub(crate) receiver_updates: crate::control::ReceiverAccessSet,
    pub(crate) identity: crate::driver::scheduler::TaskIdentity,
    pub(crate) logical_identity: crate::driver::scheduler::TaskIdentity,
    pub(crate) parent: Option<crate::driver::scheduler::TaskIdentity>,
    pub(crate) task_scope: crate::driver::scheduler::TaskScopeId,
    pub(crate) execution: etas_host::execution::ExecutionScope,
    pub(crate) resource_owner: Option<(
        crate::driver::scheduler::TaskHandle,
        etas_host::execution::ExecutionScope,
    )>,
    pub(crate) cancellation: Result<etas_host::execution::CancelSignal, etas_host::HostError>,
    pub(crate) model_policy: super::limit::ScopedPolicy,
    pub(crate) host_operations: std::rc::Rc<crate::driver::scheduler::HostOperations>,
    pub(crate) agent_context: Option<Box<crate::control::AgentRequestContext>>,
    pub(super) retry_stack: Vec<RetryAttemptRecord>,
    pub(super) handler_stack: Vec<ActiveHandlerRecord>,
    pub(crate) inherited_handlers: usize,
    /// Live residual monitor bookkeeping for this task's program scopes.
    pub(crate) residual: crate::eval::residual::ResidualRunState,
}

impl TaskLocalState {
    pub(crate) fn restore_handler_arms(
        &mut self,
        scope_id: crate::orchestration::HandlerScopeId,
        handlers: Vec<crate::orchestration::ActiveHandlerArmRecord>,
    ) -> Result<(), String> {
        let scope = self
            .handler_stack
            .iter_mut()
            .rev()
            .find(|scope| scope.id == scope_id)
            .ok_or("resumed handler is outside its scope")?;
        scope.handled_actions = handlers
            .iter()
            .map(|arm| format!("{}.{}", arm.effect_segments.join("."), arm.action))
            .collect();
        scope.handlers = handlers;
        Ok(())
    }

    pub(crate) fn inherited_handler_records(&self) -> &[ActiveHandlerRecord] {
        &self.handler_stack[..self.inherited_handlers]
    }
    pub(crate) fn has_owned_handler(&self, id: crate::orchestration::HandlerScopeId) -> bool {
        self.handler_stack[self.inherited_handlers..]
            .iter()
            .any(|record| record.id == id)
    }

    pub(crate) fn owns_inherited_handler(&self, handlers: &[ActiveHandlerRecord]) -> bool {
        self.handler_stack[self.inherited_handlers..]
            .iter()
            .any(|own| handlers.iter().any(|handler| handler.id == own.id))
    }
    pub(crate) fn dynamic_depths(&self) -> (usize, usize) {
        (self.handler_stack.len(), self.retry_stack.len())
    }
    pub(crate) fn root(
        task_scope: crate::driver::scheduler::TaskScopeId,
        execution: etas_host::execution::ExecutionScope,
        model_policy: ModelExecutionPolicy,
        host_context: HostExecutionContext,
    ) -> Self {
        Self {
            approvals: std::rc::Rc::new(std::cell::RefCell::new(
                host_context.authority.approvals.clone(),
            )),
            agent_request_root: None,
            borrowed_host_contexts: Vec::new(),
            host_context,
            authority_constraints: Vec::new(),
            model_restrictions: Vec::new(),
            agent_turn: None,
            agent_binding: None,
            agent_initializations: Vec::new(),
            record_constructions: Vec::new(),
            borrowed_record_contexts: Vec::new(),
            inherited_record_constructions: Vec::new(),
            ui_owner: None,
            agent_initialization_owner: None,
            identity: crate::driver::scheduler::TaskIdentity::Root,
            logical_identity: crate::driver::scheduler::TaskIdentity::Root,
            parent: None,
            task_scope,
            cancellation: execution.signal(),
            execution,
            resource_owner: None,
            model_policy: super::limit::ScopedPolicy {
                model_stage: model_policy,
                concurrency: None,
            },
            host_operations: Default::default(),
            receiver_updates: Default::default(),
            agent_context: None,
            retry_stack: Vec::new(),
            handler_stack: Vec::new(),
            inherited_handlers: 0,
            residual: Default::default(),
        }
    }

    /// Fork task-local dynamic state while keeping authority and budgets under
    /// the existing host execution tree. The child owns its stacks after this
    /// point; later handler/retry mutations cannot leak into its parent.
    pub(crate) fn child_in_scope(
        &self,
        task_scope: crate::driver::scheduler::TaskScopeId,
        identity: crate::driver::scheduler::TaskId,
    ) -> Result<Self, etas_host::HostError> {
        let execution = self.host_execution().child()?;
        execution.claim_body()?;
        let host_context = self.host_context();
        Ok(Self {
            approvals: std::rc::Rc::new(std::cell::RefCell::new(
                host_context.authority.approvals.clone(),
            )),
            agent_request_root: self.agent_request_root(),
            borrowed_host_contexts: Vec::new(),
            host_context,
            authority_constraints: self.authority_constraints(),
            model_restrictions: self.model_restrictions(),
            agent_turn: None,
            agent_binding: None,
            agent_initializations: Vec::new(),
            record_constructions: Vec::new(),
            borrowed_record_contexts: Vec::new(),
            inherited_record_constructions: self
                .pending_record_constructions()
                .iter()
                .map(std::rc::Rc::downgrade)
                .collect(),
            ui_owner: None,
            agent_initialization_owner: self.agent_initialization_owner(),
            identity: crate::driver::scheduler::TaskIdentity::Scheduled(identity),
            logical_identity: crate::driver::scheduler::TaskIdentity::Scheduled(identity),
            parent: Some(self.host_task_identity()),
            task_scope,
            cancellation: execution.signal(),
            execution,
            resource_owner: self.host_resource_owner(),
            model_policy: self.model_policy.clone(),
            host_operations: Default::default(),
            receiver_updates: Default::default(),
            agent_context: self.agent_context.clone(),
            retry_stack: self.retry_stack.clone(),
            handler_stack: self.handler_stack.clone(),
            inherited_handlers: self.handler_stack.len(),
            residual: Default::default(),
        })
    }
}

impl std::ops::Deref for EvalRunState {
    type Target = EvalSharedState;

    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

impl std::ops::DerefMut for EvalRunState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.shared
    }
}

impl EvalSharedState {
    #[cfg(test)]
    pub(crate) fn consumed_steps(&self) -> u64 {
        self.safe_points.consumed_steps()
    }
}

impl EvalRunState {
    pub(super) fn from_input(input: super::EvalRunStateInput) -> Self {
        let limits = input.storage_limits;
        let receipt_retention = limits.max_receipt_retention_seconds;
        let locked_model = input
            .model_policy
            .model_locked
            .then(|| input.model_policy.model.clone());
        let root_scope = crate::driver::scheduler::TaskScopeId(0);
        let root_task = TaskLocalState::root(
            root_scope,
            input.execution,
            input.model_policy,
            input.host_context,
        );
        let mut events = crate::api::lifecycle::EventLog::new(input.event_observer);
        let executor = match input.runtime {
            Some(runtime) => Ok(runtime.executor(input.cpu_threads)),
            None => crate::driver::cpu::new_executor(input.cpu_threads),
        };
        let cpu_executor = match executor {
            Ok(executor) => executor,
            Err(error) => {
                events.push(crate::orchestration::WorkflowEvent::CpuExecutorFallback {
                    task: None,
                    message: error.to_string(),
                });
                std::sync::Arc::new(crate::driver::cpu::InlineCpuExecutor::new())
            }
        };
        let shared = EvalSharedState {
            ui: None,
            inspection: None,
            replay_keys: input.replay_keys,
            pty_recording: None,
            consumed_approvals: Vec::new(),
            storage_limits: limits,
            locked_model,
            execution_limits: input.execution_limits,
            limit_span: input.limit_span,
            cpu_executor,
            cpu_min_work: input.cpu_min_work,
            cpu_programs: Default::default(),
            cpu_jobs: Default::default(),
            constant_tables: Default::default(),
            library_targets: Default::default(),
            map_indexes: Default::default(),
            schema_fingerprints: Default::default(),
            next_cpu_dispatch: 0,
            next_cpu_completion: 0,
            current_session: input.current_session,
            diagnostics: Vec::new(),
            events,
            checkpoints: Vec::new(),
            next_step: 0,
            next_checkpoint: 0,
            next_retry: 0,
            next_handler_scope: 0,
            next_host_request: 0,
            next_message: 0,
            safe_points: super::safe_point::ExecutionSafePointScheduler::new(input.consumed_steps),
            host_trace_digest_key: etas_host::HostTraceDigestKey::generate(),
            retain_clock_receipts: true,
            completed_host_boundaries: Default::default(),
            resource_versions: Vec::new(),
            storage_identity: etas_host::StorageOperationKey::new(std::time::Duration::from_secs(
                receipt_retention,
            )),
            storage_writes: Vec::new(),
            storage_operations: Default::default(),
        };
        let scheduler = crate::driver::scheduler::TaskScheduler::new(
            root_scope,
            std::num::NonZeroUsize::new(crate::driver::scheduler::MAX_CONCURRENCY)
                .expect("scheduler ceiling is non-zero"),
        );
        Self {
            shared,
            root_task,
            scheduler,
        }
    }
}

impl EvalSharedState {
    pub(super) fn next_request_id(&mut self) -> HostRequestId {
        let id = HostRequestId(self.next_host_request);
        self.next_host_request += 1;
        id
    }
}
