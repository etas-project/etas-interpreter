use std::{future::Future, pin::Pin};

use etas_host::{
    BrowserProtocolOperation, BrowserProtocolPayload, BrowserProtocolResponse, CommandProcessEvent,
    CommandProcessOperation, CommandProcessPayload, CommandProcessResponse, FilesystemEntry,
    FilesystemOperation, FilesystemResponse, HostError, HostRequestKind, HostTraceRequest,
    HostValue, PolicySubject, SecretPayload, SecretResponse, StreamFailure, StreamOperation,
    StreamPayload, StreamRead, StreamResponse, TcpConnectResponse, TlsConnectResponse,
};

use crate::{
    control::{ControlSignal, HostBoundaryDecode, HostBoundaryRequest, PendingHostBoundary},
    eval::{EvalContext, machine::EvalMachine},
    host::HostServices,
    value::{HostHandleValue, InterpValue, ListValue, RecordValue},
};

use super::{
    error::{format_host_error, retry_or_report},
    host_dispatch::{HostCompletion, HostDispatch, PendingHostOperation, TraceableHostResponse},
};

enum HostBoundaryFailure {
    Host(HostError),
    Stream(StreamFailure),
    FileReadLimit {
        max_bytes: usize,
    },
    DirectoryListLimit {
        max_entries: usize,
        max_bytes: usize,
    },
}

pub(in crate::driver) enum HostBoundaryDispatchStart<'host> {
    Complete(Option<ControlSignal>),
    Pending(Box<PendingHostBoundaryDispatch<'host>>),
}

pub(in crate::driver) struct PendingHostBoundaryDispatch<'host> {
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    operation: std::rc::Rc<crate::driver::scheduler::HostOperation>,
    future: Pin<Box<dyn Future<Output = HostBoundaryCompletion> + 'host>>,
}

pub(in crate::driver) struct CompletedHostBoundaryDispatch {
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    completion: HostBoundaryCompletion,
}

enum HostBoundaryCompletion {
    Filesystem(HostCompletion<FilesystemResponse>),
    CommandProcess(HostCompletion<CommandProcessResponse>),
    Tcp(HostCompletion<TcpConnectResponse>),
    Stream(HostCompletion<StreamResponse>),
    Tls(HostCompletion<TlsConnectResponse>),
    Secret(HostCompletion<SecretResponse>),
    Entropy(HostCompletion<etas_host::EntropyResponse>),
    Clock(HostCompletion<etas_host::ClockResponse>),
    Clipboard(HostCompletion<etas_host::ClipboardResponse>),
    Ui(HostCompletion<etas_host::ui::Response>),
    Browser(HostCompletion<BrowserProtocolResponse>),
}

pub(in crate::driver) async fn begin<'host>(
    eval: &mut EvalContext<'_>,
    _host: &'host dyn HostServices,
    boundary: PendingHostBoundary,
    _machine: &mut EvalMachine,
) -> HostBoundaryDispatchStart<'host> {
    let kind = host_boundary_kind(&boundary.request);
    let key = match host_boundary_key(eval, &boundary) {
        Ok(key) => key,
        Err(fault) => {
            return HostBoundaryDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(
                fault,
            ))));
        }
    };
    let occurrence = crate::orchestration::BoundaryOccurrenceId::HostRequest(
        host_boundary_request_id(&boundary.request),
    );
    if eval.completed_host_boundary_kind(&occurrence) == Some("pty.unavailable") {
        return HostBoundaryDispatchStart::Complete(Some(ControlSignal::runtime_fault(
            "terminal replay unavailable: a managed session cannot be re-executed from checkpoint metadata",
            boundary.span,
        )));
    }
    let trace_subject = match host_boundary_policy_subject(&boundary.request) {
        Ok(subject) => subject,
        Err(error) => {
            return HostBoundaryDispatchStart::Complete(Some(ControlSignal::missing_checked_fact(
                error.message,
                boundary.span,
            )));
        }
    };
    if let Some(key) = &key {
        let failure_kind = primitive_failure_kind(&boundary.request);
        let replay_failure = failure_kind.is_some()
            && eval.completed_host_boundary_kind(&occurrence) == failure_kind;
        let replay_kind = if replay_failure {
            failure_kind.unwrap()
        } else {
            kind
        };
        let replay = if let Some(ty) = source_filesystem_result_type(boundary.decode) {
            replay_typed_filesystem_result(eval, &occurrence, replay_kind, key, ty, boundary.span)
        } else {
            eval.completed_host_boundary_result(&occurrence, replay_kind, key, boundary.span)
        };
        match replay {
            Ok(Some(value)) => {
                let signal = if replay_failure {
                    resume_primitive_error(eval, boundary, value)
                } else {
                    eval.resume_host_signal(boundary, value)
                };
                return HostBoundaryDispatchStart::Complete(Some(signal));
            }
            Ok(None) => (),
            Err(fault) => {
                return HostBoundaryDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(
                    fault,
                ))));
            }
        }
    }
    let subjects = host_boundary_admission_subjects(&boundary.request, trace_subject);
    let budget = host_boundary_budget(&boundary.request).clone();
    let checks = subjects
        .into_iter()
        .map(|subject| (eval.boundary_policy_ref(), subject))
        .collect();
    HostBoundaryDispatchStart::Complete(Some(super::authorization::prepare(
        eval,
        crate::control::NativeBoundaryTarget::Host {
            pending: boundary,
            key,
        },
        checks,
        budget,
    )))
}

pub(in crate::driver) fn authorization_failure(
    eval: &mut EvalContext<'_>,
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    error: HostError,
) -> ControlSignal {
    if matches!(boundary.request, HostBoundaryRequest::Clipboard(_)) {
        return clipboard_failure(eval, boundary, key, error);
    }
    if primitive_failure_kind(&boundary.request).is_some() {
        return primitive_failure(eval, boundary, key, error);
    }
    if matches!(
        &boundary.request,
        HostBoundaryRequest::MemoryWrite(_)
            | HostBoundaryRequest::SessionHistory(_)
            | HostBoundaryRequest::SessionContext(_)
    ) {
        return eval.storage_error_with_continuation(error, boundary.span, boundary.continuation);
    }
    ControlSignal::runtime_fault(
        super::policy::policy_failure_message(host_boundary_kind(&boundary.request), &error),
        boundary.span,
    )
}

pub(in crate::driver) async fn begin_authorized<'host>(
    eval: &mut EvalContext<'_>,
    host: &'host dyn HostServices,
    mut boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    machine: &mut EvalMachine,
) -> HostBoundaryDispatchStart<'host> {
    let kind = host_boundary_kind(&boundary.request);
    boundary.request.bind_authority(eval.host_authority());
    if let Err(error) = host_boundary_budget(&boundary.request).check_time() {
        if matches!(boundary.request, HostBoundaryRequest::Clipboard(_)) {
            return HostBoundaryDispatchStart::Complete(Some(clipboard_failure(
                eval, boundary, key, error,
            )));
        }
        if primitive_failure_kind(&boundary.request).is_some() {
            return HostBoundaryDispatchStart::Complete(Some(primitive_failure(
                eval, boundary, key, error,
            )));
        }
        if matches!(
            &boundary.request,
            HostBoundaryRequest::MemoryWrite(_)
                | HostBoundaryRequest::SessionHistory(_)
                | HostBoundaryRequest::SessionContext(_)
        ) {
            return HostBoundaryDispatchStart::Complete(Some(
                eval.storage_error_with_continuation(error, boundary.span, boundary.continuation),
            ));
        }
        return HostBoundaryDispatchStart::Complete(retry_or_report(
            eval,
            machine,
            boundary.continuation,
            boundary.span,
            format!("{kind} host boundary failed: {}", format_host_error(&error)),
        ));
    }
    match boundary.request.clone() {
        HostBoundaryRequest::SessionContext(request) => HostBoundaryDispatchStart::Complete(Some(
            super::session_context::dispatch(eval, host, boundary, request).await,
        )),
        HostBoundaryRequest::SessionHistory(request) => HostBoundaryDispatchStart::Complete(Some(
            super::session_history::dispatch(eval, host, boundary, request).await,
        )),
        HostBoundaryRequest::MemoryWrite(request) => HostBoundaryDispatchStart::Complete(Some(
            super::memory_commit::dispatch(eval, host, boundary, request).await,
        )),
        HostBoundaryRequest::Filesystem(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Filesystem,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.filesystem(operation, request),
        ) {
            Ok(pending) => {
                pending_boundary(boundary, key, pending, HostBoundaryCompletion::Filesystem)
            }
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::CommandProcess(request) => {
            let completion_key = if matches!(request.operation, CommandProcessOperation::Pty(_)) {
                if let Some(key) = key
                    && let Err(fault) = eval.record_completed_host_boundary(
                        crate::orchestration::BoundaryOccurrenceId::HostRequest(request.id),
                        "pty.unavailable",
                        key,
                        crate::orchestration::CompletedHostBoundaryResult::Host(HostValue::Unit),
                        boundary.span,
                    )
                {
                    return HostBoundaryDispatchStart::Complete(Some(ControlSignal::Fault(
                        Box::new(fault),
                    )));
                }
                None
            } else {
                key
            };
            let recording = eval.pty_recording.clone();
            match HostDispatch::begin(
                eval,
                request.id,
                HostRequestKind::Command,
                request.trace_payload(),
                request.authority.clone(),
                request.trace.clone(),
                |operation| async move {
                    if let Some(recording) = recording
                        && let CommandProcessOperation::Pty(etas_host::PtyOperation::Write {
                            process,
                            bytes,
                        }) = &request.operation
                    {
                        recording
                            .record(&request, process, "submitted", bytes)
                            .map_err(|_| {
                                HostError::new(
                                    etas_host::HostErrorCode::IoFailure,
                                    "could not save private PTY recording",
                                )
                            })?;
                    }
                    host.command_process(operation, request).await
                },
            ) {
                Ok(pending) => pending_boundary(
                    boundary,
                    completion_key,
                    pending,
                    HostBoundaryCompletion::CommandProcess,
                ),
                Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                    eval,
                    machine,
                    boundary,
                    completion_key,
                    Err(HostBoundaryFailure::Host(error)),
                )),
            }
        }
        HostBoundaryRequest::Tcp(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Tcp,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| async move {
                host.tcp(operation.retain_resources_in_parent_scope()?, request)
                    .await
            },
        ) {
            Ok(pending) => pending_boundary(boundary, key, pending, HostBoundaryCompletion::Tcp),
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::Stream(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Stream,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.stream(operation, request),
        ) {
            Ok(pending) => pending_boundary(boundary, key, pending, HostBoundaryCompletion::Stream),
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::Tls(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Tls,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.tls(operation, request),
        ) {
            Ok(pending) => pending_boundary(boundary, key, pending, HostBoundaryCompletion::Tls),
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::Secret(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Secret,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.secret(operation, request),
        ) {
            Ok(pending) => pending_boundary(boundary, key, pending, HostBoundaryCompletion::Secret),
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::Entropy(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Random,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.entropy(operation, request),
        ) {
            Ok(pending) => {
                pending_boundary(boundary, key, pending, HostBoundaryCompletion::Entropy)
            }
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::Clock(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Clock,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.clock(operation, request),
        ) {
            Ok(pending) => pending_boundary(boundary, key, pending, HostBoundaryCompletion::Clock),
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
        HostBoundaryRequest::Ui(request) => {
            let service = eval.ui_service(host, &request);
            match HostDispatch::begin(
                eval,
                request.id,
                HostRequestKind::Ui,
                request.trace_payload(),
                request.authority.clone(),
                request.trace.clone(),
                |operation| async move {
                    match service {
                        Some((service, admitted)) => {
                            let response = service.call(request, &operation).await?;
                            // A nested denied/busy open never owns the outer app.
                            if response.result.is_ok()
                                && let Some(admitted) = admitted
                            {
                                admitted.set(true);
                            }
                            Ok(response)
                        }
                        None => Ok(etas_host::ui::Response {
                            id: request.id,
                            result: Err(etas_host::ui::Error::Unsupported),
                        }),
                    }
                },
            ) {
                Ok(pending) => pending_boundary(boundary, key, pending, HostBoundaryCompletion::Ui),
                Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                    eval,
                    machine,
                    boundary,
                    key,
                    Err(HostBoundaryFailure::Host(error)),
                )),
            }
        }
        HostBoundaryRequest::Clipboard(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Clipboard,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.clipboard(operation, request),
        ) {
            Ok(pending) => {
                pending_boundary(boundary, key, pending, HostBoundaryCompletion::Clipboard)
            }
            Err(error) => HostBoundaryDispatchStart::Complete(Some(clipboard_failure(
                eval, boundary, key, error,
            ))),
        },
        HostBoundaryRequest::Browser(request) => match HostDispatch::begin(
            eval,
            request.id,
            HostRequestKind::Browser,
            request.trace_payload(),
            request.authority.clone(),
            request.trace.clone(),
            |operation| host.browser(operation, request),
        ) {
            Ok(pending) => {
                pending_boundary(boundary, key, pending, HostBoundaryCompletion::Browser)
            }
            Err(error) => HostBoundaryDispatchStart::Complete(finish_result(
                eval,
                machine,
                boundary,
                key,
                Err(HostBoundaryFailure::Host(error)),
            )),
        },
    }
}

pub(in crate::driver) fn finish(
    eval: &mut EvalContext<'_>,
    machine: &mut EvalMachine,
    completed: CompletedHostBoundaryDispatch,
) -> Option<ControlSignal> {
    let CompletedHostBoundaryDispatch {
        boundary,
        mut key,
        completion,
    } = completed;
    let result = match completion {
        HostBoundaryCompletion::Filesystem(completion) => {
            match HostDispatch::finish(eval, completion) {
                Ok(response) => match (response.result, boundary.decode) {
                    (
                        Ok(FilesystemEntry::LimitedEntries(
                            etas_host::BoundedDirectoryList::LimitExceeded {
                                max_entries,
                                max_bytes,
                            },
                        )),
                        HostBoundaryDecode::DirectoryListLimited {
                            max_entries: expected_entries,
                            max_bytes: expected_bytes,
                        },
                    ) if max_entries == expected_entries && max_bytes == expected_bytes => {
                        Err(HostBoundaryFailure::DirectoryListLimit {
                            max_entries,
                            max_bytes,
                        })
                    }
                    (
                        Ok(FilesystemEntry::LimitedRead(
                            etas_host::BoundedFileRead::LimitExceeded { max_bytes },
                        )),
                        HostBoundaryDecode::FileReadLimited {
                            max_bytes: expected,
                        },
                    ) if max_bytes == expected => {
                        Err(HostBoundaryFailure::FileReadLimit { max_bytes })
                    }
                    (Ok(entry), decode) if let Some(ty) = source_filesystem_result_type(decode) => {
                        let HostBoundaryRequest::Filesystem(request) = &boundary.request else {
                            unreachable!("filesystem completion has a filesystem request");
                        };
                        let decoded = source_filesystem_payload(&request.operation, decode, entry)
                            .and_then(|payload| {
                                let receipt = key.as_ref().map(|_| payload.clone());
                                eval.plan.dispatch.host_codecs().decode_limited(payload, ty, &eval.storage_limits)
                                    .map(|value| (value, receipt))
                            });
                        Ok(match decoded {
                            Ok((value, receipt)) => {
                                if let (Some(key), Some(wire)) = (key.take(), receipt)
                                    && let Err(fault) = eval.record_completed_host_boundary(
                                        crate::orchestration::BoundaryOccurrenceId::HostRequest(request.id),
                                        host_boundary_kind(&boundary.request),
                                        key,
                                        crate::orchestration::CompletedHostBoundaryResult::Host(wire),
                                        boundary.span,
                                    )
                                {
                                    return Some(ControlSignal::Fault(Box::new(fault)));
                                }
                                Ok(value)
                            }
                            Err(reason) => Err(reason),
                        })
                    }
                    (Ok(FilesystemEntry::FileStream(file)), HostBoundaryDecode::SourceFileStream { result_type }) => {
                        let HostBoundaryRequest::Filesystem(request) = &boundary.request else { unreachable!() };
                        let FilesystemOperation::Open { path, mode } = &request.operation else { unreachable!() };
                        Ok(if file.path() != *path || file.mode() != *mode {
                            Err("Fs.open response has a different region, path or mode".into())
                        } else {
                            crate::value::host_handle::source_handle(eval.plan.dispatch.host_codecs(), result_type, "connection", |ty| HostHandleValue::file_stream(ty, file))
                        })
                    }
                    (Ok(entry), decode) => {
                        Ok(host_boundary_value_from_filesystem_entry(decode, entry))
                    }
                    (Err(error), _) => Err(HostBoundaryFailure::Host(error)),
                },
                Err(error) => Err(HostBoundaryFailure::Host(error)),
            }
        }
        HostBoundaryCompletion::CommandProcess(completion) => {
            let HostBoundaryRequest::CommandProcess(request) = &boundary.request else { unreachable!() };
            match HostDispatch::finish_process(eval, completion, request) {
                Ok(response) => response
                    .result
                    .map(|payload| {
                        host_boundary_value_from_command_process(
                            &request.operation,
                            boundary.decode,
                            payload,
                            eval.plan.dispatch.host_codecs(),
                            &eval.storage_limits,
                        )
                    })
                    .map_err(HostBoundaryFailure::Host),
                Err(error) => Err(HostBoundaryFailure::Host(error)),
            }
        }
        HostBoundaryCompletion::Tcp(completion) => match HostDispatch::finish(eval, completion) {
            Ok(response) => response
                .result
                .map(|stream| {
                    if let HostBoundaryDecode::SourceConnection { result_type } = boundary.decode {
                        return crate::value::host_handle::source_handle(
                            eval.plan.dispatch.host_codecs(),
                            result_type,
                            "connection",
                            |inner| HostHandleValue::tcp_stream(inner, stream),
                        );
                    }
                    let nominal_type = eval.known_std_types.tcp_stream.ok_or_else(|| {
                        "TCP response requires checked std.net.tcp.TcpStream type".to_owned()
                    })?;
                    host_boundary_value_from_tcp_stream(boundary.decode, nominal_type, stream)
                })
                .map_err(HostBoundaryFailure::Host),
            Err(error) => Err(HostBoundaryFailure::Host(error)),
        },
        HostBoundaryCompletion::Stream(completion) => {
            match HostDispatch::finish(eval, completion) {
                Ok(response) => response
                    .result
                    .map(|payload| {
                        host_boundary_value_from_stream_payload(
                            boundary.decode,
                            payload,
                            eval.plan.dispatch.host_codecs(),
                            &eval.storage_limits,
                        )
                    })
                    .map_err(HostBoundaryFailure::Stream),
                Err(error) => Err(HostBoundaryFailure::Host(error)),
            }
        }
        HostBoundaryCompletion::Tls(completion) => match HostDispatch::finish(eval, completion) {
            Ok(response) => response
                .result
                .map(|stream| {
                    if let HostBoundaryDecode::SourceConnection { result_type } = boundary.decode {
                        return crate::value::host_handle::source_handle(
                            eval.plan.dispatch.host_codecs(),
                            result_type,
                            "connection",
                            |inner| HostHandleValue::tls_stream(inner, stream),
                        );
                    }
                    let nominal_type = eval.known_std_types.tls_stream.ok_or_else(|| {
                        "TLS response requires checked std.tls.TlsStream type".to_owned()
                    })?;
                    host_boundary_value_from_tls_stream(boundary.decode, nominal_type, stream)
                })
                .map_err(HostBoundaryFailure::Host),
            Err(error) => Err(HostBoundaryFailure::Host(error)),
        },
        HostBoundaryCompletion::Secret(completion) => {
            match HostDispatch::finish(eval, completion) {
                Ok(response) => response
                    .result
                    .map(|secret| {
                        if let (
                            HostBoundaryDecode::SourceSecret { result_type },
                            SecretPayload::Value(secret),
                        ) = (boundary.decode, &secret)
                        {
                            return crate::value::host_handle::source_handle(
                                eval.plan.dispatch.host_codecs(),
                                result_type,
                                "handle",
                                |inner| HostHandleValue::secret_value(inner, secret.clone()),
                            );
                        }
                        host_boundary_value_from_secret(
                            boundary.decode,
                            secret,
                            eval.plan.dispatch.host_codecs(),
                        )
                    })
                    .map_err(HostBoundaryFailure::Host),
                Err(error) => Err(HostBoundaryFailure::Host(error)),
            }
        }
        HostBoundaryCompletion::Entropy(completion) => HostDispatch::finish(eval, completion)
            .and_then(|response| response.result)
            .and_then(|bytes| {
                let HostBoundaryRequest::Entropy(request) = &boundary.request else {
                    unreachable!()
                };
                if bytes.len() != request.count {
                    return Err(HostError::new(
                        etas_host::HostErrorCode::InvalidResponse,
                        "entropy provider returned a different byte count",
                    ));
                }
                Ok(Ok(InterpValue::Bytes(bytes.into())))
            })
            .map_err(HostBoundaryFailure::Host),
        HostBoundaryCompletion::Clock(completion) => HostDispatch::finish(eval, completion)
            .and_then(|response| response.result)
            .and_then(|observation| {
                let HostBoundaryRequest::Clock(request) = &boundary.request else {
                    unreachable!("clock completion has a clock request");
                };
                let valid = matches!(
                    (&request.operation, &observation),
                    (
                        etas_host::ClockOperation::Now,
                        etas_host::ClockObservation::Time { .. }
                    ) | (
                        etas_host::ClockOperation::Sleep { .. },
                        etas_host::ClockObservation::Woke
                    )
                );
                let valid = valid || matches!((&request.operation, &observation),
                    (etas_host::ClockOperation::Monotonic { run }, etas_host::ClockObservation::Instant { domain, .. })
                        if domain.rsplit_once('/').is_some_and(|(_, actual)| actual == run.to_hex()));
                if !valid {
                    return Err(HostError::new(
                        etas_host::HostErrorCode::InvalidResponse,
                        "clock provider returned a different observation kind",
                    ));
                }
                let HostBoundaryDecode::Clock { result_type } = boundary.decode else {
                    unreachable!("checked Clock decode");
                };
                eval.clock_observation_value(result_type, observation)
                    .map(Ok)
                    .map_err(|message| {
                        HostError::new(etas_host::HostErrorCode::InvalidResponse, message)
                    })
            })
            .map_err(HostBoundaryFailure::Host),
        HostBoundaryCompletion::Ui(completion) => match HostDispatch::finish(eval, completion) {
            Ok(response) => match response.result {
                Ok(value) => {
                    let HostBoundaryDecode::Ui { result_type } = boundary.decode else {
                        unreachable!("checked UI decode")
                    };
                    let HostBoundaryRequest::Ui(request) = &boundary.request else {
                        unreachable!("checked UI request")
                    };
                    Ok(eval.ui_result_value(result_type, request.operation, value))
                }
                Err(error) => return Some(eval.ui_failure(boundary, error)),
            },
            Err(error) => Err(HostBoundaryFailure::Host(error)),
        },
        HostBoundaryCompletion::Clipboard(completion) => match HostDispatch::finish(eval, completion) {
            Ok(response) => {
                let HostBoundaryDecode::Clipboard { result_type } = boundary.decode else { unreachable!("checked clipboard decode") };
                Ok(eval.clipboard_result_value(result_type, response.result))
            }
            Err(error) => Err(HostBoundaryFailure::Host(error)),
        },
        HostBoundaryCompletion::Browser(completion) => {
            match HostDispatch::finish(eval, completion) {
                Ok(response) => response
                    .result
                    .and_then(|payload| {
                        if let HostBoundaryDecode::SourceBrowser { result_type } = boundary.decode {
                            return host_boundary_source_browser(eval, result_type, payload)
                                .map(Ok)
                                .map_err(|message| {
                                    HostError::new(
                                        etas_host::HostErrorCode::SchemaMismatch,
                                        message,
                                    )
                                });
                        }
                        Ok(host_boundary_value_from_browser_payload(
                            boundary.decode,
                            eval.known_std_types.browser_session,
                            payload,
                        ))
                    })
                    .map_err(HostBoundaryFailure::Host),
                Err(error) => Err(HostBoundaryFailure::Host(error)),
            }
        }
    };
    finish_result(eval, machine, boundary, key, result)
}

fn source_filesystem_result_type(decode: HostBoundaryDecode) -> Option<etas_types::TypeId> {
    match decode {
        HostBoundaryDecode::SourceFileRead { result_type, .. }
        | HostBoundaryDecode::SourceDirectoryList { result_type, .. }
        | HostBoundaryDecode::SourceFilesystemStat { result_type }
        | HostBoundaryDecode::SourceWorkspacePath { result_type } => Some(result_type),
        _ => None,
    }
}

fn source_filesystem_payload(
    operation: &FilesystemOperation,
    decode: HostBoundaryDecode,
    entry: FilesystemEntry,
) -> Result<HostValue, String> {
    use crate::eval::boundary_filesystem as filesystem;
    match (decode, operation, entry) {
        (HostBoundaryDecode::SourceFileRead { max_bytes, .. }, _, entry) => {
            filesystem::source_file_read_payload(max_bytes, entry)
        }
        (
            HostBoundaryDecode::SourceDirectoryList { limits, .. },
            FilesystemOperation::ReadDir { path }
            | FilesystemOperation::ReadDirLimited { path, .. },
            entry,
        ) => filesystem::source_directory_list_payload(limits, path, entry),
        (
            HostBoundaryDecode::SourceWorkspacePath { .. },
            FilesystemOperation::Canonicalize { path },
            FilesystemEntry::Path(result),
        ) => filesystem::source_workspace_path_payload(&path.region, result),
        (HostBoundaryDecode::SourceFilesystemStat { .. }, _, entry) => {
            filesystem::source_filesystem_stat_payload(entry)
        }
        _ => Err("host response differs from its checked filesystem operation".into()),
    }
}

fn replay_typed_filesystem_result(
    eval: &EvalContext<'_>,
    occurrence: &crate::orchestration::BoundaryOccurrenceId,
    kind: &str,
    key: &etas_host::replay::ReplayFingerprint,
    ty: etas_types::TypeId,
    span: etas_core::Span,
) -> Result<Option<InterpValue>, crate::control::ExecutionFault> {
    use crate::orchestration::CompletedHostBoundaryResult;
    let Some(result) = eval.checked_completed_boundary(occurrence, kind, key, span)? else {
        return Ok(None);
    };
    match result.as_ref() {
        CompletedHostBoundaryResult::Runtime(value) => Ok(Some(value.clone())),
        CompletedHostBoundaryResult::Host(payload) => eval
            .plan
            .dispatch
            .host_codecs()
            .decode_limited(payload.clone(), ty, &eval.storage_limits)
            .map(Some)
            .map_err(|reason| {
                crate::control::ExecutionFault::new(
                    etas_core::AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    reason,
                )
            }),
    }
}

fn finish_result(
    eval: &mut EvalContext<'_>,
    machine: &mut EvalMachine,
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    result: Result<Result<InterpValue, String>, HostBoundaryFailure>,
) -> Option<ControlSignal> {
    let kind = host_boundary_kind(&boundary.request);
    let occurrence = crate::orchestration::BoundaryOccurrenceId::HostRequest(
        host_boundary_request_id(&boundary.request),
    );
    match result {
        Ok(Ok(value)) => {
            if let HostBoundaryDecode::DirectoryListLimited {
                max_entries,
                max_bytes,
            } = boundary.decode
            {
                let valid = match &boundary.request {
                    HostBoundaryRequest::Filesystem(request) => match &request.operation {
                        etas_host::FilesystemOperation::ReadDirLimited { path, .. } => {
                            crate::eval::workspace_discovery::listing_within_bounds(
                                &value,
                                path,
                                max_entries,
                                max_bytes,
                            )
                        }
                        _ => Err("bounded listing has an inconsistent request operation".into()),
                    },
                    _ => Err("bounded listing has an inconsistent boundary kind".into()),
                };
                if valid != Ok(true) {
                    return Some(ControlSignal::missing_checked_fact(
                        format!("invalid bounded directory response: {valid:?}"),
                        boundary.span,
                    ));
                }
            }
            if let Some(key) = key {
                if let Err(fault) = eval.record_completed_host_boundary(
                    occurrence,
                    kind,
                    key,
                    value.clone(),
                    boundary.span,
                ) {
                    return Some(ControlSignal::Fault(Box::new(fault)));
                }
            }
            Some(eval.resume_host_signal(boundary, value))
        }
        Ok(Err(message)) => report_boundary_failure(
            eval,
            machine,
            boundary,
            format!("{kind} host boundary failed: {message}"),
        ),
        Err(HostBoundaryFailure::Stream(failure)) => {
            Some(eval.stream_failure_signal(boundary, failure))
        }
        Err(HostBoundaryFailure::FileReadLimit { max_bytes }) => {
            Some(eval.raise_file_read_limit(max_bytes, boundary.continuation, boundary.span))
        }
        Err(HostBoundaryFailure::DirectoryListLimit {
            max_entries,
            max_bytes,
        }) => Some(eval.raise_directory_list_limit(
            max_entries,
            max_bytes,
            boundary.continuation,
            boundary.span,
        )),
        Err(HostBoundaryFailure::Host(error)) => {
            if matches!(boundary.request, HostBoundaryRequest::Clipboard(_)) {
                return Some(clipboard_failure(eval, boundary, key, error));
            }
            if primitive_failure_kind(&boundary.request).is_some() {
                return Some(primitive_failure(eval, boundary, key, error));
            }
            if matches!(&boundary.request, HostBoundaryRequest::CommandProcess(request) if matches!(request.operation, CommandProcessOperation::Pty(_)))
            {
                if let Some(signal) = eval.cancellation_signal(boundary.span) {
                    return Some(signal);
                }
                if let Some(code) = error.details.iter().find(|d| d.key == "pty_code") {
                    return Some(eval.pty_error_signal(boundary, &code.value, None));
                }
                return super::error::report_failure(
                    eval,
                    boundary.span,
                    format!("terminal host boundary failed: {}", error.code.as_str()),
                );
            }
            if matches!(&boundary.request, HostBoundaryRequest::Filesystem(_))
                && (error.code == etas_host::HostErrorCode::IoFailure
                    || error.details.iter().any(|detail| detail.key == "io_kind"))
            {
                return Some(eval.filesystem_io_failure_signal(boundary, error, None));
            }
            if let Some(signal) = eval.network_host_error_signal(boundary.clone(), error.clone()) {
                return Some(signal);
            }
            if matches!(&boundary.request, HostBoundaryRequest::Stream(_)) {
                return Some(eval.stream_failure_signal(boundary, StreamFailure::Host(error)));
            }
            report_boundary_failure(
                eval,
                machine,
                boundary,
                format!("{kind} host boundary failed: {}", format_host_error(&error)),
            )
        }
    }
}

fn report_boundary_failure(
    eval: &mut EvalContext<'_>,
    machine: &mut EvalMachine,
    boundary: PendingHostBoundary,
    message: String,
) -> Option<ControlSignal> {
    if matches!(&boundary.request, HostBoundaryRequest::CommandProcess(request) if matches!(request.operation, CommandProcessOperation::Pty(_)))
    {
        return super::error::report_failure(eval, boundary.span, message);
    }
    if matches!(&boundary.request, HostBoundaryRequest::Filesystem(request) if matches!(
        request.operation,
        FilesystemOperation::Open { .. } | FilesystemOperation::Sync { .. }
            | FilesystemOperation::Write { .. } | FilesystemOperation::AtomicReplace { .. }
            | FilesystemOperation::Delete { .. } | FilesystemOperation::CreateDir { .. }
            | FilesystemOperation::Rename { .. } | FilesystemOperation::RemoveFile { .. }
            | FilesystemOperation::RemoveDir { .. }
    )) {
        // The backend may have changed the filesystem before reporting failure.
        // A retry would repeat an operation whose effects are uncertain.
        super::error::report_failure(eval, boundary.span, message)
    } else {
        retry_or_report(eval, machine, boundary.continuation, boundary.span, message)
    }
}

fn pending_boundary<'host, Response, Call, Wrap>(
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    pending: PendingHostOperation<Response, Call>,
    wrap: Wrap,
) -> HostBoundaryDispatchStart<'host>
where
    Response: TraceableHostResponse + 'host,
    Call: Future<Output = Result<Response, HostError>> + 'host,
    Wrap: FnOnce(HostCompletion<Response>) -> HostBoundaryCompletion + 'host,
{
    let operation = pending.operation_state();
    HostBoundaryDispatchStart::Pending(Box::new(PendingHostBoundaryDispatch {
        boundary,
        key,
        operation,
        future: Box::pin(async move { wrap(HostDispatch::poll(pending).await) }),
    }))
}

impl PendingHostBoundaryDispatch<'_> {
    pub(in crate::driver) fn operation_state(
        &self,
    ) -> std::rc::Rc<crate::driver::scheduler::HostOperation> {
        self.operation.clone()
    }
    pub(in crate::driver) fn operation_id(&self) -> etas_host::execution::OperationId {
        self.operation.id()
    }

    pub(in crate::driver) async fn poll(self) -> CompletedHostBoundaryDispatch {
        CompletedHostBoundaryDispatch {
            boundary: self.boundary,
            key: self.key,
            completion: self.future.await,
        }
    }
}

fn clipboard_failure(
    eval: &mut EvalContext<'_>,
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    error: HostError,
) -> ControlSignal {
    if let Some(signal) = eval.cancellation_signal(boundary.span) {
        return signal;
    }
    if matches!(
        error.code,
        etas_host::HostErrorCode::BudgetExceeded
            | etas_host::HostErrorCode::Cancelled
            | etas_host::HostErrorCode::Interrupted
    ) {
        return ControlSignal::runtime_fault(
            format!("clipboard operation stopped: {}", error.code.as_str()),
            boundary.span,
        );
    }
    let HostBoundaryDecode::Clipboard { result_type } = boundary.decode else {
        unreachable!("checked clipboard decode")
    };
    let HostBoundaryRequest::Clipboard(request) = &boundary.request else {
        unreachable!("checked clipboard request")
    };
    let value =
        match eval.clipboard_host_error_value(result_type, request.operation.is_read(), &error) {
            Ok(value) => value,
            Err(reason) => return ControlSignal::missing_checked_fact(reason, boundary.span),
        };
    if let Some(key) = key {
        let occurrence = crate::orchestration::BoundaryOccurrenceId::HostRequest(
            host_boundary_request_id(&boundary.request),
        );
        if let Err(fault) = eval.record_completed_host_boundary(
            occurrence,
            "clipboard",
            key,
            value.clone(),
            boundary.span,
        ) {
            return ControlSignal::Fault(Box::new(fault));
        }
    }
    eval.resume_host_signal(boundary, value)
}

fn primitive_failure(
    eval: &mut EvalContext<'_>,
    boundary: PendingHostBoundary,
    key: Option<etas_host::replay::ReplayFingerprint>,
    error: HostError,
) -> ControlSignal {
    if let Some(signal) = eval.cancellation_signal(boundary.span) {
        return signal;
    }
    let failure_kind = primitive_failure_kind(&boundary.request).expect("typed primitive boundary");
    let decoded = match &boundary.request {
        HostBoundaryRequest::Entropy(_) => eval.random_error_value(error, boundary.span),
        HostBoundaryRequest::Clock(_) => eval.clock_error_value(error, boundary.span),
        HostBoundaryRequest::Ui(_) => return eval.ui_host_failure(boundary, error),
        _ => unreachable!("typed primitive boundary"),
    };
    let value = match decoded {
        Ok(value) => value,
        Err(fault) => return ControlSignal::Fault(Box::new(fault)),
    };
    if let Some(key) = key {
        let occurrence = crate::orchestration::BoundaryOccurrenceId::HostRequest(
            host_boundary_request_id(&boundary.request),
        );
        if let Err(fault) = eval.record_completed_host_boundary(
            occurrence,
            failure_kind,
            key,
            value.clone(),
            boundary.span,
        ) {
            return ControlSignal::Fault(Box::new(fault));
        }
    }
    resume_primitive_error(eval, boundary, value)
}

fn primitive_failure_kind(request: &HostBoundaryRequest) -> Option<&'static str> {
    match request {
        HostBoundaryRequest::Entropy(_) => Some("random.failure"),
        HostBoundaryRequest::Clock(_) => Some("clock.failure"),
        HostBoundaryRequest::Ui(_) => Some("ui.failure"),
        _ => None,
    }
}

fn resume_primitive_error(
    eval: &mut EvalContext<'_>,
    boundary: PendingHostBoundary,
    value: InterpValue,
) -> ControlSignal {
    match &boundary.request {
        HostBoundaryRequest::Entropy(_) => eval.resume_random_error(boundary, value),
        HostBoundaryRequest::Clock(_) => eval.resume_clock_error(boundary, value),
        _ => unreachable!("typed primitive boundary"),
    }
}

fn host_boundary_request_id(request: &HostBoundaryRequest) -> etas_host::HostRequestId {
    match request {
        HostBoundaryRequest::SessionContext(request) => request.id,
        HostBoundaryRequest::SessionHistory(request) => request.id,
        HostBoundaryRequest::MemoryWrite(request) => request.id,
        HostBoundaryRequest::Filesystem(request) => request.id,
        HostBoundaryRequest::CommandProcess(request) => request.id,
        HostBoundaryRequest::Tcp(request) => request.id,
        HostBoundaryRequest::Stream(request) => request.id,
        HostBoundaryRequest::Tls(request) => request.id,
        HostBoundaryRequest::Secret(request) => request.id,
        HostBoundaryRequest::Entropy(request) => request.id,
        HostBoundaryRequest::Clock(request) => request.id,
        HostBoundaryRequest::Clipboard(request) => request.id,
        HostBoundaryRequest::Ui(request) => request.id,
        HostBoundaryRequest::Browser(request) => request.id,
    }
}

fn host_boundary_budget(request: &HostBoundaryRequest) -> &etas_host::ExecutionBudget {
    match request {
        HostBoundaryRequest::SessionContext(request) => &request.budget,
        HostBoundaryRequest::SessionHistory(request) => &request.budget,
        HostBoundaryRequest::MemoryWrite(request) => &request.budget,
        HostBoundaryRequest::Filesystem(request) => &request.budget,
        HostBoundaryRequest::CommandProcess(request) => &request.budget,
        HostBoundaryRequest::Tcp(request) => &request.budget,
        HostBoundaryRequest::Stream(request) => &request.budget,
        HostBoundaryRequest::Tls(request) => &request.budget,
        HostBoundaryRequest::Secret(request) => &request.budget,
        HostBoundaryRequest::Entropy(request) => &request.budget,
        HostBoundaryRequest::Clock(request) => &request.budget,
        HostBoundaryRequest::Clipboard(request) => &request.budget,
        HostBoundaryRequest::Ui(request) => &request.budget,
        HostBoundaryRequest::Browser(request) => &request.budget,
    }
}

pub(in crate::driver) fn host_boundary_kind(request: &HostBoundaryRequest) -> &'static str {
    match request {
        HostBoundaryRequest::SessionContext(_) => "session",
        HostBoundaryRequest::SessionHistory(_) => "session",
        HostBoundaryRequest::MemoryWrite(_) => "memory",
        HostBoundaryRequest::Filesystem(_) => "filesystem",
        HostBoundaryRequest::CommandProcess(_) => "command process",
        HostBoundaryRequest::Tcp(_) => "tcp",
        HostBoundaryRequest::Stream(_) => "stream",
        HostBoundaryRequest::Tls(_) => "tls",
        HostBoundaryRequest::Secret(_) => "secret",
        HostBoundaryRequest::Entropy(_) => "random",
        HostBoundaryRequest::Clock(_) => "clock",
        HostBoundaryRequest::Clipboard(_) => "clipboard",
        HostBoundaryRequest::Ui(_) => "ui",
        HostBoundaryRequest::Browser(_) => "browser",
    }
}

fn host_boundary_key(
    eval: &EvalContext<'_>,
    boundary: &PendingHostBoundary,
) -> Result<Option<etas_host::replay::ReplayFingerprint>, crate::control::ExecutionFault> {
    let payload = match &boundary.request {
        HostBoundaryRequest::SessionContext(_)
        | HostBoundaryRequest::SessionHistory(_)
        | HostBoundaryRequest::MemoryWrite(_)
        | HostBoundaryRequest::Tcp(_)
        | HostBoundaryRequest::Stream(_)
        | HostBoundaryRequest::Tls(_) => return Ok(None),
        HostBoundaryRequest::CommandProcess(request) => {
            if matches!(request.operation, CommandProcessOperation::Pty(_)) {
                request.trace_payload()
            } else {
                return Ok(None);
            }
        }
        HostBoundaryRequest::Filesystem(request) => request.trace_payload(),
        HostBoundaryRequest::Secret(request) => request.trace_payload(),
        HostBoundaryRequest::Entropy(request) => request.trace_payload(),
        HostBoundaryRequest::Clock(_) if !eval.retain_clock_receipts => return Ok(None),
        HostBoundaryRequest::Clock(request) => request.trace_payload(),
        // A desktop handle is bound to a live owner. Clipboard reads contain
        // private data and must never be copied into the replay ledger.
        HostBoundaryRequest::Ui(_) | HostBoundaryRequest::Clipboard(_) => return Ok(None),
        HostBoundaryRequest::Browser(request) => request.trace_payload(),
    };
    eval.replay_payload_fingerprint(
        &payload.with_field(
            "replay_occurrence",
            HostValue::UInt(host_boundary_request_id(&boundary.request).0 as u128),
            etas_host::HostTraceFieldSensitivity::Public,
        ),
        boundary.span,
    )
    .map(Some)
}

pub(in crate::driver) fn host_boundary_value_from_filesystem_entry(
    decode: HostBoundaryDecode,
    entry: FilesystemEntry,
) -> Result<InterpValue, String> {
    match (decode, entry) {
        (
            HostBoundaryDecode::DirectoryListLimited {
                max_entries,
                max_bytes,
            },
            FilesystemEntry::LimitedEntries(etas_host::BoundedDirectoryList::Complete(entries)),
        ) => {
            let mut bytes = 0usize;
            for entry in &entries {
                bytes = bytes
                    .checked_add(entry.relative_name().map_err(|error| error.message)?.len())
                    .ok_or("directory response size overflow")?;
            }
            if entries.len() > max_entries || bytes > max_bytes {
                return Err("Host directory response exceeded requested limits".into());
            }
            Ok(InterpValue::List(ListValue::new(
                entries
                    .into_iter()
                    .map(InterpValue::WorkspacePath)
                    .collect(),
            )))
        }
        (
            HostBoundaryDecode::FileReadLimited { max_bytes },
            FilesystemEntry::LimitedRead(etas_host::BoundedFileRead::Complete(bytes)),
        ) if bytes.len() <= max_bytes => Ok(InterpValue::Bytes(bytes.into())),
        (HostBoundaryDecode::Bytes, FilesystemEntry::Bytes(bytes)) => {
            Ok(InterpValue::Bytes(bytes.into()))
        }
        (HostBoundaryDecode::PathList, FilesystemEntry::Entries(entries)) => {
            Ok(InterpValue::List(ListValue::new(
                entries
                    .into_iter()
                    .map(InterpValue::WorkspacePath)
                    .collect(),
            )))
        }
        (HostBoundaryDecode::Unit, FilesystemEntry::Unit) => Ok(InterpValue::Unit),
        (HostBoundaryDecode::FilesystemStat { nominal }, FilesystemEntry::Stat(stat)) => {
            let record = InterpValue::Record(RecordValue::new(vec![
                ("is_file".to_owned(), InterpValue::Bool(stat.is_file)),
                ("is_dir".to_owned(), InterpValue::Bool(stat.is_dir)),
                (
                    "len".to_owned(),
                    InterpValue::Number(crate::value::NumericValue::U64(stat.len)),
                ),
            ]));
            Ok(match nominal {
                Some(ty) => InterpValue::Nominal {
                    ty,
                    value: record.into(),
                },
                None => record,
            })
        }
        (decode, _) => Err(format!(
            "filesystem response payload does not match checked decode {:?}",
            decode
        )),
    }
}

// Both source handle types expose a reconnect identifier alongside an
// opaque host capability. Only an admitted host response can mint the seal.
fn source_process_handle(
    codecs: &crate::plan::host_codecs::HostCodecs,
    result_type: etas_types::TypeId,
    id: String,
    create: impl FnOnce(etas_types::TypeId, String) -> HostHandleValue,
) -> Result<InterpValue, String> {
    let state = codecs.capability_slot(result_type, "process")?;
    let handle = create(state, id.clone());
    Ok(InterpValue::Nominal {
        ty: result_type,
        value: InterpValue::Record(
            vec![
                ("reconnect_id".into(), InterpValue::String(id.into())),
                ("process".into(), InterpValue::HostHandle(handle)),
            ]
            .into(),
        )
        .into(),
    })
}

pub(in crate::driver) fn host_boundary_value_from_command_process(
    operation: &CommandProcessOperation,
    decode: HostBoundaryDecode,
    payload: CommandProcessPayload,
    codecs: &crate::plan::host_codecs::HostCodecs,
    limits: &etas_host::StorageLimits,
) -> Result<InterpValue, String> {
    if let CommandProcessPayload::PtyRead(delivery) = payload {
        let value = host_boundary_value_from_command_process(
            operation,
            decode,
            CommandProcessPayload::PtyEvent(delivery.event().clone()),
            codecs,
            limits,
        )?;
        delivery.commit();
        return Ok(value);
    }
    match (decode, payload) {
        (
            HostBoundaryDecode::PtyHandle { result_type },
            CommandProcessPayload::PtyHandle { id },
        ) => {
            use etas_host::PtyOperation;
            let selector = match operation {
                CommandProcessOperation::Pty(PtyOperation::Start { selector, .. }) => selector,
                CommandProcessOperation::Pty(PtyOperation::Reconnect {
                    process, selector, ..
                }) if process == &id => selector,
                _ => return Err("PTY handle does not match its originating operation".into()),
            };
            source_process_handle(codecs, result_type, id, |ty, id| {
                HostHandleValue::pty(ty, id, selector.clone())
            })
        }
        (HostBoundaryDecode::PtyEvent { result_type }, CommandProcessPayload::PtyEvent(event)) => {
            use etas_host::{PtyEvent, PtyExitStatus};
            let variant = |name: &str, fields| HostValue::Variant {
                name: name.into(),
                fields,
            };
            let value = match event {
                PtyEvent::Output(bytes) => {
                    if !matches!(operation, CommandProcessOperation::Pty(etas_host::PtyOperation::Read {max_bytes,..}) if !bytes.is_empty() && bytes.len() <= *max_bytes)
                    {
                        return Err("invalid PTY output length".into());
                    }
                    variant("Output", vec![HostValue::Bytes(bytes)])
                }
                PtyEvent::Stopped => variant("Stopped", vec![]),
                PtyEvent::Exited(status) => {
                    let (name, code) = match status {
                        PtyExitStatus::Code(code) => ("Code", code),
                        PtyExitStatus::Signal(signal) => ("Signal", signal),
                    };
                    variant(
                        "Exited",
                        vec![variant(name, vec![HostValue::Int(code.into())])],
                    )
                }
            };
            codecs.decode_limited(value, result_type, limits)
        }
        (
            HostBoundaryDecode::CommandProcessHandle { result_type },
            CommandProcessPayload::Handle { id },
        ) => {
            (result_type.0 < codecs.type_count)
                .then_some(())
                .ok_or_else(|| {
                    "command process response requires its checked CommandHandle type".to_owned()
                })?;
            Ok(InterpValue::HostHandle(HostHandleValue::command_process(
                result_type,
                id,
            )))
        }
        (
            HostBoundaryDecode::SourceCommandHandle { result_type },
            CommandProcessPayload::Handle { id },
        ) => {
            if let CommandProcessOperation::Reconnect { process } = operation
                && process != &id
            {
                return Err("command handle does not match its reconnect request".into());
            }
            source_process_handle(codecs, result_type, id, HostHandleValue::command_process)
        }
        (
            HostBoundaryDecode::CommandProcessEvent { result_type },
            CommandProcessPayload::Event(event),
        ) => {
            let (name, fields) = match event {
                CommandProcessEvent::Output { stdout, stderr } => (
                    "Output",
                    vec![HostValue::Bytes(stdout), HostValue::Bytes(stderr)],
                ),
                CommandProcessEvent::Exited {
                    exit_code,
                    stdout,
                    stderr,
                } => (
                    "Exited",
                    vec![
                        HostValue::Int(exit_code as i128),
                        HostValue::Bytes(stdout),
                        HostValue::Bytes(stderr),
                    ],
                ),
                CommandProcessEvent::Stopped { stdout, stderr } => (
                    "Stopped",
                    vec![HostValue::Bytes(stdout), HostValue::Bytes(stderr)],
                ),
            };
            codecs.decode_limited(
                HostValue::Variant {
                    name: name.to_owned(),
                    fields,
                },
                result_type,
                limits,
            )
        }
        (HostBoundaryDecode::Unit, CommandProcessPayload::Unit) => Ok(InterpValue::Unit),
        (decode, _) => Err(format!(
            "command process response does not match checked decode {decode:?}"
        )),
    }
}

pub(in crate::driver) fn host_boundary_value_from_tcp_stream(
    decode: HostBoundaryDecode,
    nominal_type: etas_types::TypeId,
    stream: etas_host::TcpStreamRef,
) -> Result<InterpValue, String> {
    match decode {
        HostBoundaryDecode::TcpStream => Ok(InterpValue::HostHandle(HostHandleValue::tcp_stream(
            nominal_type,
            stream,
        ))),
        decode => Err(format!(
            "tcp stream response does not match decode {:?}",
            decode
        )),
    }
}

pub(in crate::driver) fn host_boundary_value_from_stream_payload(
    decode: HostBoundaryDecode,
    payload: StreamPayload,
    codecs: &crate::plan::host_codecs::HostCodecs,
    limits: &etas_host::StorageLimits,
) -> Result<InterpValue, String> {
    match (decode, payload) {
        (
            HostBoundaryDecode::StreamRead { result_type },
            StreamPayload::Read(StreamRead::Data(bytes)),
        ) => codecs.decode_limited(
            HostValue::Variant {
                name: "Data".into(),
                fields: vec![HostValue::Bytes(bytes)],
            },
            result_type,
            limits,
        ),
        (HostBoundaryDecode::StreamRead { result_type }, StreamPayload::Read(StreamRead::Eof)) => {
            codecs.decode_limited(
                HostValue::Variant {
                    name: "Eof".into(),
                    fields: vec![],
                },
                result_type,
                limits,
            )
        }
        (HostBoundaryDecode::Unit, StreamPayload::Unit) => Ok(InterpValue::Unit),
        (decode, payload) => Err(format!(
            "stream response payload {:?} does not match decode {:?}",
            payload, decode
        )),
    }
}

pub(in crate::driver) fn host_boundary_value_from_tls_stream(
    decode: HostBoundaryDecode,
    nominal_type: etas_types::TypeId,
    stream: etas_host::TlsStreamRef,
) -> Result<InterpValue, String> {
    match decode {
        HostBoundaryDecode::TlsStream => Ok(InterpValue::HostHandle(HostHandleValue::tls_stream(
            nominal_type,
            stream,
        ))),
        decode => Err(format!(
            "tls stream response does not match decode {:?}",
            decode
        )),
    }
}

pub(in crate::driver) fn host_boundary_value_from_secret(
    decode: HostBoundaryDecode,
    payload: SecretPayload,
    codecs: &crate::plan::host_codecs::HostCodecs,
) -> Result<InterpValue, String> {
    match (decode, payload) {
        (HostBoundaryDecode::SecretValue { result_type }, SecretPayload::Value(secret)) => {
            (result_type.0 < codecs.type_count)
                .then_some(())
                .ok_or_else(|| {
                    "secret response requires its checked instantiated result type".to_owned()
                })?;
            Ok(InterpValue::HostHandle(HostHandleValue::secret_value(
                result_type,
                secret,
            )))
        }
        (HostBoundaryDecode::SecretBytes { result_type }, SecretPayload::Bytes(bytes)) => {
            codecs.decode(HostValue::Bytes(bytes), result_type)
        }
        (decode, payload) => Err(format!(
            "secret response payload {:?} does not match decode {:?}",
            payload, decode
        )),
    }
}

pub(in crate::driver) fn host_boundary_value_from_browser_payload(
    decode: HostBoundaryDecode,
    nominal_type: Option<etas_types::TypeId>,
    payload: BrowserProtocolPayload,
) -> Result<InterpValue, String> {
    match (decode, payload) {
        (HostBoundaryDecode::BrowserPayload, BrowserProtocolPayload::Session { id }) => {
            let nominal_type = nominal_type.ok_or_else(|| {
                "browser response requires checked std.browser.protocol.BrowserSession type"
                    .to_owned()
            })?;
            Ok(InterpValue::HostHandle(HostHandleValue::browser_session(
                nominal_type,
                id,
            )))
        }
        (HostBoundaryDecode::BrowserPayload, BrowserProtocolPayload::Message(bytes)) => {
            Ok(InterpValue::Record(RecordValue::new(vec![
                (
                    "kind".to_owned(),
                    InterpValue::String("Message".to_owned().into()),
                ),
                ("body".to_owned(), InterpValue::Bytes(bytes.into())),
            ])))
        }
        (HostBoundaryDecode::BrowserPayload, BrowserProtocolPayload::Screenshot(bytes)) => {
            Ok(InterpValue::Record(RecordValue::new(vec![
                (
                    "kind".to_owned(),
                    InterpValue::String("Screenshot".to_owned().into()),
                ),
                ("body".to_owned(), InterpValue::Bytes(bytes.into())),
            ])))
        }
        (HostBoundaryDecode::Unit, BrowserProtocolPayload::Unit) => Ok(InterpValue::Unit),
        (decode, payload) => Err(format!(
            "browser response payload {:?} does not match decode {:?}",
            payload, decode
        )),
    }
}

fn host_boundary_source_browser(
    eval: &EvalContext<'_>,
    result_type: etas_types::TypeId,
    payload: BrowserProtocolPayload,
) -> Result<InterpValue, String> {
    let value = match payload {
        BrowserProtocolPayload::Session { id } => {
            return crate::value::host_handle::source_handle(
                eval.plan.dispatch.host_codecs(),
                result_type,
                "connection",
                |inner| HostHandleValue::browser_session(inner, id),
            );
        }
        BrowserProtocolPayload::Message(bytes) => {
            let json = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            etas_host::value::json::host_json_to_value(json).map_err(|error| error.message)?
        }
        BrowserProtocolPayload::Screenshot(bytes) => {
            let mime_type = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                "image/png"
            } else if bytes.starts_with(b"\xff\xd8\xff") {
                "image/jpeg"
            } else {
                "application/octet-stream"
            };
            let absent = || HostValue::Variant {
                name: "None".into(),
                fields: Vec::new(),
            };
            HostValue::Record(vec![
                ("content".into(), HostValue::Bytes(bytes)),
                ("mime_type".into(), HostValue::String(mime_type.into())),
                ("width".into(), absent()),
                ("height".into(), absent()),
            ])
        }
        BrowserProtocolPayload::Unit => {
            return Err("browser action received an unexpected unit response".into());
        }
    };
    eval.plan
        .dispatch
        .host_codecs()
        .decode_limited(value, result_type, &eval.storage_limits)
}

pub(in crate::driver) fn host_boundary_policy_subject(
    request: &HostBoundaryRequest,
) -> Result<PolicySubject, HostError> {
    Ok(match request {
        HostBoundaryRequest::SessionContext(request) => {
            return super::session_context::policy_subject(request);
        }
        HostBoundaryRequest::SessionHistory(request) => {
            super::session_history::policy_subject(request)
        }
        HostBoundaryRequest::MemoryWrite(request) => super::memory_commit::policy_subject(request),
        HostBoundaryRequest::Filesystem(request) => filesystem_policy_subject(request),
        HostBoundaryRequest::CommandProcess(request) => command_process_policy_subject(request),
        HostBoundaryRequest::Tcp(request) => tcp_policy_subject(request),
        HostBoundaryRequest::Stream(request) => stream_policy_subject(request),
        HostBoundaryRequest::Tls(request) => tls_policy_subject(request),
        HostBoundaryRequest::Secret(request) => secret_policy_subject(request),
        HostBoundaryRequest::Entropy(request) => PolicySubject {
            kind: "random".into(),
            attributes: vec![
                ("action_kind".into(), HostValue::String("random".into())),
                (
                    "qualified_action".into(),
                    HostValue::String("Random.entropy".into()),
                ),
                ("count".into(), HostValue::UInt(request.count as u128)),
            ],
        },
        HostBoundaryRequest::Clock(request) => {
            let mut attributes = vec![
                ("action_kind".into(), HostValue::String("clock".into())),
                (
                    "qualified_action".into(),
                    HostValue::String(format!("Clock.{}", request.operation.action())),
                ),
            ];
            if let etas_host::ClockOperation::Sleep { millis } = request.operation {
                attributes.push(("millis".into(), HostValue::UInt(millis)));
            }
            PolicySubject {
                kind: "clock".into(),
                attributes,
            }
        }
        HostBoundaryRequest::Ui(request) => PolicySubject {
            kind: request.operation.effect().to_ascii_lowercase(),
            attributes: vec![
                (
                    "action_kind".into(),
                    HostValue::String(request.operation.effect().to_ascii_lowercase()),
                ),
                (
                    "qualified_action".into(),
                    HostValue::String(format!(
                        "{}.{}",
                        request.operation.effect(),
                        request.operation.action()
                    )),
                ),
                ("owner".into(), HostValue::UInt(request.owner.into())),
            ],
        },
        HostBoundaryRequest::Clipboard(request) => PolicySubject {
            kind: "clipboard".into(),
            attributes: vec![
                ("action_kind".into(), HostValue::String("clipboard".into())),
                (
                    "qualified_action".into(),
                    HostValue::String(format!("Clipboard.{}", request.operation.action())),
                ),
                (
                    "text_bytes".into(),
                    HostValue::UInt(request.operation.payload_bytes() as u128),
                ),
            ],
        },
        HostBoundaryRequest::Browser(request) => browser_policy_subject(request),
    })
}

pub(in crate::driver) fn filesystem_policy_subject(
    request: &etas_host::FilesystemRequest,
) -> PolicySubject {
    let (operation, action, resource) = match &request.operation {
        FilesystemOperation::Open { path, .. } => ("open", "Fs.open", format!("{path:?}")),
        FilesystemOperation::Sync { file } => ("sync", "Fs.sync", format!("{:?}", file.path())),
        FilesystemOperation::Canonicalize { path } => {
            ("canonicalize", "Fs.canonicalize", format!("{path:?}"))
        }
        FilesystemOperation::Read { path } | FilesystemOperation::ReadLimited { path, .. } => {
            ("read", "Fs.read", format!("{path:?}"))
        }
        FilesystemOperation::Write { path, .. } => ("write", "Fs.write", format!("{path:?}")),
        FilesystemOperation::Delete { path } => {
            ("delete", "HostFilesystem.delete", format!("{path:?}"))
        }
        FilesystemOperation::CreateDir { path, .. } => {
            ("create_dir", "Fs.create_dir", format!("{path:?}"))
        }
        FilesystemOperation::Rename {
            source,
            destination,
        } => (
            "rename",
            "Fs.rename",
            format!("{source:?} -> {destination:?}"),
        ),
        FilesystemOperation::RemoveFile { path } => {
            ("remove_file", "Fs.remove_file", format!("{path:?}"))
        }
        FilesystemOperation::RemoveDir { path } => {
            ("remove_dir", "Fs.remove_dir", format!("{path:?}"))
        }
        FilesystemOperation::ReadDir { path }
        | FilesystemOperation::ReadDirLimited { path, .. } => {
            ("list", "Fs.list", format!("{path:?}"))
        }
        FilesystemOperation::Stat { path } => ("stat", "Fs.stat", format!("{path:?}")),
        FilesystemOperation::AtomicReplace { path, .. } => {
            ("atomic_replace", "Fs.atomic_replace", format!("{path:?}"))
        }
    };
    let mut subject = PolicySubject {
        kind: "filesystem".to_owned(),
        attributes: vec![
            (
                "action_kind".to_owned(),
                HostValue::String("filesystem".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String(action.to_owned()),
            ),
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            ("resource".to_owned(), HostValue::String(resource)),
        ],
    };
    if let FilesystemOperation::Open { path, mode } = &request.operation {
        subject.attributes.extend([
            (
                "region".into(),
                HostValue::String(path.region.as_str().into()),
            ),
            ("mode".into(), HostValue::String(format!("{mode:?}"))),
            (
                "required_rights".into(),
                HostValue::List(
                    mode.rights()
                        .map(|right| HostValue::String(format!("Fs.{right}")))
                        .collect(),
                ),
            ),
        ]);
    }
    subject
}

fn host_boundary_admission_subjects(
    request: &HostBoundaryRequest,
    actual: PolicySubject,
) -> Vec<PolicySubject> {
    let mut subjects = vec![actual];
    match request {
        HostBoundaryRequest::MemoryWrite(request) => {
            if let etas_host::memory::MemoryWriteOperation::Batch(batch) = &request.operation {
                subjects.extend(batch.members().iter().map(|member| {
                    super::memory_commit::store_subject(member.store(), "commit", "write")
                }));
            }
        }
        HostBoundaryRequest::Filesystem(request) => {
            if let FilesystemOperation::Open { path, mode } = &request.operation {
                subjects.extend(
                    mode.rights()
                        .map(|right| filesystem_right_subject(path, right)),
                );
            }
        }
        HostBoundaryRequest::Stream(request) => {
            let (stream, right) = match &request.operation {
                StreamOperation::Read { stream, .. }
                | StreamOperation::ReadUntilLimit { stream, .. } => (stream, "read"),
                StreamOperation::WriteAll { stream, .. }
                | StreamOperation::Flush { stream, .. } => (stream, "write"),
                StreamOperation::Close { .. } => return subjects,
            };
            if let etas_host::ByteStreamOrigin::File { path, region, .. } = stream.origin() {
                subjects.push(filesystem_right_subject(
                    &etas_host::WorkspacePathRef {
                        region: region.clone(),
                        relative: path.clone(),
                    },
                    right,
                ));
            }
        }
        _ => {}
    }
    subjects
}

fn filesystem_right_subject(path: &etas_host::WorkspacePathRef, right: &str) -> PolicySubject {
    PolicySubject {
        kind: "filesystem".into(),
        attributes: vec![
            ("action_kind".into(), HostValue::String("filesystem".into())),
            (
                "qualified_action".into(),
                HostValue::String(format!("Fs.{right}")),
            ),
            ("operation".into(), HostValue::String(right.into())),
            ("resource".into(), HostValue::String(format!("{path:?}"))),
            (
                "region".into(),
                HostValue::String(path.region.as_str().into()),
            ),
        ],
    }
}

pub(in crate::driver) fn command_process_policy_subject(
    request: &etas_host::CommandProcessRequest,
) -> PolicySubject {
    let (operation, qualified_action, resource, program, argc) = match &request.operation {
        CommandProcessOperation::Pty(op) => {
            use etas_host::PtyOperation;
            match op {
                PtyOperation::Start { argv, .. } => {
                    let program = argv.first().cloned().unwrap_or_default();
                    (
                        "start_pty",
                        "Command.start_pty",
                        program.clone(),
                        Some(program),
                        Some(argv.len()),
                    )
                }
                PtyOperation::Reconnect { process, .. } => (
                    "reconnect_pty",
                    "Command.reconnect_pty",
                    process.clone(),
                    None,
                    None,
                ),
                PtyOperation::Read { process, .. } => {
                    ("read_pty", "Command.read_pty", process.clone(), None, None)
                }
                PtyOperation::Write { process, .. } => (
                    "write_pty",
                    "Command.write_pty",
                    process.clone(),
                    None,
                    None,
                ),
                PtyOperation::Resize { process, .. } => (
                    "resize_pty",
                    "Command.resize_pty",
                    process.clone(),
                    None,
                    None,
                ),
                PtyOperation::Stop { process } => {
                    ("stop_pty", "Command.stop_pty", process.clone(), None, None)
                }
            }
        }
        CommandProcessOperation::Start { argv, .. } => {
            let program = argv.first().cloned().unwrap_or_default();
            (
                "start",
                "Command.start",
                program.clone(),
                Some(program),
                Some(argv.len()),
            )
        }
        CommandProcessOperation::Reconnect { process } => (
            "reconnect",
            "Command.reconnect",
            process.clone(),
            None,
            None,
        ),
        CommandProcessOperation::Read { process, .. } => {
            ("read", "Command.read", process.clone(), None, None)
        }
        CommandProcessOperation::Write { process, .. }
        | CommandProcessOperation::CloseStdin { process } => {
            ("write", "Command.write", process.clone(), None, None)
        }
        CommandProcessOperation::Stop { process } => {
            ("stop", "Command.stop", process.clone(), None, None)
        }
    };
    let mut attributes = vec![
        (
            "action_kind".to_owned(),
            HostValue::String("command".to_owned()),
        ),
        (
            "qualified_action".to_owned(),
            HostValue::String(qualified_action.to_owned()),
        ),
        (
            "operation".to_owned(),
            HostValue::String(operation.to_owned()),
        ),
        ("resource".to_owned(), HostValue::String(resource)),
    ];
    if let Some(program) = program {
        attributes.push(("program".to_owned(), HostValue::String(program)));
    }
    if let Some(argc) = argc {
        attributes.push(("argc".to_owned(), HostValue::UInt(argc as u128)));
    }
    PolicySubject {
        kind: "command".to_owned(),
        attributes,
    }
}

pub(in crate::driver) fn tcp_policy_subject(
    request: &etas_host::TcpConnectRequest,
) -> PolicySubject {
    let (operation, resource) = match &request.operation {
        etas_host::TcpConnectOperation::Connect { endpoint, .. } => {
            ("connect", format!("{}:{}", endpoint.host, endpoint.port))
        }
    };
    PolicySubject {
        kind: "tcp".to_owned(),
        attributes: vec![
            (
                "action_kind".to_owned(),
                HostValue::String("network".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String("Net.tcp_connect".to_owned()),
            ),
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            ("resource".to_owned(), HostValue::String(resource)),
        ],
    }
}

pub(in crate::driver) fn stream_policy_subject(
    request: &etas_host::StreamRequest,
) -> PolicySubject {
    let (operation, action, resource, origin) = match &request.operation {
        StreamOperation::Read { stream, .. } => (
            "read",
            "Stream.read",
            stream.handle().identity_fingerprint(),
            stream_origin_label(stream),
        ),
        StreamOperation::ReadUntilLimit { stream, .. } => (
            "read_until_limit",
            "Stream.read",
            stream.handle().identity_fingerprint(),
            stream_origin_label(stream),
        ),
        StreamOperation::WriteAll { stream, .. } => (
            "write_all",
            "Stream.write",
            stream.handle().identity_fingerprint(),
            stream_origin_label(stream),
        ),
        StreamOperation::Flush { stream, .. } => (
            "flush",
            "Stream.flush",
            stream.handle().identity_fingerprint(),
            stream_origin_label(stream),
        ),
        StreamOperation::Close { stream } => (
            "close",
            "Stream.close",
            stream.handle().identity_fingerprint(),
            stream_origin_label(stream),
        ),
    };
    PolicySubject {
        kind: "stream".to_owned(),
        attributes: vec![
            (
                "action_kind".to_owned(),
                HostValue::String("stream".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String(action.to_owned()),
            ),
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            ("resource".to_owned(), HostValue::String(resource)),
            ("origin".to_owned(), HostValue::String(origin)),
        ],
    }
}

pub(in crate::driver) fn stream_origin_label(stream: &etas_host::ByteStreamRef) -> String {
    match stream.origin() {
        etas_host::ByteStreamOrigin::Tcp { host, port } => format!("tcp:{host}:{port}"),
        etas_host::ByteStreamOrigin::Tls {
            host,
            port,
            server_name,
        } => format!(
            "tls:{host}:{port}:{}",
            server_name.as_deref().unwrap_or("<default>")
        ),
        etas_host::ByteStreamOrigin::File { path, region, mode } => {
            format!("file:{}:{mode:?}:{}", region.as_str(), path.display())
        }
        etas_host::ByteStreamOrigin::Browser { session } => format!("browser:{session}"),
        etas_host::ByteStreamOrigin::Opaque => "opaque".to_owned(),
    }
}

pub(in crate::driver) fn tls_policy_subject(
    request: &etas_host::TlsConnectRequest,
) -> PolicySubject {
    let (operation, resource) = match &request.operation {
        etas_host::TlsConnectOperation::Connect { server_name, .. } => {
            ("connect", server_name.clone())
        }
    };
    PolicySubject {
        kind: "tls".to_owned(),
        attributes: vec![
            (
                "action_kind".to_owned(),
                HostValue::String("tls".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String("Tls.handshake".to_owned()),
            ),
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            ("resource".to_owned(), HostValue::String(resource)),
        ],
    }
}

pub(in crate::driver) fn secret_policy_subject(
    request: &etas_host::SecretRequest,
) -> PolicySubject {
    let (operation, resource, qualified_action) = match &request.operation {
        etas_host::SecretOperation::Read { key } => ("read", key.clone(), "Secret.read"),
        etas_host::SecretOperation::HmacSha256 { key, .. } => {
            ("hmac_sha256", key.id().to_owned(), "Secret.use")
        }
    };
    PolicySubject {
        kind: "secret".to_owned(),
        attributes: vec![
            (
                "action_kind".to_owned(),
                HostValue::String("secret".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String(qualified_action.to_owned()),
            ),
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            ("resource".to_owned(), HostValue::String(resource)),
        ],
    }
}

pub(in crate::driver) fn browser_policy_subject(
    request: &etas_host::BrowserProtocolRequest,
) -> PolicySubject {
    let (operation, resource) = match &request.operation {
        BrowserProtocolOperation::Attach { profile } => ("attach", profile.clone()),
        BrowserProtocolOperation::Create { profile } => ("create", profile.clone()),
        BrowserProtocolOperation::Send { session, .. } => ("send", session.clone()),
        BrowserProtocolOperation::Recv { session, .. } => ("recv", session.clone()),
        BrowserProtocolOperation::Screenshot { session, .. } => ("screenshot", session.clone()),
        BrowserProtocolOperation::Close { session } => ("close", session.clone()),
    };
    PolicySubject {
        kind: "browser".to_owned(),
        attributes: vec![
            (
                "action_kind".to_owned(),
                HostValue::String("browser".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String(format!("Browser.{operation}")),
            ),
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            ("resource".to_owned(), HostValue::String(resource)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_digest_responses_use_the_checked_result_type() {
        let mut types = etas_types::TypeInterner::new();
        let bytes = types.primitive(etas_types::PrimitiveType::Bytes);
        let boolean = types.primitive(etas_types::PrimitiveType::Bool);
        let digest = types.intern(etas_types::Type::Nominal(etas_types::NominalTypeRef {
            read_only_erased_view: false,
            name: "std.crypto.Digest".into(),
            representation: Some(bytes),
            params: vec![],
        }));
        let result = host_boundary_value_from_secret(
            HostBoundaryDecode::SecretBytes {
                result_type: digest,
            },
            SecretPayload::Bytes(vec![7; 32]),
            &crate::plan::host_codecs::HostCodecs::from_store(types.store()),
        )
        .unwrap();
        let InterpValue::Nominal { ty, value } = result else {
            panic!("host digest lost nominal identity");
        };
        assert_eq!(ty, digest);
        assert_eq!(*value, InterpValue::Bytes(vec![7; 32].into()));
        for result_type in [boolean, etas_types::TypeId(u32::MAX)] {
            assert!(
                host_boundary_value_from_secret(
                    HostBoundaryDecode::SecretBytes { result_type },
                    SecretPayload::Bytes(vec![7; 32]),
                    &crate::plan::host_codecs::HostCodecs::from_store(types.store()),
                )
                .is_err()
            );
        }
    }

    #[test]
    fn host_boundaries_create_sealed_capability_values() {
        let tcp = host_boundary_value_from_tcp_stream(
            HostBoundaryDecode::TcpStream,
            etas_types::TypeId(101),
            etas_host::TcpStreamRef::issued(
                etas_host::StreamHandleRef::issued("tcp-1", 7),
                etas_host::ByteStreamOrigin::Tcp {
                    host: "example.test".to_owned(),
                    port: 443,
                },
            ),
        )
        .expect("TCP response should decode");
        let InterpValue::HostHandle(tcp) = tcp else {
            panic!("TCP response must produce a sealed host handle");
        };
        assert_eq!(tcp.kind_name(), "tcp_stream");
        assert_eq!(tcp.nominal_type(), etas_types::TypeId(101));
        assert_eq!(
            tcp.byte_stream_ref()
                .expect("TCP is a byte stream")
                .handle()
                .generation(),
            7
        );

        let mut types = etas_types::TypeInterner::new();
        let key = types.primitive(etas_types::PrimitiveType::String);
        let constructor = types.intern(etas_types::Type::Named(etas_types::NamedTypeRef {
            source_parameter: None,
            name: "std.secret.SecretValue".into(),
        }));
        let result_type = types.intern(etas_types::Type::Applied {
            constructor: etas_types::TypeConstructorId(constructor.0),
            args: vec![key],
        });
        let secret = host_boundary_value_from_secret(
            HostBoundaryDecode::SecretValue { result_type },
            etas_host::SecretPayload::Value(etas_host::SecretValue::new(
                etas_host::SecretRef::new("secret-1"),
                "<redacted>",
            )),
            &crate::plan::host_codecs::HostCodecs::from_store(types.store()),
        )
        .expect("secret response should decode");
        let InterpValue::HostHandle(secret) = secret else {
            panic!("secret response must produce a sealed host handle");
        };
        assert_eq!(secret.kind_name(), "secret_value");
        assert_eq!(secret.nominal_type(), result_type);
        assert_eq!(
            secret
                .secret_ref()
                .expect("secret handle should bind a ref")
                .id(),
            "secret-1"
        );

        let browser = host_boundary_value_from_browser_payload(
            HostBoundaryDecode::BrowserPayload,
            Some(etas_types::TypeId(103)),
            BrowserProtocolPayload::Session {
                id: "browser-1".to_owned(),
            },
        )
        .expect("browser response should decode");
        let InterpValue::HostHandle(browser) = browser else {
            panic!("browser response must produce a sealed host handle");
        };
        assert_eq!(browser.kind_name(), "browser_session");
        assert_eq!(browser.browser_session_id(), Some("browser-1"));
    }

    #[test]
    fn stream_policy_subject_uses_canonical_action_and_origin() {
        let read_subject = stream_policy_subject(&etas_host::StreamRequest {
            id: etas_host::HostRequestId(1),
            operation: etas_host::StreamOperation::ReadUntilLimit {
                stream: etas_host::ByteStreamRef::issued(
                    etas_host::StreamHandleRef::issued("tcp-test", 0),
                    etas_host::ByteStreamOrigin::Tcp {
                        host: "example.test".to_owned(),
                        port: 443,
                    },
                ),
                limit_bytes: 1024,
                timeout_ms: None,
            },
            authority: etas_host::AuthorityContext::deny_all(),
            trace: etas_host::TraceContext::root(etas_host::TraceId(1)),
            budget: Default::default(),
        });
        assert_eq!(attribute(&read_subject, "qualified_action"), "Stream.read");
        assert_eq!(attribute(&read_subject, "origin"), "tcp:example.test:443");

        let write_subject = stream_policy_subject(&etas_host::StreamRequest {
            id: etas_host::HostRequestId(2),
            operation: etas_host::StreamOperation::WriteAll {
                stream: etas_host::ByteStreamRef::issued(
                    etas_host::StreamHandleRef::issued("tls-test", 1),
                    etas_host::ByteStreamOrigin::Tls {
                        host: "example.test".to_owned(),
                        port: 443,
                        server_name: Some("example.test".to_owned()),
                    },
                ),
                body: b"GET / HTTP/1.1\r\n\r\n".to_vec(),
                timeout_ms: None,
            },
            authority: etas_host::AuthorityContext::deny_all(),
            trace: etas_host::TraceContext::root(etas_host::TraceId(2)),
            budget: Default::default(),
        });
        assert_eq!(
            attribute(&write_subject, "qualified_action"),
            "Stream.write"
        );
        assert_eq!(
            attribute(&write_subject, "origin"),
            "tls:example.test:443:example.test"
        );
    }

    fn attribute(subject: &PolicySubject, name: &str) -> String {
        subject
            .attributes
            .iter()
            .find_map(|(key, value)| {
                (key == name).then(|| match value {
                    HostValue::String(value) => value.clone(),
                    other => panic!("attribute `{name}` should be a string, got {other:?}"),
                })
            })
            .unwrap_or_else(|| panic!("attribute `{name}` should exist"))
    }
}
