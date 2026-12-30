use crate::driver::scheduler::{HostOperation, HostOperationScope};
use std::{future::Future, rc::Rc, time::Instant};

use etas_host::{
    ApprovalResponse, BrowserProtocolResponse, CommandResponse, FilesystemResponse, HostError,
    HostErrorCode, HostOutcome, HostRequestId, HostRequestKind, HostTraceMetadata,
    HostTracePayload, HostTraceRequest, MemoryResponse, ModelResponse, PolicyResponse,
    SecretResponse, SessionResponse, StreamFailure, StreamResponse, TcpConnectResponse,
    TlsConnectResponse, ToolResponse, TraceContext, TraceEvent, console::ConsoleResponse,
};

use crate::{eval::EvalContext, orchestration::WorkflowEvent};

use etas_host::model::timing::ModelTimingRecorder;

pub(super) struct HostDispatch;

pub(in crate::driver) type ApprovalCall<'host> =
    std::pin::Pin<Box<dyn Future<Output = Result<ApprovalResponse, HostError>> + 'host>>;

pub(in crate::driver) struct PendingHostOperation<Response, Call> {
    request_id: HostRequestId,
    operation: etas_host::execution::OperationRegistration,
    owner: Rc<HostOperation>,
    started: Instant,
    model_timing: Option<ModelTimingRecorder>,
    call: Call,
    _response: std::marker::PhantomData<fn() -> Response>,
}

pub(in crate::driver) struct HostCompletion<Response> {
    request_id: HostRequestId,
    operation: etas_host::execution::OperationRegistration,
    owner: Rc<HostOperation>,
    started: Instant,
    model_timing: Option<ModelTimingRecorder>,
    result: Result<Response, HostError>,
}

fn command_pty_event(payload: &etas_host::CommandProcessPayload) -> Option<&etas_host::PtyEvent> {
    match payload {
        etas_host::CommandProcessPayload::PtyEvent(event) => Some(event),
        etas_host::CommandProcessPayload::PtyRead(delivery) => Some(delivery.event()),
        _ => None,
    }
}

impl HostDispatch {
    pub(in crate::driver) fn begin<Response, Call, Dispatch>(
        eval: &mut EvalContext<'_>,
        request_id: HostRequestId,
        kind: HostRequestKind,
        trace_payload: HostTracePayload,
        authority: etas_host::AuthorityContext,
        trace: TraceContext,
        call: Dispatch,
    ) -> Result<PendingHostOperation<Response, Call>, HostError>
    where
        Response: TraceableHostResponse,
        Call: Future<Output = Result<Response, HostError>>,
        Dispatch: FnOnce(etas_host::execution::OperationContext) -> Call,
    {
        let metadata =
            HostTraceMetadata::from_payload(&trace_payload, eval.host_trace_digest_key()?)?;
        let started_at_unix_micros = unix_timestamp_micros()?;
        let started = Instant::now();
        let scope = HostOperationScope::new(eval.task)?;
        let operation = scope
            .execution()
            .register(None, Some(request_id), trace.clone())?;
        let owner = HostOperation::new(
            scope,
            operation.context().operation(),
            crate::eval::host_completion::HostCompletionContext::capture(eval),
        );
        if let Err(error) = operation.begin_dispatch() {
            operation.complete(
                etas_host::execution::ExternalOutcome::NotDispatched,
                Vec::new(),
            )?;
            owner.finish_native()?;
            return Err(error);
        }
        eval.events
            .push(WorkflowEvent::HostTrace(TraceEvent::HostRequestStarted {
                id: request_id,
                kind,
                metadata,
                authority: Box::new(authority),
                trace,
                started_at_unix_micros,
            }));
        let context = operation.context().clone();
        let context = match &eval.task.host_resource_owner() {
            Some((_, owner)) => context.retain_resources_in_scope(owner),
            None => context.retain_resources_in_parent_scope()?,
        };
        let model_timing =
            (kind == HostRequestKind::Model).then(|| ModelTimingRecorder::new(started));
        let context = match &model_timing {
            Some(timing) => context.with_model_timing(timing.clone()),
            None => context,
        };
        let wants_text = kind == HostRequestKind::Model && eval.observes_model_text();
        let context = if wants_text {
            context.with_model_text(owner.subscribe_model_text(request_id))
        } else {
            context
        };
        let call = call(context);
        Ok(PendingHostOperation {
            request_id,
            operation,
            owner,
            started,
            model_timing,
            call,
            _response: std::marker::PhantomData,
        })
    }

    pub(in crate::driver) async fn poll<Response, Call>(
        pending: PendingHostOperation<Response, Call>,
    ) -> HostCompletion<Response>
    where
        Response: TraceableHostResponse,
        Call: Future<Output = Result<Response, HostError>>,
    {
        let PendingHostOperation {
            request_id,
            operation,
            owner,
            started,
            model_timing,
            call,
            _response: _,
        } = pending;
        let result = call.await;
        if let Some(timing) = &model_timing {
            timing.host_ready();
        }
        let result = match result {
            Ok(response) => {
                let response_id = response.response_id();
                if response_id != request_id {
                    Err(HostError::new(
                        HostErrorCode::InvalidResponse,
                        "host response id does not match the originating request id",
                    )
                    .with_detail("request_id", request_id.0.to_string())
                    .with_detail("response_id", response_id.0.to_string()))
                } else {
                    Ok(response)
                }
            }
            Err(error) => Err(error),
        };
        HostCompletion {
            request_id,
            operation,
            owner,
            started,
            model_timing,
            result,
        }
    }

    pub(in crate::driver) fn finish<Response>(
        eval: &mut EvalContext<'_>,
        completion: HostCompletion<Response>,
    ) -> Result<Response, HostError>
    where
        Response: TraceableHostResponse,
    {
        Self::finish_with_pty(eval, completion, None)
    }

    pub(super) fn finish_process(
        eval: &mut EvalContext<'_>,
        completion: HostCompletion<etas_host::CommandProcessResponse>,
        request: &etas_host::CommandProcessRequest,
    ) -> Result<etas_host::CommandProcessResponse, HostError> {
        use etas_host::context::trace::event::PtyTraceResult;
        use etas_host::{
            CommandProcessOperation, CommandProcessPayload, PtyEvent, PtyExitStatus, PtyOperation,
        };
        let CommandProcessOperation::Pty(op) = &request.operation else {
            return Self::finish(eval, completion);
        };
        let payload = completion
            .result
            .as_ref()
            .ok()
            .and_then(|r| r.result.as_ref().ok());
        let (session, result, bytes, code, signal) = match (op, payload) {
            (PtyOperation::Start { .. }, Some(CommandProcessPayload::PtyHandle { id })) => {
                (Some(id.to_owned()), "started", None, None, None)
            }
            (
                PtyOperation::Reconnect { process, .. },
                Some(CommandProcessPayload::PtyHandle { id }),
            ) if process == id => (Some(id.to_owned()), "reconnected", None, None, None),
            (PtyOperation::Read { process, .. }, Some(payload))
                if command_pty_event(payload).is_some() =>
            {
                let (result, bytes, code, signal) =
                    match command_pty_event(payload).expect("PTY event") {
                        PtyEvent::Output(data) => ("output", Some(data.len()), None, None),
                        PtyEvent::Stopped => ("stopped", None, None, None),
                        PtyEvent::Exited(PtyExitStatus::Code(code)) => {
                            ("exited", None, Some(*code), None)
                        }
                        PtyEvent::Exited(PtyExitStatus::Signal(code)) => {
                            ("exited", None, None, Some(*code))
                        }
                    };
                (Some(process.clone()), result, bytes, code, signal)
            }
            (PtyOperation::Write { process, bytes }, Some(CommandProcessPayload::Unit)) => (
                Some(process.clone()),
                "written",
                Some(bytes.len()),
                None,
                None,
            ),
            (PtyOperation::Resize { process, .. }, Some(CommandProcessPayload::Unit)) => {
                (Some(process.clone()), "resized", None, None, None)
            }
            (PtyOperation::Stop { process }, Some(CommandProcessPayload::Unit)) => {
                (Some(process.clone()), "stop", None, None, None)
            }
            (PtyOperation::Start { .. }, _) => (None, "failed", None, None, None),
            (
                PtyOperation::Reconnect { process, .. }
                | PtyOperation::Read { process, .. }
                | PtyOperation::Write { process, .. }
                | PtyOperation::Resize { process, .. }
                | PtyOperation::Stop { process },
                _,
            ) => (Some(process.clone()), "failed", None, None, None),
        };
        let meta = PtyTraceResult {
            session,
            result,
            bytes,
            code,
            signal,
        };
        let response = Self::finish_with_pty(eval, completion, Some(meta))?;
        if let Some(recording) = &eval.pty_recording
            && let PtyOperation::Read { process, .. } = op
            && let Ok(payload) = &response.result
            && let Some(PtyEvent::Output(bytes)) = command_pty_event(payload)
        {
            recording
                .record(request, process, "returned", bytes)
                .map_err(|_| {
                    HostError::new(
                        HostErrorCode::IoFailure,
                        "could not save private PTY recording",
                    )
                })?;
        }
        Ok(response)
    }

    fn finish_with_pty<Response>(
        eval: &mut EvalContext<'_>,
        completion: HostCompletion<Response>,
        pty: Option<etas_host::context::trace::event::PtyTraceResult>,
    ) -> Result<Response, HostError>
    where
        Response: TraceableHostResponse,
    {
        let HostCompletion {
            request_id,
            operation,
            owner,
            started,
            model_timing,
            result,
        } = completion;
        let model_timing = model_timing.map(|timing| Box::new(timing.completion_dispatched()));
        let outcome = match &result {
            Ok(response) => response.outcome(),
            Err(error) => HostOutcome::Failed(error.clone()),
        };
        let outcome = match (&pty, outcome) {
            (Some(_), HostOutcome::Failed(error)) => {
                let mut public_error = HostError::new(error.code, "terminal operation failed");
                if let Some(detail) = error.details.iter().find(|d| {
                    d.key == "pty_code"
                        && matches!(
                            d.value.as_str(),
                            "busy"
                                | "closed"
                                | "io"
                                | "invalid_input"
                                | "unsupported"
                                | "output_incomplete"
                                | "cleanup_failed"
                        )
                }) {
                    public_error = public_error.with_detail("pty_code", detail.value.clone());
                }
                HostOutcome::Failed(public_error)
            }
            (_, other) => other,
        };
        let external = match &result {
            Ok(response) => response.external_outcome(),
            Err(_) => etas_host::execution::ExternalOutcome::Unknown,
        };
        if let etas_host::execution::ExternalOutcome::StorageWrite(evidence) = &external {
            eval.storage_writes
                .push(crate::orchestration::StorageWriteRecord {
                    request: request_id.0,
                    evidence: evidence.clone(),
                });
            eval.events.push(WorkflowEvent::StorageWrite {
                request: request_id,
                evidence: evidence.clone(),
            });
        }
        operation.complete(external, Vec::new())?;
        owner.finish_native()?;
        let finished_at_unix_micros = unix_timestamp_micros()?;
        let duration_micros = u64::try_from(started.elapsed().as_micros()).map_err(|_| {
            HostError::new(
                HostErrorCode::InvalidResponse,
                "host request duration exceeded trace ABI range",
            )
        })?;
        eval.events
            .push(WorkflowEvent::HostTrace(TraceEvent::HostRequestFinished {
                model_timing,
                pty,
                id: request_id,
                outcome,
                command_isolation: result
                    .as_ref()
                    .ok()
                    .and_then(|response| response.command_isolation()),
                finished_at_unix_micros,
                duration_micros,
            }));
        eval.task.host_execution().signal()?.check()?;
        result
    }

    pub(super) async fn execute<Response, Call, Dispatch>(
        eval: &mut EvalContext<'_>,
        request_id: HostRequestId,
        kind: HostRequestKind,
        trace_payload: HostTracePayload,
        authority: etas_host::AuthorityContext,
        trace: TraceContext,
        call: Dispatch,
    ) -> Result<Response, HostError>
    where
        Response: TraceableHostResponse,
        Call: Future<Output = Result<Response, HostError>>,
        Dispatch: FnOnce(etas_host::execution::OperationContext) -> Call,
    {
        let pending = Self::begin(
            eval,
            request_id,
            kind,
            trace_payload,
            authority,
            trace,
            call,
        )?;
        let completion = Self::poll(pending).await;
        Self::finish(eval, completion)
    }

    pub(super) async fn execute_approval<Call, Dispatch>(
        eval: &mut EvalContext<'_>,
        request: etas_host::ApprovalRequest,
        authority: etas_host::AuthorityContext,
        call: Dispatch,
    ) -> Result<ApprovalResponse, HostError>
    where
        Call: Future<Output = Result<ApprovalResponse, HostError>> + Send,
        Dispatch: FnOnce(etas_host::execution::OperationContext) -> Call,
    {
        let pending = Self::begin_approval(eval, request, authority, call)?;
        let completion = Self::poll(pending).await;
        Self::finish(eval, completion)
    }

    pub(in crate::driver) fn begin_approval<'host, Call, Dispatch>(
        eval: &mut EvalContext<'_>,
        request: etas_host::ApprovalRequest,
        authority: etas_host::AuthorityContext,
        call: Dispatch,
    ) -> Result<PendingHostOperation<ApprovalResponse, ApprovalCall<'host>>, HostError>
    where
        Call: Future<Output = Result<ApprovalResponse, HostError>> + 'host,
        Dispatch: FnOnce(etas_host::execution::OperationContext) -> Call,
    {
        let id = request.id;
        let trace = request.trace.clone();
        let trace_payload = request.trace_payload();
        let metadata =
            HostTraceMetadata::from_payload(&trace_payload, eval.host_trace_digest_key()?)?;
        eval.events
            .push(WorkflowEvent::HostTrace(TraceEvent::ApprovalRequested {
                id,
                metadata,
                trace: trace.clone(),
            }));
        let expected = request;
        let budget = eval.host_budget();
        let checked_call = move |operation| {
            let call = call(operation);
            Box::pin(async move {
                let response = await_approval_response(call, budget).await?;
                validate_approval_response(&expected, &response)?;
                Ok(response)
            }) as ApprovalCall<'host>
        };
        Self::begin(
            eval,
            id,
            HostRequestKind::Approval,
            trace_payload,
            authority,
            trace,
            checked_call,
        )
    }
}

impl<Response, Call> PendingHostOperation<Response, Call> {
    pub(in crate::driver) fn operation_state(&self) -> Rc<HostOperation> {
        self.owner.clone()
    }
    pub(in crate::driver) fn operation_id(&self) -> etas_host::execution::OperationId {
        self.operation.context().operation()
    }
}

async fn await_approval_response(
    call: impl Future<Output = Result<ApprovalResponse, HostError>>,
    budget: etas_host::ExecutionBudget,
) -> Result<ApprovalResponse, HostError> {
    budget.check_time()?;
    match budget.deadline()? {
        Some(deadline) => tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => Err(HostError::new(
                HostErrorCode::BudgetExceeded,
                "approval input exceeded the run-owned time budget",
            )),
            response = call => response,
        },
        None => call.await,
    }
}

fn unix_timestamp_micros() -> Result<u64, HostError> {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| {
            HostError::new(
                HostErrorCode::ProviderUnavailable,
                "system clock is earlier than the Unix epoch required by host tracing",
            )
        })?;
    u64::try_from(elapsed.as_micros()).map_err(|_| {
        HostError::new(
            HostErrorCode::ProviderUnavailable,
            "system clock timestamp exceeds host trace ABI range",
        )
    })
}

pub(super) trait TraceableHostResponse: etas_host::execution::OperationResponse {
    fn response_id(&self) -> HostRequestId;
    fn outcome(&self) -> HostOutcome;
    fn command_isolation(&self) -> Option<etas_host::CommandIsolationReport> {
        None
    }
}

impl TraceableHostResponse for etas_host::compiler::CompilerResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }
    fn outcome(&self) -> HostOutcome {
        match &self.result {
            Err(etas_host::compiler::CompilerFailure::Service { .. }) => {
                HostOutcome::Failed(HostError::new(
                    HostErrorCode::ProviderUnavailable,
                    "compiler service failed",
                ))
            }
            _ => HostOutcome::Succeeded,
        }
    }
}

macro_rules! result_response {
    ($response:ty) => {
        impl TraceableHostResponse for $response {
            fn response_id(&self) -> HostRequestId {
                self.id
            }

            fn outcome(&self) -> HostOutcome {
                match &self.result {
                    Ok(_) => HostOutcome::Succeeded,
                    Err(error) => HostOutcome::Failed(error.clone()),
                }
            }
        }
    };
}

result_response!(ToolResponse);
result_response!(MemoryResponse);
result_response!(SessionResponse);
result_response!(FilesystemResponse);
result_response!(TcpConnectResponse);
result_response!(TlsConnectResponse);
result_response!(SecretResponse);
result_response!(etas_host::EntropyResponse);
result_response!(etas_host::ClockResponse);
impl TraceableHostResponse for etas_host::ui::Response {
    fn response_id(&self) -> HostRequestId {
        self.id
    }
    fn outcome(&self) -> HostOutcome {
        use etas_host::ui::Error;
        match self.result {
            Ok(_) => HostOutcome::Succeeded,
            Err(error) => HostOutcome::Failed(
                HostError::new(
                    match error {
                        Error::Denied | Error::WrongOwner => HostErrorCode::AuthorityDenied,
                        Error::Unsupported => HostErrorCode::Unsupported,
                        Error::LimitExceeded | Error::QueueFull => HostErrorCode::BudgetExceeded,
                        Error::InvalidInput => HostErrorCode::InvalidRequest,
                        _ => HostErrorCode::IoFailure,
                    },
                    "desktop operation failed",
                )
                .with_detail("ui_error", format!("{error:?}")),
            ),
        }
    }
}

impl TraceableHostResponse for etas_host::ClipboardResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }
    fn outcome(&self) -> HostOutcome {
        match self.result {
            Ok(_) => HostOutcome::Succeeded,
            Err(error) => HostOutcome::Failed(
                HostError::new(
                    match error {
                        etas_host::ClipboardError::Denied => HostErrorCode::AuthorityDenied,
                        etas_host::ClipboardError::Unavailable => {
                            HostErrorCode::ProviderUnavailable
                        }
                        etas_host::ClipboardError::WriteFailed
                        | etas_host::ClipboardError::ReadFailed => HostErrorCode::IoFailure,
                        etas_host::ClipboardError::InvalidData => HostErrorCode::InvalidRequest,
                        etas_host::ClipboardError::LimitExceeded => HostErrorCode::BudgetExceeded,
                    },
                    "clipboard operation failed",
                )
                .with_detail("clipboard_error", error.as_str()),
            ),
        }
    }
}
result_response!(BrowserProtocolResponse);

impl TraceableHostResponse for etas_host::memory::MemoryWriteResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }
    fn outcome(&self) -> HostOutcome {
        use etas_host::{
            WriteOutcome,
            memory::{MemoryNotCommitted, MemoryWriteResult},
        };
        match &self.result {
            Err(error)
            | Ok(MemoryWriteResult::Outcome(WriteOutcome::Unknown { error, .. }))
            | Ok(MemoryWriteResult::Outcome(WriteOutcome::NotCommitted {
                reason: MemoryNotCommitted::Rejected(error),
                ..
            })) => HostOutcome::Failed(error.clone()),
            Ok(_) => HostOutcome::Succeeded,
        }
    }
}

impl TraceableHostResponse for etas_host::session::SessionWriteResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }
    fn outcome(&self) -> HostOutcome {
        use etas_host::{WriteOutcome, session::SessionWriteResult};
        match &self.result {
            Err(error)
            | Ok(SessionWriteResult::Context(WriteOutcome::Unknown { error, .. }))
            | Ok(SessionWriteResult::Context(WriteOutcome::NotCommitted {
                reason: etas_host::session::SessionContextRejection::Rejected(error),
                ..
            }))
            | Ok(SessionWriteResult::Outcome(WriteOutcome::Unknown { error, .. }))
            | Ok(SessionWriteResult::Outcome(WriteOutcome::NotCommitted {
                reason: error, ..
            })) => HostOutcome::Failed(error.clone()),
            Ok(_) => HostOutcome::Succeeded,
        }
    }
}

impl TraceableHostResponse for CommandResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        match &self.result {
            Ok(_) => HostOutcome::Succeeded,
            Err(error) => HostOutcome::Failed(error.clone()),
        }
    }

    fn command_isolation(&self) -> Option<etas_host::CommandIsolationReport> {
        self.result
            .as_ref()
            .ok()
            .map(|output| output.isolation.clone())
    }
}

impl TraceableHostResponse for etas_host::CommandProcessResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        match &self.result {
            Ok(_) => HostOutcome::Succeeded,
            Err(error) => HostOutcome::Failed(error.clone()),
        }
    }

    fn command_isolation(&self) -> Option<etas_host::CommandIsolationReport> {
        self.isolation.clone()
    }
}

impl TraceableHostResponse for ModelResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        match &self.result {
            Ok(_) => HostOutcome::Succeeded,
            Err(error) => HostOutcome::Failed(error.clone()),
        }
    }
}

impl TraceableHostResponse for ConsoleResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        HostOutcome::Succeeded
    }
}

impl TraceableHostResponse for PolicyResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        HostOutcome::Succeeded
    }
}

impl TraceableHostResponse for ApprovalResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        HostOutcome::Succeeded
    }
}

impl TraceableHostResponse for StreamResponse {
    fn response_id(&self) -> HostRequestId {
        self.id
    }

    fn outcome(&self) -> HostOutcome {
        match &self.result {
            Ok(_) => HostOutcome::Succeeded,
            Err(StreamFailure::Cancelled) => HostOutcome::Cancelled {
                reason: "stream operation was cancelled".to_owned(),
            },
            Err(StreamFailure::Busy) => HostOutcome::Failed(
                HostError::new(HostErrorCode::InvalidRequest, "byte stream is busy")
                    .with_detail("stream_failure", "busy"),
            ),
            Err(StreamFailure::TimedOut) => HostOutcome::Failed(HostError::new(
                HostErrorCode::TimedOut,
                "stream operation timed out",
            )),
            Err(StreamFailure::Closed) => {
                HostOutcome::Failed(HostError::new(HostErrorCode::Closed, "stream is closed"))
            }
            Err(StreamFailure::Interrupted) => HostOutcome::Failed(HostError::new(
                HostErrorCode::Interrupted,
                "stream operation was interrupted",
            )),
            Err(StreamFailure::LimitExceeded { limit_bytes }) => HostOutcome::Failed(
                HostError::new(
                    HostErrorCode::InvalidResponse,
                    "stream read exceeded the configured byte limit",
                )
                .with_detail("limit_bytes", limit_bytes.to_string()),
            ),
            Err(StreamFailure::Host(error)) => HostOutcome::Failed(error.clone()),
        }
    }
}

fn validate_approval_response(
    request: &etas_host::ApprovalRequest,
    response: &ApprovalResponse,
) -> Result<(), HostError> {
    if response.id != request.id {
        return Err(HostError::new(
            HostErrorCode::InvalidResponse,
            "approval response id does not match the originating request id",
        )
        .with_detail("request_id", request.id.0.to_string())
        .with_detail("response_id", response.id.0.to_string()));
    }
    let etas_host::ApprovalDecision::Approved { grant } = &response.decision else {
        return Ok(());
    };
    if grant.id != request.id {
        return Err(HostError::new(
            HostErrorCode::InvalidResponse,
            "approval grant id does not match the originating request id",
        )
        .with_detail("request_id", request.id.0.to_string())
        .with_detail("grant_id", grant.id.0.to_string()));
    }
    let mut accepted: Vec<&etas_host::HostActionGrant> = Vec::new();
    for grant in &grant.grants {
        if accepted.contains(&grant) {
            return Err(HostError::new(
                HostErrorCode::InvalidResponse,
                "approval response contains a duplicate authority grant",
            ));
        }
        if !request.requested_grants.contains(grant) {
            return Err(HostError::new(
                HostErrorCode::InvalidResponse,
                "approval response grants authority outside the request",
            ));
        }
        accepted.push(grant);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn pending_approval_obeys_the_run_owned_deadline() {
        let budget = etas_host::ExecutionBudget::start(etas_host::Budget {
            time: Some(etas_host::TimeBudget { max_millis: 20 }),
            ..Default::default()
        });
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            await_approval_response(std::future::pending(), budget),
        )
        .await
        .expect("approval future must not outlive its budget");
        assert_eq!(result.unwrap_err().code, HostErrorCode::BudgetExceeded);
    }

    #[test]
    fn approval_validation_rejects_replayed_grant_id() {
        let requested = etas_host::HostActionGrant::allow("Console", "stdout_write");
        let request = etas_host::ApprovalRequest {
            id: HostRequestId(12),
            reason: "approve console".to_owned(),
            requested_grants: vec![requested.clone()],
            trace: TraceContext::root(etas_host::TraceId(1)),
        };
        let response = ApprovalResponse {
            id: request.id,
            decision: etas_host::ApprovalDecision::Approved {
                grant: etas_host::ApprovalGrant {
                    id: HostRequestId(11),
                    grants: vec![requested],
                },
            },
        };

        let error = validate_approval_response(&request, &response)
            .expect_err("a grant from another approval request must be rejected");
        assert_eq!(error.code, HostErrorCode::InvalidResponse);
        assert!(error.message.contains("approval grant id does not match"));
    }
}
