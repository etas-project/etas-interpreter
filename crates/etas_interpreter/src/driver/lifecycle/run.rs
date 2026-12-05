use super::{BodyResult, resume_checkpoint_inner, run_checked_inner};
use crate::api::lifecycle::InvocationInput;
use crate::api::{RunInfrastructureError, RunInvocation, RunOutcome};

pub(crate) async fn drive_invocation(
    run: RunInvocation<'_>,
) -> Result<crate::api::SettledRunResult, RunInfrastructureError> {
    let RunInvocation {
        project,
        runtime_plan,
        host,
        mut options,
        input,
        owner,
        inspection,
        ..
    } = run;
    // Invocation input supplies current configured authority, not approvals
    // accepted by another run. This also covers same-process resume/new runs.
    let expired = std::mem::take(&mut options.host_context.authority.approvals);
    options.host_context.authority.grants.retain(|grant| {
        !expired
            .iter()
            .any(|approval| approval.grants.contains(grant))
    });
    let body = if let Some(cause) = owner.scope.signal()?.cause()? {
        BodyResult {
            outcome: RunOutcome::Cancelled(cause),
            diagnostics: vec![],
            events: vec![],
            checkpoints: vec![],
        }
    } else {
        match input {
            InvocationInput::Run {
                entry,
                args,
                prepared,
            } => match runtime_plan {
                Some(plan) => {
                    super::prepare::run_lowered_inner(
                        plan,
                        entry,
                        args,
                        prepared,
                        host,
                        options,
                        owner.scope.clone(),
                        inspection,
                    )
                    .await
                }
                None => {
                    run_checked_inner(
                        project.expect("source run compiler input"),
                        entry,
                        args,
                        prepared,
                        host,
                        options,
                        owner.scope.clone(),
                        inspection,
                    )
                    .await
                }
            },
            InvocationInput::Resume {
                checkpoint,
                prepared,
            } => match runtime_plan {
                Some(plan) => {
                    super::resume::resume_lowered_inner(
                        plan,
                        checkpoint,
                        prepared,
                        host,
                        options,
                        owner.scope.clone(),
                        inspection,
                    )
                    .await
                }
                None => {
                    resume_checkpoint_inner(
                        project.expect("source resume compiler input"),
                        checkpoint,
                        prepared,
                        host,
                        options,
                        owner.scope.clone(),
                        inspection,
                    )
                    .await
                }
            },
            InvocationInput::ResumeSource(checkpoint) => match runtime_plan {
                Some(plan) => {
                    super::resume::resume_source_plan_inner(
                        plan,
                        checkpoint,
                        host,
                        options,
                        owner.scope.clone(),
                        inspection,
                    )
                    .await
                }
                None => {
                    super::resume_source_inner(
                        project.expect("source resume compiler input"),
                        checkpoint,
                        host,
                        options,
                        owner.scope.clone(),
                        inspection,
                    )
                    .await
                }
            },
        }
    };
    super::shutdown::settle(owner, body).await
}
