use super::super::*;
use etas_host::ApprovalGrant;

#[tokio::test(flavor = "current_thread")]
async fn command_dispatch_uses_the_authority_recorded_by_its_policy_approval() {
    let checked = checked_project(
        r#"
module app.main;
import std.host.sandbox.DefaultCommandSandbox;
import std.host.command.{command, run};

flow main() -> i32 ![Command::run<DefaultCommandSandbox>] {
    return run(command("/bin/echo", ["approved"]), DefaultCommandSandbox).exit_code;
}
"#,
    );
    let host = FakeHost::new(availability(&[
        HostRequirementKind::Command,
        HostRequirementKind::Approval,
    ]));
    let approval_id = HostRequestId(907);
    host.seed_command_output(0, b"approved\n", b"");
    host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: approval_id,
            reason: "command requires approval".to_owned(),
            requested_grants: Vec::new(),
            trace: TraceContext::root(TraceId(94)),
        },
    });
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            Vec::new(),
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: vec![HostActionGrant::allow("Command", "run")],
                        policy: boundary_policy_context(HostValue::String("command-policy".into())),
                        ..AuthorityContext::deny_all()
                    },
                    trace: TraceContext::root(TraceId(94)),
                    ..api::HostExecutionContext::default()
                },
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.command_call_count(), 1);
    let requests = host.command_requests();
    assert_eq!(requests[0].authority.approvals.len(), 1);
    assert_eq!(requests[0].authority.approvals[0].id, approval_id);
    let traced = result.events.iter().find_map(|event| match event {
        WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestStarted {
            kind: etas_host::HostRequestKind::Command,
            authority,
            ..
        }) => Some(authority),
        _ => None,
    });
    let traced = traced.expect("command request start must be traced");
    assert_eq!(traced.approvals.len(), 1);
    assert_eq!(traced.approvals[0].id, approval_id);
}

#[tokio::test(flavor = "current_thread")]
async fn repeated_read_line_and_identical_writes_are_distinct_boundary_occurrences() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.{eprintln, print, println, read_line};

flow main() -> i32 ![Console, Error<IOError>] {
    println("READY");
    let first = read_line();
    print("VALUE<");
    print(first);
    println(">");
    let second = read_line();
    print("VALUE<");
    print(second);
    println(">");
    eprintln("DONE");
    return 0;
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    host.seed_stdin("alpha\nbeta");

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value().cloned(), Some(value::InterpValue::i32(0)));
    assert_eq!(host.stdout_text(), "READY\nVALUE<alpha\n>\nVALUE<beta>\n");
    assert_eq!(host.stderr_text(), "DONE\n");
    assert_eq!(host.console_call_count(), 10);
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_reports_missing_console_host_handler_for_std_io_entry() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.{println};

flow main() -> unit ![Console, Error<IOError>]
{
    println("hi");
}
"#,
    );

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::Analysis(AnalysisDiagnosticCode::MissingHostHandler)
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_applies_policy_approval_before_console_boundary() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;

flow main() -> unit ![Console, Error<IOError>]
{
    println("hi");
}
"#,
    );

    let host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
    ]));
    let policy_ref = HostValue::String("console-policy".to_owned());
    host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(900),
            reason: "console requires approval".to_owned(),
            requested_grants: Vec::new(),
            trace: TraceContext::root(TraceId(77)),
        },
    });

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: Vec::new(),
                        approvals: Vec::new(),
                        sandbox: SandboxPolicy::deny_all(),
                        policy: boundary_policy_context(policy_ref.clone()),
                    },
                    trace: TraceContext::root(TraceId(77)),
                    budget: etas_host::ExecutionBudget::default(),
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.policy_call_count(), 1);
    assert_eq!(host.approval_call_count(), 1);
    assert_eq!(host.console_call_count(), 1);
    assert_eq!(host.stdout_text(), "hi\n");
    let requests = host.policy_requests();
    assert_eq!(requests[0].policy_ref, policy_ref);
    assert_eq!(requests[0].subject.kind, "console");
    assert!(result.events.iter().any(|event| matches!(
        event,
        WorkflowEvent::HostTrace(etas_host::TraceEvent::ApprovalRequested { id, trace, .. })
            if *id == HostRequestId(900)
                && *trace == TraceContext::root(TraceId(77))
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn policy_approval_rejects_mismatched_response_id() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;

flow main() -> unit ![Console, Error<IOError>] {
    println("blocked");
}
"#,
    );
    let host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
    ]));
    let requested = HostActionGrant::allow("Console", "stdout_write");
    host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(903),
            reason: "sensitive approval reason".to_owned(),
            requested_grants: vec![requested.clone()],
            trace: TraceContext::root(TraceId(91)),
        },
    });
    host.seed_approval_response(ApprovalResponse {
        id: HostRequestId(904),
        decision: ApprovalDecision::Approved {
            grant: etas_host::ApprovalGrant {
                id: HostRequestId(903),
                grants: vec![requested],
            },
        },
    });

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        policy: boundary_policy_context(HostValue::String(
                            "console-policy".to_owned(),
                        )),
                        ..AuthorityContext::deny_all()
                    },
                    ..api::HostExecutionContext::default()
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert_eq!(host.console_call_count(), 0);
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("approval response id does not match")
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn policy_approval_with_missing_grant_does_not_execute_action() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;
flow main() -> unit ![Console, Error<IOError>] { println("blocked"); }
"#,
    );
    let host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
    ]));
    let requested = HostActionGrant::allow("Console", "stdout_write");
    host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(906),
            reason: "console requires approval".to_owned(),
            requested_grants: vec![requested.clone()],
            trace: TraceContext::root(TraceId(93)),
        },
    });
    host.seed_approval_response(ApprovalResponse {
        id: HostRequestId(906),
        decision: ApprovalDecision::Approved {
            grant: etas_host::ApprovalGrant {
                id: HostRequestId(906),
                grants: vec![],
            },
        },
    });
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            Vec::new(),
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: vec![requested],
                        policy: boundary_policy_context(HostValue::String("console-policy".into())),
                        ..AuthorityContext::deny_all()
                    },
                    ..api::HostExecutionContext::default()
                },
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(host.approval_call_count(), 1);
    assert_eq!(host.console_call_count(), 0);
    assert!(
        result.diagnostics.iter().any(|diagnostic| diagnostic
            .message
            .contains("approval did not grant all requested authority")),
        "{:?}",
        result.diagnostics
    );
}

#[tokio::test(flavor = "current_thread")]
async fn policy_approval_rejects_grants_outside_requested_authority() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;

flow main() -> unit ![Console, Error<IOError>] {
    println("blocked");
}
"#,
    );
    let host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
    ]));
    let requested = HostActionGrant::allow("Console", "stdout_write");
    host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(905),
            reason: "console requires approval".to_owned(),
            requested_grants: vec![requested.clone()],
            trace: TraceContext::root(TraceId(92)),
        },
    });
    host.seed_approval_response(ApprovalResponse {
        id: HostRequestId(905),
        decision: ApprovalDecision::Approved {
            grant: etas_host::ApprovalGrant {
                id: HostRequestId(905),
                grants: vec![
                    requested,
                    HostActionGrant::allow("Filesystem", "read_bytes"),
                ],
            },
        },
    });

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        policy: boundary_policy_context(HostValue::String(
                            "console-policy".to_owned(),
                        )),
                        ..AuthorityContext::deny_all()
                    },
                    ..api::HostExecutionContext::default()
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert_eq!(host.console_call_count(), 0);
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("grants authority outside the request")
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn policy_approval_grant_is_preserved_for_later_boundaries() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;

flow main() -> unit ![Console, Error<IOError>]
{
    println("first");
    println("second");
}
"#,
    );

    let host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
    ]));
    let policy_ref = HostValue::String("console-policy".to_owned());
    let approved_grant = HostActionGrant::allow("Console", "stdout_write");
    host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(901),
            reason: "console requires approval".to_owned(),
            requested_grants: vec![approved_grant.clone()],
            trace: TraceContext::root(TraceId(88)),
        },
    });
    host.seed_policy_decision(PolicyDecision::Allow);

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: Vec::new(),
                        approvals: Vec::new(),
                        sandbox: SandboxPolicy::deny_all(),
                        policy: boundary_policy_context(policy_ref.clone()),
                    },
                    trace: TraceContext::root(TraceId(88)),
                    budget: etas_host::ExecutionBudget::default(),
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.policy_call_count(), 2);
    assert_eq!(host.approval_call_count(), 1);
    let requests = host.policy_requests();
    assert!(
        requests[1].authority.grants.contains(&approved_grant),
        "later policy evaluations must see approval grants accepted earlier: {requests:#?}"
    );
    assert_eq!(host.stdout_text(), "first\nsecond\n");
    let old_authority = requests[1].authority.clone();
    assert!(!old_authority.approvals.is_empty());
    let next_host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
    ]));
    next_host.seed_policy_decision(PolicyDecision::Deny {
        reason: "this run has no approval".into(),
    });
    let next = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            Vec::new(),
            &next_host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: old_authority,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(next.value().is_none());
    assert_eq!(next_host.console_call_count(), 0);
    assert_eq!(
        next_host.approval_call_count(),
        0,
        "the engine must not automatically replay approval"
    );
    let requests = next_host.policy_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].authority.approvals.is_empty());
    assert!(!requests[0].authority.grants.contains(&approved_grant));
}

#[tokio::test(flavor = "current_thread")]
async fn resume_checkpoint_revalidates_approval_under_current_authority() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;
import std.runtime.{checkpoint};

flow main() -> unit ![Console, Error<IOError>]
{
    checkpoint("before");
    println("first");
    checkpoint("after-first");
    println("second");
}
"#,
    );

    let approved_grant = HostActionGrant::allow("Console", "stdout_write");
    let policy_ref = HostValue::String("console-policy".to_owned());
    let first_host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
        HostRequirementKind::Checkpoint,
    ]));
    first_host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(902),
            reason: "console requires approval".to_owned(),
            requested_grants: vec![approved_grant.clone()],
            trace: TraceContext::root(TraceId(89)),
        },
    });
    first_host.seed_policy_decision(PolicyDecision::Allow);

    let first = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &first_host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: Vec::new(),
                        approvals: Vec::new(),
                        sandbox: SandboxPolicy::deny_all(),
                        policy: boundary_policy_context(policy_ref.clone()),
                    },
                    trace: TraceContext::root(TraceId(89)),
                    budget: etas_host::ExecutionBudget::default(),
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);
    assert_eq!(first.checkpoints.len(), 2);
    assert_eq!(
        first.checkpoints[1].host_state.trace.trace_id,
        TraceId(89),
        "checkpoint should persist only durable trace and budget host state"
    );

    let replay_host = FakeHost::new(availability(&[
        HostRequirementKind::Console,
        HostRequirementKind::Approval,
        HostRequirementKind::Checkpoint,
    ]));
    replay_host.seed_policy_decision(PolicyDecision::RequireApproval {
        request: ApprovalRequest {
            id: HostRequestId(903),
            reason: "console requires approval after resume".to_owned(),
            requested_grants: vec![approved_grant.clone()],
            trace: TraceContext::root(TraceId(90)),
        },
    });
    replay_host.seed_approval_response(ApprovalResponse {
        id: HostRequestId(903),
        decision: ApprovalDecision::Approved {
            grant: ApprovalGrant {
                id: HostRequestId(903),
                grants: vec![approved_grant.clone()],
            },
        },
    });
    let resumed = Interpreter
        .resume_checkpoint(
            &checked,
            &first.checkpoints[1],
            &replay_host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: Vec::new(),
                        approvals: Vec::new(),
                        sandbox: SandboxPolicy::deny_all(),
                        policy: boundary_policy_context(policy_ref.clone()),
                    },
                    trace: TraceContext::root(TraceId(90)),
                    budget: etas_host::ExecutionBudget::default(),
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    let replay_requests = replay_host.policy_requests();
    assert_eq!(replay_requests.len(), 1);
    assert_ne!(replay_requests[0].trace.trace_id, TraceId(89));
    assert_eq!(replay_requests[0].trace.parent_trace, Some(TraceId(89)));
    assert!(
        !replay_requests[0]
            .authority
            .grants
            .contains(&approved_grant),
        "checkpoint grants must not expand the resume invocation authority: {replay_requests:#?}"
    );
    assert_eq!(replay_host.approval_call_count(), 1);
    assert_eq!(replay_host.stdout_text(), "second\n");
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_std_io_without_checked_action_mediation_fact() {
    let original = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;

flow main() -> unit ![Console, Error<IOError>]
{
    println("hi");
}
"#,
    );
    for remove_requested in [true, false] {
        let mut checked = original.clone();
        let entry = checked.entry.expect("entry item");
        let summary = std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut checked).effects)
            .item_effects
            .get_mut(&entry)
            .expect("entry effect summary");
        if remove_requested {
            summary.requested_actions = EffectRow::default();
        }
        summary.default_actions = EffectRow::default();

        let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
        let result = Interpreter
            .run_checked(
                &checked,
                EntryPoint { item: entry },
                Vec::new(),
                &host,
                RunOptions::default(),
            )
            .await
            .expect("execution lifecycle infrastructure");

        let expected = if remove_requested {
            "checked requested action facts for Console"
        } else {
            "default action is absent from the current checked mediation plan"
        };
        assert!(result.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::Analysis(AnalysisDiagnosticCode::MissingCheckedFact)
                && diagnostic.message.contains(expected)
        }));
        assert!(
            host.console_call_count() == 0,
            "std.io must not reach the host without checked action mediation facts"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_std_command_without_checked_action_mediation_fact() {
    let mut checked = checked_project(
        r#"
module app.main;
import std.host.sandbox.DefaultCommandSandbox;
import std.host.command.{Command, CommandResult, run};

flow main(cmd: Command) -> CommandResult ![Command::run<DefaultCommandSandbox>]
{
    return run(cmd, DefaultCommandSandbox);
}
"#,
    );
    let entry = checked.entry.expect("entry item");
    let summary = std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut checked).effects)
        .item_effects
        .get_mut(&entry)
        .expect("entry effect summary");
    summary.requested_actions = EffectRow::default();
    summary.default_actions = EffectRow::default();

    let host = FakeHost::new(availability(&[HostRequirementKind::Command]));
    host.seed_command_output(0, b"ok", b"");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint { item: entry },
            vec![value::InterpValue::Command {
                argv: vec!["echo".to_owned(), "ok".to_owned()],
                env: Vec::new(),
                cwd: None,
                stdin: None,
            }],
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::Analysis(AnalysisDiagnosticCode::MissingCheckedFact)
            && diagnostic
                .message
                .contains("checked default action facts for Command.run")
    }));
    assert_eq!(
        host.command_call_count(),
        0,
        "std.host.command.run must not reach the host without checked action mediation facts"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_executes_std_command_through_command_host_service() {
    let checked = checked_project(
        r#"
module app.main;
import std.host.sandbox.DefaultCommandSandbox;
import std.host.command.{CommandResult, command, run};

flow main() -> CommandResult ![Command::run<DefaultCommandSandbox>]
{
    let cmd = command("echo", ["done"]);
    return run(cmd, DefaultCommandSandbox);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::Command]));
    host.seed_command_output(7, b"done", b"warn");
    let options = RunOptions {
        host_context: api::HostExecutionContext {
            authority: AuthorityContext {
                grants: vec![HostActionGrant::allow("Command", "run")],
                approvals: Vec::new(),
                sandbox: SandboxPolicy::deny_all(),
                policy: Default::default(),
            },
            trace: TraceContext::root(TraceId(77)),
            budget: etas_host::ExecutionBudget::default(),
        },
        ..RunOptions::default()
    };
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            options,
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::CommandResult {
            exit_code: 7,
            stdout: b"done".to_vec().into(),
            stderr: b"warn".to_vec().into(),
        })
    );
    assert_eq!(host.command_call_count(), 1);
    let requests = host.command_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].argv, vec!["echo", "done"]);
    assert!(requests[0].env.is_empty());
    assert_eq!(requests[0].stdin, None);
    assert_eq!(
        requests[0].authority.grants,
        vec![HostActionGrant::allow("Command", "run")]
    );
    assert_eq!(requests[0].trace, TraceContext::root(TraceId(77)));
}

#[tokio::test(flavor = "current_thread")]
async fn failed_child_host_completion_settles_the_enclosing_scope() {
    let checked = checked_project(
        r#"
module app.main;
import std.host.sandbox.DefaultCommandSandbox;
import std.host.command.{command, start as start_command};
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let child = start(() => {
            start_command(command("wc", ["-c"]), DefaultCommandSandbox);
            return 0;
        });
        return await(child);
    });
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Command]));
    let mut options = RunOptions::default();
    options.host_context.authority.grants = vec![HostActionGrant::allow("Command", "start")];
    options.host_context.authority.sandbox = SandboxPolicy::allow_listed(
        etas_host::FilesystemPolicy::deny_all(),
        etas_host::NetworkPolicy::deny_all(),
        etas_host::CommandPolicy::allow_trusted_programs(vec!["/bin/sh".into()]),
        etas_host::DestructiveOpPolicy::deny_all(),
    );
    let run = Interpreter.run_checked(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        options,
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("failed child Host wait must drain")
        .unwrap();
    assert!(matches!(result.outcome, api::RunOutcome::Failed(_)));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.message.contains("not allowlisted")),
        "{:?}",
        result.diagnostics
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn background_command_supports_input_output_and_stop() {
    let checked = checked_project(
        r#"
module app.main;
import std.host.sandbox.DefaultCommandSandbox;
import std.host.command.{CommandEvent, CommandHandle, close_stdin, command, read, start, stop, write};
import std.codec.text.utf8_encode;

flow main() -> bool ![
    Command::start<DefaultCommandSandbox>,
    Command::read<CommandHandle>,
    Command::write<CommandHandle>,
    Command::stop<CommandHandle>
] {
    let process = start(command("/bin/cat", []), DefaultCommandSandbox);
    write(process, utf8_encode("ping"));
    close_stdin(process);
    let output = read(process, 1024);
    let output_ok = match output {
        CommandEvent::Output(stdout, stderr) => stdout == utf8_encode("ping") && stderr == utf8_encode(""),
        CommandEvent::Exited(code, stdout, stderr) => code == 0 && stdout == utf8_encode("ping") && stderr == utf8_encode(""),
        CommandEvent::Stopped(_, _) => false,
    };

    let sleeper = start(command("/bin/sh", ["-c", "sleep 30"]), DefaultCommandSandbox);
    let stopped = stop(sleeper);
    return output_ok && match stopped {
        CommandEvent::Stopped(_, _) => true,
        _ => false,
    };
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Command]));
    let options = RunOptions {
        host_context: api::HostExecutionContext {
            authority: AuthorityContext {
                grants: vec![
                    HostActionGrant::allow("Command", "start"),
                    HostActionGrant::allow("Command", "read"),
                    HostActionGrant::allow("Command", "write"),
                    HostActionGrant::allow("Command", "stop"),
                ],
                sandbox: SandboxPolicy::allow_listed(
                    etas_host::FilesystemPolicy::deny_all(),
                    etas_host::NetworkPolicy::deny_all(),
                    etas_host::CommandPolicy::allow_trusted_programs(vec![
                        "/bin/cat".to_owned(),
                        "/bin/sh".to_owned(),
                    ]),
                    etas_host::DestructiveOpPolicy::deny_all(),
                ),
                ..AuthorityContext::deny_all()
            },
            trace: TraceContext::root(TraceId(78)),
            ..api::HostExecutionContext::default()
        },
        ..RunOptions::default()
    };

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            options,
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&value::InterpValue::Bool(true)));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_constructs_and_configures_opaque_command_values() {
    let checked = checked_project(
        r#"
module app.main;
import std.fs.{Region, WorkspacePath};
import std.host.command.{Command, command, with_cwd, with_env, with_stdin};

type ProjectRoot;
impl ProjectRoot ~ Region;

flow main(
    cwd: WorkspacePath<ProjectRoot>,
    env: Map<string, string>,
    input: bytes,
) -> Command {
    let base = command("tool", ["run"]);
    return with_stdin(with_env(with_cwd(base, cwd), env), input);
}
"#,
    );
    let cwd = etas_host::WorkspacePathRef::new(
        etas_host::WorkspaceRegionId::new("app.main.ProjectRoot").expect("valid region"),
        "tools",
    )
    .expect("valid path");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![
                value::InterpValue::WorkspacePath(cwd.clone()),
                value::InterpValue::Map(value::MapValue::new(vec![(
                    value::InterpValue::String("LANG".into()),
                    value::InterpValue::String("C".into()),
                )])),
                value::InterpValue::Bytes(b"input".to_vec().into()),
            ],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::Command {
            argv: vec!["tool".into(), "run".into()],
            env: vec![("LANG".into(), "C".into())],
            cwd: Some(cwd),
            stdin: Some(b"input".to_vec()),
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_applies_policy_deny_before_command_boundary() {
    let checked = checked_project(
        r#"
module app.main;
import std.host.sandbox.DefaultCommandSandbox;
import std.host.command.{Command, CommandResult, run};

flow main(cmd: Command) -> CommandResult ![Command::run<DefaultCommandSandbox>]
{
    return run(cmd, DefaultCommandSandbox);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::Command]));
    host.seed_command_output(0, b"should-not-run", b"");
    host.seed_policy_decision(PolicyDecision::Deny {
        reason: "command denied".to_owned(),
    });
    let policy_ref = HostValue::String("command-policy".to_owned());
    let command = value::InterpValue::Command {
        argv: vec!["echo".to_owned(), "blocked".to_owned()],
        env: Vec::new(),
        cwd: None,
        stdin: None,
    };

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            vec![command],
            &host,
            RunOptions {
                host_context: api::HostExecutionContext {
                    authority: AuthorityContext {
                        grants: vec![HostActionGrant::allow("Command", "run")],
                        approvals: Vec::new(),
                        sandbox: SandboxPolicy::deny_all(),
                        policy: boundary_policy_context(policy_ref.clone()),
                    },
                    trace: TraceContext::root(TraceId(79)),
                    budget: etas_host::ExecutionBudget::default(),
                },
                ..RunOptions::default()
            },
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert_eq!(result.value().cloned(), None);
    assert_eq!(host.policy_call_count(), 1);
    assert_eq!(host.command_call_count(), 0);
    let requests = host.policy_requests();
    assert_eq!(requests[0].policy_ref, policy_ref);
    assert_eq!(requests[0].subject.kind, "command");
    assert!(
        requests[0].subject.attributes.iter().any(
            |(name, value)| name == "program" && value == &HostValue::String("echo".to_owned())
        )
    );
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("command policy denied request: command denied")
    }));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_executes_std_io_through_console_host_service() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.{read_all, println};

flow main() -> unit ![Console, Error<IOError>]
{
    let input = read_all();
    println(input);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    host.seed_stdin("hello");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value().cloned(), Some(value::InterpValue::Unit));
    assert_eq!(host.console_call_count(), 2);
    assert_eq!(host.stdout_text(), "hello\n");
    assert_eq!(host.stderr_text(), "");
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_captures_console_host_failure_with_try_expr() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.read_line;

flow main() -> Result<string, IOError> ![Console]

{
    return read_line()?;
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    host.fail_console(HostErrorCode::ProviderUnavailable, "stdin closed");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value().cloned(),
        Some(value::InterpValue::Variant {
            name: "Err".to_owned().into(),
            fields: vec![value::InterpValue::Variant {
                name: "Host".to_owned().into(),
                fields: vec![value::InterpValue::String(
                    "ProviderUnavailable: stdin closed".to_owned().into()
                )]
                .into(),
            }]
            .into(),
        })
    );
    assert!(result.events.iter().any(|event| matches!(
        event,
        WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestFinished {
            outcome: etas_host::HostOutcome::Failed(error),
            ..
        }) if error.code == HostErrorCode::ProviderUnavailable
            && error.message == "stdin closed"
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_fails_closed_for_non_executable_checked_error_conversion() {
    let mut checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.read_line;

flow main() -> Result<string, IOError> ![Console]

{
    return read_line()?;
}
"#,
    );
    let io_error = resolve_std_type(&checked, &["std", "io", "IOError"])
        .expect("checked std.io program should contain IOError");
    let converted_error = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut checked).type_store,
    )
    .intern(Type::Named(NamedTypeRef {
        source_parameter: None,
        name: "ConvertedIOError".to_owned(),
    }));
    let original_result = checked
        .effects
        .try_captures
        .values()
        .next()
        .unwrap()
        .result_type;
    let Some(Type::Result { ok, .. }) = checked.type_store.get(original_result) else {
        panic!("checked legacy Result ABI");
    };
    let ok = *ok;
    let converted_result = std::sync::Arc::make_mut(
        &mut std::sync::Arc::make_mut(&mut checked).type_store,
    )
    .intern(Type::Result {
        ok,
        err: converted_error,
    });
    let capture = std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut checked).effects)
        .try_captures
        .values_mut()
        .next()
        .expect("read_line()? should have a checked capture fact");
    capture.captured_error = converted_error;
    capture.result_type = converted_result;
    capture.conversions = vec![ErrorConversionFact {
        source_error: io_error,
        target_error: converted_error,
    }];

    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    host.fail_console(HostErrorCode::ProviderUnavailable, "stdin closed");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert_eq!(host.console_call_count(), 1);
    assert!(
        result.diagnostics.iter().any(|diagnostic| {
            diagnostic.code
                == DiagnosticCode::Analysis(AnalysisDiagnosticCode::UnhandledRuntimeError)
        }),
        "{:?}",
        result.diagnostics
    );
    assert_eq!(result.value().cloned(), None);
    assert_eq!(
        result.diagnostics.len(),
        1,
        "terminal error conversion failure must have one diagnostic owner"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_try_expr_without_checked_capture_fact() {
    let mut checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.read_line;

flow main() -> Result<string, IOError> ![Console]

{
    return read_line()?;
}
"#,
    );
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut checked).effects)
        .try_captures
        .clear();

    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::Analysis(AnalysisDiagnosticCode::MissingCheckedFact)
    }));
    assert_eq!(
        host.console_call_count(),
        0,
        "interpreter must not cross host boundary when checked TryCaptureFact is missing"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_rejects_perform_without_checked_action_fact() {
    let mut checked = checked_project(
        r#"
module app.main;

effect Approval {
    action request(reason: string) -> bool;
}

flow main() -> unit ![Approval] {
    perform Approval::request("ship");
    return;
}
"#,
    );
    std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut checked).effects)
        .performed_actions
        .clear();

    let host = FakeHost::new(availability(&[HostRequirementKind::Approval]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == DiagnosticCode::Analysis(AnalysisDiagnosticCode::MissingCheckedFact)
    }));
    assert_eq!(
        host.approval_call_count(),
        0,
        "interpreter must not cross effect boundary when checked PerformedActionFact is missing"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_resumes_console_in_var_initializer() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.{read_line, println};

flow main() -> unit ![Console, Error<IOError>]
{
    var input: string = read_line();
    println(input);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    host.seed_stdin("var-value\n");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.stdout_text(), "var-value\n\n");
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_resumes_console_in_assign_rhs() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.{read_line, println};

flow main() -> unit ![Console, Error<IOError>]
{
    var input: string = "";
    input = read_line();
    println(input);
}
"#,
    );

    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    host.seed_stdin("assigned\n");
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.expect("entry item"),
            },
            Vec::new(),
            &host,
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(host.stdout_text(), "assigned\n\n");
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_reports_orchestration_gap_for_resume_flow() {
    let mut checked = checked_project(
        r#"
module app.main;

flow main() -> unit {
  return;
}
"#,
    );
    let entry = checked.entry.expect("entry item");
    let effects = std::sync::Arc::make_mut(&mut std::sync::Arc::make_mut(&mut checked).effects);
    let support = InterpreterSupport::RequiresInterpreterOrchestration(
        etas_effects::InterpreterOrchestrationRequirementSet::feature(
            etas_effects::InterpreterFeatureKind::Resume,
        ),
    );
    effects.interpreter_support.entry = Some(support.clone());
    effects
        .interpreter_support
        .items
        .insert(entry, support.clone());
    effects.item_effects.get_mut(&entry).unwrap().support = support.clone();
    effects
        .unit_effects
        .get_mut(&etas_effects::EffectUnit::Item(entry))
        .unwrap()
        .support = support;

    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint { item: entry },
            Vec::new(),
            &FakeHost::new(availability(&[HostRequirementKind::Network])),
            RunOptions::default(),
        )
        .await
        .expect("execution lifecycle infrastructure");

    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.code
            == DiagnosticCode::Analysis(AnalysisDiagnosticCode::UnsupportedPhase2RuntimeFeature)
    }));
}
