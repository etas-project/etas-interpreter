use etas_core::Span;
use etas_hir::{
    HirArg, HirBlockId, HirElseBranch, HirExprId, HirItemId, HirMatchArm, HirPatId, HirRangeBounds,
    HirTypeId, ResolvedActionRef, ScopeId, SymbolId,
};
use etas_types::TypeId;

use super::{
    CallTargetSnapshotChildren, CallTargetSnapshotLink, ContinuationSnapshotLink,
    ScopedCallableMetadata, SnapshotBox, SnapshotChildren,
};
use crate::api::ExecutionLimits;
use crate::value::{
    HostJsonSupportValue, InterpValue, MemorySelectionKind, MessageRoleValue, ModelResponseValue,
    PromptValue, ProvenanceValue, RangeBounds,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CheckpointId(pub u32);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct RetryAttemptId(pub u32);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct HandlerScopeId(pub u32);

#[derive(Clone, Debug)]
pub struct InterpreterCheckpoint {
    pub(crate) agent_context: Option<Box<AgentRequestContextSnapshot>>,
    pub(crate) tasks: Option<Box<super::TaskSchedulerSnapshot>>,
    pub replay_key_id: etas_host::replay::ReplayKeyId,
    /// Session-local immutable code pins. The codec never serializes these owners.
    pub(crate) retained_code: Option<std::sync::Arc<crate::api::code::CheckpointCodePins>>,
    pub id: CheckpointId,
    pub label: Option<String>,
    pub compilation: CheckpointCompilationIdentity,
    pub code_revision: Option<CheckpointCodeRevision>,
    pub entry_item: HirItemId,
    pub(crate) args: Vec<ValueSnapshot>,
    pub machine: MachineSnapshot,
    pub(crate) model_policy: ModelExecutionPolicySnapshot,
    pub handlers: HandlerSnapshot,
    pub retry_state: RetrySnapshot,
    pub trace: TraceSnapshot,
    pub execution_progress: ExecutionProgressSnapshot,
    pub host_state: CheckpointHostState,
    pub storage: StorageSnapshot,
    pub current_session: Option<String>,
    pub resource_versions: ResourceVersionSnapshot,
    pub completed_host_boundaries: HostBoundaryLedger,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageSnapshot {
    pub identity: etas_host::StorageOperationKey,
    pub operations: std::collections::BTreeMap<u32, etas_host::StorageOperationRef>,
    pub writes: Vec<StorageWriteRecord>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageWriteRecord {
    pub request: u32,
    pub evidence: etas_host::StorageWriteEvidence,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointHostState {
    pub trace: etas_host::TraceContext,
    pub budget: CheckpointBudgetSnapshot,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointBudgetSnapshot {
    pub limits: etas_host::Budget,
    pub state: etas_host::ExecutionBudgetSnapshot,
}

impl CheckpointBudgetSnapshot {
    pub fn capture(budget: &etas_host::ExecutionBudget) -> Result<Self, etas_host::HostError> {
        Ok(Self {
            limits: budget.limits().clone(),
            state: budget.snapshot()?,
        })
    }

    pub fn restore(&self) -> Result<etas_host::ExecutionBudget, etas_host::HostError> {
        etas_host::ExecutionBudget::restore(self.limits.clone(), self.state.clone())
    }

    pub fn resume_under(
        &self,
        invocation: &etas_host::ExecutionBudget,
    ) -> Result<etas_host::ExecutionBudget, etas_host::HostError> {
        self.restore()?.resume_under(invocation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionProgressSnapshot {
    pub consumed_steps: u64,
    pub original_limits: ExecutionLimits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointCompilationIdentity {
    pub schema_version: String,
    pub compiler_version: String,
    pub project_fingerprint: String,
    pub checked_hir_fingerprint: String,
    pub dependency_metadata_fingerprints: Vec<(String, String)>,
    pub entry_semantic_identity: String,
}

#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, etas_core::RetainedSize,
)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAgentReference {
    pub revision: CheckpointCodeRevision,
    pub callable: etas_code::CallableId,
    pub frozen_agent: Option<HirItemId>,
}

impl CheckpointAgentReference {
    pub(crate) fn retained_bytes(&self) -> u64 {
        etas_core::memory::MemoryFootprint::of(self).estimated_bytes()
    }

    pub(crate) fn validate_resources(
        &self,
        limits: &etas_host::StorageLimits,
    ) -> Result<(), String> {
        if self.retained_bytes() > limits.max_value_bytes as u64 {
            return Err("checkpoint agent reference exceeds byte budget".into());
        }
        Ok(())
    }
}

/// Pins the semantic revision in addition to the checked program's local IDs.
/// This data is not a compiler lease and cannot prepare executable code.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, etas_core::RetainedSize,
)]
#[serde(deny_unknown_fields)]
pub struct CheckpointCodeRevision {
    pub target: etas_code::DefinitionKey,
    pub revision_key: etas_code::RevisionKey,
    pub revision: etas_code::RevisionInputs,
    pub snapshot_fingerprint: etas_code::CodeFingerprint,
}

impl CheckpointCodeRevision {
    pub(crate) fn for_revision(revision: &crate::api::code::RuntimeCodeRevision) -> Self {
        Self {
            target: revision.identity().clone(),
            revision_key: revision.revision().key(),
            revision: revision.revision().inputs().clone(),
            snapshot_fingerprint: revision.snapshot_fingerprint(),
        }
    }
    pub(crate) fn validate(&self) -> Result<(), String> {
        if etas_code::RevisionKey::from_inputs(&self.revision) != self.revision_key {
            return Err("checkpoint code revision key differs from its inputs".into());
        }
        let valid_target = match self.target.kind() {
            etas_code::DefinitionKind::Agent => {
                self.revision.definition.as_method().is_some_and(|method| {
                    method.implementation().subject() == &self.target
                        && method.name() == "run"
                        && method.implementation().selected_spec().is_none()
                })
            }
            etas_code::DefinitionKind::Flow => {
                self.revision.definition.as_declaration() == Some(&self.target)
            }
            _ => false,
        };
        if !valid_target {
            return Err(
                "checkpoint code revision does not identify its agent entry or ordinary flow"
                    .into(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct MachineSnapshot {
    pub(crate) auxiliary: Vec<super::AuxiliaryContinuationSnapshot>,
    pub(crate) input: Option<Box<super::MachineInputSnapshot>>,
    pub(crate) frames: Vec<MachineFrameSnapshot>,
    pub(crate) program_owners: FrameProgramOwners,
    pub(crate) suspended_programs: Vec<super::SuspendedExecutionSnapshot>,
    /// Live residual monitor state referenced by frames and continuations.
    pub(crate) residual: super::ResidualMachineSnapshot,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum FrameProgramOwners {
    #[default]
    Root,
    Scoped(Vec<usize>),
}

impl MachineSnapshot {
    pub(crate) fn capture(frames: Vec<MachineFrameSnapshot>) -> Self {
        if !frames
            .iter()
            .any(|frame| matches!(frame, MachineFrameSnapshot::ProgramReturn(_)))
        {
            return Self {
                auxiliary: Vec::new(),
                input: None,
                frames,
                program_owners: FrameProgramOwners::Root,
                suspended_programs: Vec::new(),
                residual: Default::default(),
            };
        }
        let mut owner = 0;
        let program_owners = frames
            .iter()
            .map(|frame| {
                let current = owner;
                if matches!(frame, MachineFrameSnapshot::ProgramReturn(_)) {
                    owner += 1;
                }
                current
            })
            .collect();
        Self {
            auxiliary: Vec::new(),
            input: None,
            frames,
            program_owners: FrameProgramOwners::Scoped(program_owners),
            suspended_programs: Vec::new(),
            residual: Default::default(),
        }
    }

    pub(crate) fn program_owner(&self, index: usize) -> usize {
        match &self.program_owners {
            FrameProgramOwners::Root => 0,
            FrameProgramOwners::Scoped(owners) => owners[index],
        }
    }

    pub(crate) fn validate_program_owners(&self) -> Result<(), String> {
        if let FrameProgramOwners::Scoped(owners) = &self.program_owners
            && self.frames.len() != owners.len()
        {
            return Err("checkpoint frame program ownership table has a different length".into());
        }
        let mut owner = 0;
        for (index, frame) in self.frames.iter().enumerate() {
            if self.program_owner(index) != owner {
                return Err(
                    "checkpoint frame program owner does not match its active boundary".into(),
                );
            }
            if matches!(frame, MachineFrameSnapshot::ProgramReturn(_)) {
                owner += 1;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CallTargetSnapshot {
    Scoped {
        metadata: Box<ScopedCallableMetadata>,
        target: CallTargetSnapshotLink,
    },
    FlowItem(HirItemId),
    AgentItem(HirItemId),
    AgentRevision(Box<CheckpointAgentReference>),
    ToolItem(HirItemId),
    Lambda {
        expr: etas_hir::HirExprId,
        captured: LocalsSnapshot,
    },
    BoundMethod {
        target: CallTargetSnapshotLink,
        receiver: SnapshotBox,
        slot: u32,
    },
    EnumVariant(SymbolId),
    DerivedResponseDecoder(etas_types::TypeId),
    NominalConstructor(etas_types::TypeId),
    PureIntrinsic {
        intrinsic: etas_std::StdIntrinsicId,
        parameter_types: Vec<etas_types::TypeId>,
        result_type: etas_types::TypeId,
    },
    StdIntrinsic {
        origin: HirExprId,
        substitutions: Vec<crate::intrinsic::dispatch::IntrinsicSubstitutionStep>,
        intrinsic: etas_std::StdIntrinsicId,
        dispatch: etas_std::IntrinsicDispatch,
        parameter_types: Vec<etas_types::TypeId>,
        result_type: etas_types::TypeId,
    },
    Specialized {
        target: CallTargetSnapshotLink,
        type_bindings: Vec<(String, etas_types::TypeId)>,
        type_parameter_bindings: Vec<(etas_types::TypeId, etas_types::TypeId)>,
        effect_row_bindings: Vec<(String, etas_types::EffectRowRef)>,
    },
    Limited {
        target: CallTargetSnapshotLink,
        limits: Vec<crate::eval::limit::RuntimeLimit>,
    },
    Composed(CallTargetSnapshotChildren),
}

#[derive(Clone, Debug)]
pub(crate) struct LocalsSnapshot {
    pub(crate) reference: bool,
    pub(crate) shared_bindings: Vec<crate::control::BindingIdentity>,
    pub(crate) parent: Option<std::rc::Rc<LocalsSnapshot>>,
    pub(crate) handler_activations: Vec<super::HandlerActivationSnapshot>,
    pub(crate) id: u64,
    /// Identity of this invocation's scope, not reusable authorization.
    pub(crate) residual_invocation: Option<std::num::NonZeroU64>,
    // Owned checkpoint data, never a live Frame backing. Sharing only avoids
    // copying an already captured definition during validation and restoration.
    pub(crate) locals: std::rc::Rc<Vec<(SymbolId, ValueSnapshot)>>,
    pub(crate) type_bindings: Vec<(String, etas_types::TypeId)>,
    pub(crate) type_parameter_bindings: Vec<(etas_types::TypeId, etas_types::TypeId)>,
    pub(crate) effect_row_bindings: Vec<(String, etas_types::EffectRowRef)>,
}

impl LocalsSnapshot {
    pub(crate) fn reference(id: u64) -> Self {
        Self {
            reference: true,
            id,
            shared_bindings: Vec::new(),
            parent: None,
            handler_activations: Vec::new(),
            residual_invocation: None,
            locals: std::rc::Rc::new(Vec::new()),
            type_bindings: Vec::new(),
            type_parameter_bindings: Vec::new(),
            effect_row_bindings: Vec::new(),
        }
    }

    pub(crate) fn validate_reference(&self) -> Result<(), String> {
        if self.id == 0
            || !self.locals.is_empty()
            || !self.shared_bindings.is_empty()
            || self.parent.is_some()
            || !self.handler_activations.is_empty()
            || self.residual_invocation.is_some()
            || !self.type_bindings.is_empty()
            || !self.type_parameter_bindings.is_empty()
            || !self.effect_row_bindings.is_empty()
        {
            return Err(
                "captured frame reference contains an invalid identity or definition".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn into_unique_values(mut self) -> Option<Vec<(SymbolId, ValueSnapshot)>> {
        std::rc::Rc::get_mut(&mut self.locals).map(std::mem::take)
    }
    /// Descriptive bindings; frame validation rechecks their request proof.
    pub(crate) fn bindings_at(
        &self,
        hir: &etas_hir::HirRevision,
        dispatch: &crate::plan::IntrinsicDispatchTable,
        owner: etas_hir::HirOwner,
    ) -> crate::control::GenericBindings {
        let base = self.generic_bindings();
        if crate::control::handler_activation::parametric_continuation_call(dispatch, owner) {
            return base;
        }
        let Some(arm) = crate::control::handler_activation::enclosing_handler(hir, owner) else {
            return base;
        };
        self.handler_activations
            .iter()
            .find(|activation| activation.arm == arm)
            .map_or(base, |activation| activation.bindings())
    }
    pub(crate) fn generic_bindings(&self) -> crate::control::GenericBindings {
        crate::control::GenericBindings {
            types: self.type_bindings.iter().cloned().collect(),
            parameters: self.type_parameter_bindings.iter().copied().collect(),
            rows: self.effect_row_bindings.iter().cloned().collect(),
        }
    }
}

impl Drop for LocalsSnapshot {
    fn drop(&mut self) {
        let mut next = self.parent.take();
        while let Some(mut parent) = next {
            next = std::rc::Rc::get_mut(&mut parent).and_then(|frame| frame.parent.take());
        }
        if let Some(values) = std::rc::Rc::get_mut(&mut self.locals) {
            for (_, value) in std::mem::take(values) {
                super::snapshot_storage::SnapshotChild::release(value);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ValueSnapshot {
    ClockDomain {
        ty: TypeId,
        domain: String,
    },
    ScopedHandler {
        metadata: Box<crate::value::ScopedHandlerMetadata>,
        value: SnapshotBox,
    },
    TaskRuntime(TaskValueSnapshot),
    Existential {
        header: crate::value::ExistentialHeader,
        value: SnapshotBox,
    },
    MemoryWriteIntent(Box<crate::value::MemoryWriteIntentValue>),
    Unit,
    Bool(bool),
    Number(crate::value::NumericValue),
    // Immutable backing is shared with runtime values; mutations use COW.
    String(crate::value::StringValue),
    TextSequence {
        source: crate::value::StringValue,
        plan: etas_builtin::text::iteration::TextSequencePlan,
        item_type: TypeId,
    },
    Bytes(crate::value::BytesValue),
    Json(HostJsonSupportValue),
    Nominal {
        ty: TypeId,
        value: SnapshotBox,
    },
    Trust {
        wrapper: etas_types::TrustWrapper,
        value: SnapshotBox,
    },
    Prompt(PromptValue),
    Schema(TypeId),
    CodeIdentity {
        ty: TypeId,
        identity: crate::value::CodeIdentitySnapshot,
    },
    Message(MessageSnapshot),
    Conversation(ConversationSnapshot),
    Provenance(ProvenanceValue),
    StdConstant(crate::value::StdConstantValue),
    ModelResponse(ModelResponseValue),
    Command {
        argv: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<etas_host::WorkspacePathRef>,
        stdin: Option<Vec<u8>>,
    },
    CommandResult {
        exit_code: i32,
        stdout: crate::value::BytesValue,
        stderr: crate::value::BytesValue,
    },
    Tuple(SnapshotChildren<ValueSnapshot>),
    Array(SnapshotChildren<ValueSnapshot>),
    List(SnapshotChildren<ValueSnapshot>),
    Slice(SnapshotChildren<ValueSnapshot>),
    Map(SnapshotChildren<(ValueSnapshot, ValueSnapshot)>),
    Set(SnapshotChildren<ValueSnapshot>),
    Deque(SnapshotChildren<ValueSnapshot>),
    Queue(SnapshotChildren<ValueSnapshot>),
    Stack(SnapshotChildren<ValueSnapshot>),
    PriorityQueue {
        entries: SnapshotChildren<(ValueSnapshot, ValueSnapshot)>,
        comparator: Option<SnapshotBox>,
    },
    OrderedMap {
        entries: SnapshotChildren<(ValueSnapshot, ValueSnapshot)>,
        comparator: Option<SnapshotBox>,
    },
    OrderedSet {
        values: SnapshotChildren<ValueSnapshot>,
        comparator: Option<SnapshotBox>,
    },
    Range {
        start: SnapshotBox,
        end: SnapshotBox,
        bounds: RangeBounds,
    },
    Record(SnapshotChildren<(String, ValueSnapshot)>),
    Variant {
        name: String,
        fields: SnapshotChildren<ValueSnapshot>,
    },
    OptionNone,
    OptionSome(SnapshotBox),
    Callable(CallTargetSnapshot),
    Handler {
        fact_expr: etas_hir::HirExprId,
        handlers: Vec<ActiveHandlerArmRecord>,
        captured: Option<LocalsSnapshot>,
    },
    ResourceHandle {
        name: String,
        stable_id: String,
        ty: TypeId,
    },
    WorkspacePath {
        region: String,
        relative: String,
    },
    MemoryStore {
        region_stable_id: String,
        path: Vec<String>,
        key_type: TypeId,
        value_type: TypeId,
    },
    MemorySelection {
        region_stable_id: String,
        path: Vec<String>,
        key_type: TypeId,
        value_type: TypeId,
        kind: MemorySelectionKind,
        predicate_type: Option<TypeId>,
        predicate: Option<SnapshotBox>,
        limit: Option<u32>,
    },
}

/// Coordinator handles have durable logical IDs, never a live execution owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TaskValueSnapshot {
    Task { owner: u64, task: u64 },
    Scheduler { owner: u64 },
    Continuation { owner: u64, continuation: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MessageSnapshot {
    pub(crate) id: String,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) role: MessageRoleValue,
    pub(crate) session: Option<String>,
    pub(crate) created_at: String,
    pub(crate) payload: SnapshotBox,
    pub(crate) provenance: Option<ProvenanceValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConversationSnapshot {
    pub(crate) protocol: Option<SnapshotBox>,
    pub(crate) selected_context: Option<crate::value::PublishedContextValue>,
    pub(crate) session: Option<String>,
    pub(crate) history_fence: Option<etas_host::session::SessionHistoryFence>,
    pub(crate) messages: Vec<MessageSnapshot>,
    pub(crate) cursor: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum LocalPlaceSegmentSnapshot {
    Field(String),
    Index(usize),
    MapKey(Box<ValueSnapshot>),
}

#[derive(Clone, Debug)]
pub(crate) enum LocalPlaceComponentSnapshot {
    Field(String),
    Index { base: HirExprId, index: HirExprId },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SliceExprEvalSnapshot {
    pub(crate) expr: HirExprId,
    pub(crate) base: HirExprId,
    pub(crate) start: HirExprId,
    pub(crate) end: HirExprId,
    pub(crate) bounds: HirRangeBounds,
    pub(crate) span: Span,
}

#[derive(Clone, Debug)]
pub(crate) struct ModelExecutionPolicySnapshot {
    pub(crate) task_concurrency: Option<std::num::NonZeroUsize>,
    pub(crate) provider: Option<etas_host::ModelProviderId>,
    pub(crate) provider_capabilities: Option<etas_host::ModelProviderCapabilities>,
    pub(crate) model: etas_host::ModelName,
    pub(crate) model_locked: bool,
    pub(crate) tools: Vec<etas_host::ToolSchema>,
    pub(crate) tool_choice: etas_host::ModelToolChoice,
    pub(crate) policy_ref: Option<etas_host::HostValue>,
    pub(crate) options: etas_host::ModelOptions,
    pub(crate) budget: Option<etas_host::Budget>,
    pub(crate) response_decode: ModelResponseDecodeSnapshot,
    pub(crate) max_tool_rounds: usize,
}

impl ModelExecutionPolicySnapshot {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self
            .options
            .temperature
            .is_some_and(|value| !value.is_finite())
        {
            return Err("checkpoint model temperature must be finite".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ModelResponseDecodeSnapshot {
    String,
    ModelResponse,
}

#[derive(Clone, Debug)]
pub(crate) enum ArgumentDestinationSnapshot {
    Call {
        target: Option<CallTargetSnapshot>,
    },
    Perform {
        action: ResolvedActionRef,
        type_args: Vec<HirTypeId>,
        source_args: std::sync::Arc<[HirArg]>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct DefaultArgumentsSnapshot {
    pub tool: Option<HirItemId>,
    pub expr: HirExprId,
    pub parameter_count: usize,
    pub slots: Vec<u32>,
    pub values: Vec<ValueSnapshot>,
    pub defaults: Vec<etas_types::DefaultArgument>,
    pub next_default: usize,
    pub destination: ArgumentDestinationSnapshot,
    pub span: Span,
    pub frame: LocalsSnapshot,
}

#[derive(Clone, Debug)]
pub(crate) enum ContinuationSnapshot {
    ModelTextNext {
        frame: Box<ModelRequestFrameSnapshot>,
        tail: Box<super::ModelTextTail>,
    },
    DefaultArguments(Box<DefaultArgumentsSnapshot>),
    CompleteRecordConstruction {
        id: u64,
        task: crate::driver::scheduler::TaskIdentity,
        owner: crate::driver::scheduler::TaskScopeId,
    },
    ToolInvocationStart(Box<ToolInvocationSnapshot>),
    ToolInvocationResult(Box<ToolInvocationSnapshot>),
    AgentControllerStep(Box<AgentControllerSnapshot>),
    AgentControllerTool(Box<AgentControllerSnapshot>),
    AgentExecutionState(Box<AgentExecutionStateSnapshot>),
    AgentExecutionScope {
        state: Box<AgentExecutionStateSnapshot>,
        inner: ContinuationSnapshotLink,
    },
    PackExistential {
        expr: HirExprId,
        frame: LocalsSnapshot,
    },
    DirectoryListReduction {
        call: CallTargetSnapshot,
        args: Vec<ValueSnapshot>,
        max_entries: usize,
        max_bytes: usize,
        span: Span,
    },
    FileReadReduction {
        call: CallTargetSnapshot,
        args: Vec<ValueSnapshot>,
        limit: usize,
        span: Span,
    },
    ProgramResume {
        id: u32,
    },
    TaskResume {
        id: u32,
    },
    /// A captured residual scope; index into the checkpoint's residual scopes.
    ResidualScope {
        scope: u32,
    },
    /// An action outcome correlation; index into the residual attempts.
    ResidualOutcome {
        attempt: u32,
    },
    StreamReadReduction {
        call: CallTargetSnapshot,
        args: Vec<ValueSnapshot>,
        limit: usize,
        deadline_unix_ms: Option<u64>,
        body: ValueSnapshot,
        span: Span,
    },
    /// Leave a lexical block after its final expression or suspended work completes.
    ScopeExit {
        block: HirBlockId,
        keep: Vec<SymbolId>,
        frame: LocalsSnapshot,
    },
    ContinueBlock {
        block: HirBlockId,
        next_stmt_index: usize,
        frame: LocalsSnapshot,
    },
    Bind {
        block: HirBlockId,
        next_stmt_index: usize,
        pat: HirPatId,
        span: Span,
        frame: LocalsSnapshot,
    },
    Assign {
        block: HirBlockId,
        next_stmt_index: usize,
        target: HirExprId,
        span: Span,
        frame: LocalsSnapshot,
    },
    AssignTargetIndex {
        block: HirBlockId,
        next_stmt_index: usize,
        root_symbol: SymbolId,
        segments: Vec<LocalPlaceSegmentSnapshot>,
        components: Vec<LocalPlaceComponentSnapshot>,
        next_component_index: usize,
        new_value: ValueSnapshot,
        span: Span,
        frame: LocalsSnapshot,
    },
    FieldReceiver {
        expr: HirExprId,
        field: String,
        span: Span,
        frame: LocalsSnapshot,
    },
    Unary {
        op: etas_hir::HirUnaryOp,
        span: Span,
    },
    BinaryLeft {
        op: etas_hir::HirBinaryOp,
        rhs: HirExprId,
        span: Span,
        frame: LocalsSnapshot,
    },
    BinaryRight {
        op: etas_hir::HirBinaryOp,
        left: ValueSnapshot,
        span: Span,
    },
    AggregateElement {
        expr: HirExprId,
        next_index: usize,
        values: Vec<ValueSnapshot>,
        frame: LocalsSnapshot,
    },
    ListConsHead {
        tail: HirExprId,
        span: Span,
        frame: LocalsSnapshot,
    },
    ListConsTail {
        head: ValueSnapshot,
        span: Span,
    },
    RangeStart {
        end: HirExprId,
        bounds: HirRangeBounds,
        frame: LocalsSnapshot,
    },
    RangeEnd {
        start: ValueSnapshot,
        bounds: HirRangeBounds,
    },
    RecordField {
        expr: HirExprId,
        nominal_type: Option<TypeId>,
        variant_symbol: Option<SymbolId>,
        next_index: usize,
        values: Vec<(String, ValueSnapshot)>,
        frame: LocalsSnapshot,
    },
    MapKey {
        expr: HirExprId,
        index: usize,
        values: Vec<(ValueSnapshot, ValueSnapshot)>,
        frame: LocalsSnapshot,
    },
    MapValue {
        expr: HirExprId,
        index: usize,
        key: ValueSnapshot,
        values: Vec<(ValueSnapshot, ValueSnapshot)>,
        frame: LocalsSnapshot,
    },
    IndexBase {
        expr: HirExprId,
        index: HirExprId,
        span: Span,
        frame: LocalsSnapshot,
    },
    IndexValue {
        expr: HirExprId,
        base: ValueSnapshot,
        span: Span,
        frame: LocalsSnapshot,
    },
    SliceBase {
        eval: SliceExprEvalSnapshot,
        frame: LocalsSnapshot,
    },
    SliceStart {
        eval: SliceExprEvalSnapshot,
        base: ValueSnapshot,
        frame: LocalsSnapshot,
    },
    SliceEnd {
        eval: SliceExprEvalSnapshot,
        base: ValueSnapshot,
        start: ValueSnapshot,
        frame: LocalsSnapshot,
    },
    MethodReceiver {
        expr: HirExprId,
        method: String,
        type_args: Vec<HirTypeId>,
        args: etas_hir::HirArguments,
        span: Span,
        frame: LocalsSnapshot,
    },
    PromptValueMethodArg {
        messages: PromptValue,
        method: String,
        role: crate::value::PromptRole,
        allow_plain_system_content: bool,
        span: Span,
    },
    CalleeEval {
        call: HirExprId,
        args: std::sync::Arc<[HirArg]>,
        span: Span,
        frame: LocalsSnapshot,
    },
    PipelineStageTarget {
        expr: HirExprId,
        next_stage_index: usize,
        targets: Vec<CallTargetSnapshot>,
        span: Span,
        frame: LocalsSnapshot,
    },
    CallArgs {
        call: HirExprId,
        target: Option<CallTargetSnapshot>,
        args: std::sync::Arc<[HirArg]>,
        next_arg_index: usize,
        evaluated_args: Vec<ValueSnapshot>,
        span: Span,
        frame: LocalsSnapshot,
    },
    VariantArgs {
        variant_symbol: SymbolId,
        args: Vec<HirArg>,
        next_arg_index: usize,
        evaluated_args: Vec<ValueSnapshot>,
        span: Span,
        frame: LocalsSnapshot,
    },
    PerformArgs {
        expr: HirExprId,
        action: ResolvedActionRef,
        type_args: Vec<HirTypeId>,
        args: std::sync::Arc<[HirArg]>,
        next_arg_index: usize,
        evaluated_args: Vec<ValueSnapshot>,
        span: Span,
        frame: LocalsSnapshot,
    },
    IfExpr {
        then_block: HirBlockId,
        else_branch: Option<HirElseBranch>,
        span: Span,
        frame: LocalsSnapshot,
    },
    IfStmt {
        block: HirBlockId,
        next_stmt_index: usize,
        then_block: HirBlockId,
        else_branch: Option<HirElseBranch>,
        span: Span,
        frame: LocalsSnapshot,
    },
    MatchExpr {
        arms: Vec<HirMatchArm>,
        span: Span,
        frame: LocalsSnapshot,
    },
    MatchStmt {
        block: HirBlockId,
        next_stmt_index: usize,
        arms: Vec<HirMatchArm>,
        span: Span,
        frame: LocalsSnapshot,
    },
    HandleHandler {
        handle_expr: HirExprId,
        body: HirExprId,
        handler: HirExprId,
        span: Span,
        frame: LocalsSnapshot,
    },
    PipelineInput {
        expr: HirExprId,
        span: Span,
        frame: LocalsSnapshot,
    },
    PipelineTarget {
        expr: HirExprId,
        input: ValueSnapshot,
        span: Span,
        frame: LocalsSnapshot,
    },
    ComposedCall {
        remaining: Vec<CallTargetSnapshot>,
        site: Option<CallSiteSnapshot>,
        span: Span,
    },
    RestoreModelPolicy {
        previous: Box<ModelExecutionPolicySnapshot>,
        inner: ContinuationSnapshotLink,
    },
    CallBoundary {
        caller: Option<crate::control::CallOrigin>,
        span: Span,
        outer: ContinuationSnapshotLink,
    },
    ForLoop {
        max_iterations: Option<usize>,
        pat: HirPatId,
        source: Option<ValueSnapshot>,
        text_cursor: Option<etas_builtin::text::iteration::TextCursorState>,
        next_index: usize,
        body: HirBlockId,
        loop_scope: Vec<SymbolId>,
        span: Span,
        frame: LocalsSnapshot,
    },
    SourceForLoop {
        max_iterations: Option<usize>,
        iter: HirExprId,
        pat: HirPatId,
        source: Option<ValueSnapshot>,
        awaiting_step: bool,
        next_index: usize,
        body: HirBlockId,
        loop_scope: Vec<SymbolId>,
        span: Span,
        frame: LocalsSnapshot,
    },
    WhileLoop {
        iteration_budget: Option<crate::eval::limit::IterationBudget>,
        cond: HirExprId,
        body: HirBlockId,
        resume_after_body: bool,
        span: Span,
        frame: LocalsSnapshot,
    },
    RetryAttempt {
        max_attempts: Option<usize>,
        retry: RetryAttemptRecord,
        body: HirBlockId,
        next_attempt: usize,
        block: HirBlockId,
        next_stmt_index: usize,
        frame: LocalsSnapshot,
    },
    TryExpr {
        expr: HirExprId,
        result_type: TypeId,
        span: Span,
    },
    MemoryClearDeleteAll {
        region_stable_id: String,
        path: Vec<String>,
        span: Span,
    },
    MemoryClearDeleteNext {
        region_stable_id: String,
        path: Vec<String>,
        remaining_keys: Vec<ValueSnapshot>,
        next_index: usize,
        span: Span,
    },
    RestoreHandlerArms {
        scope_id: HandlerScopeId,
        handlers: Vec<ActiveHandlerArmRecord>,
    },
    HandlerDispatch {
        outer: ContinuationSnapshotLink,
        deferred: Option<crate::value::ContinuationTokenValue>,
    },
    ReenterHandler {
        boundary: ContinuationSnapshotLink,
    },
    HandleBoundary {
        scope_id: HandlerScopeId,
        inner: ContinuationSnapshotLink,
        handlers: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: LocalsSnapshot,
    },
    AgentInference {
        expr: HirExprId,
        span: Span,
        model_policy: Box<ModelExecutionPolicySnapshot>,
    },
    ScopedModelPolicy {
        policy: Box<ModelExecutionPolicySnapshot>,
        inner: ContinuationSnapshotLink,
    },
    Chain {
        inner: ContinuationSnapshotLink,
        outer: ContinuationSnapshotLink,
    },
    Return,
    Resume,
    Finish,
    BlockValue,
}

#[derive(Clone, Debug)]
pub(crate) struct AgentRequestContextSnapshot {
    pub(crate) selected_model: Option<String>,
    pub(crate) timeout_millis: Option<u64>,
    pub(crate) program: super::ExecutionProgramSnapshot,
    pub(crate) method: etas_hir::SymbolId,
    pub(crate) request: etas_host::HostRequestId,
    pub(crate) policy: ModelExecutionPolicySnapshot,
}

#[derive(Clone, Debug)]
pub(crate) struct AgentExecutionStateSnapshot {
    pub(crate) request: Option<Box<AgentRequestContextSnapshot>>,
    pub(crate) policy: ModelExecutionPolicySnapshot,
}

#[derive(Clone, Debug)]
pub(crate) struct ToolInvocationSnapshot {
    pub call: ToolInvocationOriginSnapshot,
    pub input: ValueSnapshot,
    pub context: Box<AgentRequestContextSnapshot>,
    pub request: etas_host::HostRequestId,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub(crate) enum ToolInvocationOriginSnapshot {
    Standard(CallTargetSnapshot),
    Controller { inference: etas_hir::HirExprId },
    Source(super::ActionEvidenceSnapshot),
}

#[derive(Clone, Debug)]
pub(crate) struct AgentControllerSnapshot {
    pub inference: etas_hir::HirExprId,
    pub conversation: ValueSnapshot,
    pub calls: ValueSnapshot,
    pub next_call: usize,
    pub results: Vec<ValueSnapshot>,
    pub round: usize,
    pub repairs: usize,
    pub max_tool_rounds: usize,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub(crate) struct ModelRequestFrameSnapshot {
    pub(crate) boundary_request_id: etas_host::HostRequestId,
    pub(crate) pending: PendingModelSnapshot,
    pub(crate) boundary_key: etas_host::replay::ReplayFingerprint,
    pub(crate) outer_continuation: ContinuationSnapshot,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingModelSnapshot {
    pub(crate) request: super::ModelRequestSnapshot,
    pub(crate) decode: ModelDecodeSnapshot,
    pub(crate) span: Span,
    pub(crate) continuation: ContinuationSnapshot,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ModelDecodeSnapshot {
    String,
    ModelResponse,
    Typed(TypeId),
    Step { result: TypeId, output: TypeId },
}

#[derive(Clone, Debug)]
pub(crate) enum MachineFrameSnapshot {
    ProgramReturn(Box<ProgramReturnSnapshot>),
    Block {
        continuation: ContinuationSnapshot,
    },
    Expr {
        continuation: ContinuationSnapshot,
    },
    Call {
        caller: Option<crate::control::CallOrigin>,
        continuation: ContinuationSnapshot,
        span: Span,
    },
    Continuation {
        continuation: ContinuationSnapshot,
    },
    Handler {
        continuation: ContinuationSnapshot,
    },
    Retry {
        continuation: ContinuationSnapshot,
    },
    ModelRequest(Box<ModelRequestFrameSnapshot>),
    /// Index into `MachineSnapshot::residual.scopes`.
    ResidualScope {
        scope: u32,
    },
}

impl MachineFrameSnapshot {
    pub(crate) fn continuation_roots(&self) -> [Option<&ContinuationSnapshot>; 2] {
        match self {
            Self::ProgramReturn(frame) => [Some(&frame.outer), None],
            Self::Block { continuation }
            | Self::Expr { continuation }
            | Self::Call { continuation, .. }
            | Self::Continuation { continuation }
            | Self::Handler { continuation }
            | Self::Retry { continuation } => [Some(continuation), None],
            Self::ModelRequest(frame) => [
                Some(&frame.pending.continuation),
                Some(&frame.outer_continuation),
            ],
            Self::ResidualScope { .. } => [None, None],
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ExpressionCallSnapshot {
    pub tool: Option<HirItemId>,
    pub source: super::ExecutionProgramSnapshot,
    pub unit: ExpressionUnitSnapshot,
    pub site: CallSiteSnapshot,
    pub slots: Vec<u32>,
}

#[derive(Clone, Debug)]
pub(crate) enum ExpressionUnitSnapshot {
    Default(etas_code::descriptor::ParameterDefaultInfo),
    Handler {
        caller: super::ExecutionProgramSnapshot,
        site: CallSiteSnapshot,
        handler: SnapshotBox,
        body: bool,
    },
}

impl ExpressionUnitSnapshot {
    pub(crate) fn same_entry(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Default(a), Self::Default(b)) => a == b,
            (
                Self::Handler {
                    caller: a,
                    site: asite,
                    handler: ah,
                    body: ab,
                },
                Self::Handler {
                    caller: b,
                    site: bsite,
                    handler: bh,
                    body: bb,
                },
            ) => {
                a == b
                    && asite.kind == bsite.kind
                    && asite.frame.id == bsite.frame.id
                    && ab == bb
                    && ah == bh
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ProgramCallSnapshot {
    Callable(CallTargetSnapshot),
    Expression(Box<ExpressionCallSnapshot>),
}

impl ProgramCallSnapshot {
    pub(crate) fn same_entry(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Callable(left), Self::Callable(right)) => left == right,
            (Self::Expression(left), Self::Expression(right)) => {
                left.source == right.source
                    && left.unit.same_entry(&right.unit)
                    && left.slots == right.slots
                    && left.site.kind == right.site.kind
                    && left.site.frame.id == right.site.frame.id
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProgramReturnSnapshot {
    pub call: ProgramCallSnapshot,
    pub call_site: CallSiteSnapshot,
    pub handler_floor: usize,
    pub outer: ContinuationSnapshot,
    pub parent_model_policy: ModelExecutionPolicySnapshot,
    pub parent_agent_context: Option<Box<AgentRequestContextSnapshot>>,
    pub span: Span,
    pub retry_depth: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct CallSiteSnapshot {
    pub kind: crate::control::CallSiteKind,
    pub frame: LocalsSnapshot,
    pub composition: Option<ComposedInvocationSnapshot>,
    pub task_callback: Option<Box<CallTargetSnapshot>>,
}

#[derive(Clone, Debug)]
pub(crate) struct ComposedInvocationSnapshot {
    pub root: CallTargetSnapshotLink,
    pub path: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HandlerSnapshot {
    pub handlers: Vec<ActiveHandlerRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActiveHandlerRecord {
    pub id: HandlerScopeId,
    pub handled_actions: Vec<String>,
    pub handlers: Vec<ActiveHandlerArmRecord>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActiveHandlerArmRecord {
    pub arm: etas_hir::HirHandlerArmId,
    pub effect_segments: Vec<String>,
    pub action: String,
    pub action_symbol: Option<SymbolId>,
    pub patterns: Vec<HirPatId>,
    pub continuation: Option<SymbolId>,
    pub body: HirBlockId,
    pub scope: ScopeId,
    pub span: Span,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetrySnapshot {
    pub attempts: Vec<RetryAttemptRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetryAttemptRecord {
    pub id: RetryAttemptId,
    pub ordinal: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TraceSnapshot {
    pub events_recorded: usize,
    pub next_message: u32,
    pub next_host_request: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceVersionSnapshot {
    pub versions: Vec<ResourceVersionRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceVersionRecord {
    pub resource: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostBoundaryLedger {
    pub completed: Vec<CompletedHostBoundary>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompletedHostBoundary {
    pub occurrence: BoundaryOccurrenceId,
    pub kind: String,
    pub key: etas_host::replay::ReplayFingerprint,
    pub result: CompletedHostBoundaryResult,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BoundaryOccurrenceId {
    HostRequest(etas_host::HostRequestId),
    SourceToolCall {
        model_request: etas_host::HostRequestId,
        call_id: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CompletedHostBoundaryResult {
    Runtime(InterpValue),
    Host(etas_host::HostValue),
}

impl From<InterpValue> for CompletedHostBoundaryResult {
    fn from(value: InterpValue) -> Self {
        Self::Runtime(value)
    }
}
