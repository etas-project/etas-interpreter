use etas_builtin::BuiltinError;
use etas_effects::{
    ActionRef, COMMAND_RUN_ACTION, COMMAND_TAG, CONSOLE_STDERR_WRITE_ACTION,
    CONSOLE_STDIN_READ_ALL_ACTION, CONSOLE_STDIN_READ_LINE_ACTION, CONSOLE_STDOUT_WRITE_ACTION,
    CONSOLE_TAG,
};
use etas_std::StdLimitKind;

use super::*;
use crate::control::ExecutionFault;

macro_rules! std_value {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        }
    };
}

impl<'a> EvalContext<'a> {
    pub(super) fn execute_std_callable(
        &mut self,
        kind: StdCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        self.execute_std_callable_with_generic_bindings(
            kind,
            checked_call,
            call_args,
            span,
            &Default::default(),
        )
    }

    pub(super) fn execute_std_callable_with_generic_bindings(
        &mut self,
        kind: StdCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
        bindings: &crate::control::GenericBindings,
    ) -> ControlSignal {
        let specialized =
            match checked_call.specialize_generic(self.plan.dispatch.type_operands(), bindings) {
                Ok(call) => call,
                Err(message) => return ControlSignal::missing_checked_fact(message, span),
            };
        if let Some(reducer) = std_value!(self.plan.dispatch.default_action(&specialized).map_err(
            |message| ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                message
            )
        ))
        .and_then(|adapter| adapter.reducer.clone())
        {
            return self.start_action_reducer(reducer, specialized, call_args, span);
        }
        let mediation = std_value!(self.prepare_native_action(&specialized, &call_args, span));
        if let Some((proof, args)) = mediation {
            let boundary = crate::control::DefaultActionBoundary::Native {
                kind,
                call: specialized,
                args: call_args,
                type_bindings: bindings.types.clone(),
                span,
            };
            return self.mediate_native_action(proof, args, boundary, span);
        }
        self.execute_std_default(kind, &specialized, call_args, span, &bindings.types)
    }

    pub(in crate::eval) fn execute_std_default(
        &mut self,
        kind: StdCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
        type_bindings: &std::collections::HashMap<String, etas_types::TypeId>,
    ) -> ControlSignal {
        match kind {
            StdCallable::ToolInvoke => self.execute_tool_invoke(checked_call, call_args, span),
            StdCallable::AgentStep => self.execute_agent_step(checked_call, call_args, span),
            StdCallable::ToolReference => self.eval_tool_reference(checked_call.origin, span),
            StdCallable::AgentSupport(kind) => {
                self.execute_agent_support_callable(kind, checked_call, call_args, span)
            }
            StdCallable::Collection(operation) => {
                self.execute_collection_intrinsic(operation, checked_call, call_args, span)
            }
            StdCallable::Task(operation) => {
                self.execute_task_callable(operation, checked_call, call_args, span)
            }
            StdCallable::ForwardAction => {
                self.execute_action_forwarder(checked_call, call_args, span)
            }
            StdCallable::CodeSyntax(kind) => {
                self.execute_code_syntax(kind, checked_call, call_args, span)
            }
            StdCallable::SessionContext(kind) => {
                self.execute_session_context(kind, checked_call, &call_args, span)
            }
            StdCallable::SessionHistoryPage => {
                self.execute_session_history_page(checked_call, &call_args, span)
            }
            StdCallable::MemoryIntent(callable) => {
                self.execute_memory_intent_callable(callable, checked_call, call_args, span)
            }
            StdCallable::Approval => self.execute_approval_callable(checked_call, call_args, span),
            StdCallable::Checkpoint => self.execute_checkpoint_callable(call_args, span),
            StdCallable::MemoryRegion => {
                self.execute_memory_region_callable(checked_call.result_type, call_args, span)
            }
            StdCallable::MemoryStore(callable) => {
                self.execute_memory_store_callable(callable, checked_call, call_args, span)
            }
            StdCallable::MemoryVersionConstructor => {
                self.execute_memory_version_constructor(call_args, span)
            }
            StdCallable::MoneyUsdConstructor => {
                self.execute_money_usd_constructor(checked_call.result_type, call_args, span)
            }
            StdCallable::CurrentSession => {
                self.execute_current_session(checked_call.result_type, call_args, span)
            }
            StdCallable::SessionPolicyConstructor(name) => self.execute_session_policy_constructor(
                checked_call.result_type,
                name,
                call_args,
                span,
            ),
            StdCallable::RuntimeLimitConstructor(kind) => self.execute_runtime_limit_constructor(
                checked_call.result_type,
                kind,
                call_args,
                span,
            ),
            StdCallable::TrustWrapper(wrapper) => {
                self.execute_trust_wrapper_constructor(wrapper, call_args, span)
            }
            StdCallable::Console(callable) => {
                self.execute_console_callable(callable, checked_call, call_args, span)
            }
            StdCallable::Command(callable) => {
                self.execute_command_callable(callable, checked_call, call_args, span)
            }
            StdCallable::Filesystem(callable) => self.execute_filesystem_callable(
                callable,
                checked_call,
                call_args,
                span,
                type_bindings,
            ),
            StdCallable::Tcp(callable) => {
                self.execute_tcp_callable(callable, call_args, HostBoundaryDecode::TcpStream, span)
            }
            StdCallable::Stream(callable) => {
                self.execute_stream_callable(callable, checked_call.result_type, call_args, span)
            }
            StdCallable::Tls(callable) => {
                self.execute_tls_callable(callable, call_args, HostBoundaryDecode::TlsStream, span)
            }
            StdCallable::Secret(callable) => self.execute_secret_callable(
                callable,
                checked_call.parameter_types[0],
                checked_call.result_type,
                HostBoundaryDecode::SecretValue {
                    result_type: checked_call.result_type,
                },
                call_args,
                span,
            ),
            StdCallable::Json(callable) => self.execute_json_callable(callable, call_args, span),
            StdCallable::Browser(callable) => self.execute_browser_callable(
                callable,
                call_args,
                HostBoundaryDecode::BrowserPayload,
                span,
            ),
        }
    }

    fn execute_approval_callable(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        if call_args.len() != 3 {
            return ControlSignal::invalid_arguments(
                format!(
                    "std.runtime.approval.approve expects exactly three arguments, got {}",
                    call_args.len()
                ),
                span,
            );
        }
        let path = etas_hir::unresolved_path_from_segments(&["Approval"], span);
        // The approval request is a checked standard action, so residual
        // scopes and handlers observe the same canonical action identity.
        let checked_action = crate::control::CheckedActionInvocation::standard(
            self.checked_execution_program(),
            checked_call,
        )
        .ok();
        ControlSignal::pending_perform(PendingPerform {
            declined_boundary: None,
            checked_action,
            default_boundary: None,
            forwarded_call: None,
            inference: None,
            expr: None,
            action: ResolvedActionRef {
                effect: HirEffectRef {
                    path,
                    args: Vec::new(),
                    span,
                },
                action: "request".to_owned(),
                action_symbol: ResolveResult::Unresolved,
                span,
            },
            error_type: None,
            args: call_args,
            span,
            continuation: Continuation::BlockValue,
            residual: None,
        })
    }

    pub(super) fn execute_checkpoint_callable(
        &mut self,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [state]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.runtime.checkpoint expects exactly one argument, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        let label = match state {
            InterpValue::String(label) => Some(label.into_string()),
            _ => None,
        };
        ControlSignal::pending_checkpoint(PendingCheckpoint {
            label,
            continuation: Continuation::BlockValue,
        })
    }

    fn execute_memory_region_callable(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [stable_id, name]: [InterpValue; 2] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.memory.region expects exactly two arguments, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        let InterpValue::String(stable_id) = stable_id else {
            return ControlSignal::invalid_arguments(
                "std.memory.region stable_id must be a string",
                span,
            );
        };
        let InterpValue::String(name) = name else {
            return ControlSignal::invalid_arguments(
                "std.memory.region store name must be a string",
                span,
            );
        };
        ControlSignal::Value(InterpValue::ResourceHandle {
            name: name.into_string(),
            stable_id: stable_id.into_string(),
            ty: result_type,
        })
    }

    fn execute_memory_store_callable(
        &mut self,
        callable: crate::intrinsic::dispatch::MemoryStoreCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let mut args = call_args.into_iter();
        let Some(InterpValue::MemoryStore {
            region_stable_id,
            path,
            key_type,
            value_type,
        }) = args.next()
        else {
            return ControlSignal::invalid_arguments(
                format!(
                    "std.memory.{} expects a Store<K, V> as its first argument",
                    memory_store_callable_name(callable)
                ),
                span,
            );
        };
        self.finish_memory_store_method(MemoryStoreArgs {
            region_stable_id,
            path,
            key_type,
            value_type,
            result_type: checked_call.result_type,
            query_type: checked_call.parameter_types.get(1).copied(),
            method: memory_store_callable_name(callable).to_owned(),
            evaluated_args: args.collect(),
            span,
        })
    }

    fn execute_money_usd_constructor(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [amount]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.runtime.budget.usd expects exactly one argument, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        if !matches!(amount, InterpValue::Number(_)) {
            return ControlSignal::invalid_arguments(
                "std.runtime.budget.usd amount must be numeric",
                span,
            );
        }
        ControlSignal::Value(InterpValue::Nominal {
            ty: result_type,
            value: crate::value::SharedValue::new(InterpValue::Record(RecordValue::new(vec![
                ("amount".to_owned(), amount),
                (
                    "currency".to_owned(),
                    InterpValue::String("USD".to_owned().into()),
                ),
            ]))),
        })
    }

    fn execute_runtime_limit_constructor(
        &mut self,
        result_type: etas_types::TypeId,
        kind: StdLimitKind,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        if self.checked.hir.source_standard_types {
            return match crate::value::enum_value::construct(
                result_type,
                runtime_limit_constructor_name(kind),
                call_args,
                self.checked,
            ) {
                Ok(value) => ControlSignal::Value(value),
                Err(reason) => ControlSignal::missing_checked_fact(reason, span),
            };
        }
        if kind == StdLimitKind::Concurrency {
            let Some(value) = call_args
                .as_slice()
                .first()
                .and_then(InterpValue::as_number)
                .and_then(crate::value::NumericValue::as_usize)
            else {
                return ControlSignal::invalid_arguments(
                    "Concurrency expects one positive usize argument",
                    span,
                );
            };
            if call_args.len() != 1
                || value == 0
                || value > crate::driver::scheduler::MAX_CONCURRENCY
            {
                return ControlSignal::invalid_arguments(
                    "Concurrency must be positive and within the runtime implementation ceiling",
                    span,
                );
            }
        }
        let value = InterpValue::Variant {
            name: runtime_limit_constructor_name(kind).to_owned().into(),
            fields: call_args.into(),
        };
        match self.checked_std_result(result_type, etas_std::RuntimeTypeRole::Limit, value, span) {
            Ok(value) => ControlSignal::Value(value),
            Err(fault) => ControlSignal::Fault(Box::new(fault)),
        }
    }

    fn execute_session_policy_constructor(
        &mut self,
        result_type: etas_types::TypeId,
        name: &'static str,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        if call_args.len() != 1 {
            return ControlSignal::invalid_arguments(
                format!("{name} expects exactly one argument"),
                span,
            );
        }
        let role = match name {
            "LastTurns" | "SummaryPlusRecent" => etas_std::RuntimeTypeRole::ContextPolicy,
            "Days" => etas_std::RuntimeTypeRole::RetentionPolicy,
            _ => {
                return ControlSignal::missing_checked_fact(
                    "unknown checked session policy constructor",
                    span,
                );
            }
        };
        let value = InterpValue::Variant {
            name: name.to_owned().into(),
            fields: call_args.into(),
        };
        match self.checked_std_result(result_type, role, value, span) {
            Ok(value) => ControlSignal::Value(value),
            Err(fault) => ControlSignal::Fault(Box::new(fault)),
        }
    }

    fn execute_current_session(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        if !call_args.is_empty() {
            return ControlSignal::invalid_arguments(
                "current_session expects no arguments".to_owned(),
                span,
            );
        }
        let Some(session) = self.current_session.clone() else {
            let message = "current_session requires an active runtime session".to_owned();
            return ControlSignal::runtime_fault(message, span);
        };
        match self.checked_std_result(
            result_type,
            etas_std::RuntimeTypeRole::SessionId,
            InterpValue::String(session.into()),
            span,
        ) {
            Ok(value) => ControlSignal::Value(value),
            Err(fault) => ControlSignal::Fault(Box::new(fault)),
        }
    }

    fn execute_memory_version_constructor(
        &mut self,
        mut call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        if call_args.len() != 1 {
            return ControlSignal::invalid_arguments(
                "std.memory.version expects exactly one string argument".to_owned(),
                span,
            );
        }
        let InterpValue::String(token) = call_args.remove(0) else {
            return ControlSignal::invalid_arguments(
                "std.memory.version expects a string version token".to_owned(),
                span,
            );
        };
        let Some(version_type) = self.known_std_types.memory_version else {
            return ControlSignal::fault(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                "std.memory.version requires checked std.memory.MemoryVersion type facts",
            );
        };
        ControlSignal::Value(InterpValue::Nominal {
            ty: version_type,
            value: crate::value::SharedValue::new(InterpValue::Record(
                vec![("opaque".to_owned(), InterpValue::String(token))].into(),
            )),
        })
    }

    fn execute_trust_wrapper_constructor(
        &mut self,
        wrapper: etas_types::TrustWrapper,
        mut call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        if call_args.len() != 1 {
            return ControlSignal::invalid_arguments(
                format!("{wrapper} expects exactly one argument"),
                span,
            );
        }
        ControlSignal::Value(InterpValue::Trust {
            wrapper,
            value: crate::value::SharedValue::new(call_args.remove(0)),
        })
    }

    fn execute_json_callable(
        &mut self,
        callable: JsonCallable,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        match callable {
            JsonCallable::Parse => {
                let [text]: [InterpValue; 1] = match call_args.try_into() {
                    Ok(args) => args,
                    Err(args) => {
                        return self.invalid_arguments_abort(
                            span,
                            format!(
                                "std.json.parse expects exactly one string argument, got {}",
                                args.len()
                            ),
                        );
                    }
                };
                let InterpValue::String(text) = text else {
                    return self
                        .invalid_arguments_abort(span, "std.json.parse expects a string argument");
                };
                let json = match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(value) => value,
                    Err(error) => {
                        return ControlSignal::Value(json_error_result(format!(
                            "std.json.parse received invalid JSON: {error}"
                        )));
                    }
                };
                match super::host_value::host_json_support_value_from_serde(json) {
                    Ok(value) => ControlSignal::Value(json_ok_result(InterpValue::Json(value))),
                    Err(error) => ControlSignal::Value(json_error_result(format!(
                        "std.json.parse cannot represent JSON value: {error:?}"
                    ))),
                }
            }
            JsonCallable::Stringify => {
                let [value]: [InterpValue; 1] = match call_args.try_into() {
                    Ok(args) => args,
                    Err(args) => {
                        return self.invalid_arguments_abort(
                            span,
                            format!(
                                "std.json.stringify expects exactly one JsonValue argument, got {}",
                                args.len()
                            ),
                        );
                    }
                };
                let value @ InterpValue::Json(_) = value else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.json.stringify expects a JsonValue argument",
                    );
                };
                match super::host_value::interp_to_host_json_string(&value) {
                    Ok(text) => {
                        ControlSignal::Value(json_ok_result(InterpValue::String(text.into())))
                    }
                    Err(error) => ControlSignal::Value(json_error_result(format!(
                        "std.json.stringify cannot encode JsonValue: {error:?}"
                    ))),
                }
            }
        }
    }

    fn execute_console_callable(
        &mut self,
        callable: ConsoleCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let request_id = HostRequestId(self.next_host_request);
        self.next_host_request += 1;
        let (operation, decode, action) = match callable {
            ConsoleCallable::ReadAll => {
                if !call_args.is_empty() {
                    return ControlSignal::fault(
                        AnalysisDiagnosticCode::InvalidArguments,
                        span,
                        "std.io.read_all expects no arguments",
                    );
                }
                (
                    ConsoleOperation::ReadAllStdin,
                    ConsoleDecode::String,
                    CONSOLE_STDIN_READ_ALL_ACTION,
                )
            }
            ConsoleCallable::ReadLine => {
                if !call_args.is_empty() {
                    return ControlSignal::fault(
                        AnalysisDiagnosticCode::InvalidArguments,
                        span,
                        "std.io.read_line expects no arguments",
                    );
                }
                (
                    ConsoleOperation::ReadLineStdin,
                    ConsoleDecode::String,
                    CONSOLE_STDIN_READ_LINE_ACTION,
                )
            }
            ConsoleCallable::Print
            | ConsoleCallable::PrintLn
            | ConsoleCallable::EPrint
            | ConsoleCallable::EPrintLn => {
                let text = match call_args.as_slice() {
                    [InterpValue::String(text)] => text.clone(),
                    args => {
                        return ControlSignal::fault(
                            AnalysisDiagnosticCode::InvalidArguments,
                            span,
                            format!(
                                "std.io callable expects exactly one string argument, got {}",
                                args.len()
                            ),
                        );
                    }
                };
                let operation = match callable {
                    ConsoleCallable::Print => ConsoleOperation::WriteStdout {
                        text: text.into_string(),
                        newline: false,
                    },
                    ConsoleCallable::PrintLn => ConsoleOperation::WriteStdout {
                        text: text.into_string(),
                        newline: true,
                    },
                    ConsoleCallable::EPrint => ConsoleOperation::WriteStderr {
                        text: text.into_string(),
                        newline: false,
                    },
                    ConsoleCallable::EPrintLn => ConsoleOperation::WriteStderr {
                        text: text.into_string(),
                        newline: true,
                    },
                    ConsoleCallable::ReadAll | ConsoleCallable::ReadLine => unreachable!(),
                };
                let action = match callable {
                    ConsoleCallable::Print | ConsoleCallable::PrintLn => {
                        CONSOLE_STDOUT_WRITE_ACTION
                    }
                    ConsoleCallable::EPrint | ConsoleCallable::EPrintLn => {
                        CONSOLE_STDERR_WRITE_ACTION
                    }
                    ConsoleCallable::ReadAll | ConsoleCallable::ReadLine => unreachable!(),
                };
                (operation, ConsoleDecode::Unit, action)
            }
        };
        let action = ActionRef {
            tag: CONSOLE_TAG,
            action,
        };
        if !self.plan.action_mediation.requires_action(&action) {
            return ControlSignal::missing_checked_fact(
                "std.io console execution requires checked requested action facts for Console",
                span,
            );
        }
        let payload = match &operation {
            ConsoleOperation::Terminal(_) | ConsoleOperation::IsTerminal(_) => {
                unreachable!("source action only")
            }
            ConsoleOperation::ReadAllStdin | ConsoleOperation::ReadLineStdin => Vec::new(),
            ConsoleOperation::WriteStdout { text, newline }
            | ConsoleOperation::WriteStderr { text, newline } => {
                let text = if *newline {
                    format!("{text}\n")
                } else {
                    text.clone()
                };
                vec![InterpValue::String(text.into())]
            }
        };
        let boundary = PendingConsole {
            request: ConsoleRequest {
                id: request_id,
                operation,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            },
            decode,
            span,
            continuation: Continuation::BlockValue,
        };
        self.mediate_default_action(
            checked_call,
            action,
            payload,
            crate::control::DefaultActionBoundary::Console(Box::new(boundary)),
            span,
        )
    }

    fn execute_command_callable(
        &mut self,
        callable: CommandCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        match callable {
            CommandCallable::New => self.execute_command_new(call_args, span),
            CommandCallable::WithEnv => self.execute_command_with_env(call_args, span),
            CommandCallable::WithCwd => self.execute_command_with_cwd(call_args, span),
            CommandCallable::WithStdin => self.execute_command_with_stdin(call_args, span),
            CommandCallable::Run => self.execute_command_run(call_args, span),
            CommandCallable::Start => {
                self.execute_command_process_start(checked_call.result_type, call_args, span)
            }
            CommandCallable::Reconnect => {
                self.execute_command_process_reconnect(checked_call.result_type, call_args, span)
            }
            CommandCallable::Read => {
                self.execute_command_process_read(checked_call.result_type, call_args, span)
            }
            CommandCallable::Write => self.execute_command_process_write(call_args, span),
            CommandCallable::CloseStdin => {
                self.execute_command_process_close_stdin(call_args, span)
            }
            CommandCallable::Stop => {
                self.execute_command_process_stop(checked_call.result_type, call_args, span)
            }
            CommandCallable::HandleId => self.execute_command_handle_id(call_args, span),
        }
    }

    fn execute_command_new(&self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [InterpValue::String(program), InterpValue::Array(args)] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.command expects a program string and Array<string>",
                span,
            );
        };
        if program.is_empty() {
            return ControlSignal::invalid_arguments(
                "std.host.command.command program must not be empty",
                span,
            );
        }
        let mut argv = Vec::with_capacity(args.borrow().len() + 1);
        argv.push(program.to_string());
        for arg in args.borrow().iter() {
            let InterpValue::String(arg) = arg else {
                return ControlSignal::missing_checked_fact(
                    "checked command argument array contains a non-string value",
                    span,
                );
            };
            argv.push(arg.to_string());
        }
        ControlSignal::Value(InterpValue::Command {
            argv,
            env: Vec::new(),
            cwd: None,
            stdin: None,
        })
    }

    fn execute_command_with_env(&self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [
            command @ InterpValue::Command { .. },
            InterpValue::Map(entries),
        ] = call_args.as_slice()
        else {
            return ControlSignal::invalid_arguments(
                "std.host.command.with_env expects Command and Map<string, string>",
                span,
            );
        };
        let mut env = Vec::with_capacity(entries.borrow().len());
        for (key, value) in entries.borrow().iter() {
            let (InterpValue::String(key), InterpValue::String(value)) = (key, value) else {
                return ControlSignal::missing_checked_fact(
                    "checked command environment contains a non-string entry",
                    span,
                );
            };
            env.push((key.to_string(), value.to_string()));
        }
        self.command_with(command, Some(env), None, None, span)
    }

    fn execute_command_with_cwd(&self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [
            command @ InterpValue::Command { .. },
            InterpValue::WorkspacePath(path),
        ] = call_args.as_slice()
        else {
            return ControlSignal::invalid_arguments(
                "std.host.command.with_cwd expects Command and WorkspacePath<R>",
                span,
            );
        };
        self.command_with(command, None, Some(path.clone()), None, span)
    }

    fn execute_command_with_stdin(&self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [
            command @ InterpValue::Command { .. },
            InterpValue::Bytes(stdin),
        ] = call_args.as_slice()
        else {
            return ControlSignal::invalid_arguments(
                "std.host.command.with_stdin expects Command and bytes",
                span,
            );
        };
        self.command_with(command, None, None, Some(stdin.to_vec()), span)
    }

    fn command_with(
        &self,
        command: &InterpValue,
        replacement_env: Option<Vec<(String, String)>>,
        replacement_cwd: Option<etas_host::WorkspacePathRef>,
        replacement_stdin: Option<Vec<u8>>,
        span: Span,
    ) -> ControlSignal {
        let InterpValue::Command {
            argv,
            env,
            cwd,
            stdin,
        } = command
        else {
            return ControlSignal::missing_checked_fact(
                "checked command builder received a non-command value",
                span,
            );
        };
        ControlSignal::Value(InterpValue::Command {
            argv: argv.clone(),
            env: replacement_env.unwrap_or_else(|| env.clone()),
            cwd: replacement_cwd.or_else(|| cwd.clone()),
            stdin: replacement_stdin.or_else(|| stdin.clone()),
        })
    }

    fn execute_command_run(&mut self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [command, sandbox] = call_args.as_slice() else {
            return ControlSignal::fault(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "std.host.command.run expects Command and SandboxProfile arguments",
            );
        };
        let InterpValue::Command {
            argv,
            env,
            cwd,
            stdin,
        } = command
        else {
            return ControlSignal::fault(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "std.host.command.run first argument must be a Command support value",
            );
        };
        let valid = matches!(sandbox, InterpValue::StdConstant(value)
            if value.role() == etas_std::StdValueRole::DefaultCommandSandbox
                && value.validate(&self.checked.types.known_std_types).is_ok());
        if !valid {
            return ControlSignal::fault(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "std.host.command.run requires the DefaultCommandSandbox support value",
            );
        }
        if argv.is_empty() {
            return ControlSignal::fault(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "std.host.command.run requires a non-empty argv",
            );
        }
        let action = ActionRef {
            tag: COMMAND_TAG,
            action: COMMAND_RUN_ACTION,
        };
        if !self.plan.action_mediation.requires_action(&action)
            || !self.plan.action_mediation.has_default_action(&action)
        {
            return ControlSignal::missing_checked_fact(
                "std.host.command.run requires checked default action facts for Command.run",
                span,
            );
        }
        let request_id = HostRequestId(self.next_host_request);
        self.next_host_request += 1;
        ControlSignal::pending_command(PendingCommand {
            request: CommandRequest {
                id: request_id,
                argv: argv.clone(),
                env: env.clone(),
                cwd: cwd.clone(),
                stdin: stdin.clone(),
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            },
            decode: CommandDecode::CommandResult,
            span,
            continuation: Continuation::BlockValue,
        })
    }

    fn execute_command_process_start(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [command, sandbox] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.start expects Command and SandboxProfile",
                span,
            );
        };
        let InterpValue::Command {
            argv,
            env,
            cwd,
            stdin,
        } = command
        else {
            return ControlSignal::invalid_arguments(
                "std.host.command.start first argument must be Command",
                span,
            );
        };
        if !self.is_default_command_sandbox(sandbox) {
            return ControlSignal::invalid_arguments(
                "std.host.command.start requires the DefaultCommandSandbox support value",
                span,
            );
        }
        if argv.is_empty() {
            return ControlSignal::invalid_arguments(
                "std.host.command.start requires a non-empty argv",
                span,
            );
        }
        if stdin.is_some() {
            return ControlSignal::invalid_arguments(
                "std.host.command.start does not accept buffered stdin; call Command.write and Command.close_stdin after starting",
                span,
            );
        }
        self.execute_command_process_boundary(
            CommandProcessOperation::Start {
                argv: argv.clone(),
                env: env.clone(),
                cwd: cwd.clone(),
            },
            HostBoundaryDecode::CommandProcessHandle { result_type },
            "Command.start",
            span,
        )
    }

    fn execute_command_process_reconnect(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [InterpValue::String(process), sandbox] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.reconnect expects string and SandboxProfile",
                span,
            );
        };
        if process.is_empty() || !self.is_default_command_sandbox(sandbox) {
            return ControlSignal::invalid_arguments(
                "std.host.command.reconnect requires a non-empty process id and DefaultCommandSandbox",
                span,
            );
        }
        self.execute_command_process_boundary(
            CommandProcessOperation::Reconnect {
                process: process.to_string(),
            },
            HostBoundaryDecode::CommandProcessHandle { result_type },
            "Command.reconnect",
            span,
        )
    }

    fn execute_command_process_read(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [handle, max_bytes] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.read expects CommandHandle and usize",
                span,
            );
        };
        let process = std_value!(self.command_process_id_argument(handle, span));
        let max_bytes =
            std_value!(self.usize_argument(max_bytes, "std.host.command.read max_bytes", span,));
        if max_bytes == 0 {
            return ControlSignal::invalid_arguments(
                "std.host.command.read max_bytes must be greater than zero",
                span,
            );
        }
        self.execute_command_process_boundary(
            CommandProcessOperation::Read { process, max_bytes },
            HostBoundaryDecode::CommandProcessEvent { result_type },
            "Command.read",
            span,
        )
    }

    fn execute_command_process_write(
        &mut self,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [handle, bytes] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.write expects CommandHandle and bytes",
                span,
            );
        };
        let process = std_value!(self.command_process_id_argument(handle, span));
        let bytes = std_value!(self.bytes_argument(bytes, "std.host.command.write bytes", span,));
        self.execute_command_process_boundary(
            CommandProcessOperation::Write { process, bytes },
            HostBoundaryDecode::Unit,
            "Command.write",
            span,
        )
    }

    fn execute_command_process_close_stdin(
        &mut self,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [handle] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.close_stdin expects CommandHandle",
                span,
            );
        };
        let process = std_value!(self.command_process_id_argument(handle, span));
        self.execute_command_process_boundary(
            CommandProcessOperation::CloseStdin { process },
            HostBoundaryDecode::Unit,
            "Command.write",
            span,
        )
    }

    fn execute_command_process_stop(
        &mut self,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [handle] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.stop expects CommandHandle",
                span,
            );
        };
        let process = std_value!(self.command_process_id_argument(handle, span));
        self.execute_command_process_boundary(
            CommandProcessOperation::Stop { process },
            HostBoundaryDecode::CommandProcessEvent { result_type },
            "Command.stop",
            span,
        )
    }

    fn execute_command_handle_id(&self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [handle] = call_args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "std.host.command.id expects CommandHandle",
                span,
            );
        };
        match self.command_process_id_argument(handle, span) {
            Ok(process) => ControlSignal::Value(InterpValue::String(process.into())),
            Err(fault) => ControlSignal::Fault(Box::new(fault)),
        }
    }

    fn execute_command_process_boundary(
        &mut self,
        operation: CommandProcessOperation,
        decode: HostBoundaryDecode,
        action: &str,
        span: Span,
    ) -> ControlSignal {
        let _action = std_value!(self.require_checked_default_action(action, span));
        self.pending_command_process(operation, decode, span, Continuation::BlockValue)
    }

    pub(super) fn command_process_id_argument(
        &self,
        value: &InterpValue,
        span: Span,
    ) -> Result<String, ExecutionFault> {
        let InterpValue::HostHandle(handle) = value else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "expected std.host.command.CommandHandle",
            ));
        };
        handle
            .command_process_id()
            .map(str::to_owned)
            .ok_or_else(|| {
                ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    "host handle is not a command process handle",
                )
            })
    }

    fn is_default_command_sandbox(&self, value: &InterpValue) -> bool {
        matches!(value, InterpValue::StdConstant(constant)
            if constant.role() == etas_std::StdValueRole::DefaultCommandSandbox
                && constant.validate(&self.checked.types.known_std_types).is_ok())
    }

    fn execute_filesystem_callable(
        &mut self,
        callable: FilesystemCallable,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
        type_bindings: &std::collections::HashMap<String, etas_types::TypeId>,
    ) -> ControlSignal {
        let result = match callable {
            FilesystemCallable::Root => {
                if !call_args.is_empty() {
                    return ControlSignal::invalid_arguments(
                        "std.fs.root expects no arguments",
                        span,
                    );
                }
                return match self
                    .workspace_path_region(checked_call.result_type, type_bindings, span)
                    .and_then(|region| {
                        etas_host::WorkspaceRegionId::new(region).map_err(|error| {
                            ExecutionFault::new(
                                AnalysisDiagnosticCode::MissingCheckedFact,
                                span,
                                error.message,
                            )
                        })
                    }) {
                    Ok(region) => ControlSignal::Value(InterpValue::WorkspacePath(
                        etas_host::WorkspacePathRef::root(region),
                    )),
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                };
            }
            FilesystemCallable::RelativeName => {
                let [InterpValue::WorkspacePath(path)] = call_args.as_slice() else {
                    return ControlSignal::invalid_arguments(
                        "std.fs.relative_name expects WorkspacePath<R>",
                        span,
                    );
                };
                return match path.relative_name() {
                    Ok(name) => ControlSignal::Value(InterpValue::String(name.into())),
                    Err(error) => ControlSignal::missing_checked_fact(error.message, span),
                };
            }
            FilesystemCallable::ReadBytesLimited | FilesystemCallable::ListLimited => {
                return ControlSignal::missing_checked_fact(
                    "bounded filesystem read requires its checked action reducer",
                    span,
                );
            }
            FilesystemCallable::Path => {
                return self.execute_workspace_path_constructor(
                    checked_call.result_type,
                    type_bindings,
                    call_args,
                    span,
                );
            }
            FilesystemCallable::ReadBytes => {
                let [path] = call_args.as_slice() else {
                    return self
                        .invalid_arguments_abort(span, "std.fs.read_bytes expects WorkspacePath");
                };
                self.workspace_path(path, span).map(|path| {
                    (
                        FilesystemOperation::Read { path },
                        HostBoundaryDecode::Bytes,
                    )
                })
            }
            FilesystemCallable::WriteBytes => {
                let [path, body] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.fs.write_bytes expects WorkspacePath and bytes",
                    );
                };
                let path = std_value!(self.workspace_path(path, span));
                let contents =
                    std_value!(self.bytes_argument(body, "std.fs.write_bytes body", span,));
                Ok((
                    FilesystemOperation::Write {
                        path,
                        contents,
                        create_dirs: false,
                    },
                    HostBoundaryDecode::Unit,
                ))
            }
            FilesystemCallable::List => {
                let [path] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(span, "std.fs.list expects WorkspacePath");
                };
                self.workspace_path(path, span).map(|path| {
                    (
                        FilesystemOperation::ReadDir { path },
                        HostBoundaryDecode::PathList,
                    )
                })
            }
            FilesystemCallable::Stat => {
                let [path] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(span, "std.fs.stat expects WorkspacePath");
                };
                self.workspace_path(path, span).map(|path| {
                    (
                        FilesystemOperation::Stat { path },
                        HostBoundaryDecode::FilesystemStat {
                            nominal: matches!(self.checked.type_store.get(checked_call.result_type),
                                Some(etas_types::Type::Nominal(nominal)) if nominal.representation.is_some())
                                .then_some(checked_call.result_type),
                        },
                    )
                })
            }
            FilesystemCallable::AtomicReplace => {
                let [path, body] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.fs.atomic_replace expects WorkspacePath and bytes",
                    );
                };
                let path = std_value!(self.workspace_path(path, span));
                let contents =
                    std_value!(self.bytes_argument(body, "std.fs.atomic_replace body", span,));
                Ok((
                    FilesystemOperation::AtomicReplace { path, contents },
                    HostBoundaryDecode::Unit,
                ))
            }
        };
        let (operation, decode) = std_value!(result);
        ControlSignal::pending_host(PendingHostBoundary {
            request: HostBoundaryRequest::Filesystem(FilesystemRequest {
                id: self.next_host_request_id(),
                operation,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            }),
            decode,
            span,
            continuation: Continuation::BlockValue,
        })
    }

    pub(super) fn execute_tcp_callable(
        &mut self,
        callable: TcpCallable,
        call_args: Vec<InterpValue>,
        decode: HostBoundaryDecode,
        span: Span,
    ) -> ControlSignal {
        match callable {
            TcpCallable::Connect => {
                let [host, port, options] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.net.tcp.connect expects Host, Port, TcpOptions",
                    );
                };
                let host =
                    std_value!(
                        self.string_support_argument(host, &["host", "name"], "Host", span,)
                    );
                let port = std_value!(self.port_argument(port, span));
                let options = if self.checked.hir.source_standard_types {
                    std_value!(self.source_tcp_options(options, span))
                } else {
                    Default::default()
                };
                ControlSignal::pending_host(PendingHostBoundary {
                    request: HostBoundaryRequest::Tcp(TcpConnectRequest {
                        id: self.next_host_request_id(),
                        operation: TcpConnectOperation::Connect {
                            options,
                            endpoint: TcpEndpoint { host, port },
                        },
                        authority: self.host_authority(),
                        trace: self.host_trace(),
                        budget: self.host_budget(),
                    }),
                    decode,
                    span,
                    continuation: Continuation::BlockValue,
                })
            }
        }
    }

    pub(super) fn execute_stream_callable(
        &mut self,
        callable: StreamCallable,
        result_type: etas_types::TypeId,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let (operation, decode) = match callable {
            StreamCallable::Read => {
                let (stream, max_bytes, timeout) = match call_args.as_slice() {
                    [stream, max_bytes] => (stream, max_bytes, None),
                    [stream, max_bytes, timeout] => (stream, max_bytes, Some(timeout)),
                    _ => {
                        return self.invalid_arguments_abort(
                            span,
                            "std.stream.read expects ByteStream, max byte count, and optional Timeout",
                        );
                    }
                };
                let timeout_ms = std_value!(self.optional_timeout_ms(timeout, span));
                let stream = std_value!(self.stream_ref_argument(stream, span));
                let max_bytes =
                    std_value!(self.usize_argument(max_bytes, "stream read limit", span));
                (
                    StreamOperation::Read {
                        stream,
                        max_bytes,
                        timeout_ms,
                    },
                    HostBoundaryDecode::StreamRead { result_type },
                )
            }
            StreamCallable::ReadUntilLimit => {
                return ControlSignal::missing_checked_fact(
                    "read_until_limit requires its checked action reducer",
                    span,
                );
            }
            StreamCallable::WriteAll => {
                let (stream, body, timeout) =
                    match call_args.as_slice() {
                        [stream, body] => (stream, body, None),
                        [stream, body, timeout] => (stream, body, Some(timeout)),
                        _ => return self.invalid_arguments_abort(
                            span,
                            "std.stream.write_all expects ByteStream, bytes and optional Timeout",
                        ),
                    };
                let timeout_ms = std_value!(self.optional_timeout_ms(timeout, span));
                let stream = std_value!(self.stream_ref_argument(stream, span));
                let body = std_value!(self.bytes_argument(body, "std.stream.write_all body", span));
                (
                    StreamOperation::WriteAll {
                        stream,
                        body,
                        timeout_ms,
                    },
                    HostBoundaryDecode::Unit,
                )
            }
            StreamCallable::Flush => {
                let (stream, timeout) = match call_args.as_slice() {
                    [stream] => (stream, None),
                    [stream, timeout] => (stream, Some(timeout)),
                    _ => {
                        return self.invalid_arguments_abort(
                            span,
                            "std.stream.flush expects ByteStream and optional Timeout",
                        );
                    }
                };
                let timeout_ms = std_value!(self.optional_timeout_ms(timeout, span));
                let stream = std_value!(self.stream_ref_argument(stream, span));
                (
                    StreamOperation::Flush { stream, timeout_ms },
                    HostBoundaryDecode::Unit,
                )
            }
            StreamCallable::Close => {
                let [stream] = call_args.as_slice() else {
                    return self
                        .invalid_arguments_abort(span, "std.stream.close expects ByteStream");
                };
                let stream = std_value!(self.stream_ref_argument(stream, span));
                (StreamOperation::Close { stream }, HostBoundaryDecode::Unit)
            }
        };
        ControlSignal::pending_host(PendingHostBoundary {
            request: HostBoundaryRequest::Stream(StreamRequest {
                id: self.next_host_request_id(),
                operation,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            }),
            decode,
            span,
            continuation: Continuation::BlockValue,
        })
    }

    pub(super) fn execute_tls_callable(
        &mut self,
        callable: TlsCallable,
        call_args: Vec<InterpValue>,
        decode: HostBoundaryDecode,
        span: Span,
    ) -> ControlSignal {
        match callable {
            TlsCallable::Connect => {
                let [stream, server_name, config] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.tls.connect expects TcpStream, Host, TlsConfig",
                    );
                };
                let stream = std_value!(self.tcp_stream_ref_argument(stream, span));
                let server_name = std_value!(self.string_support_argument(
                    server_name,
                    &["host", "name"],
                    "Host",
                    span,
                ));
                let options = if self.checked.hir.source_standard_types {
                    std_value!(self.source_tls_options(config, span))
                } else {
                    Default::default()
                };
                ControlSignal::pending_host(PendingHostBoundary {
                    request: HostBoundaryRequest::Tls(TlsConnectRequest {
                        id: self.next_host_request_id(),
                        operation: TlsConnectOperation::Connect {
                            options,
                            stream,
                            server_name,
                        },
                        authority: self.host_authority(),
                        trace: self.host_trace(),
                        budget: self.host_budget(),
                    }),
                    decode,
                    span,
                    continuation: Continuation::BlockValue,
                })
            }
        }
    }

    pub(super) fn execute_secret_callable(
        &mut self,
        callable: SecretCallable,
        key_type: etas_types::TypeId,
        result_type: etas_types::TypeId,
        read_decode: HostBoundaryDecode,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        match callable {
            SecretCallable::Read => {
                let [key] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(span, "std.secret.read expects SecretKey");
                };
                let key = std_value!(self.string_support_argument(
                    key,
                    &["key", "name"],
                    "SecretKey",
                    span,
                ));
                ControlSignal::pending_host(PendingHostBoundary {
                    request: HostBoundaryRequest::Secret(SecretRequest {
                        id: self.next_host_request_id(),
                        operation: SecretOperation::Read { key },
                        authority: self.host_authority(),
                        trace: self.host_trace(),
                        budget: self.host_budget(),
                    }),
                    decode: read_decode,
                    span,
                    continuation: Continuation::BlockValue,
                })
            }
            SecretCallable::HmacSha256 => {
                let [key, body] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.crypto.hmac_sha256 expects SecretValue and bytes",
                    );
                };
                let InterpValue::HostHandle(handle) = key else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.crypto.hmac_sha256 expects a sealed SecretValue host handle",
                    );
                };
                if key_type != handle.nominal_type() {
                    return ControlSignal::missing_checked_fact(
                        "secret handle does not match the checked SecretValue<K> parameter",
                        span,
                    );
                }
                let Some(key) = handle.secret_ref() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.crypto.hmac_sha256 expects a sealed SecretValue host handle",
                    );
                };
                let body =
                    std_value!(self.bytes_argument(body, "std.crypto.hmac_sha256 body", span,));
                let _action = std_value!(self.require_checked_default_action("Secret.use", span));
                ControlSignal::pending_host(PendingHostBoundary {
                    request: HostBoundaryRequest::Secret(SecretRequest {
                        id: self.next_host_request_id(),
                        operation: SecretOperation::HmacSha256 { key, body },
                        authority: self.host_authority(),
                        trace: self.host_trace(),
                        budget: self.host_budget(),
                    }),
                    decode: HostBoundaryDecode::SecretBytes { result_type },
                    span,
                    continuation: Continuation::BlockValue,
                })
            }
        }
    }

    pub(super) fn execute_browser_callable(
        &mut self,
        callable: BrowserCallable,
        call_args: Vec<InterpValue>,
        payload_decode: HostBoundaryDecode,
        span: Span,
    ) -> ControlSignal {
        let (operation, decode) = match callable {
            BrowserCallable::Attach | BrowserCallable::Create => {
                let [profile] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.browser.protocol attach/create expects BrowserProfile",
                    );
                };
                let profile = std_value!(self.string_support_argument(
                    profile,
                    &["profile", "name"],
                    "BrowserProfile",
                    span,
                ));
                let operation = match callable {
                    BrowserCallable::Attach => BrowserProtocolOperation::Attach { profile },
                    BrowserCallable::Create => BrowserProtocolOperation::Create { profile },
                    BrowserCallable::Send
                    | BrowserCallable::Recv
                    | BrowserCallable::Screenshot
                    | BrowserCallable::Close => unreachable!(),
                };
                (operation, payload_decode)
            }
            BrowserCallable::Send => {
                let [session, message] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.browser.protocol.send expects BrowserSession and BrowserMessage",
                    );
                };
                let session = std_value!(self.browser_session_argument(session, span));
                let message = std_value!(self.bytes_argument(message, "BrowserMessage", span));
                (
                    BrowserProtocolOperation::Send { session, message },
                    HostBoundaryDecode::Unit,
                )
            }
            BrowserCallable::Recv => {
                let [session] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.browser.protocol.recv expects BrowserSession",
                    );
                };
                let session = std_value!(self.browser_session_argument(session, span));
                (
                    BrowserProtocolOperation::Recv {
                        session,
                        max_bytes: 1024 * 1024,
                    },
                    payload_decode,
                )
            }
            BrowserCallable::Screenshot => {
                let [session] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.browser.protocol.screenshot expects BrowserSession",
                    );
                };
                let session = std_value!(self.browser_session_argument(session, span));
                (
                    BrowserProtocolOperation::Screenshot {
                        session,
                        max_bytes: 1024 * 1024,
                    },
                    payload_decode,
                )
            }
            BrowserCallable::Close => {
                let [session] = call_args.as_slice() else {
                    return self.invalid_arguments_abort(
                        span,
                        "std.browser.protocol.close expects BrowserSession",
                    );
                };
                let session = std_value!(self.browser_session_argument(session, span));
                (
                    BrowserProtocolOperation::Close { session },
                    HostBoundaryDecode::Unit,
                )
            }
        };
        ControlSignal::pending_host(PendingHostBoundary {
            request: HostBoundaryRequest::Browser(BrowserProtocolRequest {
                id: self.next_host_request_id(),
                operation,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            }),
            decode,
            span,
            continuation: Continuation::BlockValue,
        })
    }

    fn require_checked_default_action(
        &self,
        action_name: &str,
        span: Span,
    ) -> Result<ActionRef, ExecutionFault> {
        let action = self
            .checked
            .effect_registry
            .action_by_name(action_name)
            .ok_or_else(|| {
                ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    format!(
                        "standard action `{action_name}` is missing from the checked effect registry"
                    ),
                )
            })?;
        if !self.plan.action_mediation.requires_action(&action)
            || !self.plan.action_mediation.has_default_action(&action)
        {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                format!("`{action_name}` execution requires checked default action facts"),
            ));
        }
        Ok(action)
    }

    fn invalid_arguments_abort(&self, span: Span, message: impl Into<String>) -> ControlSignal {
        ControlSignal::invalid_arguments(message, span)
    }

    pub(super) fn workspace_path(
        &self,
        value: &InterpValue,
        span: Span,
    ) -> Result<etas_host::WorkspacePathRef, ExecutionFault> {
        match value {
            InterpValue::WorkspacePath(path) => Ok(path.clone()),
            _ => Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "std.fs requires an opaque WorkspacePath<R> created by std.fs.path",
            )),
        }
    }

    fn execute_workspace_path_constructor(
        &self,
        result_type: etas_types::TypeId,
        type_bindings: &std::collections::HashMap<String, etas_types::TypeId>,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [InterpValue::String(relative)]: [InterpValue; 1] = (match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.fs.path expects exactly one string argument, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        }) else {
            return ControlSignal::invalid_arguments(
                "std.fs.path expects a string relative path",
                span,
            );
        };
        let (error_type, region) =
            match self.workspace_path_result_type(result_type, type_bindings, span) {
                Ok(parts) => parts,
                Err(fault) => return ControlSignal::Fault(Box::new(fault)),
            };
        let region = match etas_host::WorkspaceRegionId::new(region) {
            Ok(region) => region,
            Err(error) => {
                return ControlSignal::missing_checked_fact(
                    format!(
                        "checked workspace region identity is invalid: {}",
                        error.message
                    ),
                    span,
                );
            }
        };
        match etas_host::WorkspacePathRef::new(region, relative.as_str()) {
            Ok(path) => ControlSignal::Value(InterpValue::Variant {
                name: "Ok".to_owned().into(),
                fields: vec![InterpValue::WorkspacePath(path)].into(),
            }),
            Err(error) => ControlSignal::Value(InterpValue::Variant {
                name: "Err".to_owned().into(),
                fields: vec![InterpValue::Nominal {
                    ty: error_type,
                    value: crate::value::SharedValue::new(InterpValue::String(
                        error.message.into(),
                    )),
                }]
                .into(),
            }),
        }
    }

    fn workspace_path_result_type(
        &self,
        result_type: etas_types::TypeId,
        type_bindings: &std::collections::HashMap<String, etas_types::TypeId>,
        span: Span,
    ) -> Result<(etas_types::TypeId, String), ExecutionFault> {
        let Some(etas_types::Type::Result { ok, err }) = self.checked.type_store.get(result_type)
        else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                "std.fs.path checked result is not Result<WorkspacePath<R>, IOError>",
            ));
        };
        let region = self.workspace_path_region(*ok, type_bindings, span)?;
        Ok((*err, region))
    }

    pub(super) fn workspace_path_region(
        &self,
        ty: etas_types::TypeId,
        type_bindings: &std::collections::HashMap<String, etas_types::TypeId>,
        span: Span,
    ) -> Result<String, ExecutionFault> {
        let Some(etas_types::Type::Applied { constructor, args }) = self.checked.type_store.get(ty)
        else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                "std.fs.path checked success type is not WorkspacePath<R>",
            ));
        };
        let expected = match self.checked.compile_options.standard_library_mode {
            // An application links the SDK type, while the SDK owns its declaration
            // and private fields in a separate checked revision.
            etas_frontend::StandardLibraryMode::Artifact => self.known_std_types.workspace_path,
            etas_frontend::StandardLibraryMode::SourceBootstrap => {
                self.source_workspace_path_constructor()
            }
            etas_frontend::StandardLibraryMode::Consumer => self
                .checked
                .types
                .known_std_types
                .runtime_type(etas_std::RuntimeTypeRole::WorkspacePath),
        };
        if expected != Some(etas_types::TypeId(constructor.0)) || args.len() != 1 {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                "std.fs.path checked success type has inconsistent WorkspacePath identity",
            ));
        }
        self.canonical_region_identity(args[0], type_bindings, span)
    }

    fn source_workspace_path_constructor(&self) -> Option<etas_types::TypeId> {
        let region =
            self.source_item_id_for_import_path(&["std", "fs", "Region"].map(str::to_owned))?;
        let HirItem::Spec(region) = self.checked.hir.items.get(region)? else {
            return None;
        };
        self.checked.hir.items.iter().find_map(|(_, item)| {
            let HirItem::Type(declaration) = item else {
                return None;
            };
            let symbol = self.checked.symbols.get(declaration.symbol)?;
            let module = self.checked.hir.modules_arena.get(symbol.defining_module)?;
            if symbol.name.rsplit('.').next()? != "WorkspacePath"
                || !module
                    .name
                    .as_ref()?
                    .segments
                    .iter()
                    .map(|segment| segment.name.as_str())
                    .eq(["std", "fs"])
            {
                return None;
            }
            let [parameter] = declaration.type_params.as_slice() else {
                return None;
            };
            let [bound] = self
                .checked
                .types
                .type_param_bounds
                .get(parameter)?
                .as_slice()
            else {
                return None;
            };
            if !bound.args.is_empty()
                || self
                    .checked
                    .hir
                    .canonical_source_symbol(bound.spec_symbol)?
                    != region.symbol
            {
                return None;
            }
            let etas_hir::HirTypeDeclBody::Representation(representation) = declaration.body else {
                return None;
            };
            let etas_hir::HirType::Record { fields, .. } =
                self.checked.hir.types.get(representation)?
            else {
                return None;
            };
            let [field] = fields.as_slice() else {
                return None;
            };
            let field_symbol = self.checked.symbols.get(field.symbol)?;
            if field_symbol.visibility != etas_hir::Visibility::Private
                || field_symbol.name != "relative"
            {
                return None;
            }
            let etas_types::SymbolTypeFact::NominalType {
                constructor,
                representation: Some(representation),
                ..
            } = self.checked.types.symbol_types.get(&declaration.symbol)?
            else {
                return None;
            };
            let Some(etas_types::Type::Record(record)) =
                self.checked.type_store.get(*representation)
            else {
                return None;
            };
            let [field] = record.fields.as_slice() else {
                return None;
            };
            (field.name == "relative"
                && matches!(
                    self.checked.type_store.get(field.ty),
                    Some(etas_types::Type::Primitive(
                        etas_types::PrimitiveType::String
                    ))
                ))
            .then_some(etas_types::TypeId(constructor.0))
        })
    }

    pub(super) fn canonical_region_identity(
        &self,
        mut ty: etas_types::TypeId,
        type_bindings: &std::collections::HashMap<String, etas_types::TypeId>,
        span: Span,
    ) -> Result<String, ExecutionFault> {
        let mut visited = std::collections::BTreeSet::new();
        loop {
            if !visited.insert(ty) {
                return Err(ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    "workspace region type binding contains a cycle",
                ));
            }
            match self.checked.type_store.get(ty) {
                Some(etas_types::Type::Nominal(nominal)) => return Ok(nominal.name.clone()),
                Some(etas_types::Type::Named(named)) => {
                    let Some(bound) = type_bindings.get(&named.name).copied() else {
                        return Err(ExecutionFault::new(
                            AnalysisDiagnosticCode::MissingCheckedFact,
                            span,
                            format!(
                                "workspace region type parameter `{}` has no runtime checked binding",
                                named.name
                            ),
                        ));
                    };
                    ty = bound;
                }
                _ => {
                    return Err(ExecutionFault::new(
                        AnalysisDiagnosticCode::MissingCheckedFact,
                        span,
                        "WorkspacePath<R> region argument is not a canonical nominal type",
                    ));
                }
            }
        }
    }

    fn string_support_argument(
        &self,
        value: &InterpValue,
        field_names: &[&str],
        expected: &str,
        span: Span,
    ) -> Result<String, ExecutionFault> {
        let value = nominal_representation_ref(value);
        match value {
            InterpValue::String(value) => Ok(value.to_string()),
            InterpValue::Record(record) => {
                let fields = record.borrow();
                field_names
                    .iter()
                    .find_map(|field_name| {
                        fields.iter().find_map(|(name, value)| {
                            if name == field_name
                                && let InterpValue::String(value) =
                                    nominal_representation_ref(value)
                            {
                                return Some(value.to_string());
                            }
                            None
                        })
                    })
                    .ok_or_else(|| {
                        ExecutionFault::new(
                            AnalysisDiagnosticCode::InvalidArguments,
                            span,
                            format!("{expected} is missing its checked string field"),
                        )
                    })
            }
            _ => Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                format!("{expected} must be a string support value"),
            )),
        }
    }

    fn bytes_argument(
        &self,
        value: &InterpValue,
        expected: &str,
        span: Span,
    ) -> Result<Vec<u8>, ExecutionFault> {
        let value = nominal_representation_ref(value);
        match value {
            InterpValue::Bytes(bytes) => Ok(bytes.to_vec()),
            InterpValue::Record(record) => record
                .borrow()
                .iter()
                .find_map(|(name, value)| {
                    if (name == "body" || name == "bytes" || name == "message")
                        && let InterpValue::Bytes(bytes) = nominal_representation_ref(value)
                    {
                        return Some(bytes.to_vec());
                    }
                    None
                })
                .ok_or_else(|| {
                    ExecutionFault::new(
                        AnalysisDiagnosticCode::InvalidArguments,
                        span,
                        format!("{expected} is missing its checked bytes field"),
                    )
                }),
            _ => Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                format!("{expected} must be bytes"),
            )),
        }
    }

    fn port_argument(&self, value: &InterpValue, span: Span) -> Result<u16, ExecutionFault> {
        let value = nominal_representation_ref(value);
        let port = match value {
            InterpValue::Number(port) => port.as_u32(),
            InterpValue::Record(record) => record.snapshot().iter().find_map(|(name, value)| {
                if name == "port" || name == "value" {
                    return nominal_representation_ref(value)
                        .as_number()
                        .and_then(|value| value.as_u32());
                }
                None
            }),
            _ => {
                return Err(ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    "Port must be an integer support value",
                ));
            }
        };
        let Some(port) = port.and_then(|port| u16::try_from(port).ok()) else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "TCP port must be in range 0..=65535",
            ));
        };
        Ok(port)
    }

    pub(super) fn usize_argument(
        &self,
        value: &InterpValue,
        expected: &str,
        span: Span,
    ) -> Result<usize, ExecutionFault> {
        let value = nominal_representation_ref(value);
        let value = match value {
            InterpValue::Number(value) => value.as_usize(),
            InterpValue::Record(record) => {
                let fields = record.snapshot();
                let Some(value) = int_field(&fields, &["value", "bytes", "limit", "max_bytes"])
                else {
                    return Err(ExecutionFault::new(
                        AnalysisDiagnosticCode::InvalidArguments,
                        span,
                        format!("{expected} must include a non-negative integer field"),
                    ));
                };
                usize::try_from(value).ok()
            }
            _ => {
                return Err(ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    format!("{expected} must be a non-negative integer"),
                ));
            }
        };
        value.ok_or_else(|| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                format!("{expected} is outside usize range"),
            )
        })
    }

    pub(super) fn optional_timeout_ms(
        &self,
        value: Option<&InterpValue>,
        span: Span,
    ) -> Result<Option<u64>, ExecutionFault> {
        match value {
            None | Some(InterpValue::OptionNone) => Ok(None),
            Some(InterpValue::OptionSome(value)) => self.timeout_ms_argument(value, span).map(Some),
            Some(value) => self.timeout_ms_argument(value, span).map(Some),
        }
    }

    fn timeout_ms_argument(&self, value: &InterpValue, span: Span) -> Result<u64, ExecutionFault> {
        let value = nominal_representation_ref(value);
        let timeout = match value {
            InterpValue::Number(timeout) => timeout.as_u64(),
            InterpValue::Record(record) => {
                let fields = record.snapshot();
                fields.iter().find_map(|(name, value)| {
                    if matches!(name.as_str(), "ms" | "millis" | "milliseconds" | "value") {
                        return nominal_representation_ref(value)
                            .as_number()
                            .and_then(|value| value.as_u64());
                    }
                    None
                })
            }
            _ => {
                return Err(ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    "Timeout must be an integer millisecond support value",
                ));
            }
        };
        timeout.ok_or_else(|| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "Timeout is outside u64 millisecond range",
            )
        })
    }

    pub(super) fn stream_ref_argument(
        &self,
        value: &InterpValue,
        span: Span,
    ) -> Result<ByteStreamRef, ExecutionFault> {
        let InterpValue::HostHandle(handle) = value else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "ByteStream must be a sealed host handle",
            ));
        };
        handle
            .byte_stream_ref()
            .map(|stream| stream.for_read_owner(&format!("{:?}", self.task.logical_identity)))
            .ok_or_else(|| {
                ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    "host handle is not a ByteStream",
                )
            })
    }

    fn tcp_stream_ref_argument(
        &self,
        value: &InterpValue,
        span: Span,
    ) -> Result<TcpStreamRef, ExecutionFault> {
        let InterpValue::HostHandle(handle) = value else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "TcpStream must be a sealed host handle",
            ));
        };
        handle.tcp_stream_ref().ok_or_else(|| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "host handle is not a TcpStream",
            )
        })
    }

    fn browser_session_argument(
        &self,
        value: &InterpValue,
        span: Span,
    ) -> Result<String, ExecutionFault> {
        let InterpValue::HostHandle(handle) = value else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                "BrowserSession must be a sealed host handle",
            ));
        };
        handle
            .browser_session_id()
            .map(str::to_owned)
            .ok_or_else(|| {
                ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    "host handle is not a BrowserSession",
                )
            })
    }

    pub(super) fn std_intrinsic(
        &self,
        symbol: SymbolId,
    ) -> Option<crate::intrinsic::dispatch::StdIntrinsicIdentity> {
        self.plan.dispatch.std_intrinsic(symbol)
    }
}

fn int_field(fields: &[(String, InterpValue)], names: &[&str]) -> Option<i64> {
    names.iter().find_map(|field_name| {
        fields.iter().find_map(|(name, value)| {
            if name == field_name {
                return nominal_representation_ref(value)
                    .as_number()
                    .and_then(|value| value.as_i64());
            }
            None
        })
    })
}

pub(super) fn nominal_representation_ref(mut value: &InterpValue) -> &InterpValue {
    while let InterpValue::Nominal { value: inner, .. } = value {
        value = inner;
    }
    value
}

fn json_ok_result(value: InterpValue) -> InterpValue {
    InterpValue::Variant {
        name: "Ok".to_owned().into(),
        fields: vec![value].into(),
    }
}

fn json_error_result(message: String) -> InterpValue {
    InterpValue::Variant {
        name: "Err".to_owned().into(),
        fields: vec![InterpValue::Variant {
            name: "InvalidJson".to_owned().into(),
            fields: vec![InterpValue::String(message.into())].into(),
        }]
        .into(),
    }
}

fn runtime_limit_constructor_name(kind: StdLimitKind) -> &'static str {
    match kind {
        StdLimitKind::Iterations => "Iterations",
        StdLimitKind::Tokens => "Tokens",
        StdLimitKind::ContextTokens => "ContextTokens",
        StdLimitKind::Cost => "Cost",
        StdLimitKind::WallTime => "WallTime",
        StdLimitKind::Attempts => "Attempts",
        StdLimitKind::Concurrency => "Concurrency",
    }
}

fn memory_store_callable_name(
    callable: crate::intrinsic::dispatch::MemoryStoreCallable,
) -> &'static str {
    use crate::intrinsic::dispatch::MemoryStoreCallable;

    match callable {
        MemoryStoreCallable::Page => "page",
        MemoryStoreCallable::GetEntry => "get_entry",
        MemoryStoreCallable::Get => "get",
        MemoryStoreCallable::Put => "put",
        MemoryStoreCallable::PutVersioned => "put_versioned",
        MemoryStoreCallable::Contains => "contains",
        MemoryStoreCallable::Keys => "keys",
        MemoryStoreCallable::Insert => "insert",
        MemoryStoreCallable::Delete => "delete",
        MemoryStoreCallable::DeleteVersioned => "delete_versioned",
        MemoryStoreCallable::Update => "update",
        MemoryStoreCallable::Clear => "clear",
        MemoryStoreCallable::Select => "select",
        MemoryStoreCallable::Query => "query",
        MemoryStoreCallable::Scan => "scan",
        MemoryStoreCallable::RelatedTo => "related_to",
        MemoryStoreCallable::Upsert => "upsert",
    }
}

pub(super) fn builtin_abort_message(
    error: &crate::intrinsic::pure::AdapterError,
) -> Option<String> {
    match error {
        crate::intrinsic::pure::AdapterError::Builtin(BuiltinError::Abort { message }) => {
            Some(message.clone())
        }
        crate::intrinsic::pure::AdapterError::Builtin(BuiltinError::AssertionFailed) => {
            Some("assertion failed".to_owned())
        }
        _ => None,
    }
}
