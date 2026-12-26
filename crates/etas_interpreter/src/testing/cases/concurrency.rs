use super::super::*;

mod callables;
mod shared_runtime;

async fn run(source: &str) -> api::RunResult {
    let checked = checked_project(source);
    Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .unwrap()
}

async fn run_with_cpu_threads(
    checked: &etas_frontend::CheckedProject,
    threads: usize,
    minimum_work: u64,
) -> (api::RunResult, Vec<api::CpuTaskTelemetry>) {
    let observer = std::sync::Arc::new(CpuTelemetry::default());
    let mut options = RunOptions::default();
    options.cpu_threads = std::num::NonZeroUsize::new(threads).expect("CPU threads are non-zero");
    options.cpu_min_work = minimum_work;
    options.event_observer = Some(observer.clone());
    let result = Interpreter
        .run_checked(
            checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &FakeHost::new(HostServiceAvailability::default()),
            options,
        )
        .await
        .unwrap();
    let telemetry = observer.0.lock().unwrap().clone();
    (result, telemetry)
}

#[derive(Debug, Default)]
struct CpuTelemetry(std::sync::Mutex<Vec<api::CpuTaskTelemetry>>);

impl api::RunEventObserver for CpuTelemetry {
    fn observe(&self, _event: &WorkflowEvent) {}
    fn observe_cpu(&self, telemetry: &api::CpuTaskTelemetry) {
        self.0.lock().unwrap().push(telemetry.clone());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn tiny_and_unknown_work_stays_inline_with_multiple_cpu_threads() {
    for expression in ["value + 1", "recursive(value)"] {
        let checked = checked_project(&format!(
            r#"
module app.main;
import std.task.{{run, map_concurrent, Scheduler}};
flow recursive(value: i32) -> i32 {{
    if value == 0 {{ return 1; }}
    return 1 + recursive(value - 1);
}}
flow job(value: i32) -> i32 {{ return {expression}; }}
flow main() -> Array<i32> {{
    return run((scheduler: Scheduler) => {{ return map_concurrent([1, 2], job); }});
}}
"#
        ));
        let (result, telemetry) =
            run_with_cpu_threads(&checked, 4, RunOptions::default().cpu_min_work).await;
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        assert_eq!(
            result.value(),
            Some(&InterpValue::Array(
                vec![InterpValue::i32(2), InterpValue::i32(3)].into()
            ))
        );
        assert!(telemetry.is_empty());
        assert!(
            !result
                .events
                .iter()
                .any(|event| matches!(event, WorkflowEvent::TaskDispatched { .. }))
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn pure_map_tasks_run_on_multiple_cpu_workers_with_stable_output() {
    let checked = checked_project(
        r#"
module app.main;
import std.task.{map_concurrent, run, Scheduler};

flow burn(value: i32) -> i32 {
    var index = 0;
    while index < 20000 {
        index = index + 1;
    }
    return value;
}

flow main() -> bool {
    let mapped = run((scheduler: Scheduler) => {
        return map_concurrent([1, 2, 3, 4], burn);
    });
    return mapped == [1, 2, 3, 4];
}
"#,
    );
    let (inline, _) = run_with_cpu_threads(&checked, 1, 0).await;
    let (parallel, telemetry) = run_with_cpu_threads(&checked, 4, 0).await;

    assert!(inline.diagnostics.is_empty(), "{:#?}", inline.diagnostics);
    assert!(
        parallel.diagnostics.is_empty(),
        "{:#?}",
        parallel.diagnostics
    );
    assert_eq!(inline.value(), Some(&InterpValue::Bool(true)));
    assert_eq!(parallel.value(), inline.value());
    let worker_threads = parallel
        .events
        .iter()
        .filter_map(|event| match event {
            WorkflowEvent::TaskCpuCompleted { worker, .. } => Some(*worker),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        worker_threads.len() >= 2,
        "expected at least two CPU worker threads, got {worker_threads:?}"
    );
    let threads = telemetry
        .iter()
        .filter_map(|metric| metric.thread)
        .collect::<std::collections::HashSet<_>>();
    assert!(
        threads.len() >= 2,
        "OS thread evidence belongs in telemetry"
    );
    let (repeated, _) = run_with_cpu_threads(&checked, 4, 0).await;
    assert_eq!(repeated.value(), parallel.value());
    let mut shapes = Vec::new();
    for result in [&parallel, &repeated] {
        let report = api::codec::run_report_json("run", &[], "main", result).unwrap();
        assert!(!report.to_string().contains("ThreadId("));
        assert_eq!(report["schema"], api::codec::INTERPRETER_REPORT_SCHEMA);
        let dispatches = result
            .events
            .iter()
            .filter_map(|event| match event {
                WorkflowEvent::TaskDispatched {
                    job,
                    dispatch_sequence,
                    ..
                } => Some((*job, *dispatch_sequence)),
                _ => None,
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut next_completion = 0;
        for event in &result.events {
            if let WorkflowEvent::TaskCpuCompleted {
                job,
                worker,
                dispatch_sequence,
                completion_sequence,
                ..
            } = event
            {
                assert_eq!(dispatches[job], *dispatch_sequence);
                assert_eq!(*completion_sequence, next_completion);
                assert!(worker.0 < 4);
                next_completion += 1;
            }
        }
        assert_eq!(next_completion, 4);
        assert_eq!(
            dispatches.values().copied().collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        let mut shape = report["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["layer"] == "cpu_scheduling")
            .map(|event| {
                (
                    event["kind"].as_str().unwrap().to_owned(),
                    event
                        .as_object()
                        .unwrap()
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        shape.sort();
        shapes.push(shape);
    }
    assert!(!shapes[0].is_empty());
    assert_eq!(shapes[0], shapes[1]);
}

#[tokio::test(flavor = "current_thread")]
async fn effectful_map_tasks_stay_on_the_coordinator() {
    let checked = checked_project(
        r#"
module app.main;
import std.effects.Console;
import std.io.println;
import std.task.{map_concurrent, run, Scheduler};

flow report(value: i32) -> i32 ![Console, Error<IOError>] {
    println("task");
    return value;
}

flow main() -> bool ![Console, Error<IOError>, Error<std.runtime.error.BudgetExceeded>, Error<std.task.TaskError>] {
    let mapped = run((scheduler: Scheduler) => {
        return map_concurrent([1, 2], report);
    });
    return mapped == [1, 2];
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let mut options = RunOptions::default();
    options.cpu_threads = std::num::NonZeroUsize::new(4).unwrap();
    options.cpu_min_work = 0;
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &host,
            options,
        )
        .await
        .unwrap();

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::Bool(true)));
    assert_eq!(host.console_call_count(), 2);
    assert!(result.events.iter().all(|event| !matches!(
        event,
        WorkflowEvent::TaskDispatched { .. } | WorkflowEvent::TaskCpuCompleted { .. }
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn cpu_workers_share_the_run_step_budget() {
    let checked = checked_project(
        r#"
module app.main;
import std.task.{map_concurrent, run, Scheduler};
flow burn(value: i32) -> i32 {
    var index = 0;
    while index < 10000 { index = index + 1; }
    return value;
}
flow main() -> Array<i32> {
    return run((scheduler: Scheduler) => { return map_concurrent([1, 2, 3, 4], burn); });
}
"#,
    );
    let mut options = RunOptions::default();
    options.cpu_threads = std::num::NonZeroUsize::new(4).unwrap();
    options.cpu_min_work = 0;
    options.execution_limits.max_steps = std::num::NonZeroU64::new(2000);
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &FakeHost::new(HostServiceAvailability::default()),
            options,
        )
        .await
        .unwrap();
    assert!(result.value().is_none());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("steps (2000)"))
    );
}

#[derive(Debug)]
struct CpuDispatchObserver(std::sync::Arc<tokio::sync::Notify>);

impl api::RunEventObserver for CpuDispatchObserver {
    fn observe(&self, event: &WorkflowEvent) {
        if matches!(event, WorkflowEvent::TaskDispatched { .. }) {
            self.0.notify_one();
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cpu_workers_stop_with_their_parent_execution_scope() {
    let checked = checked_project(
        r#"
module app.main;
import std.task.{map_concurrent, run, Scheduler};
flow burn(value: i32) -> i32 {
    while true {}
    return value;
}
flow main() -> Array<i32> {
    return run((scheduler: Scheduler) => { return map_concurrent([1, 2, 3, 4], burn); });
}
"#,
    );
    let dispatched = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut options = RunOptions::default();
    options.cpu_threads = std::num::NonZeroUsize::new(4).unwrap();
    options.cpu_min_work = 0;
    options.event_observer = Some(std::sync::Arc::new(CpuDispatchObserver(dispatched.clone())));
    let host = FakeHost::new(HostServiceAvailability::default());
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        options,
    );
    let control = invocation.control();
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            dispatched.notified().await;
            control
                .stop(etas_host::execution::CancellationReason::Requested)
                .unwrap();
        })
    })
    .await
    .expect("CPU tasks must stop at a safe point");
    let result = result.unwrap();
    assert!(matches!(result.outcome, api::RunOutcome::Cancelled(_)));
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
}

#[tokio::test(flavor = "current_thread")]
async fn handler_scheduler_serializes_conflicting_console_actions() {
    let checked = checked_project(include_str!(
        "../../../examples/handler_scheduler_speedup.es"
    ));
    let mut host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let gate = host.pause_console_completion();
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![InterpValue::Bool(true)],
        &host,
        RunOptions::default(),
    );

    let (scheduled, serialized) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            let mut serialized = true;
            for expected in 1..=4 {
                while host.console_call_count() < expected {
                    gate.started.notified().await;
                }
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
                serialized &= host.console_call_count() == expected;
                gate.release.add_permits(1);
            }
            serialized
        })
    })
    .await
    .expect("serialized Console tasks should complete");
    let scheduled = scheduled.unwrap();

    assert!(
        scheduled.diagnostics.is_empty(),
        "{:#?}",
        scheduled.diagnostics
    );
    assert!(serialized, "conflicting Console actions overlapped");
    assert_eq!(scheduled.value(), Some(&InterpValue::i32(4)));
    assert_eq!(host.console_call_count(), 4);
    assert_eq!(
        scheduled
            .events
            .iter()
            .filter(|event| matches!(
                event,
                WorkflowEvent::ContinuationConsumed { kind, .. } if kind == "park"
            ))
            .count(),
        4,
        "each await must be scheduled by the Handler"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn structured_task_start_and_await_execute_through_the_scheduler() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let task = start(() => { return 42; });
        return await(task);
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(42)));
}

#[tokio::test(flavor = "current_thread")]
async fn repeated_await_reads_the_cached_terminal_value() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let task = start(() => { return 20; });
        let first = await(task);
        let second = await(task);
        return first + second;
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(40)));
}

#[tokio::test(flavor = "current_thread")]
async fn task_join_and_map_concurrent_preserve_input_order() {
    let result = run(r#"
module app.main;
import std.task.{run, join, map_concurrent, Scheduler};
flow main() -> bool {
    return run((scheduler: Scheduler) => {
        let (number, text) = join((
            () => { return 41; },
            () => { return "ok"; }
        ));
        let mapped = map_concurrent([1, 2, 3], (value: i32) => {
            return value * 2;
        });
        let joined = join([() => { return 2; }, () => { return 4; }]);
        return number == 41
            && text == "ok"
            && mapped == [2, 4, 6]
            && joined == [2, 4];
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::Bool(true)));
}

#[tokio::test(flavor = "current_thread")]
async fn task_error_combinators_keep_typed_errors_as_data() {
    let result = run(r#"
module app.main;
import std.task.{run, try_join, collect, race, map_concurrent_collect, Scheduler};

flow one() -> i32 ![Error<i32>] {
    if 1 == 0 { return perform Error<i32>::raise(1); }
    return 1;
}
flow fail_seven() -> i32 ![Error<i32>] { return perform Error<i32>::raise(7); }
flow fail_three() -> i32 ![Error<i32>] { return perform Error<i32>::raise(3); }
flow nine() -> i32 ![Error<i32>] {
    if 9 == 0 { return perform Error<i32>::raise(9); }
    return 9;
}
flow race_job(value: i32, fails: bool) -> () -> i32 ![Error<i32>] {
    return () => {
        if fails { return perform Error<i32>::raise(value); }
        return value;
    };
}

flow map_value(value: i32) -> i32 ![Error<i32>] {
    if value < 0 { return perform Error<i32>::raise(0 - value); }
    return value * 10;
}

flow main() -> (Result<Array<i32>, i32>, Array<Result<i32, i32>>, i32, Array<Result<i32, i32>>) ![Error<i32>, Error<std.runtime.error.BudgetExceeded>, Error<std.task.TaskError>] {
    return run((scheduler: Scheduler) => {
        let failed = try_join([one, fail_seven]);
        let collected = collect([fail_three, nine]);
        let winner = race<i32, i32>([race_job(5, true), race_job(11, false)]);
        let mapped = map_concurrent_collect<i32, i32, i32>([1, -2, 3], map_value);
        return (failed, collected, winner, mapped);
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    let expected = InterpValue::Tuple(
        vec![
            InterpValue::Variant {
                name: "Err".into(),
                fields: vec![InterpValue::i32(7)].into(),
            },
            InterpValue::Array(
                vec![
                    InterpValue::Variant {
                        name: "Err".into(),
                        fields: vec![InterpValue::i32(3)].into(),
                    },
                    InterpValue::Variant {
                        name: "Ok".into(),
                        fields: vec![InterpValue::i32(9)].into(),
                    },
                ]
                .into(),
            ),
            InterpValue::i32(11),
            InterpValue::Array(
                vec![
                    InterpValue::Variant {
                        name: "Ok".into(),
                        fields: vec![InterpValue::i32(10)].into(),
                    },
                    InterpValue::Variant {
                        name: "Err".into(),
                        fields: vec![InterpValue::i32(2)].into(),
                    },
                    InterpValue::Variant {
                        name: "Ok".into(),
                        fields: vec![InterpValue::i32(30)].into(),
                    },
                ]
                .into(),
            ),
        ]
        .into(),
    );
    assert_eq!(result.value(), Some(&expected));
}

#[tokio::test(flavor = "current_thread")]
async fn task_run_settles_unawaited_children_before_returning() {
    let checked = checked_project(
        r#"
module app.main;
import std.io.println;
import std.task.{run, start, Scheduler};
flow main() -> i32 {
    let done = run((scheduler: Scheduler) => {
        let child = start(() => {
            println("child")?;
            return 1;
        });
        return;
    });
    println("after")?;
    return 7;
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(7)));
    assert_eq!(host.stdout_text(), "child\nafter\n");
}

#[tokio::test(flavor = "current_thread")]
async fn child_failure_cancels_a_sibling_waiting_on_host_io() {
    let checked = checked_project(
        r#"
module app.main;
import std.io.println;
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let blocked = start(() => {
            println("blocked")?;
            return 1;
        });
        let failed = start(() => {
            let one: i32 = 1;
            return one / 0;
        });
        return await(blocked) + await(failed);
    });
}
"#,
    );
    let mut host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let gate = host.pause_console_completion();
    let execution = Interpreter
        .create_run(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &host,
            RunOptions::default(),
        )
        .execute();
    tokio::pin!(execution);
    tokio::select! {
        result = &mut execution => panic!(
            "scope returned before its Host operation started cleanup: {:#?}",
            result.unwrap().events
        ),
        () = gate.started.notified() => {}
    }
    gate.release.add_permits(1);
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), execution)
        .await
        .expect("cancelled Host I/O cleanup should settle after completion")
        .unwrap();

    assert!(result.value().is_none());
    assert!(result.diagnostics.iter().any(|diagnostic| {
        diagnostic.message.contains("numeric division failed")
            && diagnostic.message.contains("divisor is zero")
    }));
    assert_eq!(host.console_call_count(), 1);
    assert!(result.events.iter().any(|event| matches!(
        event,
        WorkflowEvent::ScopeExited { outcome, .. } if outcome == "failed"
    )));
    assert!(result.events.iter().any(|event| matches!(
        event,
        WorkflowEvent::TaskCancellationRequested { reason, .. } if reason == "ChildFailed"
    )));
    assert!(
        result
            .events
            .iter()
            .any(|event| matches!(event, WorkflowEvent::TaskCleanupCompleted { .. }))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn nested_task_runs_publish_owned_scope_lifetimes() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((outer: Scheduler) => {
        return run((inner: Scheduler) => {
            let task = start(() => { return 31; });
            return await(task);
        });
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(31)));
    let entered = result
        .events
        .iter()
        .filter_map(|event| {
            let WorkflowEvent::ScopeEntered { scope, parent, .. } = event else {
                return None;
            };
            Some((*scope, *parent))
        })
        .collect::<Vec<_>>();
    assert_eq!(entered.len(), 2);
    assert_eq!(entered[1].1, entered[0].0);
    assert_eq!(
        result
            .events
            .iter()
            .filter(|event| matches!(event, WorkflowEvent::ScopePolicy { policy, .. } if policy == "run"))
            .count(),
        2
    );
    assert_eq!(
        result
            .events
            .iter()
            .filter(|event| matches!(event, WorkflowEvent::ScopeResolved { .. }))
            .count(),
        2
    );
    assert_eq!(
        result
            .events
            .iter()
            .filter(|event| matches!(event, WorkflowEvent::ScopeBudgetObserved { .. }))
            .count(),
        2
    );
    let exited = result
        .events
        .iter()
        .filter_map(|event| {
            let WorkflowEvent::ScopeExited { scope, outcome } = event else {
                return None;
            };
            Some((*scope, outcome.as_str()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        exited,
        vec![(entered[1].0, "completed"), (entered[0].0, "completed")]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn model_task_inside_async_handler_resumes_its_parked_continuation() {
    let checked = checked_project(
        r#"
module app.main;
import std.task.{run, start, await, Scheduler};
import std.task.scheduler.park;
agent Solver(input: string) -> string {
    return perform infer(Prompt::new().data(input));
}
flow main() -> string {
    return run((scheduler: Scheduler) => {
        return handle {
            let task = start(() => { return Solver::run("hello"); });
            await(task)
        } with {
            Async::await(task) as k => { park(scheduler, task, k); }
        };
    });
}
"#,
    );
    for threads in [1, 4] {
        let host = FakeHost::new(availability(&[HostRequirementKind::Agentic]));
        host.seed_model_response_text("ok");
        let mut options = RunOptions::default();
        options.cpu_threads = std::num::NonZeroUsize::new(threads).unwrap();
        options
            .host_context
            .authority
            .grants
            .push(HostActionGrant::allow("Agentic", "infer"));
        let result = Interpreter
            .run_checked(
                &checked,
                EntryPoint {
                    item: checked.entry.unwrap(),
                },
                vec![],
                &host,
                options,
            )
            .await
            .unwrap();
        assert!(
            result.diagnostics.is_empty(),
            "{threads} threads: {:#?}",
            result.diagnostics
        );
        assert_eq!(result.value(), Some(&InterpValue::String("ok".into())));
        assert_eq!(host.model_call_count(), 1);
        for transfer in [false, true] {
            assert_eq!(
                result
                    .events
                    .iter()
                    .filter(|event| match event {
                        WorkflowEvent::ContinuationConsumed { kind, .. } if !transfer =>
                            kind == "park",
                        WorkflowEvent::ContinuationTransferred { kind, .. } if transfer =>
                            kind == "park",
                        _ => false,
                    })
                    .count(),
                1
            );
        }
        assert!(
            !result
                .events
                .iter()
                .any(|event| matches!(event, WorkflowEvent::TaskDispatched { .. }))
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn custom_scheduler_park_resumes_after_task_completion() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
import std.task.scheduler.park;
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let task = start(() => { return 7; });
        let resumed = handle { await(task) } with {
            Async::await(waited) as k => {
                park(scheduler, waited, k);
            }
        };
        return resumed + 1;
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(8)));
}

#[tokio::test(flavor = "current_thread")]
async fn custom_scheduler_park_observes_an_already_completed_task() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
import std.task.scheduler.park;
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let task = start(() => { return 11; });
        let completed = await(task);
        return handle { await(task) } with {
            Async::await(waited) as k => {
                park(scheduler, waited, k);
            }
        };
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(11)));
}

#[tokio::test(flavor = "current_thread")]
async fn custom_scheduler_requeue_resumes_with_the_supplied_value() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
import std.task.scheduler.requeue;
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        handle { perform Async::yield() } with {
            Async::yield() as k => {
                requeue(scheduler, k, ());
            }
        };
        return 19;
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(19)));
}

#[tokio::test(flavor = "current_thread")]
async fn structured_task_trace_records_park_wakeup_and_transfer_order() {
    let result = run(r#"
module app.main;
import std.task.{run, start, await, Scheduler};
import std.task.scheduler.{park, requeue};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let slow = start(() => {
            handle { perform Async::yield() } with {
                Async::yield() as k => {
                    requeue(scheduler, k, ());
                }
            };
            return 7;
        });
        let waiter = start(() => {
            return handle { await(slow) } with {
                Async::await(waited) as k => {
                    park(scheduler, waited, k);
                }
            };
        });
        return await(waiter);
    });
}
"#)
    .await;

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(7)));

    let consumed = result
        .events
        .iter()
        .position(|event| {
            matches!(
                event,
                WorkflowEvent::ContinuationConsumed { kind, .. } if kind == "park"
            )
        })
        .expect("waiter task should consume its one-shot continuation");
    let (transferred, waiter_task) = result
        .events
        .iter()
        .enumerate()
        .find_map(|(index, event)| {
            let WorkflowEvent::ContinuationTransferred {
                task: Some(task),
                kind,
                ..
            } = event
            else {
                return None;
            };
            (kind == "park").then_some((index, *task))
        })
        .expect("waiter task should transfer its continuation to park");
    let (parked, slow_task) = result
        .events
        .iter()
        .enumerate()
        .find_map(|(index, event)| {
            let WorkflowEvent::TaskParked {
                task, waiting_on, ..
            } = event
            else {
                return None;
            };
            (*task == waiter_task).then_some((index, *waiting_on))
        })
        .expect("waiter task should park on the slow task");
    let ready = result
        .events
        .iter()
        .position(
            |event| matches!(event, WorkflowEvent::TaskReady { task, .. } if *task == waiter_task),
        )
        .expect("waiter task should become ready after the slow task settles");
    let settled = result
        .events
        .iter()
        .position(|event| {
            matches!(
                event,
                WorkflowEvent::TaskSettled {
                    task,
                    outcome,
                    ..
                } if *task == waiter_task && outcome == "completed"
            )
        })
        .expect("waiter task should settle after resumption");
    assert!(consumed < parked && parked < transferred && transferred < ready && ready < settled);
    assert_ne!(waiter_task, slow_task);
}

#[tokio::test(flavor = "current_thread")]
async fn conflicting_console_siblings_hold_the_serial_scope_slot() {
    let checked = checked_project(
        r#"
module app.main;
import std.io.println;
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let first = start(() => {
            println("first")?;
            return 1;
        });
        let second = start(() => {
            println("second")?;
            return 2;
        });
        return await(first) + await(second);
    });
}
"#,
    );
    let mut host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let gate = host.pause_console_completion();
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        RunOptions::default(),
    );

    let (result, serialized) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            while host.console_call_count() < 1 {
                gate.started.notified().await;
            }
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            let serialized = host.console_call_count() == 1;
            gate.release.add_permits(1);
            while host.console_call_count() < 2 {
                gate.started.notified().await;
            }
            gate.release.add_permits(1);
            serialized
        })
    })
    .await
    .expect("serialized sibling Host operations should complete");
    let result = result.unwrap();

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert!(
        serialized,
        "conflicting Console siblings overlapped, observed {} calls",
        host.console_call_count()
    );
    assert_eq!(result.value(), Some(&InterpValue::i32(3)));
    assert_eq!(host.console_call_count(), 2);
    assert_eq!(host.stdout_text(), "first\nsecond\n");
}

#[tokio::test(flavor = "current_thread")]
async fn the_root_waiting_on_console_keeps_driving_its_children() {
    let checked = checked_project(
        r#"
module app.main;
import std.io.println;
import std.task.{run, start, await, Scheduler};
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let child = start(() => {
            println("child")?;
            return 2;
        });
        println("root")?;
        return await(child) + 1;
    });
}
"#,
    );
    let mut host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let gate = host.pause_console_completion();
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        RunOptions::default(),
    );

    let (result, both_started) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            let both_started = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                while host.console_call_count() < 2 {
                    gate.started.notified().await;
                }
            })
            .await
            .is_ok();
            gate.release.add_permits(2);
            both_started
        })
    })
    .await
    .expect("the child Host operation should start while the root operation is pending");
    let result = result.unwrap();

    assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    assert!(
        both_started,
        "expected root and child Console calls, observed {}",
        host.console_call_count()
    );
    assert_eq!(result.value(), Some(&InterpValue::i32(3)));
    assert_eq!(host.console_call_count(), 2);
    assert_eq!(host.stdout_text(), "root\nchild\n");
}

#[tokio::test(flavor = "current_thread")]
async fn caller_handler_resumes_a_run_task_and_continues_both_bodies() {
    let result = run(r#"
module app.main;
import std.task.{Scheduler, run};
effect Probe { action value() -> i32; }
flow scheduled(scheduler: Scheduler) -> i32 ![Probe::value] {
    let value = perform Probe::value();
    return value + 2;
}
flow main() -> i32 {
    let result = handle { run(scheduled) } with { Probe::value() => { resume 40; } };
    return result + 1;
}
"#)
    .await;
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(43)));
}

#[tokio::test(flavor = "current_thread")]
async fn synchronous_run_owner_keeps_outer_binding_identity_through_checkpoint() {
    let source = r#"
module app.main;
import std.task.{Scheduler, run};
import std.runtime.checkpoint;
effect Probe { action keep(callback: () -> i32 ![]) -> i32; }
flow main() -> i32 {
    var n = 0;
    let result = handle { run((scheduler: Scheduler) => {
        n = n + 1;
        var inner = n;
        return perform Probe::keep(() => inner);
    }) } with { Probe::keep(callback) => {
        checkpoint("run owner binding");
        resume 1;
    } };
    return result + n;
}
"#;
    let checked = checked_project(source);
    let host = FakeHost::new(HostServiceAvailability {
        checkpoint: true,
        ..HostServiceAvailability::default()
    });
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(2)));
    let artifact =
        api::codec::checkpoint_artifact_json(&["main.es".into()], "main", &result.checkpoints[0])
            .unwrap();
    let saved =
        api::codec::checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime)
            .unwrap();
    let resumed = Interpreter
        .resume_checkpoint(&checked, &saved, &host, RunOptions::default())
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), result.value());
}

#[tokio::test(flavor = "current_thread")]
async fn caller_handler_rejects_a_payload_retaining_the_childs_local_var() {
    let result = run(r#"
module app.main;
import std.task.{Scheduler, run, start, await};
effect Probe { action use(callback: () -> i32 ![]) -> i32; }
flow independent() -> i32 ![Probe::use] {
    var n = 0;
    let answer = perform Probe::use(() => { n = n + 1; return n; });
    return n + answer;
}
flow main() -> i32 {
    return handle { run((scheduler: Scheduler) => { return await(start(independent)); }) } with {
        Probe::use(callback) => { resume 0; }
    };
}
"#)
    .await;
    assert!(result.value().is_none());
    assert!(
        result.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .message
                .contains("task action payload captures a local var")
        }),
        "{:?}",
        result.diagnostics
    );
}

#[tokio::test(flavor = "current_thread")]
async fn caller_handler_finish_cancels_the_run_task_and_returns_the_handle_answer() {
    let result = run(r#"
module app.main;
import std.task.{Scheduler, run};
effect Probe { action value() -> i32; }
flow scheduled(scheduler: Scheduler) -> i32 ![Probe::value] { return perform Probe::value(); }
flow main() -> string {
    return handle { run(scheduled); "normal" } with { Probe::value() => { finish "finished"; } };
}
"#)
    .await;
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value(),
        Some(&InterpValue::String("finished".into()))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn caller_handler_uses_the_nearest_scheduled_parent() {
    let result = run(r#"
module app.main;
import std.task.{Scheduler, run, start, await};
effect Probe { action value() -> i32; }
flow main() -> i32 {
    return handle { run((scheduler: Scheduler) => {
        let result = handle {
            let child = start(() => { let value = perform Probe::value(); return value + 2; });
            await(child)
        } with { Probe::value() => { resume 40; } };
        return result + 1;
    }) } with { Probe::value() => { resume 99; } };
}
"#)
    .await;
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(43)));
}

#[tokio::test(flavor = "current_thread")]
async fn caller_handler_finish_keeps_its_scheduled_owner_running() {
    let result = run(r#"
module app.main;
import std.task.{Scheduler, run, start, await};
effect Probe { action value() -> i32; }
flow main() -> string {
    return run((scheduler: Scheduler) => {
        let answer = handle {
            let child = start(() => { return perform Probe::value(); });
            await(child); "normal"
        } with { Probe::value() => { finish "finished"; } };
        if answer == "finished" { return "continued"; } return "wrong";
    });
}
"#)
    .await;
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(
        result.value(),
        Some(&InterpValue::String("continued".into()))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn caller_task_handler_checkpoint_resumes_under_independently_checked_source() {
    const SOURCE: &str = r#"
module app.main;
import std.task.{run, Scheduler};
import std.runtime.checkpoint.checkpoint;
effect Query { action<T> next(value: T) -> T; }
flow identity<Value>(value: Value) -> Value { return value; }
flow scheduled(scheduler: Scheduler) -> i32 ![Query::next] {
    let value = perform Query::next(40);
    return value + 2;
}
flow dispatch() -> i32 ![Query::next] { return run(scheduled); }
flow parent(scheduler: Scheduler) -> i32 ![] {
    let value = handle { dispatch() } with {
        Query::next(value) => { checkpoint("nested-handler"); resume identity(value); }
    };
    return value + 1;
}
flow main() -> i32 ![] {
    let value = handle { dispatch() } with {
        Query::next(value) => { checkpoint("caller-handler"); resume identity(value); }
    };
    return value + run(parent) + 1;
}
"#;
    let checked = checked_project(SOURCE);
    let host = FakeHost::new(HostServiceAvailability {
        checkpoint: true,
        ..Default::default()
    });
    let first = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);
    assert_eq!(first.value(), Some(&InterpValue::i32(86)));
    assert_eq!(first.checkpoints.len(), 2);
    for (index, saved) in first.checkpoints.iter().enumerate() {
        let artifact = api::codec::checkpoint_artifact_json(&[], "main", saved).unwrap();
        let bytes = api::codec::checkpoint_file_to_bytes(artifact, Default::default()).unwrap();
        let artifact = api::codec::checkpoint_file_from_bytes(&bytes, Default::default()).unwrap();
        let current = checked_project(SOURCE);
        let revisions = std::sync::Arc::new(api::code::PreparedRevisionSet::new(
            crate::testing::lowered(&current.clone()).runtime.clone(),
        ));
        let checkpoint = api::codec::checkpoint_from_json_with_revisions(
            &Default::default(),
            &artifact,
            &crate::testing::lowered(&current).runtime,
            Some(&revisions),
        )
        .unwrap();
        let resumed = Interpreter
            .resume_checkpoint(
                &current,
                &checkpoint,
                &host,
                RunOptions {
                    checkpoint_revisions: Some(revisions),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
        assert_eq!(resumed.value(), first.value());
        assert_eq!(
            resumed.checkpoints.len(),
            first.checkpoints.len() - index - 1
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ready_parent_keeps_its_nearest_handler_and_restores_its_completed_wait() {
    const SOURCE: &str = r#"module app.main;
import std.task.{run, start, await, Scheduler};
import std.runtime.checkpoint.checkpoint;
effect Probe { action value() -> i32; }
flow main() -> i32 {
    return handle { run((scheduler: Scheduler) => {
        return handle {
            let ready = start(() => { return 1; });
            let requesting = start(() => { return perform Probe::value(); });
            let first = await(ready);
            first + await(requesting) + 2
        } with { Probe::value() => { checkpoint("ready-parent"); resume 40; } };
    }) } with { Probe::value() => { resume 99; } };
}
"#;
    let checked = checked_project(SOURCE);
    let host = FakeHost::new(HostServiceAvailability {
        checkpoint: true,
        ..Default::default()
    });
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![],
            &host,
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(43)));
    assert_eq!(result.checkpoints.len(), 1);
    let artifact =
        api::codec::checkpoint_artifact_json(&[], "main", &result.checkpoints[0]).unwrap();
    let bytes = api::codec::checkpoint_file_to_bytes(artifact, Default::default()).unwrap();
    let artifact = api::codec::checkpoint_file_from_bytes(&bytes, Default::default()).unwrap();
    let current = checked_project(SOURCE);
    let revisions = std::sync::Arc::new(api::code::PreparedRevisionSet::new(
        crate::testing::lowered(&current.clone()).runtime.clone(),
    ));
    let checkpoint = api::codec::checkpoint_from_json_with_revisions(
        &Default::default(),
        &artifact,
        &crate::testing::lowered(&current).runtime,
        Some(&revisions),
    )
    .unwrap();
    let resumed = Interpreter
        .resume_checkpoint(
            &current,
            &checkpoint,
            &host,
            RunOptions {
                checkpoint_revisions: Some(revisions),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), result.value());
    assert!(resumed.checkpoints.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn host_waiting_parent_handles_a_child_while_its_arm_also_waits_on_host() {
    const SOURCE: &str = r#"module app.main;
import std.io.println;
import std.runtime.checkpoint.checkpoint;
import std.task.{run, start, await, Scheduler};
effect Probe { action value() -> i32; }
flow main() -> i32 {
    return handle { run((scheduler: Scheduler) => {
        return handle {
            let child = start(() => { return perform Probe::value(); });
            println("owner")?;
            await(child) + 1
        } with { Probe::value() => { println("handler")?; checkpoint("host-owner"); resume 40; } };
    }) } with { Probe::value() => { resume 99; } };
}
"#;
    let checked = checked_project(SOURCE);
    let mut host = FakeHost::new(HostServiceAvailability {
        checkpoint: true,
        ..availability(&[HostRequirementKind::Console])
    });
    let gate = host.pause_console_completion();
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        RunOptions::default(),
    );
    let (result, both_started) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            let both_started = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                while host.console_call_count() < 2 {
                    gate.started.notified().await;
                }
            })
            .await
            .is_ok();
            gate.release.add_permits(2);
            both_started
        })
    })
    .await
    .expect("owner and Handler Host operations should settle");
    let result = result.unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert!(
        both_started,
        "the nearest Handler must run before the owner's Host reply"
    );
    assert_eq!(result.value(), Some(&InterpValue::i32(41)));
    assert_eq!(host.console_call_count(), 2);
    assert_eq!(host.stdout_text(), "owner\nhandler\n");
    assert_eq!(result.checkpoints.len(), 1);
    let artifact =
        api::codec::checkpoint_artifact_json(&[], "main", &result.checkpoints[0]).unwrap();
    let bytes = api::codec::checkpoint_file_to_bytes(artifact, Default::default()).unwrap();
    let artifact = api::codec::checkpoint_file_from_bytes(&bytes, Default::default()).unwrap();
    let current = checked_project(SOURCE);
    let revisions = std::sync::Arc::new(api::code::PreparedRevisionSet::new(
        crate::testing::lowered(&current.clone()).runtime.clone(),
    ));
    let checkpoint = api::codec::checkpoint_from_json_with_revisions(
        &Default::default(),
        &artifact,
        &crate::testing::lowered(&current).runtime,
        Some(&revisions),
    )
    .unwrap();
    let resumed = Interpreter
        .resume_checkpoint(
            &current,
            &checkpoint,
            &host,
            RunOptions {
                checkpoint_revisions: Some(revisions),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), result.value());
    assert!(resumed.checkpoints.is_empty());
    assert_eq!(
        host.console_call_count(),
        2,
        "restoring a settled Host wait must not replay I/O"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn host_waiting_parent_can_finish_its_handler_and_keep_its_next_host_operation() {
    let checked = checked_project(
        r#"module app.main;
import std.io.println;
import std.task.{run, start, await, Scheduler};
effect Probe { action value() -> i32; }
flow main() -> i32 {
    return run((scheduler: Scheduler) => {
        let value = handle {
            let child = start(() => { return perform Probe::value(); });
            println("abandoned")?;
            await(child)
        } with { Probe::value() => { finish 40; } };
        println("continuing")?;
        return value + 1;
    });
}
"#,
    );
    let mut host = FakeHost::new(availability(&[HostRequirementKind::Console]));
    let gate = host.pause_console_completion();
    gate.pending_calls
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        RunOptions::default(),
    );
    let control = invocation.control();
    let (result, both_started) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            let started = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                while host.console_call_count() < 2 {
                    gate.started.notified().await;
                }
            })
            .await
            .is_ok();
            if started {
                let signals = gate.signals.lock().unwrap();
                assert!(
                    signals[0].is_cancelled(),
                    "finish cancels its abandoned Host wait"
                );
                assert!(
                    !signals[1].is_cancelled(),
                    "the continuing caller retains its authority"
                );
            }
            gate.release.add_permits(2);
            started
        })
    })
    .await
    .expect("finish must drain the old supervisor and complete the continuing caller");
    let result = result.unwrap();
    assert!(
        both_started,
        "the caller must continue before the abandoned Host reply"
    );
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(41)));
    assert_eq!(host.stdout_text(), "abandoned\ncontinuing\n");
    let original = result
        .events
        .iter()
        .find_map(|event| match event {
            WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestStarted {
                id,
                kind: etas_host::HostRequestKind::Console,
                ..
            }) => Some(*id),
            _ => None,
        })
        .unwrap();
    let finished = result.events.iter().position(|event| matches!(event,
        WorkflowEvent::HostTrace(etas_host::TraceEvent::HostRequestFinished { id, .. }) if *id == original)).unwrap();
    let owner = result
        .events
        .iter()
        .find_map(|event| match event {
            WorkflowEvent::TaskSettled { task, outcome, .. } if outcome == "completed" => {
                Some(*task)
            }
            _ => None,
        })
        .unwrap();
    let cleaned = result
        .events
        .iter()
        .position(|event| {
            matches!(event,
        WorkflowEvent::TaskCleanupCompleted { task, .. } if *task == owner)
        })
        .unwrap();
    assert!(
        finished < cleaned,
        "the task retains resources until its abandoned Host supervisor settles"
    );
    let report = control.join().await.unwrap();
    assert!(matches!(
        report.outcome(),
        etas_host::execution::ScopeOutcome::Completed
    ));
    assert_eq!(report.operations().len(), 2);
    assert!(
        report
            .operations()
            .iter()
            .all(|operation| operation.outcome().is_some())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn root_handler_keeps_two_child_host_waits_and_restores_the_older_one() {
    const SOURCE: &str = r#"module app.main;
import std.io.println;
import std.task.{run, start, await, Scheduler};
import std.runtime.checkpoint.checkpoint;
effect Probe { action value(value: i32) -> i32; }
flow main() -> i32 {
    var handled = 0;
    let result = handle { run((scheduler: Scheduler) => {
        let first = start(() => { return perform Probe::value(1); });
        let second = start(() => { return perform Probe::value(2); });
        return await(first) + await(second);
    }) } with { Probe::value(value) => {
        handled = handled + 1;
        println("handler")?;
        if value == 2 { checkpoint("root-host-owner"); }
        resume value;
    } };
    if handled != 2 { return 99; }
    return result;
}
"#;
    let checked = checked_project(SOURCE);
    let mut host = FakeHost::new(HostServiceAvailability {
        checkpoint: true,
        ..availability(&[HostRequirementKind::Console])
    });
    let gate = host.pause_console_completion();
    let invocation = Interpreter.create_run(
        &checked,
        EntryPoint {
            item: checked.entry.unwrap(),
        },
        vec![],
        &host,
        RunOptions::default(),
    );
    let (result, both_started) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(invocation.execute(), async {
            let started = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                while host.console_call_count() < 2 {
                    gate.started.notified().await;
                }
            })
            .await
            .is_ok();
            gate.release.add_permits(2);
            started
        })
    })
    .await
    .expect("the root Handler must service both children while Host work is pending");
    let result = result.unwrap();
    assert!(
        both_started,
        "the root must not wait for the older reply before serving another child: {:?}, {:?}",
        result.diagnostics, result.events
    );
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(3)));
    assert_eq!(result.checkpoints.len(), 1);
    let artifact =
        api::codec::checkpoint_artifact_json(&[], "main", &result.checkpoints[0]).unwrap();
    let bytes = api::codec::checkpoint_file_to_bytes(artifact, Default::default()).unwrap();
    let artifact = api::codec::checkpoint_file_from_bytes(&bytes, Default::default()).unwrap();
    let current = checked_project(SOURCE);
    let revisions = std::sync::Arc::new(api::code::PreparedRevisionSet::new(
        crate::testing::lowered(&current.clone()).runtime.clone(),
    ));
    let checkpoint = api::codec::checkpoint_from_json_with_revisions(
        &Default::default(),
        &artifact,
        &crate::testing::lowered(&current).runtime,
        Some(&revisions),
    )
    .unwrap();
    let resumed = Interpreter
        .resume_checkpoint(
            &current,
            &checkpoint,
            &host,
            RunOptions {
                checkpoint_revisions: Some(revisions),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), result.value());
    assert_eq!(host.console_call_count(), 2);
}
