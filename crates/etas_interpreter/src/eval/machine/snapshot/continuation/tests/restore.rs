use super::{Continuation, ContinuationSnapshot, RuntimeTree, measure};
use crate::eval::machine::snapshot::RestoreContext;
use crate::{
    orchestration::{HandlerScopeId, LocalsSnapshot, ModelExecutionPolicySnapshot, ValueSnapshot},
    value::InterpValue,
};

#[test]
fn shared_continuation_dag_restore_preserves_unique_node_cost() {
    const WORKER: &str = "ETAS_SHARED_CONTINUATION_RESTORE_WORKER";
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
        let mut saved = ContinuationSnapshot::Return;
        for _ in 0..depth {
            let child: crate::orchestration::ContinuationSnapshotLink = saved.into();
            saved = ContinuationSnapshot::Chain {
                inner: child.clone(),
                outer: child,
            };
        }
        let (_, cost) = measure(|| {
            let restored = saved
                .clone()
                .restore_with(&mut RestoreContext::default())
                .unwrap();
            let mut cursor = &restored;
            for _ in 0..depth {
                let Continuation::Chain { inner, outer } = cursor else {
                    panic!("chain")
                };
                assert!(std::ptr::eq(inner.as_ref(), outer.as_ref()));
                cursor = inner;
            }
            assert!(matches!(cursor, Continuation::Return));
        });
        eprintln!("shared continuation restore depth={depth}: {cost:?}");
        assert!(cost.count < depth + 64, "expanded snapshot DAG: {cost:?}");
        assert_eq!(cost.bytes, cost.released_bytes, "restore leaked: {cost:?}");
    }
}

#[test]
fn deep_continuation_restore_uses_explicit_traversal_without_stack_overflow() {
    const WORKER: &str = "ETAS_TEST_CONTINUATION_RESTORE_WORKER";
    if std::env::var_os(WORKER).is_none() {
        let current = std::thread::current();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", current.name().unwrap(), "--nocapture"])
            .env(WORKER, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "restore subprocess failed: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    for depth in [1000, 4000, 30_000] {
        for mode in 0..3 {
            for shared in [false, true] {
                let mut snapshot = ContinuationSnapshot::Return;
                for _ in 0..depth {
                    snapshot = match mode {
                        0 => ContinuationSnapshot::CallBoundary {
                            caller: None,
                            span: crate::testing::synthetic_span(),
                            outer: snapshot.into(),
                        },
                        1 => ContinuationSnapshot::Chain {
                            inner: snapshot.into(),
                            outer: ContinuationSnapshot::Finish.into(),
                        },
                        _ => ContinuationSnapshot::Chain {
                            inner: ContinuationSnapshot::Resume.into(),
                            outer: snapshot.into(),
                        },
                    };
                }
                let retained = shared.then(|| snapshot.clone());
                let (restored, cost) = measure(|| {
                    snapshot
                        .restore_with(&mut RestoreContext::default())
                        .unwrap()
                });
                let runtime = RuntimeTree(Some(restored));
                eprintln!(
                    "continuation restore depth={depth} mode={mode} shared={shared}: {cost:?}"
                );
                let edges = depth * if mode == 0 { 1 } else { 2 };
                assert!(cost.count <= edges + 32, "copied snapshot graph: {cost:?}");
                assert!(cost.bytes <= edges * size_of::<Continuation>() + depth * 512 + 4096);
                let mut cursor = runtime.0.as_ref().unwrap();
                for _ in 0..depth {
                    cursor = match (mode, cursor) {
                        (0, Continuation::CallBoundary { outer, .. }) => outer,
                        (1, Continuation::Chain { inner, outer }) => {
                            assert!(matches!(**outer, Continuation::Finish));
                            inner
                        }
                        (2, Continuation::Chain { inner, outer }) => {
                            assert!(matches!(**inner, Continuation::Resume));
                            outer
                        }
                        _ => panic!("wrong restored continuation topology"),
                    };
                }
                assert!(matches!(cursor, Continuation::Return));
                if let Some(retained) = retained {
                    let mut cursor = &retained;
                    for _ in 0..depth {
                        cursor = match (mode, cursor) {
                            (0, ContinuationSnapshot::CallBoundary { outer, .. }) => outer,
                            (1, ContinuationSnapshot::Chain { inner, .. }) => inner,
                            (2, ContinuationSnapshot::Chain { outer, .. }) => outer,
                            _ => panic!("changed retained snapshot"),
                        };
                    }
                    assert!(matches!(cursor, ContinuationSnapshot::Return));
                }
            }
        }
    }
}

fn frame(id: u64) -> LocalsSnapshot {
    LocalsSnapshot {
        reference: false,
        shared_bindings: Default::default(),
        parent: None,
        handler_activations: Default::default(),
        residual_invocation: None,
        effect_row_bindings: Vec::new(),
        id,
        locals: std::rc::Rc::new(vec![(
            etas_hir::SymbolId(1),
            ValueSnapshot::capture(&InterpValue::i32(7)).unwrap(),
        )]),
        type_parameter_bindings: Vec::new(),
        type_bindings: vec![],
    }
}

#[test]
fn restored_shared_links_preserve_frames_and_validate_every_parent() {
    use crate::orchestration::ContinuationSnapshotLink;
    let saved_frame = frame(7);
    let shared: ContinuationSnapshotLink = ContinuationSnapshot::ContinueBlock {
        block: etas_hir::HirBlockId(3),
        next_stmt_index: 0,
        frame: saved_frame.clone(),
    }
    .into();
    let first = ContinuationSnapshot::CallBoundary {
        caller: None,
        span: crate::testing::synthetic_span(),
        outer: shared.clone(),
    };
    let second = ContinuationSnapshot::HandlerDispatch {
        outer: shared.clone(),
        deferred: None,
    };
    let mut context = RestoreContext::default();
    let first = first.restore_with(&mut context).unwrap();
    let second = second.restore_with(&mut context).unwrap();
    let (
        Continuation::CallBoundary { outer: a, .. },
        Continuation::HandlerDispatch { outer: b, .. },
    ) = (&first, &second)
    else {
        panic!("parent kind changed")
    };
    assert!(std::ptr::eq(a.as_ref(), b.as_ref()));
    let Continuation::ContinueBlock { frame: live, .. } = a.as_ref() else {
        panic!("block")
    };
    assert!(live.clone().set(etas_hir::SymbolId(1), InterpValue::i32(9)));
    assert!(saved_frame.locals[0].1.clone().restore().unwrap() == InterpValue::i32(7));

    let mut bad = saved_frame;
    std::rc::Rc::make_mut(&mut bad.locals)[0].1 = ValueSnapshot::Unit;
    let bad_parent = ContinuationSnapshot::HandleBoundary {
        scope_id: HandlerScopeId(1),
        inner: shared.clone(),
        handlers: vec![],
        span: super::span(),
        frame: bad,
    };
    let error = bad_parent.restore_with(&mut context).unwrap_err();
    assert!(error.contains("conflicting definitions"), "{error}");

    let fresh = ContinuationSnapshot::CallBoundary {
        caller: None,
        span: crate::testing::synthetic_span(),
        outer: shared,
    }
    .restore_with(&mut RestoreContext::default())
    .unwrap();
    let Continuation::CallBoundary { outer, .. } = fresh else {
        panic!("boundary")
    };
    let Continuation::ContinueBlock { frame: fresh, .. } = outer.as_ref() else {
        panic!("block")
    };
    assert_eq!(fresh.get(etas_hir::SymbolId(1)), Some(InterpValue::i32(7)));
}

#[test]
fn failed_shared_dag_restore_releases_completed_cached_nodes() {
    use crate::orchestration::ContinuationSnapshotLink;
    let mut saved = ContinuationSnapshot::Return;
    for _ in 0..4000 {
        let child: ContinuationSnapshotLink = saved.into();
        saved = ContinuationSnapshot::Chain {
            inner: child.clone(),
            outer: child,
        };
    }
    let saved = ContinuationSnapshot::Chain {
        inner: saved.into(),
        outer: ContinuationSnapshot::ContinueBlock {
            block: etas_hir::HirBlockId(3),
            next_stmt_index: 0,
            frame: frame(0),
        }
        .into(),
    };
    for _ in 0..2 {
        let (_, cost) = measure(|| {
            let error = saved
                .clone()
                .restore_with(&mut RestoreContext::default())
                .unwrap_err();
            assert!(error.contains("nonzero"), "{error}");
        });
        assert!(cost.count < 4100, "expanded invalid snapshot: {cost:?}");
        assert_eq!(
            cost.bytes, cost.released_bytes,
            "restore failure leaked: {cost:?}"
        );
    }
}

fn policy(rounds: usize) -> Box<ModelExecutionPolicySnapshot> {
    Box::new(super::super::capture_model_policy(
        &crate::eval::limit::ScopedPolicy {
            model_stage: crate::api::ModelExecutionPolicy {
                max_tool_rounds: rounds,
                ..Default::default()
            },
            concurrency: std::num::NonZeroUsize::new(rounds),
        },
    ))
}

#[test]
fn mixed_restore_preserves_metadata_frame_aliases_and_retained_definitions() {
    for same_frame in [false, true] {
        let saved = frame(7);
        let mut snapshot = ContinuationSnapshot::ContinueBlock {
            block: etas_hir::HirBlockId(3),
            next_stmt_index: 5,
            frame: if same_frame { saved.clone() } else { frame(8) },
        };
        let depth = 4000;
        for i in 0..depth {
            snapshot = match i % 5 {
                0 => ContinuationSnapshot::CallBoundary {
                    caller: None,
                    span: crate::testing::synthetic_span(),
                    outer: snapshot.into(),
                },
                1 => ContinuationSnapshot::HandlerDispatch {
                    outer: snapshot.into(),
                    deferred: None,
                },
                2 => ContinuationSnapshot::HandleBoundary {
                    scope_id: HandlerScopeId(i as u32),
                    inner: snapshot.into(),
                    handlers: vec![],
                    span: super::span(),
                    frame: saved.clone(),
                },
                3 => ContinuationSnapshot::RestoreModelPolicy {
                    previous: policy(i),
                    inner: snapshot.into(),
                },
                _ => ContinuationSnapshot::ScopedModelPolicy {
                    policy: policy(i),
                    inner: snapshot.into(),
                },
            };
        }
        let retained = snapshot.clone();
        let runtime = RuntimeTree(Some(
            snapshot
                .restore_with(&mut RestoreContext::default())
                .unwrap(),
        ));
        let mut cursor = runtime.0.as_ref().unwrap();
        let mut outer_frame = None;
        for i in (0..depth).rev() {
            cursor = match (i % 5, cursor) {
                (0, Continuation::CallBoundary { outer, .. })
                | (1, Continuation::HandlerDispatch { outer, .. }) => outer,
                (
                    2,
                    Continuation::HandleBoundary {
                        scope_id,
                        inner,
                        handlers,
                        span,
                        frame,
                    },
                ) => {
                    assert_eq!(*scope_id, HandlerScopeId(i as u32));
                    assert_eq!(*span, super::span());
                    assert!(handlers.is_empty());
                    outer_frame.get_or_insert_with(|| frame.clone());
                    inner
                }
                (3, Continuation::RestoreModelPolicy { previous, inner }) => {
                    assert_eq!(previous.max_tool_rounds, i);
                    assert_eq!(previous.concurrency, std::num::NonZeroUsize::new(i));
                    inner
                }
                (4, Continuation::ScopedModelPolicy { policy, inner }) => {
                    assert_eq!(policy.max_tool_rounds, i);
                    assert_eq!(policy.concurrency, std::num::NonZeroUsize::new(i));
                    inner
                }
                _ => panic!("wrong restored wrapper"),
            };
        }
        let Continuation::ContinueBlock {
            block,
            next_stmt_index,
            frame: leaf,
        } = cursor
        else {
            panic!("missing restored block")
        };
        assert_eq!(*block, etas_hir::HirBlockId(3));
        assert_eq!(*next_stmt_index, 5);
        assert!(
            outer_frame
                .unwrap()
                .set(etas_hir::SymbolId(1), InterpValue::i32(9))
        );
        assert_eq!(
            leaf.get(etas_hir::SymbolId(1)),
            Some(InterpValue::i32(if same_frame { 9 } else { 7 }))
        );
        // Runtime mutations must not alter any retained snapshot definition.
        let mut cursor = &retained;
        loop {
            cursor = match cursor {
                ContinuationSnapshot::CallBoundary { outer, .. }
                | ContinuationSnapshot::HandlerDispatch { outer, .. } => outer,
                ContinuationSnapshot::RestoreModelPolicy { inner, .. }
                | ContinuationSnapshot::ScopedModelPolicy { inner, .. } => inner,
                ContinuationSnapshot::HandleBoundary { inner, frame, .. } => {
                    assert_eq!(frame, &saved);
                    inner
                }
                ContinuationSnapshot::ContinueBlock { frame, .. } => {
                    assert_eq!(frame.locals, saved.locals);
                    break;
                }
                _ => panic!("changed retained snapshot"),
            };
        }
    }
}

#[test]
fn restore_rejects_late_invalid_frames_and_releases_completed_deep_branches() {
    for bad_parent in [false, true] {
        for conflicting in [false, true] {
            let mut inner = ContinuationSnapshot::ContinueBlock {
                block: etas_hir::HirBlockId(1),
                next_stmt_index: 0,
                frame: frame(7),
            };
            let shared_frame = frame(7);
            for i in 0..30_000 {
                inner = match i % 6 {
                    0 => ContinuationSnapshot::CallBoundary {
                        caller: None,
                        span: crate::testing::synthetic_span(),
                        outer: inner.into(),
                    },
                    1 => ContinuationSnapshot::HandlerDispatch {
                        outer: inner.into(),
                        deferred: None,
                    },
                    2 => ContinuationSnapshot::HandleBoundary {
                        scope_id: HandlerScopeId(i as u32 + 2),
                        inner: inner.into(),
                        handlers: vec![],
                        span: super::span(),
                        frame: shared_frame.clone(),
                    },
                    3 => ContinuationSnapshot::RestoreModelPolicy {
                        previous: policy(i),
                        inner: inner.into(),
                    },
                    4 => ContinuationSnapshot::ScopedModelPolicy {
                        policy: policy(i),
                        inner: inner.into(),
                    },
                    _ => ContinuationSnapshot::Chain {
                        inner: inner.into(),
                        outer: ContinuationSnapshot::BlockValue.into(),
                    },
                };
            }
            let mut bad = frame(if conflicting { 7 } else { 0 });
            if conflicting {
                std::rc::Rc::make_mut(&mut bad.locals)[0].1 = ValueSnapshot::Unit;
            }
            let snapshot = if bad_parent {
                ContinuationSnapshot::HandleBoundary {
                    scope_id: HandlerScopeId(1),
                    inner: inner.into(),
                    handlers: vec![],
                    span: super::span(),
                    frame: bad,
                }
            } else {
                ContinuationSnapshot::Chain {
                    inner: inner.into(),
                    outer: ContinuationSnapshot::ContinueBlock {
                        block: etas_hir::HirBlockId(1),
                        next_stmt_index: 0,
                        frame: bad,
                    }
                    .into(),
                }
            };
            for _ in 0..2 {
                let result = snapshot
                    .clone()
                    .restore_with(&mut RestoreContext::default());
                let error = match result {
                    Ok(value) => {
                        drop(RuntimeTree(Some(value)));
                        panic!("accepted malformed frame definition")
                    }
                    Err(error) => error,
                };
                let expected = if conflicting {
                    "conflicting definitions"
                } else {
                    "nonzero"
                };
                assert!(error.contains(expected), "{error}");
            }
        }
    }
}
