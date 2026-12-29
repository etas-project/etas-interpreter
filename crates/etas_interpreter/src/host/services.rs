use std::{future::Future, pin::Pin};

use etas_host::console::{ConsoleRequest, ConsoleResponse};
use etas_host::{
    ApprovalRequest, ApprovalResponse, BrowserProtocolRequest, BrowserProtocolResponse,
    CommandProcessRequest, CommandProcessResponse, CommandRequest, CommandResponse,
    FilesystemRequest, FilesystemResponse, MemoryRequest, MemoryResponse, ModelRequest,
    ModelResponse, PolicyEvaluationRequest, PolicyResponse, SecretRequest, SecretResponse,
    SessionRequest, SessionResponse, StreamRequest, StreamResponse, TcpConnectRequest,
    TcpConnectResponse, TlsConnectRequest, TlsConnectResponse, ToolRequest, ToolResponse,
};

use super::HostServiceAvailability;

pub type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait HostServices {
    fn availability(&self) -> HostServiceAvailability;

    fn checked_candidate_resolver(
        &self,
    ) -> Option<&dyn etas_frontend::code::service::CheckedCandidateResolver> {
        None
    }

    fn compiler<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: etas_host::compiler::CompilerRequest,
    ) -> HostFuture<'a, Result<etas_host::compiler::CompilerResponse, etas_host::HostError>>;

    fn model<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: ModelRequest,
    ) -> HostFuture<'a, Result<ModelResponse, etas_host::HostError>>;

    fn tool<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: ToolRequest,
    ) -> HostFuture<'a, Result<ToolResponse, etas_host::HostError>>;

    fn memory<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: MemoryRequest,
    ) -> HostFuture<'a, Result<MemoryResponse, etas_host::HostError>>;

    fn memory_write<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: etas_host::memory::MemoryWriteRequest,
    ) -> HostFuture<'a, Result<etas_host::memory::MemoryWriteResponse, etas_host::HostError>>;

    fn session<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: SessionRequest,
    ) -> HostFuture<'a, Result<SessionResponse, etas_host::HostError>>;

    fn session_write<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: etas_host::session::SessionWriteRequest,
    ) -> HostFuture<'a, Result<etas_host::session::SessionWriteResponse, etas_host::HostError>>;

    fn filesystem<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: FilesystemRequest,
    ) -> HostFuture<'a, Result<FilesystemResponse, etas_host::HostError>>;

    fn command_review_directory(
        &self,
        _request: &CommandRequest,
    ) -> Result<std::path::PathBuf, etas_host::HostError> {
        Err(etas_host::HostError::new(
            etas_host::HostErrorCode::ProviderUnavailable,
            "Host does not support foreground command review",
        ))
    }
    fn command<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: CommandRequest,
    ) -> HostFuture<'a, Result<CommandResponse, etas_host::HostError>>;

    fn command_process<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: CommandProcessRequest,
    ) -> HostFuture<'a, Result<CommandProcessResponse, etas_host::HostError>>;

    fn tcp<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: TcpConnectRequest,
    ) -> HostFuture<'a, Result<TcpConnectResponse, etas_host::HostError>>;

    fn stream<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: StreamRequest,
    ) -> HostFuture<'a, Result<StreamResponse, etas_host::HostError>>;

    fn tls<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: TlsConnectRequest,
    ) -> HostFuture<'a, Result<TlsConnectResponse, etas_host::HostError>>;

    fn secret<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: SecretRequest,
    ) -> HostFuture<'a, Result<SecretResponse, etas_host::HostError>>;

    fn entropy<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: etas_host::EntropyRequest,
    ) -> HostFuture<'a, Result<etas_host::EntropyResponse, etas_host::HostError>> {
        Box::pin(async move { etas_host::random::entropy(request, &operation).await })
    }

    fn clock<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: etas_host::ClockRequest,
    ) -> HostFuture<'a, Result<etas_host::ClockResponse, etas_host::HostError>> {
        Box::pin(async move { etas_host::clock::clock(request, &operation).await })
    }

    fn browser<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: BrowserProtocolRequest,
    ) -> HostFuture<'a, Result<BrowserProtocolResponse, etas_host::HostError>>;

    /// Create a fresh UI adapter on the first UI request of this invocation.
    /// Capability checks still apply to each individual call.
    fn ui_service(&self, _run: etas_host::replay::ReplayKeyId) -> Option<etas_host::ui::Service> {
        None
    }

    fn clipboard<'a>(
        &'a self,
        _operation: etas_host::execution::OperationContext,
        request: etas_host::ClipboardRequest,
    ) -> HostFuture<'a, Result<etas_host::ClipboardResponse, etas_host::HostError>> {
        Box::pin(async move {
            Ok(etas_host::ClipboardResponse {
                id: request.id,
                result: Err(etas_host::ClipboardError::Unavailable),
            })
        })
    }

    fn console<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: ConsoleRequest,
    ) -> HostFuture<'a, Result<ConsoleResponse, etas_host::HostError>>;

    fn approval<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: ApprovalRequest,
    ) -> HostFuture<'a, Result<ApprovalResponse, etas_host::HostError>>;

    fn policy<'a>(
        &'a self,
        operation: etas_host::execution::OperationContext,
        request: PolicyEvaluationRequest,
    ) -> HostFuture<'a, Result<PolicyResponse, etas_host::HostError>>;
}
