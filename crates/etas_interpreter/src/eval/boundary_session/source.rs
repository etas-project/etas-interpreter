use super::*;
use crate::intrinsic::dispatch::SessionContextCallable;
use etas_host::session::{
    MessageEnvelope, SessionLeaseOperation, SessionLeaseResult, SessionLeaseScope,
    message_envelope_from_host_value,
};
use etas_host::{HostError, SessionCursor, SessionOperation, SessionRef, SessionResult};

impl EvalContext<'_> {
    pub(crate) fn source_session_action(
        &mut self,
        perform: &PendingPerform,
    ) -> Option<ControlSignal> {
        let ("Session", name) = self.source_default_signature(perform)? else {
            return None;
        };
        let proof = perform.checked_action.as_ref().unwrap();
        let span = perform.span;
        let signal = match name {
            "publish" | "reconcile" => {
                let kind = if name == "publish" {
                    SessionContextCallable::Publish
                } else {
                    SessionContextCallable::Reconcile
                };
                match self.session_context_operation(kind, &proof.parameters, &perform.args) {
                    Ok(operation) => self.pending_session_context(operation, proof.output, span),
                    Err(error) => self.storage_error_signal(error, span),
                }
            }
            "append" | "read" | "acquire" | "handoff" | "release" => {
                match self.source_session_operation(name, &proof.parameters, &perform.args) {
                    Ok(operation) => ControlSignal::pending_session(PendingSession {
                        request: etas_host::SessionRequest {
                            id: self.next_host_request_id(),
                            operation,
                            authority: self.host_authority(),
                            trace: self.host_trace(),
                            budget: self.host_budget(),
                        },
                        decode: SessionDecode::SourceValue {
                            result_type: proof.output,
                        },
                        span,
                        continuation: Continuation::BlockValue,
                    }),
                    Err(error) => self.storage_error_signal(error, span),
                }
            }
            _ => return None,
        };
        Some(self.continue_chain_signal(signal, perform.continuation.clone()))
    }

    fn source_session_operation(
        &self,
        name: &str,
        parameters: &[etas_types::TypeId],
        args: &[InterpValue],
    ) -> Result<SessionOperation, HostError> {
        use crate::eval::storage::{invalid, text};
        match (name, parameters, args) {
            ("acquire", [config_type], [config]) => {
                if self.task.host_resource_owner().is_none() {
                    return Err(invalid(
                        "session lease acquisition requires a resource scope",
                    ));
                }
                let config = self.checked_session_config(config, Some(config_type))?;
                let ttl = std::time::Duration::from_secs(
                    self.storage_limits.max_receipt_retention_seconds,
                );
                Ok(SessionOperation::Lease(SessionLeaseOperation::Acquire(
                    SessionLeaseScope::new(SessionRef { id: config.id }, ttl)?,
                )))
            }
            ("handoff" | "release", [expected], [InterpValue::HostHandle(lease)])
                if lease.nominal_type() == *expected =>
            {
                let lease = lease
                    .take_session_lease()
                    .ok_or_else(|| invalid("session lease was already consumed"))?;
                let operation = if name == "handoff" {
                    SessionLeaseOperation::Handoff(lease)
                } else {
                    SessionLeaseOperation::Release(lease)
                };
                Ok(SessionOperation::Lease(operation))
            }
            ("append", [config_type, message_type], [config, message]) => {
                let config = self.checked_session_config(config, Some(config_type))?;
                crate::value::contract::runtime::validate_value(
                    self.checked,
                    self.plan,
                    message,
                    *message_type,
                    &self.storage_limits,
                )
                .map_err(invalid)?;
                let mut message =
                    crate::eval::message_context::source_message_value(message).map_err(invalid)?;
                if message.session.as_ref().is_some_and(|id| id != &config.id) {
                    return Err(invalid("message belongs to a different session"));
                }
                message.session = Some(config.id);
                let message = session_message_from_message_value(&message).map_err(invalid)?;
                Ok(SessionOperation::Append { message })
            }
            ("read", [config_type, cursor_type, limit_type], [config, cursor, limit]) => {
                let config = self.checked_session_config(config, Some(config_type))?;
                let cursor = self
                    .checked_option_payload(cursor, *cursor_type)
                    .ok_or_else(|| {
                        invalid("Session.read requires a checked Option<SessionCursor>")
                    })?
                    .map(|cursor| {
                        let fields = self.checked_storage_record(
                            cursor,
                            &["std", "agent", "session", "SessionCursor"],
                        )?;
                        Ok(SessionCursor {
                            opaque: text(fields, "opaque", &self.storage_limits)?.to_owned(),
                        })
                    })
                    .transpose()?;
                let limit = self
                    .checked_option_payload(limit, *limit_type)
                    .ok_or_else(|| invalid("Session.read requires a checked Option<u32>"))?
                    .map(|limit| {
                        limit
                            .as_number()
                            .and_then(|number| number.as_u32())
                            .filter(|limit| {
                                *limit > 0
                                    && *limit as usize <= self.storage_limits.max_page_entries
                            })
                            .ok_or_else(|| invalid("session page limit is outside checked bounds"))
                    })
                    .transpose()?;
                Ok(SessionOperation::Load {
                    session: SessionRef { id: config.id },
                    context: config.context,
                    cursor,
                    limit,
                })
            }
            _ => Err(invalid(
                "session action payload differs from its checked signature",
            )),
        }
    }

    pub(super) fn decode_session_lease_result(
        &mut self,
        request: etas_host::HostRequestId,
        operation: &SessionLeaseOperation,
        result: SessionResult,
        ty: etas_types::TypeId,
    ) -> Result<InterpValue, HostError> {
        use SessionLeaseOperation as Op;
        use SessionLeaseResult as Receipt;
        let lease = match (operation, result) {
            (Op::Acquire(scope), SessionResult::Lease(Receipt::Acquired(lease)))
                if lease.scope() == scope =>
            {
                lease
            }
            (Op::Handoff(previous), SessionResult::Lease(Receipt::Transferred(next)))
                if previous.scope() == next.scope()
                    && previous.generation() != next.generation() =>
            {
                next
            }
            (Op::Release(_), SessionResult::Lease(Receipt::Released)) => {
                return Ok(InterpValue::Unit);
            }
            _ => {
                return Err(HostError::new(
                    etas_host::HostErrorCode::InvalidResponse,
                    "session lease response does not confirm the requested transition",
                ));
            }
        };
        if self
            .plan
            .dispatch
            .resolve_type(&["std", "agent", "session", "SessionLease"])
            != Some(ty)
        {
            return Err(HostError::new(
                etas_host::HostErrorCode::SchemaMismatch,
                "session lease response has no checked capability type",
            ));
        }
        let pending_delivery = matches!(operation, Op::Handoff(_)).then(|| {
            let source_request = match self.task.agent_request_root() {
                Some(crate::driver::scheduler::TaskIdentity::Scheduled(task)) => Some(task.0),
                _ => None,
            };
            self.events
                .push(crate::orchestration::WorkflowEvent::SessionHandoff {
                    handoff: request,
                    source_request,
                    session: lease.session().id.clone(),
                    generation: blake3::hash(lease.generation().as_token().as_bytes())
                        .to_hex()
                        .to_string(),
                });
            (request, self.scheduler.pending_handoff())
        });
        let scope = lease.scope().clone();
        let handle = crate::value::HostHandleValue::session_lease(ty, lease, pending_delivery);
        let acquisition_owner = match operation {
            Op::Acquire(_) => self.task.host_resource_owner().map(|(owner, _)| owner),
            _ => None,
        };
        self.scheduler
            .confirm_lease_generation(acquisition_owner, &scope, &handle);
        Ok(InterpValue::HostHandle(handle))
    }

    pub(super) fn decode_source_session_result(
        &self,
        operation: &SessionOperation,
        result: &SessionResult,
        ty: etas_types::TypeId,
    ) -> Result<InterpValue, String> {
        let value = match (operation, result) {
            (SessionOperation::Resolve { .. }, SessionResult::Resolved { session, .. }) => {
                HostValue::String(session.id.clone())
            }
            (SessionOperation::Append { .. }, SessionResult::Appended { message, .. }) => {
                source_message_response(MessageEnvelope {
                    id: message.id.clone(),
                    from: message.from.clone(),
                    to: message.to.clone(),
                    role: message.role,
                    session: Some(message.session.clone()),
                    created_at: message.created_at.clone(),
                    payload: message.payload.clone(),
                    provenance: message.provenance.clone(),
                })?
            }
            (SessionOperation::Load { session, limit, .. }, SessionResult::History { .. }) => {
                let mut value = etas_host::session::session_history_selection_value(
                    result,
                    session,
                    *limit,
                    &self.storage_limits,
                )
                .map_err(|error| error.message)?;
                let HostValue::Record(fields) = &mut value else {
                    unreachable!("validated session page representation");
                };
                let Some((_, HostValue::List(messages))) =
                    fields.iter_mut().find(|(name, _)| name == "messages")
                else {
                    unreachable!("validated session page messages");
                };
                *messages = std::mem::take(messages)
                    .into_iter()
                    .map(|message| {
                        let message = message_envelope_from_host_value(message)
                            .map_err(|error| error.message)?;
                        source_message_response(message)
                    })
                    .collect::<Result<_, _>>()?;
                value
            }
            _ => return Err("session host returned a different operation's result".into()),
        };
        self.plan
            .dispatch
            .host_codecs()
            .decode_limited(value, ty, &self.storage_limits)
    }
}

fn source_message_response(message: MessageEnvelope) -> Result<HostValue, String> {
    use etas_host::SessionMessageRole as Role;
    let millis = etas_host::session::session_timestamp_signed_millis(&message.created_at)
        .ok_or("session message has no representable timestamp")?;
    let role = match message.role {
        Role::System => "System",
        Role::User => "User",
        Role::Assistant => "Assistant",
        Role::Tool => "Tool",
    };
    let provenance = message
        .provenance
        .as_ref()
        .map(provenance_from_host)
        .transpose()?
        .map(|provenance| {
            HostValue::Record(vec![
                ("trace_id".into(), optional_text(provenance.trace_id)),
                ("source".into(), optional_text(provenance.source)),
            ])
        });
    Ok(HostValue::Record(vec![
        ("id".into(), HostValue::String(message.id)),
        (
            "from".into(),
            HostValue::String(message.from.unwrap_or_default()),
        ),
        (
            "to".into(),
            HostValue::String(message.to.unwrap_or_default()),
        ),
        (
            "role".into(),
            HostValue::Variant {
                name: role.into(),
                fields: Vec::new(),
            },
        ),
        (
            "session".into(),
            optional_text(message.session.map(|session| session.id)),
        ),
        (
            "created_at".into(),
            HostValue::Record(vec![("unix_millis".into(), HostValue::Int(millis))]),
        ),
        ("content".into(), message.payload),
        (
            "provenance".into(),
            provenance.unwrap_or_else(|| {
                HostValue::Record(vec![
                    ("trace_id".into(), host_option(None)),
                    ("source".into(), host_option(None)),
                ])
            }),
        ),
    ]))
}

fn optional_text(text: Option<String>) -> HostValue {
    host_option(text.map(HostValue::String))
}

fn host_option(value: Option<HostValue>) -> HostValue {
    match value {
        Some(value) => HostValue::Variant {
            name: "Some".into(),
            fields: vec![value],
        },
        None => HostValue::Variant {
            name: "None".into(),
            fields: Vec::new(),
        },
    }
}
