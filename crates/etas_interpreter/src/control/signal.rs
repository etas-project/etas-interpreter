use etas_core::Span;
use etas_hir::{HirBlockId, HirExprId, HirItemId, ResolvedActionRef};
use etas_host::console::ConsoleRequest;
use etas_host::{
    BrowserProtocolRequest, CommandRequest, FilesystemRequest, MemoryRequest, ModelRequest,
    SecretRequest, SessionRequest, StreamRequest, TcpConnectRequest, TlsConnectRequest,
};

use crate::{
    control::{CallTarget, Continuation},
    value::InterpValue,
};

#[derive(Clone, Debug)]
pub enum ControlSignal {
    Value(InterpValue),
    Return(InterpValue),
    Break,
    Continue,
    Cancelled(etas_host::execution::CancellationCause),
    Apply(Box<PendingContinuation>),
    Checkpoint(Box<PendingCheckpoint>),
    Block(Box<PendingBlock>),
    Expr(Box<PendingExpr>),
    ProgramExpr(Box<PendingProgramExpr>),
    Call(Box<PendingCall>),
    Native(Box<PendingNative>),
    Perform(Box<PendingPerform>),
    Memory(Box<PendingMemory>),
    Session(Box<PendingSession>),
    Console(Box<PendingConsole>),
    Command(Box<PendingCommand>),
    Model(Box<PendingModel>),
    Host(Box<PendingHostBoundary>),
    Task(Box<PendingTaskControl>),
    Resume(InterpValue),
    Finish(InterpValue),
    Fault(Box<crate::control::ExecutionFault>),
}

impl ControlSignal {
    pub fn fault(
        code: etas_core::AnalysisDiagnosticCode,
        span: Span,
        message: impl Into<String>,
    ) -> Self {
        Self::Fault(Box::new(crate::control::ExecutionFault::new(
            code, span, message,
        )))
    }

    pub fn execution_aborted(message: impl Into<String>, span: Span) -> Self {
        Self::fault(
            etas_core::AnalysisDiagnosticCode::ExecutionAborted,
            span,
            message,
        )
    }

    pub fn invalid_arguments(message: impl Into<String>, span: Span) -> Self {
        Self::fault(
            etas_core::AnalysisDiagnosticCode::InvalidArguments,
            span,
            message,
        )
    }

    pub fn missing_checked_fact(message: impl Into<String>, span: Span) -> Self {
        Self::fault(
            etas_core::AnalysisDiagnosticCode::MissingCheckedFact,
            span,
            message,
        )
    }

    pub fn runtime_fault(message: impl Into<String>, span: Span) -> Self {
        Self::fault(
            etas_core::AnalysisDiagnosticCode::UnhandledRuntimeError,
            span,
            message,
        )
    }

    pub fn pending_continuation(pending: PendingContinuation) -> Self {
        Self::Apply(Box::new(pending))
    }

    pub fn pending_checkpoint(pending: PendingCheckpoint) -> Self {
        Self::Checkpoint(Box::new(pending))
    }

    pub fn pending_block(pending: PendingBlock) -> Self {
        Self::Block(Box::new(pending))
    }

    pub fn pending_expr(pending: PendingExpr) -> Self {
        Self::Expr(Box::new(pending))
    }

    pub fn pending_call(pending: PendingCall) -> Self {
        Self::Call(Box::new(pending))
    }

    pub(crate) fn pending_native(work: crate::intrinsic::pure::PendingNativeWork) -> Self {
        Self::Native(Box::new(PendingNative {
            work,
            continuation: None,
        }))
    }

    pub fn pending_perform(pending: PendingPerform) -> Self {
        Self::Perform(Box::new(pending))
    }

    pub fn pending_memory(pending: PendingMemory) -> Self {
        Self::Memory(Box::new(pending))
    }

    pub fn pending_session(pending: PendingSession) -> Self {
        Self::Session(Box::new(pending))
    }

    pub fn pending_command(pending: PendingCommand) -> Self {
        Self::Command(Box::new(pending))
    }

    pub fn pending_model(pending: PendingModel) -> Self {
        Self::Model(Box::new(pending))
    }

    pub fn pending_host(pending: PendingHostBoundary) -> Self {
        Self::Host(Box::new(pending))
    }

    pub(crate) fn pending_task(pending: PendingTaskControl) -> Self {
        Self::Task(Box::new(pending))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingNative {
    pub work: crate::intrinsic::pure::PendingNativeWork,
    pub continuation: Option<super::ContinuationLink>,
}

#[derive(Clone, Debug)]
pub struct PendingContinuation {
    pub continuation: Continuation,
    pub input: ContinuationInput,
}

#[derive(Clone, Debug)]
pub enum ContinuationInput {
    Value(InterpValue),
    Return(InterpValue),
    Resume(InterpValue),
    Finish(InterpValue),
    Break,
    Continue,
    RetryFailure {
        span: Span,
        cause: crate::control::RetryCause,
    },
}

#[derive(Clone, Debug)]
pub struct PendingCheckpoint {
    pub label: Option<String>,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingBlock {
    pub(crate) agent_context: Option<Box<super::AgentRequestContext>>,
    pub block: HirBlockId,
    pub next_stmt_index: usize,
    pub frame: crate::control::Frame,
    pub continuation: Continuation,
    /// A callable body whose invocation activates an installed residual scope.
    pub(crate) residual: Option<Box<super::residual::ResidualScopeActivation>>,
}

#[derive(Clone, Debug)]
pub struct PendingExpr {
    pub expr: HirExprId,
    pub frame: crate::control::Frame,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingProgramExpr {
    pub(crate) call: crate::eval::machine::expression_call::ExpressionCall,
    pub(crate) args: Vec<InterpValue>,
    pub(crate) span: Span,
    pub(crate) continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingCall {
    pub purity: CallPurity,
    pub site: Option<super::CallSite>,
    pub target: CallTarget,
    pub args: Vec<InterpValue>,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallPurity {
    Ordinary,
    Pure,
}

impl ControlSignal {
    pub(crate) fn requested_operation_span(&self, invocation: Span) -> Option<Span> {
        Some(match self {
            Self::Checkpoint(_) => invocation,
            Self::Perform(value) => value.span,
            Self::Memory(value) => value.span,
            Self::Session(value) => value.span,
            Self::Console(value) => value.span,
            Self::Command(value) => value.span,
            Self::Model(value) => value.span,
            Self::Host(value) => value.span,
            Self::Task(value) => value.span(),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub enum PendingTaskControl {
    ManagedAgent(Box<super::PendingManagedAgent>),
    ManagedAuthorization(Box<super::PendingManagedAuthorization>),
    NativeAuthorization(Box<super::PendingNativeAuthorization>),
    AuthorizedNative(Box<super::AuthorizedNativeBoundary>),
    AgentReply {
        task: crate::driver::scheduler::TaskHandle,
        continuation: Continuation,
        span: Span,
    },
    ChannelWait {
        id: u64,
        version: u64,
        reader: bool,
        span: Span,
    },
    NextCompletion {
        scope: crate::driver::scheduler::TaskScopeId,
        result_type: etas_types::TypeId,
        span: Span,
    },
    ResumeHandled {
        task: crate::driver::scheduler::TaskHandle,
        handler: crate::orchestration::HandlerScopeId,
        value: InterpValue,
        span: Span,
    },
    JoinHandlerChild {
        task: crate::driver::scheduler::TaskHandle,
        span: Span,
    },
    RestoreHandlerWait {
        span: Span,
    },
    Run {
        scope: crate::driver::scheduler::TaskScopeId,
        span: Span,
    },
    Requeue {
        token: crate::value::ContinuationTokenValue,
        value: InterpValue,
        span: Span,
    },
    Park {
        task: crate::driver::scheduler::TaskHandle,
        token: crate::value::ContinuationTokenValue,
        span: Span,
    },
}

impl PendingTaskControl {
    pub(crate) fn continuation_mut(&mut self) -> Option<&mut Continuation> {
        match self {
            Self::NativeAuthorization(pending) => pending.target.continuation_mut(),
            Self::AuthorizedNative(pending) => pending.target.continuation_mut(),
            Self::ManagedAgent(pending) => Some(&mut pending.continuation),
            Self::ManagedAuthorization(pending) => Some(&mut pending.original.continuation),
            Self::AgentReply { continuation, .. } => Some(continuation),
            _ => None,
        }
    }

    pub(crate) fn span(&self) -> Span {
        match self {
            Self::NativeAuthorization(pending) => pending.target.span(),
            Self::AuthorizedNative(pending) => pending.target.span(),
            Self::ManagedAgent(pending) => pending.span,
            Self::ManagedAuthorization(pending) => pending.original.span,
            Self::ChannelWait { span, .. } | Self::NextCompletion { span, .. } => *span,
            Self::AgentReply { span, .. }
            | Self::Run { span, .. }
            | Self::Requeue { span, .. }
            | Self::Park { span, .. }
            | Self::JoinHandlerChild { span, .. }
            | Self::RestoreHandlerWait { span }
            | Self::ResumeHandled { span, .. } => *span,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PendingPerform {
    pub(crate) declined_boundary: Option<super::DeclinedBoundary>,
    pub checked_action: Option<super::CheckedActionInvocation>,
    pub default_boundary: Option<Box<super::DefaultActionBoundary>>,
    pub forwarded_call: Option<crate::intrinsic::dispatch::CheckedStdIntrinsicCall>,
    pub expr: Option<HirExprId>,
    pub action: ResolvedActionRef,
    pub error_type: Option<etas_types::TypeId>,
    pub inference: Option<Box<super::AgentRequestContext>>,
    pub args: Vec<InterpValue>,
    pub span: Span,
    pub continuation: Continuation,
    /// Set once the action was observed by every enclosing residual scope;
    /// it is the action's single-dispatch permit.
    pub(crate) residual: Option<super::residual::ResidualAttemptTag>,
}

impl PendingPerform {
    pub(crate) fn typed_error(
        ty: etas_types::TypeId,
        payload: InterpValue,
        span: Span,
        continuation: Continuation,
    ) -> Self {
        Self {
            declined_boundary: None,
            checked_action: None,
            default_boundary: None,
            forwarded_call: None,
            expr: None,
            action: ResolvedActionRef {
                effect: etas_hir::HirEffectRef {
                    path: etas_hir::unresolved_path_from_segments(&["Error"], span),
                    args: Vec::new(),
                    span,
                },
                action: "raise".into(),
                action_symbol: etas_hir::ResolveResult::Unresolved,
                span,
            },
            error_type: Some(ty),
            inference: None,
            args: vec![payload],
            span,
            continuation,
            residual: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PendingMemory {
    pub request: MemoryRequest,
    pub decode: MemoryDecode,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingSession {
    pub request: SessionRequest,
    pub decode: SessionDecode,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingConsole {
    pub request: ConsoleRequest,
    pub decode: ConsoleDecode,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingCommand {
    pub request: CommandRequest,
    pub decode: CommandDecode,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingModel {
    pub request: ModelRequest,
    pub decode: ModelDecode,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub struct PendingHostBoundary {
    pub request: HostBoundaryRequest,
    pub decode: HostBoundaryDecode,
    pub span: Span,
    pub continuation: Continuation,
}

#[derive(Clone, Debug)]
pub enum HostBoundaryRequest {
    SessionHistory(SessionRequest),
    SessionContext(etas_host::session::SessionWriteRequest),
    MemoryWrite(etas_host::memory::MemoryWriteRequest),
    Filesystem(FilesystemRequest),
    CommandProcess(etas_host::CommandProcessRequest),
    Tcp(TcpConnectRequest),
    Stream(StreamRequest),
    Tls(TlsConnectRequest),
    Secret(SecretRequest),
    Entropy(etas_host::EntropyRequest),
    Clock(etas_host::ClockRequest),
    Clipboard(etas_host::ClipboardRequest),
    Ui(etas_host::ui::Request),
    Browser(BrowserProtocolRequest),
}

impl HostBoundaryRequest {
    pub(crate) fn bind_authority(&mut self, current: etas_host::AuthorityContext) {
        match self {
            Self::SessionHistory(request) => request.authority = current,
            Self::SessionContext(request) => request.authority = current,
            Self::MemoryWrite(request) => request.authority = current,
            Self::Filesystem(request) => request.authority = current,
            Self::CommandProcess(request) => request.authority = current,
            Self::Tcp(request) => request.authority = current,
            Self::Stream(request) => request.authority = current,
            Self::Tls(request) => request.authority = current,
            Self::Secret(request) => request.authority = current,
            Self::Entropy(request) => request.authority = current,
            Self::Clock(request) => request.authority = current,
            Self::Clipboard(request) => request.authority = current,
            Self::Ui(request) => request.authority = current,
            Self::Browser(request) => request.authority = current,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SourceToolBinding {
    pub item: HirItemId,
}

#[derive(Clone, Copy, Debug)]
pub enum MemoryDecode {
    SourceRead {
        result_type: etas_types::TypeId,
        selection: bool,
    },
    Page {
        result_type: etas_types::TypeId,
    },
    Entry {
        result_type: etas_types::TypeId,
    },
    OptionValue {
        value_type: etas_types::TypeId,
    },
    BoolContains,
    KeyList {
        key_type: etas_types::TypeId,
    },
    JsonEntries,
    Unit,
}

#[derive(Clone, Debug)]
pub enum SessionDecode {
    ResolveThenAppendMessage {
        message: crate::value::MessageValue,
    },
    ResolveThenLoadConversation {
        config: crate::value::SessionConfigValue,
        payload_type: etas_types::TypeId,
    },
    ReturnMessage {
        message: crate::value::MessageValue,
    },
    ReturnConversation {
        payload_type: etas_types::TypeId,
    },
    SourceValue {
        result_type: etas_types::TypeId,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum ConsoleDecode {
    Bool,
    Terminal(etas_types::TypeId),
    String,
    Unit,
}

#[derive(Clone, Copy, Debug)]
pub enum CommandDecode {
    CommandResult,
    SourceResult { result_type: etas_types::TypeId },
}

#[derive(Clone, Copy, Debug)]
pub enum HostBoundaryDecode {
    Ui {
        result_type: etas_types::TypeId,
    },
    Clipboard {
        result_type: etas_types::TypeId,
    },
    Clock {
        result_type: etas_types::TypeId,
    },
    SessionHistory {
        result_type: etas_types::TypeId,
    },
    SessionContext {
        result_type: etas_types::TypeId,
    },
    Storage {
        result_type: etas_types::TypeId,
    },
    Bytes,
    Unit,
    PathList,
    FilesystemStat {
        nominal: Option<etas_types::TypeId>,
    },
    SourceFileRead {
        result_type: etas_types::TypeId,
        max_bytes: Option<usize>,
    },
    SourceDirectoryList {
        result_type: etas_types::TypeId,
        limits: Option<(usize, usize)>,
    },
    SourceFilesystemStat {
        result_type: etas_types::TypeId,
    },
    SourceFileStream {
        result_type: etas_types::TypeId,
    },
    SourceWorkspacePath {
        result_type: etas_types::TypeId,
    },
    FileReadLimited {
        max_bytes: usize,
    },
    DirectoryListLimited {
        max_entries: usize,
        max_bytes: usize,
    },
    CommandProcessHandle {
        result_type: etas_types::TypeId,
    },
    PtyHandle {
        result_type: etas_types::TypeId,
    },
    PtyEvent {
        result_type: etas_types::TypeId,
    },
    SourceCommandHandle {
        result_type: etas_types::TypeId,
    },
    CommandProcessEvent {
        result_type: etas_types::TypeId,
    },
    TcpStream,
    SourceConnection {
        result_type: etas_types::TypeId,
    },
    StreamRead {
        result_type: etas_types::TypeId,
    },
    TlsStream,
    SecretValue {
        result_type: etas_types::TypeId,
    },
    SourceSecret {
        result_type: etas_types::TypeId,
    },
    SecretBytes {
        result_type: etas_types::TypeId,
    },
    BrowserPayload,
    SourceBrowser {
        result_type: etas_types::TypeId,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum ModelDecode {
    String,
    ModelResponse,
    Typed(etas_types::TypeId),
    Step {
        result: etas_types::TypeId,
        output: etas_types::TypeId,
    },
}

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn pending_boundaries_do_not_inflate_control_signal_stack_slots() {
        assert!(
            std::mem::size_of::<ControlSignal>() <= 256,
            "ControlSignal must keep large pending boundary payloads off the Rust stack"
        );
    }
}
