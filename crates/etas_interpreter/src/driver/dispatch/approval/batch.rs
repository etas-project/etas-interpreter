use super::{ApprovalDispatchStart, PendingApprovalDispatch};
use crate::driver::dispatch::{
    command::policy_subject, host_dispatch::HostDispatch, policy::AuthorizationRequest,
};
use crate::{
    control::{ControlSignal, PendingPerform, PolicyAuthorization},
    eval::EvalContext,
    host::HostServices,
};
use etas_host::{
    ApprovalDecision, ApprovalRequest, ApprovalResponse, CommandRequest, HostError, HostErrorCode,
    PolicyDecision, PolicyEvaluationRequest,
    execution::{ReviewedCommand, ReviewedPolicy},
};

pub(super) struct PendingReview {
    owner: etas_host::execution::ExecutionScope,
    items: tokio::sync::oneshot::Receiver<Vec<ReviewedCommand>>,
}

impl PendingReview {
    pub(super) fn publish(mut self, id: etas_host::HostRequestId) -> Result<(), HostError> {
        let items = self.items.try_recv().map_err(|_| {
            HostError::new(
                HostErrorCode::InvalidResponse,
                "approved batch has no checked command list",
            )
        })?;
        self.owner.publish_command_review(id, items)
    }
}

struct Preview {
    command: CommandRequest,
    checks: Vec<PolicyEvaluationRequest>,
}

pub(super) fn begin<'host>(
    eval: &mut EvalContext<'_>,
    host: &'host dyn HostServices,
    perform: PendingPerform,
    commands: Vec<CommandRequest>,
) -> ApprovalDispatchStart<'host> {
    let owner = eval.task.host_execution();
    if let Err(error) = owner.check_command_review_scope() {
        return ApprovalDispatchStart::Complete(super::finish_error(eval, perform, error));
    }
    let id = eval.next_host_request_id();
    let mut previews = Vec::with_capacity(commands.len());
    let mut lines = Vec::with_capacity(commands.len());
    for (index, command) in commands.into_iter().enumerate() {
        let prepare = || -> Result<_, HostError> {
            let directory = host.command_review_directory(&command)?;
            let workspace = directory.to_str().ok_or_else(|| {
                HostError::new(
                    HostErrorCode::InvalidRequest,
                    "review cannot display a non-UTF-8 workspace path",
                )
            })?;
            let mut authorization = PolicyAuthorization::new(
                eval.task,
                eval.boundary_policy_ref(),
                policy_subject(&command),
            );
            let mut checks = Vec::new();
            while let Some(AuthorizationRequest::Policy(check)) =
                authorization.next_request(eval)?
            {
                checks.push(check);
            }
            let fields = serde_json::json!({
                "workspace": workspace,
                "region": command.cwd.as_ref().map(|p| p.region.as_str()),
                "argv": command.argv, "env": command.env, "stdin_bytes": command.stdin,
            });
            // Keep control and bidirectional formatting characters out of the terminal.
            let mut line = String::new();
            for ch in fields.to_string().chars() {
                if ch.is_ascii_graphic() || ch == ' ' {
                    line.push(ch);
                } else {
                    line.extend(ch.escape_debug());
                }
            }
            Ok((
                format!("{}. {line}", index + 1),
                Preview { command, checks },
            ))
        };
        match prepare() {
            Ok((line, item)) => {
                lines.push(line);
                previews.push(item);
            }
            Err(e) if e.code == HostErrorCode::AuthorityDenied => {
                return ApprovalDispatchStart::Complete(Some(
                    eval.resume_perform_signal(perform, crate::value::InterpValue::Bool(false)),
                ));
            }
            Err(e) => {
                return ApprovalDispatchStart::Complete(super::finish_error(eval, perform, e));
            }
        }
    }
    let request = ApprovalRequest {
        id,
        reason: format!(
            "Review {} exact foreground commands (default sandbox):\n{}",
            previews.len(),
            lines.join("\n")
        ),
        requested_grants: Vec::new(),
        trace: eval.host_trace(),
    };
    let (publish, items) = tokio::sync::oneshot::channel();
    let result = HostDispatch::begin_approval(
        eval,
        request.clone(),
        eval.host_authority(),
        |operation| async move {
            let mut reviewed = Vec::with_capacity(previews.len());
            for preview in previews {
                let mut policies = Vec::new();
                for check in preview.checks {
                    let expected = check.id;
                    let reference = check.policy_ref.clone();
                    let context = check.authority.policy.clone();
                    let response = host.policy(operation.clone(), check).await?;
                    if response.id != expected {
                        return Err(HostError::new(
                            HostErrorCode::InvalidResponse,
                            "batch policy response ID mismatch",
                        ));
                    }
                    match response.decision {
                        PolicyDecision::Allow => (),
                        PolicyDecision::Deny { reason } => {
                            return Ok(ApprovalResponse {
                                id,
                                decision: ApprovalDecision::Denied { reason },
                            });
                        }
                        PolicyDecision::RequireApproval { request } => {
                            policies.push(ReviewedPolicy {
                                reference,
                                context,
                                grants: request.requested_grants,
                                reason: request.reason,
                            })
                        }
                    }
                }
                reviewed.push(ReviewedCommand {
                    command: preview.command,
                    policies,
                });
            }
            let decision = host.approval(operation.clone(), request).await?;

            if matches!(decision.decision, ApprovalDecision::Approved { .. }) {
                operation.signal().check()?;
                let _ = publish.send(reviewed);
            }
            Ok(decision)
        },
    );
    match result {
        Ok(pending) => ApprovalDispatchStart::Pending(Box::new(PendingApprovalDispatch {
            perform,
            review: Some(PendingReview { owner, items }),
            key: None,
            request_id: id,
            pending,
        })),
        Err(e) => ApprovalDispatchStart::Complete(Some(ControlSignal::runtime_fault(
            e.message,
            perform.span,
        ))),
    }
}
