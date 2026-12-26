use super::*;
use crate::{api::RunOptions, testing::allocation::measure};

#[test]
fn perform_suspension_does_not_copy_named_argument_descriptors() {
    for count in [1000, 2000, 4000] {
        let params = (0..count)
            .map(|i| format!("p{i}: i32"))
            .collect::<Vec<_>>()
            .join(",");
        let arguments = (0..count)
            .map(|i| {
                if i == 0 {
                    "p0 = first()".to_owned()
                } else {
                    format!("p{i} = {i}")
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let checked = crate::testing::project::checked_project(&format!(
            "module app.main; effect Probe {{ action send({params}) -> unit; }} flow first() -> i32 {{ return 0; }} flow main() -> unit ![Probe::send] {{ perform Probe::send({arguments}); }}"
        ));
        let plan = crate::Interpreter
            .plan(&checked, crate::api::PlanOptions)
            .plan
            .unwrap();
        let expr = checked
            .hir
            .exprs
            .iter()
            .find_map(|(id, value)| matches!(value, HirExpr::Perform { .. }).then_some(id))
            .unwrap();
        // Suspend before the first argument so the snapshot measures descriptors alone.
        let mut options = RunOptions::default();
        options.execution_limits.max_steps = std::num::NonZeroU64::new(10_000);
        let lowered_fixture_112 = crate::testing::lowered(&checked);
        let (program, mut run_state) = EvalContextInput {
            replay_keys: crate::eval::replay::RunReplayKeys::start(
                &crate::api::RunOptions::default(),
            )
            .unwrap(),
            storage_limits: Default::default(),
            code_definitions: None,
            syntax_limits: Default::default(),
            event_observer: None,
            execution: etas_host::execution::ExecutionScope::new_owned(),
            checked: &lowered_fixture_112.runtime,
            plan: &plan,
            host_context: options.host_context,
            model_policy: options.model_policy,
            execution_limits: options.execution_limits,
            cpu_threads: options.cpu_threads,
            runtime: options.runtime.clone(),
            cpu_min_work: options.cpu_min_work,
            consumed_steps: 0,
            current_session: None,
            entry_item: checked.entry.unwrap(),
            entry_args: &[],
        }
        .into_parts();
        let mut eval = EvalContext::new(program, &mut run_state);
        let mut frame = Frame::new(plan.slots.clone());
        let (signal, cost) = measure(|| eval.eval_expr_frame(expr, &mut frame));
        eprintln!("perform entry n={count}: {cost:?}");
        assert!(
            cost.count <= 32,
            "descriptor copies on perform entry: {cost:?}"
        );
        let ControlSignal::Expr(pending) = signal else {
            panic!("pending argument")
        };
        let continuation = perform_args(&pending.continuation).unwrap();
        let Continuation::PerformArgs {
            args,
            evaluated_args,
            ..
        } = continuation
        else {
            unreachable!()
        };
        let planned = checked.hir.exprs[expr].call_arguments().unwrap().clone();
        assert!(std::ptr::eq(args.as_slice(), planned.as_slice()));
        // Suspend at the first operand so the measured snapshot contains only descriptors.
        assert!(evaluated_args.is_empty());
        assert!(evaluated_args.capacity() >= count);
        let (snapshot, capture_cost) =
            measure(|| crate::orchestration::ContinuationSnapshot::capture(continuation).unwrap());
        let (alias, clone_cost) = measure(|| snapshot.clone());
        let (restored, restore_cost) = measure(|| {
            snapshot
                .restore_with(&mut crate::eval::machine::snapshot::RestoreContext::default())
                .unwrap()
        });
        let Continuation::PerformArgs { args, .. } = restored else {
            panic!("restored perform")
        };
        assert!(std::ptr::eq(args.as_slice(), planned.as_slice()));
        for cost in [capture_cost, clone_cost, restore_cost] {
            assert!(
                cost.count < 32 && cost.bytes < 4096,
                "descriptor snapshot copies: {cost:?}"
            );
        }
        eprintln!(
            "perform snapshot n={count}: capture={capture_cost:?}, clone={clone_cost:?}, restore={restore_cost:?}"
        );
        let limits = etas_host::StorageLimits::default();
        let lowered_fixture_113 = crate::testing::lowered(&checked);
        let validator = crate::eval::machine::snapshot::SnapshotValidator::new(
            &lowered_fixture_113.runtime,
            &plan.slots,
            &plan.dispatch,
            &plan.closures,
            &limits,
        );
        let machine = |continuation| crate::orchestration::MachineSnapshot {
            auxiliary: Vec::new(),
            input: None,
            program_owners: Default::default(),
            suspended_programs: Vec::new(),
            frames: vec![crate::orchestration::MachineFrameSnapshot::Continuation { continuation }],
            residual: Default::default(),
        };
        validator.validate_machine(&machine(alias.clone())).unwrap();
        let mut bad = alias.clone();
        let crate::orchestration::ContinuationSnapshot::PerformArgs { args, .. } = &mut bad else {
            unreachable!()
        };
        let HirArg::Named { label, .. } = &mut args[0] else {
            panic!("named")
        };
        label.name = "not_the_checked_parameter".into();
        let error = validator.validate_machine(&machine(bad)).unwrap_err();
        assert!(error.contains("descriptors disagree"), "{error}");
        validator.validate_machine(&machine(alias)).unwrap();

        let HirExpr::Perform { action, span, .. } = &checked.hir.exprs[expr] else {
            unreachable!()
        };
        let (matches, fact_cost) =
            measure(|| eval.performed_action_fact_matches(expr, action, &planned));
        assert!(matches);
        assert_eq!(
            fact_cost.count, 0,
            "action fact query copied descriptors: {fact_cost:?}"
        );
        let mut reordered = planned.clone();
        reordered.swap(0, 1);
        assert!(!eval.performed_action_fact_matches(expr, action, &reordered));
        let mut values = Vec::with_capacity(count);
        values.resize(count / 2, InterpValue::i32(0));
        let pointer = values.as_ptr();
        let (signal, cost) = measure(|| {
            eval.resume_perform_args(
                PerformArgsResume {
                    expr,
                    action: action.as_ref().clone(),
                    type_args: vec![],
                    args: planned.clone(),
                    start_arg_index: count / 2,
                    evaluated_args: values,
                    span: *span,
                },
                &mut frame,
            )
        });
        let ControlSignal::Expr(pending) = signal else {
            panic!("pending resume")
        };
        let Continuation::PerformArgs {
            evaluated_args,
            args,
            ..
        } = perform_args(&pending.continuation).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(evaluated_args.as_ptr(), pointer);
        assert!(std::ptr::eq(args.as_slice(), planned.as_slice()));
        assert!(
            cost.count < 16 && cost.bytes < 1024,
            "partial argument copies: {cost:?}"
        );
    }
}

fn perform_args(value: &Continuation) -> Option<&Continuation> {
    match value {
        Continuation::PerformArgs { .. } => Some(value),
        Continuation::Chain { inner, outer } => perform_args(inner).or_else(|| perform_args(outer)),
        _ => None,
    }
}

#[test]
fn abortive_errors_restore_model_policy_but_resumable_actions_keep_the_scope() {
    let checked = crate::testing::project::checked_project(
        "module app.main; effect Probe { action query() -> i32; } flow probe() -> i32 ![Probe::query] { return perform Probe::query(); } flow main() -> unit ![Error<i32>] { perform Error<i32>::raise(7); }",
    );
    let plan = crate::Interpreter
        .plan(&checked, crate::api::PlanOptions)
        .plan
        .unwrap();
    let (expr, action, error_type, span) = checked
        .hir
        .exprs
        .iter()
        .find_map(|(expr, node)| {
            let HirExpr::Perform { action, span, .. } = node else {
                return None;
            };
            if action.action != "raise" {
                return None;
            }
            let error = checked.effects.performed_actions[&expr]
                .summary
                .escaping_effects
                .effects
                .iter()
                .find_map(|effect| match effect {
                    etas_effects::Effect::Error(ty) => Some(*ty),
                    _ => None,
                })?;
            Some((expr, action.clone(), error, *span))
        })
        .unwrap();
    let (probe_expr, probe, probe_span) = checked
        .hir
        .exprs
        .iter()
        .find_map(|(expr, node)| match node {
            HirExpr::Perform { action, span, .. } if action.action == "query" => {
                Some((expr, action.clone(), *span))
            }
            _ => None,
        })
        .unwrap();
    for abortive in [true, false] {
        let options = RunOptions::default();
        let mut previous = options.model_policy.clone();
        previous.model = etas_host::ModelName("previous".into());
        let mut active = options.model_policy;
        active.model = etas_host::ModelName("active".into());
        let lowered_fixture_114 = crate::testing::lowered(&checked);
        let (program, mut run_state) = EvalContextInput {
            replay_keys: crate::eval::replay::RunReplayKeys::start(
                &crate::api::RunOptions::default(),
            )
            .unwrap(),
            storage_limits: Default::default(),
            code_definitions: None,
            syntax_limits: Default::default(),
            event_observer: None,
            execution: etas_host::execution::ExecutionScope::new_owned(),
            checked: &lowered_fixture_114.runtime,
            plan: &plan,
            host_context: options.host_context,
            model_policy: active.clone(),
            execution_limits: options.execution_limits,
            cpu_threads: options.cpu_threads,
            runtime: options.runtime.clone(),
            cpu_min_work: options.cpu_min_work,
            consumed_steps: 0,
            current_session: None,
            entry_item: checked.entry.unwrap(),
            entry_args: &[],
        }
        .into_parts();
        let mut eval = EvalContext::new(program, &mut run_state);
        let signal = eval.propagate_perform_signal(PendingPerform {
            declined_boundary: None,
            checked_action: None,
            default_boundary: None,
            forwarded_call: None,
            expr: Some(if abortive { expr } else { probe_expr }),
            action: if abortive {
                action.as_ref().clone()
            } else {
                probe.as_ref().clone()
            },
            error_type: abortive.then_some(error_type),
            inference: None,
            args: if abortive {
                vec![InterpValue::i32(7)]
            } else {
                vec![]
            },
            span: if abortive { span } else { probe_span },
            continuation: Continuation::RestoreModelPolicy {
                previous: Box::new(crate::eval::limit::ScopedPolicy {
                    model_stage: previous.clone(),
                    concurrency: None,
                }),
                inner: Continuation::Return.into(),
            },
            residual: None,
        });
        let ControlSignal::Perform(pending) = signal else {
            panic!("pending action")
        };
        if abortive {
            assert_eq!(*eval.task.model_policy, previous);
            assert!(matches!(pending.continuation, Continuation::Return));
        } else {
            assert_eq!(*eval.task.model_policy, active);
            assert!(matches!(
                pending.continuation,
                Continuation::RestoreModelPolicy { .. }
            ));
        }
    }
}
