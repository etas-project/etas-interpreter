use super::*;
use crate::{
    control::ExecutionFault,
    value::host_handle::{HostHandleValue, open_source_handle, source_handle},
};
use etas_host::{
    HostValue as V,
    console::{
        ConsoleOperation, ConsoleRequest, ConsoleResult, StandardStream,
        terminal::{Modes, Options, Request, TerminalOperation as Op},
    },
};
use etas_types::TypeId;
use std::time::Duration;

fn field<'a>(v: &'a V, k: &str) -> Result<&'a V, String> {
    if let V::Record(fields) = v
        && let Some((_, v)) = fields.iter().find(|(key, _)| key == k)
    {
        return Ok(v);
    }
    Err(format!("terminal record lacks {k}"))
}
fn variant(v: &V) -> Result<(&str, &[V]), String> {
    if let V::Variant { name, fields } = v {
        Ok((name, fields))
    } else {
        Err("expected a terminal variant".into())
    }
}
fn number(v: &V) -> Result<u128, String> {
    match v {
        V::UInt(v) => Ok(*v),
        V::Int(v) => u128::try_from(*v).map_err(|_| "negative terminal bound".into()),
        _ => Err("invalid terminal integer".into()),
    }
}
fn duration(v: &V) -> Result<Duration, String> {
    number(field(v, "millis")?)?
        .try_into()
        .map(Duration::from_millis)
        .map_err(|_| "terminal duration out of range".into())
}
fn modes(v: &V) -> Result<Option<Modes>, String> {
    let (name, fields) = variant(v)?;
    if name == "Suspended" && fields.is_empty() {
        return Ok(None);
    }
    let [
        V::Bool(raw),
        alt,
        V::Bool(cursor),
        mouse,
        mode,
        paste,
        focus,
        keyboard,
    ] = fields
    else {
        return Err("invalid TerminalModes.Active fields".into());
    };
    if name != "Active" {
        return Err("invalid TerminalModes variant".into());
    }
    let request = |v: &V| -> Result<Request, String> {
        match variant(v)?.0 {
            "Prefer" => Ok(Request::Prefer),
            "Off" => Ok(Request::Off),
            "Require" => Ok(Request::Require),
            _ => Err("unknown feature request".into()),
        }
    };
    Ok(Some(Modes {
        raw: *raw,
        cursor_visible: *cursor,
        alternate_screen: request(alt)?,
        mouse: request(mouse)?,
        mouse_mode: match variant(mode)?.0 {
            "Buttons" => 0,
            "Drag" => 1,
            "Motion" => 2,
            _ => return Err("invalid mouse mode".into()),
        },
        paste: request(paste)?,
        focus: request(focus)?,
        keyboard: request(keyboard)?,
    }))
}
fn options(v: &V) -> Result<Options, String> {
    let bound = |k| {
        number(field(v, k)?)?
            .try_into()
            .map_err(|_| "terminal bound out of range".to_owned())
    };
    Ok(Options {
        controlling: match variant(field(v, "target")?)?.0 {
            "Controlling" => true,
            "Stdio" => false,
            _ => return Err("invalid target".into()),
        },
        modes: modes(field(v, "modes")?)?.ok_or("open requires active modes")?,
        escape: duration(field(v, "escape_timeout")?)?,
        event_cap: bound("max_event_bytes")?,
        paste_cap: bound("max_paste_bytes")?,
        queue_cap: bound("max_pending_events")?,
    })
}
impl EvalContext<'_> {
    pub(super) fn source_terminal_action(
        &mut self,
        perform: &PendingPerform,
    ) -> Option<ControlSignal> {
        let (effect, action) = self.source_default_signature(perform)?;
        if effect != "Terminal" && (effect, action) != ("Console", "is_terminal") {
            return None;
        }
        let proof = perform.checked_action.as_ref()?;
        let args = perform.args.as_slice();
        let wire = super::host_value::interp_to_host_value;
        let session = |value: &InterpValue| -> Result<u64, String> {
            let ty = self
                .plan
                .dispatch
                .resolve_type(&["std", "terminal", "TerminalSession"])
                .ok_or("missing TerminalSession ABI")?;
            if let InterpValue::HostHandle(h) =
                open_source_handle(self.plan.dispatch.host_codecs(), ty, "endpoint", value)?
                && let Some(r) = h.terminal_reference()
            {
                Ok(r.id)
            } else {
                Err("invalid terminal handle".into())
            }
        };
        let call = (|| -> Result<_, String> {
            if effect == "Console" {
                let [stream] = args else {
                    return Err("expected one StandardStream".into());
                };
                let v = wire(stream)?;
                return Ok((
                    ConsoleOperation::IsTerminal(match variant(&v)?.0 {
                        "Stdin" => StandardStream::Stdin,
                        "Stdout" => StandardStream::Stdout,
                        "Stderr" => StandardStream::Stderr,
                        _ => return Err("invalid standard stream".into()),
                    }),
                    ConsoleDecode::Bool,
                ));
            }
            let op = match (action, args) {
                ("open", [v]) => {
                    let options = options(&wire(v)?)?;
                    if options.event_cap > self.storage_limits.max_value_bytes
                        || options.paste_cap > self.storage_limits.max_value_bytes
                        || options.queue_cap > self.storage_limits.max_nodes
                    {
                        return Err("terminal bounds exceed the run limits".into());
                    }
                    Op::Open(options)
                }
                ("size", [v]) => Op::Size(session(v)?),
                ("capabilities", [v]) => Op::Capabilities(session(v)?),
                ("close", [v]) => Op::Close(session(v)?),
                ("flush", [v]) => Op::Flush(session(v)?),
                ("write", [v, InterpValue::Bytes(data)]) => Op::Write(session(v)?, data.to_vec()),
                ("configure", [v, m]) => Op::Configure(session(v)?, modes(&wire(m)?)?),
                ("read_event", [v, t]) => {
                    let time = wire(t)?;
                    let timeout = match variant(&time)? {
                        ("None", []) => None,
                        ("Some", [d]) => Some(duration(d)?),
                        _ => return Err("invalid terminal timeout".into()),
                    };
                    Op::Read(session(v)?, timeout)
                }
                _ => return Err("unknown terminal action ABI".into()),
            };
            Ok((
                ConsoleOperation::Terminal(op),
                ConsoleDecode::Terminal(proof.output),
            ))
        })();
        let (operation, decode) = match call {
            Ok(v) => v,
            Err(reason) if effect == "Terminal" => {
                let ty = self
                    .plan
                    .dispatch
                    .resolve_type(&["std", "terminal", "TerminalError"])?;
                let err = V::Variant {
                    name: "InvalidInput".into(),
                    fields: vec![],
                };
                return Some(match self.plan.dispatch.host_codecs().decode(err, ty) {
                    Ok(v) => {
                        self.raise_file_error(ty, v, perform.continuation.clone(), perform.span)
                    }
                    Err(_) => ControlSignal::missing_checked_fact(reason, perform.span),
                });
            }
            Err(reason) => return Some(ControlSignal::missing_checked_fact(reason, perform.span)),
        };
        Some(ControlSignal::Console(Box::new(PendingConsole {
            request: ConsoleRequest {
                id: self.next_host_request_id(),
                operation,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            },
            decode,
            span: perform.span,
            continuation: perform.continuation.clone(),
        })))
    }
    pub(super) fn terminal_cleanup(
        &self,
        session: &InterpValue,
    ) -> Result<(etas_host::console::terminal::TerminalReference, InterpValue), String> {
        let session_ty = self
            .plan
            .dispatch
            .resolve_type(&["std", "terminal", "TerminalSession"])
            .ok_or("missing TerminalSession")?;
        let InterpValue::HostHandle(handle) = open_source_handle(
            self.plan.dispatch.host_codecs(),
            session_ty,
            "endpoint",
            session,
        )?
        else {
            return Err("expected a terminal session".into());
        };
        let reference = handle
            .terminal_reference()
            .ok_or("invalid terminal session")?
            .clone();
        let ty = self
            .plan
            .dispatch
            .resolve_type(&["std", "terminal", "TerminalModes"])
            .ok_or("missing TerminalModes")?;
        let wire = reference.current().map(Modes::wire).unwrap_or(V::Variant {
            name: "Suspended".into(),
            fields: vec![],
        });
        Ok((
            reference,
            self.plan.dispatch.host_codecs().decode(wire, ty)?,
        ))
    }
    pub(super) fn terminal_result(
        &self,
        ty: TypeId,
        result: ConsoleResult,
        span: Span,
    ) -> Result<InterpValue, ExecutionFault> {
        match result {
            ConsoleResult::OpenedTerminal(id) => {
                source_handle(self.plan.dispatch.host_codecs(), ty, "endpoint", |slot| {
                    HostHandleValue::terminal(slot, id)
                })
            }
            ConsoleResult::TerminalRead(delivery) => {
                let v = V::Variant {
                    name: "Some".into(),
                    fields: vec![delivery.event().clone()],
                };
                self.plan
                    .dispatch
                    .host_codecs()
                    .decode(v, ty)
                    .inspect(|_| delivery.commit())
            }
            ConsoleResult::TerminalValue(v) => self.plan.dispatch.host_codecs().decode(v, ty),
            _ => Err("invalid terminal response ABI".into()),
        }
        .map_err(|e| ExecutionFault::new(AnalysisDiagnosticCode::MissingCheckedFact, span, e))
    }
    pub(super) fn terminal_error(
        &mut self,
        console: PendingConsole,
        error: etas_host::HostError,
    ) -> ControlSignal {
        let Some(ty) = self
            .plan
            .dispatch
            .resolve_type(&["std", "terminal", "TerminalError"])
        else {
            return ControlSignal::missing_checked_fact("missing TerminalError", console.span);
        };
        let name = match error.details.iter().find(|d| d.key == "terminal") {
            Some(d) => d.value.as_str(),
            None if error.code == etas_host::HostErrorCode::Unsupported => "Unsupported",
            None => {
                return ControlSignal::runtime_fault(
                    format!("terminal host boundary failed: {}", error.code.as_str()),
                    console.span,
                );
            }
        };
        let fields = if matches!(name, "Io" | "RestoreFailed") {
            vec![V::String(error.message)]
        } else {
            vec![]
        };
        match self.plan.dispatch.host_codecs().decode(
            V::Variant {
                name: name.to_owned(),
                fields,
            },
            ty,
        ) {
            Ok(v) => self.raise_file_error(ty, v, console.continuation, console.span),
            Err(e) => ControlSignal::missing_checked_fact(e, console.span),
        }
    }
}
