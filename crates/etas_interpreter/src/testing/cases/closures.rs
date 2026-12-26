use super::super::*;
use crate::{
    api::codec::{checkpoint_artifact_json, checkpoint_from_json},
    control::CallTarget,
};

#[tokio::test(flavor = "current_thread")]
async fn run_checked_preserves_callback_returned_from_argument_factory() {
    let checked = checked_project(
        r#"
module app.main;
type Cursor<T> = { next: () -> Option<(T, Cursor<T>)> ![] };
impl Cursor<T> {
    public flow empty() -> Cursor<T> ![] {
        return Cursor { next= () => None };
    }
    public flow bind<U>(self, factory: (T) -> Cursor<U> ![]) -> Cursor<U> ![] {
        return Cursor { next= () => match (self.next)() {
            None => None,
            Some((value, _)) => ((factory(value)).next)(),
        } };
    }
}
flow main() -> i32 ![] {
    let input: Cursor<i32> = Cursor { next= () => Some((7, Cursor::empty())) };
    let mapped = input.bind((value: i32) => Cursor {
        next= () => Some((value + 1, Cursor::empty()))
    });
    return match (mapped.next)() {
        Some((value, _)) => value,
        None => 0,
    };
}
"#,
    );
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            Vec::new(),
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&value::InterpValue::i32(8)));
}

#[tokio::test(flavor = "current_thread")]
async fn run_checked_preserves_callbacks_through_composed_record_updates() {
    let checked = checked_project(
        r#"
module app.main;
type Cell<T> = { value: Option<T>, callback: () -> i32 ![] };
impl Cell<T> {
    public flow push(self, value: T) -> Cell<T> ![] {
        return Cell { value= Some(value), callback= self.callback };
    }
    public flow pop(self) -> (Cell<T>, Option<T>) ![] {
        return (Cell { value= None, callback= self.callback }, self.value);
    }
    public flow push_pop(self, value: T) -> (Cell<T>, T) ![] {
        let inserted = self.push(value);
        let (remaining, value) = inserted.pop();
        return (remaining, value.unwrap());
    }
}
flow main() -> i32 ![] {
    let initial: Cell<i32> = Cell { value= None, callback= () => 34 };
    let (cell, value) = initial.push_pop(8);
    return (cell.callback)() + value;
}
"#,
    );
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            Vec::new(),
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&value::InterpValue::i32(42)));
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_lambdas_and_handler_share_the_original_var_and_keep_let_snapshots() {
    let source = r#"
module app.main;
effect Counter { action tick() -> unit; }
flow twice(increment: () -> i32 ![]) -> i32 ![] {
    let first = increment();
    let second = increment();
    return first + second;
}
flow main() -> (i32, i32, i32) ![] {
    var n = 0;
    let snapshot = n;
    let current = () => n;
    let saved = () => snapshot;
    let increment = () => { n = n + 1; return n; };
    let same = increment;
    n = 7;
    let before = current();
    same();
    let sum = twice(same);
    if sum != 19 { return (0, 0, 0); }
    handle { perform Counter::tick(); } with {
        Counter::tick() => { n = n + 1; resume (); }
    };
    return (before, current(), saved());
}
"#;
    for level in [
        etas_frontend::OptimizationLevel::O0,
        etas_frontend::OptimizationLevel::O2,
    ] {
        let checked = project::checked_project_with_options(
            source,
            etas_frontend::ProjectCompileOptions {
                optimization_level: level,
                ..Default::default()
            },
        );
        let host = FakeHost::new(availability(&[]));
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
        assert!(
            result.diagnostics.is_empty(),
            "{level:?}: {:?}",
            result.diagnostics
        );
        assert_eq!(
            result.value(),
            Some(&InterpValue::Tuple(
                vec![
                    InterpValue::i32(7),
                    InterpValue::i32(11),
                    InterpValue::i32(0)
                ]
                .into()
            )),
            "{level:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn finishing_a_handler_ends_the_abandoned_lambda_capture_scope() {
    let checked = checked_project(
        r#"
module app.main;
effect Capture { action save(callback: () -> i32 ![]) -> unit; }
flow main() -> i32 ![] {
    var escaped: () -> i32 ![] = () => 0;
    handle {
        var n = 0;
        let inner = () => { n = n + 1; return n; };
        perform Capture::save(() => { let retained = inner; return 1; });
    } with {
        Capture::save(callback) => { escaped = callback; finish (); }
    };
    return escaped();
}
"#,
    );
    let host = FakeHost::new(availability(&[]));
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
    assert!(
        result.diagnostics.iter().any(|diagnostic| diagnostic
            .message
            .contains("lambda retaining a local var cannot run after its owning scope ends")),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn nested_closure_checkpoint_lifecycle_does_not_recurse_through_rust_frames() {
    const WORKER: &str = "ETAS_TEST_NESTED_CLOSURE_CHECKPOINT_WORKER";
    if std::env::var_os(WORKER).is_none() {
        let current = std::thread::current();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", current.name().unwrap(), "--nocapture"])
            .env(WORKER, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "nested closure checkpoint subprocess failed: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    eprintln!("closure checkpoint: checking source");
    let checked = checked_project(
        r#"
module app.main;
import std.runtime.checkpoint;
flow wrap(inner: () -> unit ![]) -> () -> unit ![] {
    return () => { inner(); };
}
flow main() -> i32 {
    var callback: () -> unit ![] = () => { return; };
    var count = 0;
    while count < 1000 {
        callback = wrap(callback);
        count = count + 1;
    }
    checkpoint("closure-graph");
    return count;
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Checkpoint]));
    eprintln!("closure checkpoint: running source");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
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
            assert_eq!(result.value(), Some(&InterpValue::i32(1000)));
            eprintln!("closure checkpoint: encoding artifact");
            let wire = crate::api::codec::checkpoint_artifact_json(
                &["main.es".into()],
                "main",
                &result.checkpoints[0],
            )
            .unwrap();
            eprintln!("closure checkpoint: decoding artifact");
            let decoded = crate::api::codec::checkpoint_from_json(
                &wire,
                &crate::testing::lowered(&checked).runtime,
            )
            .unwrap();
            for checkpoint in [&result.checkpoints[0], &decoded] {
                eprintln!("closure checkpoint: resuming artifact");
                let resumed = Interpreter
                    .resume_checkpoint(&checked, checkpoint, &host, RunOptions::default())
                    .await
                    .unwrap();
                assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
                assert_eq!(resumed.value(), result.value());
                eprintln!("closure checkpoint: resume completed");
            }
            let mut invalid = wire.clone();
            let mut pending: Vec<&mut serde_json::Value> = vec![&mut invalid];
            let mut closures = 0;
            let mut captured_frame = None;
            while let Some(value) = pending.pop() {
                match value {
                    serde_json::Value::Object(fields) => {
                        if fields.get("kind").and_then(serde_json::Value::as_str) == Some("lambda")
                        {
                            closures += 1;
                            if closures == 700 {
                                captured_frame = Some(fields["captured"]["id"].clone());
                                break;
                            }
                        }
                        pending.extend(fields.values_mut());
                    }
                    serde_json::Value::Array(values) => pending.extend(values.iter_mut()),
                    _ => (),
                }
            }
            assert_eq!(closures, 700);
            drop(pending);
            let captured_frame = captured_frame.unwrap();
            let mut pending: Vec<&mut serde_json::Value> = vec![&mut invalid];
            while let Some(value) = pending.pop() {
                match value {
                    serde_json::Value::Object(fields) => {
                        if fields.get("kind").and_then(serde_json::Value::as_str) == Some("lambda")
                            && fields["captured"]["id"] == captured_frame
                        {
                            fields.insert("expr".into(), serde_json::json!(u32::MAX));
                        }
                        pending.extend(fields.values_mut());
                    }
                    serde_json::Value::Array(values) => pending.extend(values.iter_mut()),
                    _ => (),
                }
            }
            let error = checkpoint_from_json(&invalid, &crate::testing::lowered(&checked).runtime)
                .unwrap_err();
            assert!(
                error.message().contains("missing HIR expression"),
                "{error:?}"
            );
            drop(invalid);
            eprintln!("closure checkpoint: releasing decoded snapshot");
            drop(decoded);
            eprintln!("closure checkpoint: releasing wire document");
            drop(wire);
            eprintln!("closure checkpoint: releasing run result");
            drop(result);
            eprintln!("closure checkpoint: released all roots");
        });
}

#[tokio::test(flavor = "current_thread")]
async fn calling_a_lambda_does_not_retain_parameters_in_its_capture_frame() {
    let checked = checked_project(
        r#"
module app.main;
flow make(base: i32) -> i32 -> i32 { return (value: i32) => base + value; }
flow main() -> i32 -> i32 {
    let f = make(7);
    let first = f(1);
    let second = f(2);
    return f;
}
"#,
    );
    let host = FakeHost::new(availability(&[]));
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
    let Some(InterpValue::Callable(CallTarget::Lambda { captured, .. })) = result.value() else {
        panic!("returned closure")
    };
    let names = captured
        .sorted_locals()
        .into_iter()
        .map(|(symbol, _)| checked.symbols.get(symbol).unwrap().name.clone())
        .collect::<Vec<_>>();
    assert_eq!(names, ["base"]);
}

#[tokio::test(flavor = "current_thread")]
async fn closure_does_not_retain_unused_payloads_or_project_slots() {
    let checked = checked_project(
        r#"
module app.main;
flow main(used: string, unused: string) -> () -> string {
    let extra = unused;
    return () => used;
}
"#,
    );
    let result = Interpreter
        .run_checked(
            &checked,
            EntryPoint {
                item: checked.entry.unwrap(),
            },
            vec![
                InterpValue::String("kept".into()),
                InterpValue::String("x".repeat(1_000_000).into()),
            ],
            &FakeHost::new(HostServiceAvailability::default()),
            RunOptions::default(),
        )
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let Some(InterpValue::Callable(CallTarget::Lambda { expr, captured })) = result.value() else {
        panic!("expected closure")
    };
    let locals = captured.sorted_locals();
    assert_eq!(locals.len(), 1);
    assert_eq!(checked.hir.symbols.get(locals[0].0).unwrap().name, "used");
    assert_eq!(locals[0].1, InterpValue::String("kept".into()));
    let plan = Interpreter.plan(&checked, Default::default()).plan.unwrap();
    let layout = plan.closures.get(*expr).unwrap();
    assert_eq!(layout.captures.len(), 1);
    assert_eq!(layout.slots.slot_count(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn nested_closure_captures_forwarded_bindings_and_record_shorthand() {
    let checked = checked_project(
        r#"
module app.main;
flow make(seed: i32) -> i32 -> i32 {
    let unused = "not captured";
    return (offset: i32) => {
        let nested = (value: i32) => {
            let record = { seed, offset };
            return record.seed + record.offset + value;
        };
        return nested(3);
    };
}
flow main() -> i32 { let f = make(7); return f(2); }
"#,
    );
    let result = Interpreter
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
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(12)));
    let plan = Interpreter.plan(&checked, Default::default()).plan.unwrap();
    let mut names = checked
        .hir
        .exprs
        .iter()
        .filter(|(_, data)| matches!(data, etas_hir::HirExpr::Lambda { .. }))
        .map(|(expr, _)| {
            let mut names = plan
                .closures
                .get(expr)
                .unwrap()
                .captures
                .iter()
                .map(|s| checked.hir.symbols.get(*s).unwrap().name.clone())
                .collect::<Vec<_>>();
            names.sort();
            names
        })
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        vec![
            vec!["offset".to_owned(), "seed".to_owned()],
            vec!["seed".to_owned()]
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn shadowed_lambda_parameter_is_not_a_capture() {
    let checked = checked_project(
        r#"
module app.main;
flow make(value: i32) -> i32 -> i32 { return (value: i32) => value + 1; }
flow main() -> i32 { let f = make(99); return f(4); }
"#,
    );
    let result = Interpreter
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
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(5)));
    let plan = Interpreter.plan(&checked, Default::default()).plan.unwrap();
    for (expr, data) in checked.hir.exprs.iter() {
        if matches!(data, etas_hir::HirExpr::Lambda { .. }) {
            assert!(plan.closures.get(expr).unwrap().captures.is_empty());
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cyclic_mutable_capture_graph_survives_independent_checkpoint_restores() {
    let checked = checked_project(
        r#"
module app.main;
import std.runtime.checkpoint;
flow keep(callback: () -> i32 ![]) -> i32 ![] { return 1; }
flow main() -> i32 ![] {
    var n = 0;
    var current: () -> i32 ![] = () => 0;
    var next: () -> i32 ![] = () => 0;
    current = () => { n = n + keep(next); return n; };
    next = () => { n = n + keep(current); return n; };
    let same = next;
    checkpoint("cyclic binding graph");
    let first = same();
    return first + current();
}
"#,
    );
    let host = FakeHost::new(availability(&[]));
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
    assert_eq!(result.value(), Some(&InterpValue::i32(3)));
    assert_eq!(result.checkpoints.len(), 1);
    let wire =
        checkpoint_artifact_json(&["main.es".into()], "main", &result.checkpoints[0]).unwrap();
    let restored = checkpoint_from_json(&wire, &crate::testing::lowered(&checked).runtime).unwrap();
    let first = Interpreter
        .resume_checkpoint(&checked, &restored, &host, RunOptions::default())
        .await
        .unwrap();
    let second = Interpreter
        .resume_checkpoint(&checked, &restored, &host, RunOptions::default())
        .await
        .unwrap();
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);
    assert!(second.diagnostics.is_empty(), "{:?}", second.diagnostics);
    assert_eq!(first.value(), Some(&InterpValue::i32(3)));
    assert_eq!(second.value(), first.value());
}

#[tokio::test(flavor = "current_thread")]
async fn captured_bindings_survive_host_suspension_and_checkpoint_with_strict_layouts() {
    let checked = checked_project(
        r#"
module app.main;
import std.runtime.checkpoint;
flow make(seed: i32) -> i32 -> i32 {
    return (offset: i32) => {
        checkpoint("inside closure");
        return seed + offset;
    };
}
flow main() -> i32 {
    let unrelated = 100;
    let f = make(7);
    checkpoint("before closure");
    return f(2);
}
"#,
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Checkpoint]));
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
    assert_eq!(first.value(), Some(&InterpValue::i32(9)));
    assert_eq!(first.checkpoints.len(), 2);
    for checkpoint in &first.checkpoints {
        let artifact = checkpoint_artifact_json(&["main.es".into()], "main", checkpoint).unwrap();
        let restored =
            checkpoint_from_json(&artifact, &crate::testing::lowered(&checked).runtime).unwrap();
        let resumed = Interpreter
            .resume_checkpoint(&checked, &restored, &host, RunOptions::default())
            .await
            .unwrap();
        assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
        assert_eq!(resumed.value(), Some(&InterpValue::i32(9)));
    }

    let unrelated = checked
        .hir
        .symbols
        .iter()
        .find(|symbol| symbol.name == "unrelated")
        .unwrap()
        .id;
    for inject in [false, true] {
        let mut bad =
            checkpoint_artifact_json(&["main.es".into()], "main", &first.checkpoints[0]).unwrap();
        let mut edits = 0;
        corrupt_captures(&mut bad, &mut |locals| {
            if inject {
                let mut row = serde_json::json!({"symbol": unrelated.0, "value": null});
                row["value"] = std::mem::take(
                    &mut *crate::api::codec::value_json(&InterpValue::i32(100)).unwrap(),
                );
                locals.push(row);
            } else {
                locals.clear();
            }
            edits += 1;
        });
        assert!(edits > 0);
        let error =
            checkpoint_from_json(&bad, &crate::testing::lowered(&checked).runtime).unwrap_err();
        assert!(
            error.message().contains(if inject {
                "outside its checked layout"
            } else {
                "missing a required capture"
            }),
            "{error:?}"
        );

        let mut bad = first.checkpoints[0].clone();
        let mut edits = 0;
        for machine_frame in &mut bad.machine.frames {
            use crate::orchestration::{
                CallTargetSnapshot, ContinuationSnapshot, MachineFrameSnapshot, ValueSnapshot,
            };
            let continuation = match machine_frame {
                MachineFrameSnapshot::Block { continuation }
                | MachineFrameSnapshot::Continuation { continuation } => continuation,
                _ => continue,
            };
            if let ContinuationSnapshot::ContinueBlock { frame, .. } = continuation {
                for (_, value) in std::rc::Rc::make_mut(&mut frame.locals) {
                    if let ValueSnapshot::Callable(CallTargetSnapshot::Lambda {
                        captured, ..
                    }) = value
                    {
                        if inject {
                            std::rc::Rc::make_mut(&mut captured.locals).push((
                                unrelated,
                                ValueSnapshot::capture(&InterpValue::i32(100)).unwrap(),
                            ));
                        } else {
                            std::rc::Rc::make_mut(&mut captured.locals).clear();
                        }
                        edits += 1;
                    }
                }
            }
        }
        assert!(edits > 0, "must corrupt a real captured frame");
        let rejected = Interpreter
            .resume_checkpoint(&checked, &bad, &host, RunOptions::default())
            .await
            .unwrap();
        assert!(matches!(
            rejected.outcome,
            crate::api::RunOutcome::Failed(crate::api::RunFailure::RestoreRejected { .. })
        ));
        assert!(rejected.events.is_empty());
    }
}

fn corrupt_captures(
    value: &mut serde_json::Value,
    edit: &mut impl FnMut(&mut Vec<serde_json::Value>),
) {
    match value {
        serde_json::Value::Object(object) => {
            if object.get("kind").and_then(serde_json::Value::as_str) == Some("lambda") {
                if let Some(locals) = object
                    .get_mut("captured")
                    .and_then(|frame| frame.get_mut("locals"))
                    .and_then(serde_json::Value::as_array_mut)
                {
                    edit(locals);
                }
            }
            for value in object.values_mut() {
                corrupt_captures(value, edit);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                corrupt_captures(value, edit);
            }
        }
        _ => {}
    }
}
