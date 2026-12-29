//! Runtime primitives for checked source actions. Language handlers have
//! already had the opportunity to consume the request before this boundary.
use super::*;
use etas_effects::{
    CONSOLE_STDERR_WRITE_ACTION, CONSOLE_STDIN_READ_ALL_ACTION, CONSOLE_STDIN_READ_LINE_ACTION,
    CONSOLE_STDOUT_WRITE_ACTION, CONSOLE_TAG,
};
use etas_host::console::{ConsoleOperation, ConsoleRequest};

impl EvalContext<'_> {
    pub(in crate::eval) fn has_checked_default_action(
        &self,
        action: &etas_effects::ActionRef,
    ) -> bool {
        self.plan.action_mediation.check_with_owners(
            self.checked,
            self.foreign.as_deref(),
            action,
            crate::plan::ActionMediationTable::has_default_action,
        )
    }

    pub(crate) fn source_compiler_default(
        &self,
        perform: &PendingPerform,
        role: etas_std::CompilerActionRole,
    ) -> bool {
        let (Some(proof), Some(action)) = (
            perform.checked_action.as_ref(),
            self.plan.dispatch.native_actions().compiler(role),
        ) else {
            return false;
        };
        std::sync::Arc::ptr_eq(&proof.program, self.checked)
            && self.has_checked_default_action(action)
            && match &proof.effect {
                etas_effects::Effect::Action(actual) => actual == action,
                etas_effects::Effect::AppliedAction(actual) => &actual.action == action,
                _ => false,
            }
    }

    pub(crate) fn source_host_action(&mut self, perform: &PendingPerform) -> Option<ControlSignal> {
        if self
            .source_action_signature(perform)
            .is_some_and(|(action, _, _)| {
                self.plan.dispatch.native_actions().model_text() == Some(action)
            })
        {
            return Some(self.resume_perform_signal(perform.clone(), InterpValue::Unit));
        }
        self.source_terminal_action(perform)
            .or_else(|| self.source_clipboard_action(perform))
            .or_else(|| self.source_ui_action(perform))
            .or_else(|| self.source_console_action(perform))
            .or_else(|| self.source_filesystem_action(perform))
            .or_else(|| self.source_network_action(perform))
            .or_else(|| self.source_browser_action(perform))
            .or_else(|| self.source_secret_action(perform))
            .or_else(|| self.source_random_action(perform))
            .or_else(|| self.source_clock_action(perform))
            .or_else(|| self.source_command_action(perform))
            .or_else(|| self.source_session_action(perform))
            .or_else(|| self.source_memory_action(perform))
            .or_else(|| self.source_agent_step(perform))
            .or_else(|| self.source_tool_action(perform))
    }

    pub(in crate::eval) fn source_default_signature<'a>(
        &'a self,
        perform: &'a PendingPerform,
    ) -> Option<(&'a str, &'a str)> {
        let (action, owner, name) = self.source_action_signature(perform)?;
        self.has_checked_default_action(action)
            .then_some((owner, name))
    }

    /// A handled source action can have no reachable runtime default. Its
    /// declaration still identifies the request for matching an explicit arm.
    pub(in crate::eval) fn source_action_signature<'a>(
        &'a self,
        perform: &'a PendingPerform,
    ) -> Option<(&'a etas_effects::ActionRef, &'a str, &'a str)> {
        let proof = perform.checked_action.as_ref()?;
        let action = match &proof.effect {
            etas_effects::Effect::Action(action) => action,
            etas_effects::Effect::AppliedAction(instance) => &instance.action,
            _ => return None,
        };
        if !std::sync::Arc::ptr_eq(&proof.program, self.checked) {
            return None;
        }
        let (owner, name) = self.plan.dispatch.native_actions().source(action)?;
        Some((action, owner, name))
    }

    pub(crate) fn source_console_action(
        &mut self,
        perform: &PendingPerform,
    ) -> Option<ControlSignal> {
        let proof = perform.checked_action.as_ref()?;
        let etas_effects::Effect::Action(action) = &proof.effect else {
            return None;
        };
        let native = self.plan.dispatch.native_actions();
        if action.tag != CONSOLE_TAG || !native.has_default(action) {
            return None;
        }
        let (write, decode) = match action.action {
            CONSOLE_STDOUT_WRITE_ACTION | CONSOLE_STDERR_WRITE_ACTION => {
                (true, ConsoleDecode::Unit)
            }
            CONSOLE_STDIN_READ_ALL_ACTION | CONSOLE_STDIN_READ_LINE_ACTION => {
                (false, ConsoleDecode::String)
            }
            _ => return None,
        };
        if !std::sync::Arc::ptr_eq(&proof.program, self.checked)
            || !self.plan.action_mediation.has_default_action(action)
        {
            return Some(ControlSignal::missing_checked_fact(
                "Console default is absent from the checked mediation plan",
                perform.span,
            ));
        }
        if !native.console_abi(write, &proof.parameters, proof.output) {
            return Some(ControlSignal::missing_checked_fact(
                "Console action signature differs from the runtime primitive ABI",
                perform.span,
            ));
        }
        if !perform.expr.is_some_and(|expr| native.console_site(expr)) {
            return Some(ControlSignal::missing_checked_fact(
                "Console runtime default requires exactly Error<IOError>",
                perform.span,
            ));
        }
        let operation = match (action.action, perform.args.as_slice()) {
            (CONSOLE_STDOUT_WRITE_ACTION, [InterpValue::String(text)]) => {
                ConsoleOperation::WriteStdout {
                    text: text.to_string(),
                    newline: false,
                }
            }
            (CONSOLE_STDERR_WRITE_ACTION, [InterpValue::String(text)]) => {
                ConsoleOperation::WriteStderr {
                    text: text.to_string(),
                    newline: false,
                }
            }
            (CONSOLE_STDIN_READ_ALL_ACTION, []) => ConsoleOperation::ReadAllStdin,
            (CONSOLE_STDIN_READ_LINE_ACTION, []) => ConsoleOperation::ReadLineStdin,
            _ => {
                return Some(ControlSignal::missing_checked_fact(
                    "Console payload differs from the checked action ABI",
                    perform.span,
                ));
            }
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
}
