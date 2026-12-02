use etas_host::{
    CommandRequest, CommandResponse, HostRequestKind, HostTraceRequest, HostValue, PolicySubject,
};

use crate::{
    control::{ControlSignal, PendingCommand},
    eval::EvalContext,
    host::HostServices,
};

use super::host_dispatch::{HostCompletion, HostDispatch, PendingHostOperation};

type CommandCall<'host> =
    crate::host::HostFuture<'host, Result<CommandResponse, etas_host::HostError>>;

pub(in crate::driver) enum CommandDispatchStart<'host> {
    Complete(Option<ControlSignal>),
    Pending(Box<PendingCommandDispatch<'host>>),
}

pub(in crate::driver) struct PendingCommandDispatch<'host> {
    command: PendingCommand,
    key: etas_host::replay::ReplayFingerprint,
    pending: PendingHostOperation<CommandResponse, CommandCall<'host>>,
}

pub(in crate::driver) struct CompletedCommandDispatch {
    command: PendingCommand,
    key: etas_host::replay::ReplayFingerprint,
    completion: HostCompletion<CommandResponse>,
}

pub(in crate::driver) async fn begin<'host>(
    eval: &mut EvalContext<'_>,
    _host: &'host dyn HostServices,
    command: PendingCommand,
) -> CommandDispatchStart<'host> {
    let key = match eval.command_boundary_key(&command) {
        Ok(key) => key,
        Err(fault) => {
            return CommandDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(fault))));
        }
    };
    match eval.completed_host_boundary_result(
        &crate::orchestration::BoundaryOccurrenceId::HostRequest(command.request.id),
        "command",
        &key,
        command.span,
    ) {
        Ok(Some(value)) => {
            return CommandDispatchStart::Complete(Some(
                eval.resume_command_signal(command, value),
            ));
        }
        Ok(None) => (),
        Err(fault) => {
            return CommandDispatchStart::Complete(Some(ControlSignal::Fault(Box::new(fault))));
        }
    }
    if let Err(error) = command.request.budget.check_time() {
        return CommandDispatchStart::Complete(Some(
            eval.command_host_error_signal(command, error.with_detail("process_started", "false")),
        ));
    }
    let budget = command.request.budget.clone();
    let subject = policy_subject(&command.request);
    CommandDispatchStart::Complete(Some(super::authorization::prepare(
        eval,
        crate::control::NativeBoundaryTarget::Command {
            review: eval
                .task
                .host_execution()
                .claim_reviewed_command(&command.request),
            grants: Vec::new(),
            pending: command,
            key,
        },
        vec![(eval.boundary_policy_ref(), subject)],
        budget,
    )))
}

pub(in crate::driver) async fn begin_authorized<'host>(
    eval: &mut EvalContext<'_>,
    host: &'host dyn HostServices,
    mut command: PendingCommand,
    key: etas_host::replay::ReplayFingerprint,
    review: Option<etas_host::execution::CommandApproval>,
    grants: Vec<etas_host::HostActionGrant>,
) -> CommandDispatchStart<'host> {
    let request_id = command.request.id;
    command.request.authority = eval.host_authority();
    // Apply the approved policy grants only to their concrete command request.
    for grant in grants {
        if !command.request.authority.grants.contains(&grant) {
            command.request.authority.grants.push(grant);
        }
    }
    let mut payload = command.request.trace_payload();
    if let Some(review) = review {
        let public = etas_host::HostTraceFieldSensitivity::Public;
        payload = payload
            .with_field(
                "approval_batch",
                HostValue::UInt(review.batch.0.into()),
                public,
            )
            .with_field(
                "approval_item",
                HostValue::UInt(review.index as u128),
                public,
            );
    }
    match HostDispatch::begin(
        eval,
        request_id,
        HostRequestKind::Command,
        payload,
        command.request.authority.clone(),
        command.request.trace.clone(),
        |operation| host.command(operation, command.request.clone()),
    ) {
        Ok(pending) => CommandDispatchStart::Pending(Box::new(PendingCommandDispatch {
            command,
            key,
            pending,
        })),
        Err(error) => CommandDispatchStart::Complete(Some(
            eval.command_host_error_signal(command, error.with_detail("process_started", "false")),
        )),
    }
}

pub(in crate::driver) fn finish(
    eval: &mut EvalContext<'_>,
    completed: CompletedCommandDispatch,
) -> Option<ControlSignal> {
    let CompletedCommandDispatch {
        command,
        key,
        completion,
    } = completed;
    let request_id = command.request.id;
    match HostDispatch::finish(eval, completion).and_then(|response| response.result) {
        Ok(output) => {
            let value = match eval.command_result_value(&command, output) {
                Ok(value) => value,
                Err(reason) => {
                    return Some(ControlSignal::missing_checked_fact(reason, command.span));
                }
            };
            if let Err(fault) = eval.record_completed_host_boundary(
                crate::orchestration::BoundaryOccurrenceId::HostRequest(request_id),
                "command",
                key,
                value.clone(),
                command.span,
            ) {
                return Some(ControlSignal::Fault(Box::new(fault)));
            }
            Some(eval.resume_command_signal(command, value))
        }
        Err(error) => Some(eval.command_host_error_signal(command, error)),
    }
}

impl PendingCommandDispatch<'_> {
    pub(in crate::driver) fn operation_state(
        &self,
    ) -> std::rc::Rc<crate::driver::scheduler::HostOperation> {
        self.pending.operation_state()
    }
    pub(in crate::driver) fn operation_id(&self) -> etas_host::execution::OperationId {
        self.pending.operation_id()
    }

    pub(in crate::driver) async fn poll(self) -> CompletedCommandDispatch {
        CompletedCommandDispatch {
            command: self.command,
            key: self.key,
            completion: HostDispatch::poll(self.pending).await,
        }
    }
}

pub(super) fn policy_subject(request: &CommandRequest) -> PolicySubject {
    let program = request.argv.first().cloned().unwrap_or_default();
    let mut attributes = vec![
        (
            "action_kind".to_owned(),
            HostValue::String("command".to_owned()),
        ),
        (
            "qualified_action".to_owned(),
            HostValue::String("Command.run".to_owned()),
        ),
        ("operation".to_owned(), HostValue::String("run".to_owned())),
        ("program".to_owned(), HostValue::String(program.clone())),
        ("resource".to_owned(), HostValue::String(program)),
    ];
    attributes.push((
        "argc".to_owned(),
        HostValue::UInt(request.argv.len() as u128),
    ));
    if let Some(cwd) = &request.cwd {
        attributes.push(("cwd".to_owned(), HostValue::String(format!("{cwd:?}"))));
    }
    PolicySubject {
        kind: "command".to_owned(),
        attributes,
    }
}
