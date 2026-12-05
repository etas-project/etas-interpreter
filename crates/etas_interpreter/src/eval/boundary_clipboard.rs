use super::*;
use etas_host::{ClipboardError, HostError, HostErrorCode, HostValue};
use etas_types::{PrimitiveType, Type};

impl EvalContext<'_> {
    pub(crate) fn source_clipboard_action(
        &mut self,
        perform: &PendingPerform,
    ) -> Option<ControlSignal> {
        if self.source_default_signature(perform)? != ("Clipboard", "write_text") {
            return None;
        }
        let proof = perform.checked_action.as_ref().unwrap();
        let error =
            self.plan
                .dispatch
                .resolve_type(&["std", "host", "clipboard", "ClipboardError"]);
        let result = self
            .plan
            .dispatch
            .resolve_type(&["std", "result", "Result"]);
        let valid = matches!(&proof.effect, etas_effects::Effect::Action(_))
            && proof.parameters.len() == 1
            && self
                .plan
                .dispatch
                .host_codecs()
                .primitive(proof.parameters[0])
                == Some(PrimitiveType::String)
            && self
                .plan
                .dispatch
                .type_operands()
                .result(proof.output)
                .is_some_and(|(ok, err, source)| {
                    source
                        && self.plan.dispatch.host_codecs().primitive(ok)
                            == Some(PrimitiveType::Unit)
                        && Some(err) == error
                        && self
                            .plan
                            .dispatch
                            .type_operands()
                            .applied(proof.output)
                            .is_some_and(|(constructor, _)| Some(constructor) == result)
                });
        let [InterpValue::String(text)] = perform.args.as_slice() else {
            return Some(ControlSignal::missing_checked_fact(
                "Clipboard.write_text requires its checked string payload",
                perform.span,
            ));
        };
        if !valid {
            return Some(ControlSignal::missing_checked_fact(
                "Clipboard.write_text differs from its checked result ABI",
                perform.span,
            ));
        }
        let output = proof.output;
        Some(ControlSignal::pending_host(PendingHostBoundary {
            request: HostBoundaryRequest::Clipboard(etas_host::ClipboardRequest {
                id: self.next_host_request_id(),
                text: text.to_string(),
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
        output: etas_types::TypeId,
        result: Result<(), ClipboardError>,
    ) -> Result<InterpValue, String> {
        let value = match result {
            Ok(()) => HostValue::Variant {
                name: "Ok".into(),
                fields: vec![HostValue::Unit],
            },
            Err(error) => HostValue::Variant {
                name: "Err".into(),
                fields: vec![HostValue::Variant {
                    name: error.as_str().into(),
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
        output: etas_types::TypeId,
        error: &HostError,
    ) -> Result<InterpValue, String> {
        let error = match error.code {
            HostErrorCode::AuthorityDenied | HostErrorCode::ProviderRejected => {
                ClipboardError::Denied
            }
            HostErrorCode::Unsupported => ClipboardError::Unavailable,
            HostErrorCode::IoFailure
            | HostErrorCode::ProviderUnavailable
            | HostErrorCode::TimedOut
            | HostErrorCode::Closed => ClipboardError::WriteFailed,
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
