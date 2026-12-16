use crate::{
    control::Continuation, orchestration::ContinuationSnapshot, testing::allocation::measure,
};

mod restore;

#[test]
fn shared_capture_preserves_parent_identity_and_freezes_live_frames() {
    use super::CaptureContext;
    use crate::{
        control::{ContinuationLink, Frame},
        value::InterpValue,
    };
    use etas_hir::{HirBlockId, SymbolId};
    let mut frame = Frame::from_snapshot(vec![(SymbolId(0), InterpValue::i32(1))]).unwrap();
    let leaf: ContinuationLink = Continuation::ContinueBlock {
        block: HirBlockId(1),
        next_stmt_index: 2,
        frame: frame.clone(),
    }
    .into();
    let first = Continuation::CallBoundary {
        caller: None,
        span: crate::testing::synthetic_span(),
        outer: leaf.clone(),
    };
    let second = Continuation::HandlerDispatch {
        outer: leaf,
        deferred: None,
    };
    let (saved_first, saved_second) = {
        let mut context = CaptureContext::default();
        (
            context.continuation(&first).unwrap(),
            context.continuation(&second).unwrap(),
        )
    };
    let (
        ContinuationSnapshot::CallBoundary { outer: a, .. },
        ContinuationSnapshot::HandlerDispatch { outer: b, .. },
    ) = (&saved_first, &saved_second)
    else {
        panic!("parent kind lost")
    };
    assert!(std::ptr::eq(a.as_ref(), b.as_ref()));
    assert!(frame.set(SymbolId(0), InterpValue::i32(2)));
    let ContinuationSnapshot::ContinueBlock { frame: saved, .. } = a.as_ref() else {
        panic!("leaf")
    };
    assert!(saved.locals[0].1.clone().restore().unwrap() == InterpValue::i32(1));
    let newer = ContinuationSnapshot::capture(&first).unwrap();
    let ContinuationSnapshot::CallBoundary { outer, .. } = newer else {
        panic!("parent")
    };
    let ContinuationSnapshot::ContinueBlock { frame: saved, .. } = outer.as_ref() else {
        panic!("leaf")
    };
    assert!(saved.locals[0].1.clone().restore().unwrap() == InterpValue::i32(2));
}

#[test]
fn shared_dag_capture_failure_releases_memoized_nodes() {
    use crate::{
        control::ContinuationLink,
        value::{HostHandleValue, InterpValue},
    };
    let mut root = Continuation::Return;
    for _ in 0..4000 {
        let child: ContinuationLink = root.into();
        root = Continuation::Chain {
            inner: child.clone(),
            outer: child,
        };
    }
    let root = Continuation::Chain {
        inner: root.into(),
        outer: Continuation::PipelineTarget {
            expr: etas_hir::HirExprId(0),
            input: Box::new(InterpValue::HostHandle(HostHandleValue::browser_session(
                etas_types::TypeId(1),
                "live-session".into(),
            ))),
            span: span(),
            frame: crate::control::Frame::from_snapshot(vec![]).unwrap(),
        }
        .into(),
    };
    for _ in 0..2 {
        let (_, cost) = measure(|| {
            let error = ContinuationSnapshot::capture(&root).unwrap_err();
            assert!(error.contains("host handles cannot be captured"), "{error}");
        });
        assert_eq!(
            cost.bytes, cost.released_bytes,
            "failed capture leaked: {cost:?}"
        );
        assert!(
            cost.count < 4100,
            "expanded graph before rejection: {cost:?}"
        );
    }
}

#[test]
fn shared_continuation_dag_capture_does_not_expand_occurrences() {
    const WORKER: &str = "ETAS_SHARED_CONTINUATION_CAPTURE_WORKER";
    if std::env::var_os(WORKER).is_none() {
        let thread = std::thread::current();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", thread.name().unwrap(), "--nocapture"])
            .env(WORKER, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    for depth in [10, 1000, 4000, 30_000] {
        let mut root = Continuation::Return;
        for _ in 0..depth {
            let child: crate::control::ContinuationLink = root.into();
            root = Continuation::Chain {
                inner: child.clone(),
                outer: child,
            };
        }
        let (_, cost) = measure(|| {
            let saved = ContinuationSnapshot::capture(&root).unwrap();
            let mut cursor = &saved;
            for _ in 0..depth {
                let ContinuationSnapshot::Chain { inner, outer } = cursor else {
                    panic!("chain")
                };
                assert!(std::ptr::eq(inner.as_ref(), outer.as_ref()));
                cursor = inner;
            }
            assert!(matches!(cursor, ContinuationSnapshot::Return));
        });
        eprintln!("shared continuation DAG depth={depth}: {cost:?}");
        assert!(
            cost.count < depth + 64,
            "expanded shared control graph: {cost:?}"
        );
        assert_eq!(
            cost.bytes, cost.released_bytes,
            "captured graph leaked: {cost:?}"
        );
    }
}

#[test]
fn continuation_capture_reuses_shared_frames_across_chain_nodes() {
    use crate::{control::Frame, value::InterpValue};
    use etas_hir::{HirBlockId, SymbolId};
    for count in [1000, 2000, 4000] {
        let frame = Frame::from_snapshot(vec![(
            SymbolId(0),
            InterpValue::Array(vec![InterpValue::Bool(true); 128].into()),
        )])
        .unwrap();
        let mut root = Continuation::Return;
        for i in 0..count {
            root = Continuation::Chain {
                inner: Continuation::ContinueBlock {
                    block: HirBlockId(i),
                    next_stmt_index: i as usize,
                    frame: frame.clone(),
                }
                .into(),
                outer: root.into(),
            };
        }
        let runtime = RuntimeTree(Some(root));
        let (saved, cost) =
            measure(|| ContinuationSnapshot::capture(runtime.0.as_ref().unwrap()).unwrap());
        eprintln!("shared continuation frames={count}: {cost:?}");
        assert!(
            cost.count < count as usize * 2 + 32,
            "recaptured chain locals: {cost:?}"
        );
        let mut cursor = &saved;
        let mut first = None;
        for i in (0..count).rev() {
            let ContinuationSnapshot::Chain { inner, outer } = cursor else {
                panic!("chain")
            };
            let ContinuationSnapshot::ContinueBlock { block, frame, .. } = &**inner else {
                panic!("block")
            };
            assert_eq!(block.0, i);
            if let Some(first) = first {
                assert_eq!(std::rc::Rc::as_ptr(&frame.locals), first);
            } else {
                first = Some(std::rc::Rc::as_ptr(&frame.locals));
            }
            cursor = outer;
        }
        assert!(matches!(cursor, ContinuationSnapshot::Return));
    }
}

// Tests retain normal runtime ownership, including its production Drop path.
struct RuntimeTree(Option<Continuation>);

#[test]
fn deep_continuation_capture_uses_explicit_traversal_without_stack_overflow() {
    const WORKER: &str = "ETAS_TEST_CONTINUATION_CAPTURE_WORKER";
    if std::env::var_os(WORKER).is_none() {
        let current = std::thread::current();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", current.name().unwrap(), "--nocapture"])
            .env(WORKER, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "capture subprocess failed: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    for depth in [1000, 4000, 30_000] {
        for mode in 0..3 {
            let mut node = Continuation::Return;
            for _ in 0..depth {
                node = match mode {
                    0 => Continuation::CallBoundary {
                        caller: None,
                        span: crate::testing::synthetic_span(),
                        outer: node.into(),
                    },
                    1 => Continuation::Chain {
                        inner: node.into(),
                        outer: Continuation::Finish.into(),
                    },
                    _ => Continuation::Chain {
                        inner: Continuation::Resume.into(),
                        outer: node.into(),
                    },
                };
            }
            let runtime = RuntimeTree(Some(node));
            let (snapshot, cost) =
                measure(|| ContinuationSnapshot::capture(runtime.0.as_ref().unwrap()).unwrap());
            eprintln!("continuation capture depth={depth} mode={mode}: {cost:?}");
            let edges = depth * if mode == 0 { 1 } else { 2 };
            let edge_bytes = size_of::<ContinuationSnapshot>() + 2 * size_of::<usize>();
            assert!(cost.count <= edges + 32, "extra snapshot tree: {cost:?}");
            assert!(
                cost.bytes <= edges * edge_bytes + depth * 64 + 4096,
                "copied tree instead of bounded DFS frontier: {cost:?}"
            );
            let mut cursor = &snapshot;
            for _ in 0..depth {
                cursor = match (mode, cursor) {
                    (0, ContinuationSnapshot::CallBoundary { outer, .. }) => outer,
                    (1, ContinuationSnapshot::Chain { inner, outer }) => {
                        assert!(matches!(**outer, ContinuationSnapshot::Finish));
                        inner
                    }
                    (2, ContinuationSnapshot::Chain { inner, outer }) => {
                        assert!(matches!(**inner, ContinuationSnapshot::Resume));
                        outer
                    }
                    _ => panic!("wrong captured continuation topology"),
                };
            }
            assert!(matches!(cursor, ContinuationSnapshot::Return));
            drop(snapshot);
            drop(runtime);
        }
    }
}

fn span() -> etas_core::Span {
    etas_core::Span::empty(etas_core::SourceId(7), etas_core::TextSize::ZERO)
}

#[test]
fn machine_capture_preserves_its_deep_runtime_continuation_stack() {
    use crate::{
        eval::machine::{frame::EvalFrame, state::EvalMachine},
        orchestration::MachineFrameSnapshot,
    };
    for depth in [1000, 4000, 30_000] {
        let mut root = Continuation::Return;
        for _ in 0..depth {
            root = Continuation::CallBoundary {
                caller: None,
                span: crate::testing::synthetic_span(),
                outer: root.into(),
            };
        }
        let mut runtime = RuntimeTree(None);
        let mut machine = EvalMachine::new();
        machine.push_frame(EvalFrame::from_continuation(root));
        let result = machine.snapshot();
        let frame_count = machine.frames().len();
        runtime.0 = Some(machine.pop_frame().unwrap().into_continuation().unwrap());
        assert_eq!(frame_count, 1);
        let snapshot = result.unwrap();
        let MachineFrameSnapshot::Call {
            continuation, span, ..
        } = &snapshot.frames[0]
        else {
            panic!("wrong machine frame kind")
        };
        assert_eq!(*span, crate::testing::synthetic_span());
        let mut cursor = continuation;
        for _ in 1..depth {
            let ContinuationSnapshot::CallBoundary { outer, .. } = cursor else {
                panic!("missing captured edge")
            };
            cursor = outer;
        }
        assert!(matches!(cursor, ContinuationSnapshot::Return));
    }
}

#[test]
fn mixed_capture_preserves_wrapper_metadata_and_detaches_live_frames() {
    use crate::{api::ModelExecutionPolicy, control::Frame, orchestration::HandlerScopeId};
    use etas_hir::SymbolId;
    let symbol = SymbolId(2);
    let mut frame =
        Frame::from_snapshot(vec![(symbol, crate::value::InterpValue::i32(7))]).unwrap();
    let mut node = Continuation::Resume;
    let depth = 30_000;
    for i in 0..depth {
        node = match i % 5 {
            0 => Continuation::CallBoundary {
                caller: None,
                span: crate::testing::synthetic_span(),
                outer: node.into(),
            },
            1 => Continuation::HandlerDispatch {
                outer: node.into(),
                deferred: None,
            },
            2 => Continuation::HandleBoundary {
                scope_id: HandlerScopeId(i as u32),
                inner: node.into(),
                handlers: vec![],
                span: span(),
                frame: frame.clone(),
            },
            3 => Continuation::RestoreModelPolicy {
                previous: Box::new(crate::eval::limit::ScopedPolicy {
                    model_stage: ModelExecutionPolicy {
                        max_tool_rounds: i,
                        ..Default::default()
                    },
                    concurrency: std::num::NonZeroUsize::new(i),
                }),
                inner: node.into(),
            },
            _ => Continuation::ScopedModelPolicy {
                policy: Box::new(crate::eval::limit::ScopedPolicy {
                    model_stage: ModelExecutionPolicy {
                        max_tool_rounds: i,
                        ..Default::default()
                    },
                    concurrency: std::num::NonZeroUsize::new(i),
                }),
                inner: node.into(),
            },
        };
    }
    let runtime = RuntimeTree(Some(node));
    let snapshot = ContinuationSnapshot::capture(runtime.0.as_ref().unwrap()).unwrap();
    assert!(frame.set(symbol, crate::value::InterpValue::i32(9)));
    let mut cursor = &snapshot;
    for i in (0..depth).rev() {
        cursor = match (i % 5, cursor) {
            (0, ContinuationSnapshot::CallBoundary { outer, .. })
            | (1, ContinuationSnapshot::HandlerDispatch { outer, .. }) => outer,
            (
                2,
                ContinuationSnapshot::HandleBoundary {
                    scope_id,
                    inner,
                    handlers,
                    span: actual,
                    frame: saved,
                },
            ) => {
                assert_eq!(*scope_id, HandlerScopeId(i as u32));
                assert_eq!(*actual, span());
                assert!(handlers.is_empty());
                assert_eq!(saved.id, frame.snapshot_id());
                assert_eq!(saved.locals[0].0, symbol);
                assert_eq!(
                    saved.locals[0].1,
                    crate::orchestration::ValueSnapshot::capture(&crate::value::InterpValue::i32(
                        7
                    ))
                    .unwrap()
                );
                inner
            }
            (3, ContinuationSnapshot::RestoreModelPolicy { previous, inner }) => {
                assert_eq!(previous.max_tool_rounds, i);
                assert_eq!(previous.task_concurrency, std::num::NonZeroUsize::new(i));
                inner
            }
            (4, ContinuationSnapshot::ScopedModelPolicy { policy, inner }) => {
                assert_eq!(policy.max_tool_rounds, i);
                assert_eq!(policy.task_concurrency, std::num::NonZeroUsize::new(i));
                inner
            }
            _ => panic!("changed captured wrapper"),
        };
    }
    assert!(matches!(cursor, ContinuationSnapshot::Resume));
}

#[test]
fn capture_rejects_late_live_handles_and_releases_completed_deep_subtrees() {
    use crate::{
        control::Frame,
        orchestration::HandlerScopeId,
        value::{HostHandleValue, InterpValue},
    };
    use etas_hir::SymbolId;
    for in_parent in [false, true] {
        let mut inner = Continuation::Return;
        for _ in 0..30_000 {
            inner = Continuation::CallBoundary {
                caller: None,
                span: crate::testing::synthetic_span(),
                outer: inner.into(),
            };
        }
        let handle = InterpValue::HostHandle(HostHandleValue::browser_session(
            etas_types::TypeId(1),
            "live-session".into(),
        ));
        let root = if in_parent {
            Continuation::HandleBoundary {
                scope_id: HandlerScopeId(1),
                inner: inner.into(),
                handlers: vec![],
                span: span(),
                frame: Frame::from_snapshot(vec![(SymbolId(1), handle)]).unwrap(),
            }
        } else {
            Continuation::Chain {
                inner: inner.into(),
                outer: Continuation::PipelineTarget {
                    expr: etas_hir::HirExprId(0),
                    input: Box::new(handle),
                    span: span(),
                    frame: Frame::from_snapshot(vec![]).unwrap(),
                }
                .into(),
            }
        };
        let runtime = RuntimeTree(Some(root));
        for _ in 0..2 {
            let error = ContinuationSnapshot::capture(runtime.0.as_ref().unwrap()).unwrap_err();
            assert!(error.contains("host handles cannot be captured"), "{error}");
        }
    }
}
