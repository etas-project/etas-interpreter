use etas_core::Span;
mod storage;
use etas_hir::{
    HirArg, HirBlockId, HirElseBranch, HirExprId, HirMatchArm, HirPatId, ResolvedActionRef,
    SymbolId,
};
pub use storage::ContinuationLink;

use crate::{
    control::{CallTarget, Frame},
    orchestration::{ActiveHandlerArmRecord, HandlerScopeId, RetryAttemptRecord},
    value::InterpValue,
};

#[derive(Clone, Debug)]
pub enum Continuation {
    DefaultArguments(Box<crate::eval::arguments::DefaultArguments>),
    CompleteRecordConstruction(std::rc::Rc<super::RecordConstruction>),
    PublishAgentConstruction {
        initialization: std::rc::Rc<super::AgentInitialization>,
        span: Span,
    },
    FinishReceiver {
        outcome: super::ReceiverOutcome,
        frame: Frame,
        symbol: SymbolId,
        span: Span,
    },
    CommitReceiver {
        lease: super::ReceiverLease,
        outcome: super::ReceiverOutcome,
        span: Span,
    },
    ToolInvocationStart(Box<crate::eval::tool::ToolInvocation>),
    ToolInvocationResult(Box<crate::eval::tool::ToolInvocation>),
    /// Restore the caller's scoped agent identity and model policy on exit.
    AgentExecutionState(Box<super::AgentExecutionState>),
    /// Reenter suspended code once, then restore the state of its resumer.
    AgentExecutionScope {
        state: Box<super::AgentExecutionState>,
        inner: ContinuationLink,
    },
    PackExistential {
        expr: HirExprId,
        frame: Frame,
    },
    ValidateCompileResult {
        definition: Box<InterpValue>,
        span: Span,
    },
    ValidateFileOpenResult {
        result_type: etas_types::TypeId,
        mode: etas_host::FileMode,
        span: Span,
    },
    PriorityQueueUpdate(Box<crate::eval::priority_queue::PriorityQueueUpdate>),
    OrderedSearch(Box<crate::eval::ordered_collection::OrderedSearch>),
    ValueEquality(Box<crate::eval::value_equality::ValueEquality>),
    StorageTransfer(Box<crate::eval::storage_transfer::StorageTransfer>),
    ModelTextNext(crate::eval::machine::ModelTextNext),
    ModelStepProviderData(Box<crate::eval::machine::ModelStepProviderData>),
    StreamReadReduction(Box<super::StreamReadReduction>),
    FileReadReduction(Box<super::FileReadReduction>),
    DirectoryListReduction(Box<super::DirectoryListReduction>),
    ProgramResume(crate::eval::machine::ProgramContinuation),
    TaskResume(crate::eval::machine::TaskHandlerContinuation),
    /// An invocation's residual scope captured while an effect request is
    /// handled outside it. Restored as its explicit frame on resume.
    ResidualScope(super::residual::SharedResidualScope),
    /// Correlates a governed action's completed outcome with the scopes that
    /// observed it, then continues with the outcome value.
    ResidualOutcome(super::residual::ResidualAttemptTag),
    /// Leave a lexical block after its final expression or suspended work completes.
    ScopeExit {
        block: HirBlockId,
        guard: Option<std::rc::Rc<super::ScopeExitGuard>>,
        keep: std::rc::Rc<std::collections::HashSet<SymbolId>>,
        frame: Frame,
    },
    ContinueBlock {
        block: HirBlockId,
        next_stmt_index: usize,
        frame: Frame,
    },
    Bind {
        block: HirBlockId,
        next_stmt_index: usize,
        pat: HirPatId,
        span: Span,
        frame: Frame,
    },
    Assign {
        block: HirBlockId,
        next_stmt_index: usize,
        target: HirExprId,
        span: Span,
        frame: Frame,
    },
    AssignTargetIndex {
        block: HirBlockId,
        next_stmt_index: usize,
        root_symbol: SymbolId,
        segments: Vec<crate::eval::LocalPlaceSegment>,
        components: Vec<crate::eval::LocalPlaceComponent>,
        next_component_index: usize,
        new_value: Box<InterpValue>,
        span: Span,
        frame: Frame,
    },
    FieldReceiver {
        expr: HirExprId,
        field: String,
        span: Span,
        frame: Frame,
    },
    Unary {
        op: etas_hir::HirUnaryOp,
        span: Span,
    },
    BinaryLeft {
        op: etas_hir::HirBinaryOp,
        rhs: HirExprId,
        span: Span,
        frame: Frame,
    },
    BinaryRight {
        op: etas_hir::HirBinaryOp,
        left: Box<InterpValue>,
        span: Span,
    },
    AggregateElement {
        expr: HirExprId,
        next_index: usize,
        values: Vec<InterpValue>,
        frame: Frame,
    },
    ListConsHead {
        tail: HirExprId,
        span: Span,
        frame: Frame,
    },
    ListConsTail {
        head: Box<InterpValue>,
        span: Span,
    },
    RangeStart {
        end: HirExprId,
        bounds: etas_hir::HirRangeBounds,
        frame: Frame,
    },
    RangeEnd {
        start: Box<InterpValue>,
        bounds: etas_hir::HirRangeBounds,
    },
    RecordField {
        expr: HirExprId,
        nominal_type: Option<etas_types::TypeId>,
        variant_symbol: Option<SymbolId>,
        next_index: usize,
        values: Vec<(String, InterpValue)>,
        frame: Frame,
    },
    MapKey {
        expr: HirExprId,
        index: usize,
        values: Vec<(InterpValue, InterpValue)>,
        frame: Frame,
    },
    MapValue {
        expr: HirExprId,
        index: usize,
        key: Box<InterpValue>,
        values: Vec<(InterpValue, InterpValue)>,
        frame: Frame,
    },
    IndexBase {
        expr: HirExprId,
        index: HirExprId,
        span: Span,
        frame: Frame,
    },
    IndexValue {
        expr: HirExprId,
        base: Box<InterpValue>,
        span: Span,
        frame: Frame,
    },
    SliceBase {
        eval: crate::eval::SliceExprEval,
        frame: Frame,
    },
    SliceStart {
        eval: crate::eval::SliceExprEval,
        base: Box<InterpValue>,
        frame: Frame,
    },
    SliceEnd {
        eval: crate::eval::SliceExprEval,
        base: Box<InterpValue>,
        start: Box<InterpValue>,
        frame: Frame,
    },
    MethodReceiver {
        expr: HirExprId,
        method: String,
        type_args: Vec<etas_hir::HirTypeId>,
        args: etas_hir::HirArguments,
        span: Span,
        frame: Frame,
    },
    PromptValueMethodArg {
        messages: crate::value::PromptValue,
        method: String,
        role: crate::value::PromptRole,
        allow_plain_system_content: bool,
        span: Span,
    },
    CalleeEval {
        call: HirExprId,
        args: std::sync::Arc<[HirArg]>,
        span: Span,
        frame: Frame,
    },
    PipelineStageTarget {
        expr: HirExprId,
        next_stage_index: usize,
        targets: Vec<CallTarget>,
        span: Span,
        frame: Frame,
    },
    CallArgs {
        call: HirExprId,
        target: Option<CallTarget>,
        args: std::sync::Arc<[HirArg]>,
        next_arg_index: usize,
        evaluated_args: Vec<InterpValue>,
        span: Span,
        frame: Frame,
    },
    VariantArgs {
        variant_symbol: SymbolId,
        args: Vec<HirArg>,
        next_arg_index: usize,
        evaluated_args: Vec<InterpValue>,
        span: Span,
        frame: Frame,
    },
    PerformArgs {
        expr: HirExprId,
        action: Box<ResolvedActionRef>,
        type_args: Vec<etas_hir::HirTypeId>,
        args: std::sync::Arc<[HirArg]>,
        next_arg_index: usize,
        evaluated_args: Vec<InterpValue>,
        span: Span,
        frame: Frame,
    },
    IfExpr {
        then_block: HirBlockId,
        else_branch: Option<HirElseBranch>,
        span: Span,
        frame: Frame,
    },
    IfStmt {
        block: HirBlockId,
        next_stmt_index: usize,
        then_block: HirBlockId,
        else_branch: Option<HirElseBranch>,
        span: Span,
        frame: Frame,
    },
    MatchExpr {
        arms: Vec<HirMatchArm>,
        span: Span,
        frame: Frame,
    },
    MatchStmt {
        block: HirBlockId,
        next_stmt_index: usize,
        arms: Vec<HirMatchArm>,
        span: Span,
        frame: Frame,
    },
    HandleHandler {
        handle_expr: HirExprId,
        body: HirExprId,
        handler: HirExprId,
        span: Span,
        frame: Frame,
    },
    PipelineInput {
        expr: HirExprId,
        span: Span,
        frame: Frame,
    },
    PipelineTarget {
        expr: HirExprId,
        input: Box<InterpValue>,
        span: Span,
        frame: Frame,
    },
    ComposedCall {
        remaining: super::CallTargetChildren,
        next_index: usize,
        site: Option<super::CallSite>,
        span: Span,
    },
    RestoreModelPolicy {
        previous: Box<crate::api::ModelExecutionPolicy>,
        inner: ContinuationLink,
    },
    CallBoundary {
        caller: Option<super::CallOrigin>,
        span: Span,
        outer: ContinuationLink,
    },
    ForLoop {
        max_iterations: Option<usize>,
        pat: HirPatId,
        source: Option<Box<crate::value::iteration::IterationSource>>,
        next_index: usize,
        body: HirBlockId,
        loop_scope: std::collections::HashSet<SymbolId>,
        span: Span,
        frame: Frame,
    },
    SourceForLoop {
        max_iterations: Option<usize>,
        iter: HirExprId,
        pat: HirPatId,
        source: Option<Box<InterpValue>>,
        awaiting_step: bool,
        next_index: usize,
        body: HirBlockId,
        loop_scope: std::collections::HashSet<SymbolId>,
        span: Span,
        frame: Frame,
    },
    WhileLoop {
        iteration_budget: Option<crate::eval::limit::IterationBudget>,
        cond: HirExprId,
        body: HirBlockId,
        resume_after_body: bool,
        span: Span,
        frame: Frame,
    },
    RetryAttempt {
        max_attempts: Option<usize>,
        retry: RetryAttemptRecord,
        body: HirBlockId,
        next_attempt: usize,
        block: HirBlockId,
        next_stmt_index: usize,
        frame: Frame,
    },
    TryExpr {
        expr: HirExprId,
        result_type: etas_types::TypeId,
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
        remaining_keys: Vec<InterpValue>,
        next_index: usize,
        span: Span,
    },
    RestoreHandlerArms {
        scope_id: HandlerScopeId,
        handlers: Vec<ActiveHandlerArmRecord>,
    },
    HandlerDispatch {
        outer: ContinuationLink,
        deferred: Option<crate::value::ContinuationTokenValue>,
    },
    ReenterHandler {
        boundary: ContinuationLink,
    },
    HandleBoundary {
        scope_id: HandlerScopeId,
        inner: ContinuationLink,
        handlers: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: Frame,
    },
    AgentInference {
        expr: HirExprId,
        span: Span,
        model_policy: Box<crate::api::ModelExecutionPolicy>,
    },
    AgentControllerStep(Box<crate::eval::agent::controller::AgentController>),
    AgentControllerTool(Box<crate::eval::agent::controller::AgentController>),
    ScopedModelPolicy {
        policy: Box<crate::api::ModelExecutionPolicy>,
        inner: ContinuationLink,
    },
    Chain {
        inner: ContinuationLink,
        outer: ContinuationLink,
    },
    Return,
    Resume,
    Finish,
    BlockValue,
}

impl Continuation {
    pub(crate) fn handler_scope_occurrences(&self, scope_id: HandlerScopeId) -> usize {
        let mut count = 0;
        let mut pending = vec![self];
        while let Some(continuation) = pending.pop() {
            match continuation {
                Self::HandleBoundary {
                    scope_id: boundary_scope,
                    inner,
                    ..
                } => {
                    count += usize::from(*boundary_scope == scope_id);
                    pending.push(inner);
                }
                Self::RestoreModelPolicy { inner, .. }
                | Self::ReenterHandler { boundary: inner }
                | Self::ScopedModelPolicy { inner, .. } => pending.push(inner),
                Self::CallBoundary { outer, .. } | Self::HandlerDispatch { outer, .. } => {
                    pending.push(outer);
                }
                Self::Chain { inner, outer } => {
                    pending.push(outer);
                    pending.push(inner);
                }
                _ => {}
            }
        }
        count
    }

    /// Residual scopes captured in this continuation, innermost first. A
    /// suspended revision segment is not entered: its scopes belong to the
    /// child program and are inactive while the segment is suspended.
    pub(crate) fn residual_scopes(&self, found: &mut Vec<super::residual::SharedResidualScope>) {
        let mut pending = vec![self];
        while let Some(continuation) = pending.pop() {
            match continuation {
                Self::ResidualScope(scope) => found.push(scope.clone()),
                Self::HandleBoundary { inner, .. }
                | Self::RestoreModelPolicy { inner, .. }
                | Self::ScopedModelPolicy { inner, .. } => pending.push(inner),
                Self::CallBoundary { outer, .. } | Self::HandlerDispatch { outer, .. } => {
                    pending.push(outer);
                }
                Self::Chain { inner, outer } => {
                    pending.push(outer);
                    pending.push(inner);
                }
                _ => {}
            }
        }
    }
}
