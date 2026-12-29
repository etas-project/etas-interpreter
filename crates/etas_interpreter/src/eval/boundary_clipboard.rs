use super::*;
use etas_host::{
    ClipboardError, ClipboardOperation, ClipboardValue, HostError, HostErrorCode, HostValue,
};
use etas_types::{PrimitiveType as P, TypeId};

impl EvalContext<'_> {
    pub(crate) fn source_clipboard_action(
        &mut self,
        perform: &PendingPerform,
    ) -> Option<ControlSignal> {
        let ("Clipboard", action) = self.source_default_signature(perform)? else {
            return None;
        };
        let proof = perform.checked_action.as_ref()?;
        let dispatch = &self.plan.dispatch;
        let codec = dispatch.host_codecs();
        let operands = dispatch.type_operands();
        let result = dispatch.resolve_type(&["std", "result", "Result"]);
        let error = dispatch.resolve_type(&["std", "host", "clipboard", "ClipboardError"]);
        let output = proof.output;
        let valid = matches!(&proof.effect, etas_effects::Effect::Action(_))
            && operands
                .applied(output)
                .is_some_and(|(ty, _)| Some(ty) == result)
            && operands.result(output).is_some_and(|(ok, err, source)| {
                source
                    && Some(err) == error
                    && match action {
                        "write" | "write_text" => codec.primitive(ok) == Some(P::Unit),
                        "read" | "read_text" => {
                            operands.option(ok).is_some_and(|(payload, source)| {
                                source
                                    && codec.primitive(payload)
                                        == Some(if action == "read" {
                                            P::Bytes
                                        } else {
                                            P::String
                                        })
                            })
                        }
                        _ => false,
                    }
            });
        if !valid {
            return Some(ControlSignal::missing_checked_fact(
                "Clipboard action differs from its checked result ABI",
                perform.span,
            ));
        }
        let operation=match (action,proof.parameters.as_slice(),perform.args.as_slice()){
            ("read_text",[],[])=>ClipboardOperation::ReadText,
            ("write_text",[ty],[InterpValue::String(text)]) if codec.primitive(*ty)==Some(P::String)=>ClipboardOperation::WriteText(text.to_string()),
            ("read",[ty],[InterpValue::String(mime)]) if codec.primitive(*ty)==Some(P::String)=>ClipboardOperation::Read(mime.to_string()),
            ("write",[ty],[map]) if operands.applied(*ty).is_some_and(|(ctor,params)|{
                Some(ctor)==dispatch.resolve_type(&["std","collections","Map"]) &&
                matches!(params,[key,value] if codec.primitive(TypeId(*key))==Some(P::String) && codec.primitive(TypeId(*value))==Some(P::Bytes))
            })=>{
                let data=crate::value::source_map::entries(map).and_then(|entries|entries.into_iter()
                    .map(|(key,value)| match (key,value){
                        (InterpValue::String(key),InterpValue::Bytes(bytes))=>Ok((key.to_string(),bytes.to_vec())),
                        _=>Err("Clipboard.write requires Map<string, bytes>")
                    }).collect());
                match data {Ok(data)=>ClipboardOperation::Write(data),Err(reason)=>return Some(ControlSignal::missing_checked_fact(reason,perform.span))}
            }
            _=>return Some(ControlSignal::missing_checked_fact("Clipboard action differs from its checked argument ABI",perform.span)),
        };
        Some(ControlSignal::pending_host(PendingHostBoundary {
            request: HostBoundaryRequest::Clipboard(etas_host::ClipboardRequest {
                id: self.next_host_request_id(),
                operation,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            }),
            decode: HostBoundaryDecode::Clipboard {
                result_type: output,
            },
            span: perform.span,
            continuation: perform.continuation.clone(),
        }))
    }

    pub(crate) fn clipboard_result_value(
        &self,
        output: TypeId,
        result: Result<ClipboardValue, ClipboardError>,
    ) -> Result<InterpValue, String> {
        fn optional(payload: Option<HostValue>) -> HostValue {
            HostValue::Variant {
                name: if payload.is_some() { "Some" } else { "None" }.into(),
                fields: payload.into_iter().collect(),
            }
        }
        let result = result.and_then(|value| {
            if value.payload_bytes() > etas_host::CLIPBOARD_MAX_BYTES {
                Err(ClipboardError::LimitExceeded)
            } else {
                Ok(value)
            }
        });
        let value = match result {
            Ok(payload) => HostValue::Variant {
                name: "Ok".into(),
                fields: vec![match payload {
                    ClipboardValue::Written => HostValue::Unit,
                    ClipboardValue::Text(text) => optional(text.map(HostValue::String)),
                    ClipboardValue::Bytes(bytes) => optional(bytes.map(HostValue::Bytes)),
                }],
            },
            Err(err) => HostValue::Variant {
                name: "Err".into(),
                fields: vec![HostValue::Variant {
                    name: err.as_str().into(),
                    fields: vec![],
                }],
            },
        };
        self.plan
            .dispatch
            .host_codecs()
            .decode_limited(value, output, &self.storage_limits)
    }

    pub(crate) fn clipboard_host_error_value(
        &self,
        output: TypeId,
        reading: bool,
        error: &HostError,
    ) -> Result<InterpValue, String> {
        let error = match error.code {
            HostErrorCode::AuthorityDenied | HostErrorCode::ProviderRejected => {
                ClipboardError::Denied
            }
            HostErrorCode::Unsupported | HostErrorCode::ProviderUnavailable => {
                ClipboardError::Unavailable
            }
            HostErrorCode::InvalidRequest => ClipboardError::InvalidData,
            HostErrorCode::IoFailure | HostErrorCode::TimedOut | HostErrorCode::Closed => {
                if reading {
                    ClipboardError::ReadFailed
                } else {
                    ClipboardError::WriteFailed
                }
            }
            _ => {
                return Err(format!(
                    "invalid clipboard Host response: {}",
                    error.code.as_str()
                ));
            }
        };
        self.clipboard_result_value(output, Err(error))
    }
}
