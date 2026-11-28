use etas_host::{
    HostRequestKind, HostTraceRequest, HostValue, PolicySubject,
    console::{ConsoleOperation, ConsoleRequest, ConsoleResponse},
};

use crate::{
    control::{ControlSignal, PendingConsole},
    eval::EvalContext,
    host::HostServices,
};

use super::host_dispatch::{HostCompletion, HostDispatch, PendingHostOperation};

type ConsoleCall<'host> =
    crate::host::HostFuture<'host, Result<ConsoleResponse, etas_host::HostError>>;

pub(in crate::driver) enum ConsoleDispatchStart<'host> {
    Complete(Option<ControlSignal>),
    Pending(Box<PendingConsoleDispatch<'host>>),
}

pub(in crate::driver) struct PendingConsoleDispatch<'host> {
    console: PendingConsole,
    key: etas_host::replay::ReplayFingerprint,
    pending: PendingHostOperation<ConsoleResponse, ConsoleCall<'host>>,
}

pub(in crate::driver) struct CompletedConsoleDispatch {
    console: PendingConsole,
    key: etas_host::replay::ReplayFingerprint,
    completion: HostCompletion<ConsoleResponse>,
}

pub(in crate::driver) async fn begin<'host>(
    eval: &mut EvalContext<'_>,
    _host: &'host dyn HostServices,
    console: PendingConsole,
) -> ConsoleDispatchStart<'host> {
    let key = match eval.console_boundary_key(&console) {
        Ok(key) => key,
        Err(fault) => {
            return ConsoleDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(fault))));
        }
    };
    if eval.completed_host_boundary_kind(&crate::orchestration::BoundaryOccurrenceId::HostRequest(
        console.request.id,
    )) == Some("terminal.unavailable")
    {
        return ConsoleDispatchStart::Complete(Some(ControlSignal::runtime_fault(
            "cannot restore live terminal I/O from a checkpoint",
            console.span,
        )));
    }
    match eval.completed_host_boundary_result(
        &crate::orchestration::BoundaryOccurrenceId::HostRequest(console.request.id),
        "console",
        &key,
        console.span,
    ) {
        Ok(Some(value)) => {
            return ConsoleDispatchStart::Complete(Some(
                eval.resume_console_signal(console, value),
            ));
        }
        Ok(None) => (),
        Err(fault) => {
            return ConsoleDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(fault))));
        }
    }
    if let Err(error) = console.request.budget.check_time() {
        return ConsoleDispatchStart::Complete(Some(
            eval.console_host_error_signal(console, error),
        ));
    }
    let budget = console.request.budget.clone();
    let subject = policy_subject(&console.request);
    ConsoleDispatchStart::Complete(Some(super::authorization::prepare(
        eval,
        crate::control::NativeBoundaryTarget::Console {
            pending: console,
            key,
        },
        vec![(eval.boundary_policy_ref(), subject)],
        budget,
    )))
}

pub(in crate::driver) async fn begin_authorized<'host>(
    eval: &mut EvalContext<'_>,
    host: &'host dyn HostServices,
    mut console: PendingConsole,
    key: etas_host::replay::ReplayFingerprint,
) -> ConsoleDispatchStart<'host> {
    let request_id = console.request.id;
    console.request.authority = eval.host_authority();
    if matches!(console.request.operation, ConsoleOperation::Terminal(_))
        && let Err(fault) = eval.record_completed_host_boundary(
            crate::orchestration::BoundaryOccurrenceId::HostRequest(request_id),
            "terminal.unavailable",
            key.clone(),
            crate::orchestration::CompletedHostBoundaryResult::Host(HostValue::Unit),
            console.span,
        )
    {
        return ConsoleDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(fault))));
    }
    match HostDispatch::begin(
        eval,
        request_id,
        HostRequestKind::Console,
        console.request.trace_payload(),
        console.request.authority.clone(),
        console.request.trace.clone(),
        |operation| host.console(operation, console.request.clone()),
    ) {
        Ok(pending) => ConsoleDispatchStart::Pending(Box::new(PendingConsoleDispatch {
            console,
            key,
            pending,
        })),
        Err(error) => {
            ConsoleDispatchStart::Complete(Some(eval.console_host_error_signal(console, error)))
        }
    }
}

pub(in crate::driver) fn finish(
    eval: &mut EvalContext<'_>,
    completed: CompletedConsoleDispatch,
) -> Option<ControlSignal> {
    let CompletedConsoleDispatch {
        console,
        key,
        completion,
    } = completed;
    let request_id = console.request.id;
    match HostDispatch::finish(eval, completion) {
        Ok(response) => match eval.console_result_value(&console, response.result) {
            Ok(value) => {
                if !matches!(console.request.operation, ConsoleOperation::Terminal(_))
                    && let Err(fault) = eval.record_completed_host_boundary(
                        crate::orchestration::BoundaryOccurrenceId::HostRequest(request_id),
                        "console",
                        key,
                        value.clone(),
                        console.span,
                    )
                {
                    return Some(ControlSignal::Fault(Box::new(fault)));
                }
                Some(eval.resume_console_signal(console, value))
            }
            Err(fault) => Some(ControlSignal::Fault(Box::new(fault))),
        },
        Err(error) => Some(eval.console_host_error_signal(console, error)),
    }
}

impl PendingConsoleDispatch<'_> {
    pub(in crate::driver) fn operation_state(
        &self,
    ) -> std::rc::Rc<crate::driver::scheduler::HostOperation> {
        self.pending.operation_state()
    }
    pub(in crate::driver) fn operation_id(&self) -> etas_host::execution::OperationId {
        self.pending.operation_id()
    }

    pub(in crate::driver) async fn poll(self) -> CompletedConsoleDispatch {
        CompletedConsoleDispatch {
            console: self.console,
            key: self.key,
            completion: HostDispatch::poll(self.pending).await,
        }
    }
}

fn policy_subject(request: &ConsoleRequest) -> PolicySubject {
    let (operation, effect_action, attributes) = match &request.operation {
        ConsoleOperation::IsTerminal(stream) => (
            "is_terminal",
            "is_terminal",
            vec![("stream".into(), HostValue::String(format!("{stream:?}")))],
        ),
        ConsoleOperation::Terminal(call) => {
            return PolicySubject {
                kind: "terminal".into(),
                attributes: vec![
                    ("action_kind".into(), HostValue::String("terminal".into())),
                    ("operation".into(), HostValue::String(call.action().into())),
                    (
                        "qualified_action".into(),
                        HostValue::String(format!("Terminal.{}", call.action())),
                    ),
                ],
            };
        }
        ConsoleOperation::ReadAllStdin => ("read_all_stdin", "stdin_read_all", Vec::new()),
        ConsoleOperation::ReadLineStdin => ("read_line_stdin", "stdin_read_line", Vec::new()),
        ConsoleOperation::WriteStdout { text, newline } => (
            "write_stdout",
            "stdout_write",
            vec![
                ("text_len".to_owned(), HostValue::UInt(text.len() as u128)),
                ("newline".to_owned(), HostValue::Bool(*newline)),
            ],
        ),
        ConsoleOperation::WriteStderr { text, newline } => (
            "write_stderr",
            "stderr_write",
            vec![
                ("text_len".to_owned(), HostValue::UInt(text.len() as u128)),
                ("newline".to_owned(), HostValue::Bool(*newline)),
            ],
        ),
    };
    let mut attributes = attributes;
    attributes.splice(
        0..0,
        [
            (
                "operation".to_owned(),
                HostValue::String(operation.to_owned()),
            ),
            (
                "action_kind".to_owned(),
                HostValue::String("console".to_owned()),
            ),
            (
                "qualified_action".to_owned(),
                HostValue::String(format!("Console.{effect_action}")),
            ),
            ("resource".to_owned(), HostValue::String("stdio".to_owned())),
        ],
    );
    PolicySubject {
        kind: "console".to_owned(),
        attributes,
    }
}
