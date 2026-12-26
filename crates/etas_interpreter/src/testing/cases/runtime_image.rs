use super::super::*;
use std::sync::Arc;

#[tokio::test(flavor = "current_thread")]
async fn runtime_image_reads_nested_constant_table_without_initializer_nodes() {
    let rows = (0..16)
        .map(|i| {
            format!(
                "Row {{ count = {i}, enabled = {}, parts = [1, {i}] }}",
                i % 2 == 0
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let checked = checked_project(&format!(
        r#"
module app.main;
type Row = {{ count: i32, enabled: bool, parts: Array<i32> }};
let ROWS: Array<Row> = [{rows}];
flow main() -> i32 {{
    var total: i32 = 0;
    for row in ROWS {{
        if row.enabled {{
            total = total + row.count;
            for part in row.parts {{ total = total + part; }}
        }}
    }}
    return total;
}}
"#
    ));
    let root = checked
        .hir
        .items
        .iter()
        .find_map(|(_, item)| match item {
            etas_hir::HirItem::TopLevelLet(decl) => decl.value,
            _ => None,
        })
        .unwrap();
    let image = crate::encode_runnable_entry(&checked, &[], &etas_utils::ProfileHandle::disabled())
        .unwrap();
    drop(checked);
    let plan = crate::load_runtime_entry(&image).unwrap().plan;
    let program = plan.runtime_program();
    assert!(program.constant_tables.contains(root));
    assert!(program.hir.exprs.get(root).is_none());
    let host = FakeHost::new(availability(&[]));
    let result = Interpreter
        .create_runtime_run(&plan, vec![], &host, Default::default())
        .execute()
        .await
        .unwrap();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert_eq!(result.value(), Some(&InterpValue::i32(120)));
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_image_executes_and_resumes_after_releasing_the_compiler() {
    let checked = checked_project(
        r#"
module app.main;
import std.runtime.checkpoint;
spec Score { flow score(self) -> i32 ![]; }
type Label = string;
impl Label ~ Score { flow score(self) -> i32 ![] { return 41; } }
flow make<T, effect E>(f: (T) -> T ![E]) -> ((T) -> T ![E]) ![] {
    return (value: T) => { return f(value); };
}
flow main() -> i32 {
    let value: ? ~ Score = Label("image");
    let increment = make<i32, ![]>((value: i32) => value + 1);
    checkpoint("compiler-released");
    return increment(value.score());
}
"#,
    );
    let project = Arc::downgrade(&checked);
    let types = Arc::downgrade(&checked.types);
    let store = Arc::downgrade(&checked.type_store);
    let effects = Arc::downgrade(&checked.effects);
    let plan = Interpreter
        .plan(&checked, Default::default())
        .plan
        .expect("lowered entry");
    let image = crate::encode_runnable_entry(&checked, &[], &etas_utils::ProfileHandle::disabled())
        .unwrap();
    drop(checked);
    assert!(
        project.upgrade().is_none(),
        "execution retained CheckedProject"
    );
    assert!(types.upgrade().is_none(), "execution retained TypeFacts");
    assert!(store.upgrade().is_none(), "execution retained TypeStore");
    assert!(
        effects.upgrade().is_none(),
        "execution retained EffectFacts"
    );
    drop(plan);

    let loaded = crate::load_runtime_entry(&image).unwrap();
    assert!(
        loaded
            .plan
            .runtime_program()
            .hir
            .source_map
            .syntax_nodes
            .is_empty()
    );
    assert!(
        loaded
            .plan
            .runtime_program()
            .hir
            .source_map
            .syntax_to_hir
            .is_empty()
    );
    let host = FakeHost::new(availability(&[HostRequirementKind::Checkpoint]));
    let first = Interpreter
        .create_runtime_run(&loaded.plan, vec![], &host, RunOptions::default())
        .execute()
        .await
        .unwrap();
    assert!(first.diagnostics.is_empty(), "{:?}", first.diagnostics);
    assert_eq!(first.value(), Some(&InterpValue::i32(42)));
    let checkpoint =
        crate::api::codec::checkpoint_artifact_json(&[], "main", &first.checkpoints[0]).unwrap();
    let mut bytes = Vec::new();
    checkpoint.write_to(&mut bytes).unwrap();
    let json = serde_json::from_slice(&bytes).unwrap();
    let restored =
        crate::api::codec::checkpoint_from_json(&json, loaded.plan.runtime_program()).unwrap();
    let resumed = Interpreter
        .create_runtime_resume(&loaded.plan, &restored, &host, RunOptions::default())
        .execute()
        .await
        .unwrap();
    assert!(resumed.diagnostics.is_empty(), "{:?}", resumed.diagnostics);
    assert_eq!(resumed.value(), first.value());
}
