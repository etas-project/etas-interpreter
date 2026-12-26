use super::*;
use etas_code::{DefinitionKey, DefinitionKind, PackageKey};
use etas_frontend::{
    EntryPolicy, Frontend, ProjectInput, SourceInput, code::identity::DefinitionOrigins,
};
use std::sync::Arc;

fn package_key(name: &[u8]) -> PackageKey {
    PackageKey::from_canonical_fingerprint(CodeFingerprint::of_bytes(
        "etas.test.revision-types",
        name,
    ))
}

fn catalog(source: &str, owner: PackageKey) -> DefinitionCatalog {
    let mut input = ProjectInput::single_source(SourceInput::anonymous(source));
    input.options.entry_policy = EntryPolicy::Optional;
    let output = Frontend.check_project(input);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let checked = output.checked.unwrap();
    let origins = DefinitionOrigins {
        source_modules: DefinitionOrigins::declared_source_modules(&checked, owner).unwrap(),
        standard_package: package_key(b"std"),
        external_definitions: BTreeMap::new(),
    };
    DefinitionCatalog::build(checked, &origins, Default::default()).unwrap()
}

fn local(catalog: &DefinitionCatalog, name: &str) -> TypeId {
    let checked = catalog.checked_program();
    checked
        .types
        .symbol_types
        .iter()
        .find_map(|(symbol, fact)| {
            if checked.hir.symbols.get(*symbol)?.name != name {
                return None;
            }
            match fact {
                etas_types::SymbolTypeFact::NominalType { constructor, .. } => {
                    Some(TypeId(constructor.0))
                }
                _ => None,
            }
        })
        .expect("checked nominal declaration")
}

fn owner(package: PackageKey, name: &str) -> GenericOwner {
    GenericOwner::Declaration(
        DefinitionKey::new(
            package,
            vec!["app".into()],
            vec![name.into()],
            DefinitionKind::Type,
        )
        .unwrap(),
    )
}

struct BridgeFixture {
    bridge: RevisionTypeBridge,
    _original: Arc<crate::plan::PreparedProgram>,
    _candidate: Arc<crate::plan::PreparedProgram>,
}
impl std::ops::Deref for BridgeFixture {
    type Target = RevisionTypeBridge;
    fn deref(&self) -> &Self::Target {
        &self.bridge
    }
}
fn bridge(original: &DefinitionCatalog, candidate: &DefinitionCatalog) -> BridgeFixture {
    let source = crate::testing::lowered(original.checked_program());
    let target = crate::testing::lowered(candidate.checked_program());
    let bridge = CompilerRevisionTypeBridge::catalog_correspondence(original, candidate)
        .unwrap()
        .into_runtime(source.runtime.clone(), target.runtime.clone())
        .unwrap();
    BridgeFixture {
        bridge,
        _original: source,
        _candidate: target,
    }
}

const FIRST: &str = "module app; type A = string; type B = string; agent Worker(value: A) -> B { return B(\"b\"); } flow inspect() -> unit { let definition = ^Worker; return; }";
const SECOND: &str = "module app; type B = string; type A = string; agent Worker(value: A) -> B { return B(\"b\"); } flow inspect() -> unit { let definition = ^Worker; return; }";

#[test]
fn reordered_type_arenas_map_by_checked_nominal_identity_not_index_or_representation() {
    let package = package_key(b"app");
    let first = catalog(FIRST, package);
    let second = catalog(SECOND, package);
    let (a, a2, b, b2) = (
        local(&first, "A"),
        local(&second, "A"),
        local(&first, "B"),
        local(&second, "B"),
    );
    assert_ne!(
        a, a2,
        "the regression must cross different native arena indices"
    );
    let bridge = bridge(&first, &second);
    assert_eq!(
        bridge
            .to_candidate(
                &crate::testing::lowered(first.checked_program()).runtime,
                &owner(package, "A"),
                a
            )
            .unwrap(),
        a2
    );
    assert_eq!(
        bridge
            .to_candidate(
                &crate::testing::lowered(first.checked_program()).runtime,
                &owner(package, "B"),
                b
            )
            .unwrap(),
        b2
    );
    assert_eq!(
        bridge
            .to_original(
                &crate::testing::lowered(second.checked_program()).runtime,
                &owner(package, "A"),
                a2
            )
            .unwrap(),
        a
    );
    assert_ne!(a2, b2);
    assert!(
        bridge
            .to_candidate(
                &crate::testing::lowered(first.checked_program()).runtime,
                &owner(package, "A"),
                b
            )
            .is_err()
    );
    assert!(
        bridge
            .to_candidate(
                &crate::testing::lowered(first.checked_program()).runtime,
                &owner(package, "A"),
                TypeId(u32::MAX)
            )
            .is_err()
    );
}

#[test]
fn same_text_and_native_indices_do_not_bridge_different_package_owners() {
    let package = package_key(b"app");
    let first = catalog(FIRST, package);
    let second = catalog(FIRST, package_key(b"unrelated"));
    let a = local(&first, "A");
    assert_eq!(a, local(&second, "A"));
    let bridge = bridge(&first, &second);
    assert!(
        bridge
            .to_candidate(
                &crate::testing::lowered(first.checked_program()).runtime,
                &owner(package, "A"),
                a
            )
            .is_err()
    );
    assert!(matches!(
        bridge.to_candidate(
            &crate::testing::lowered(second.checked_program()).runtime,
            &owner(package, "A"),
            a
        ),
        Err(RevisionTypeBridgeError::WrongProgram)
    ));
    assert!(bridge.tables.forward.values().all(Option::is_none));
}

#[test]
fn nominal_values_retag_across_reordered_arenas_and_reject_same_shape_siblings() {
    use crate::value::InterpValue;
    let package = package_key(b"app");
    let first = catalog(FIRST, package);
    let second = catalog(SECOND, package);
    let bridge = bridge(&first, &second);
    let (a, a2, b) = (local(&first, "A"), local(&second, "A"), local(&first, "B"));
    assert_ne!(a, a2);
    let value = InterpValue::Nominal {
        ty: a,
        value: InterpValue::String("a".into()).into(),
    };
    let translated = bridge
        .value_to_candidate(
            &crate::testing::lowered(first.checked_program()).runtime,
            &owner(package, "A"),
            a,
            value.clone(),
        )
        .unwrap();
    assert!(matches!(&translated, InterpValue::Nominal { ty, .. } if *ty == a2));
    assert_eq!(
        bridge
            .value_to_original(
                &crate::testing::lowered(second.checked_program()).runtime,
                &owner(package, "A"),
                a2,
                translated
            )
            .unwrap(),
        value
    );
    let wrong = InterpValue::Nominal {
        ty: b,
        value: InterpValue::String("a".into()).into(),
    };
    assert!(
        matches!(bridge.value_to_candidate(&crate::testing::lowered(first.checked_program()).runtime, &owner(package, "A"), a, wrong), Err(super::super::RevisionValueBridgeError::Value { failure: super::super::RevisionValueFailure::WrongNominalIdentity { actual }, .. }) if actual == b)
    );
    assert!(matches!(
        bridge.value_to_candidate(
            &crate::testing::lowered(first.checked_program()).runtime,
            &owner(package, "A"),
            a,
            InterpValue::String("a".into())
        ),
        Err(super::super::RevisionValueBridgeError::Value {
            failure: super::super::RevisionValueFailure::WrongValueKind { .. },
            ..
        })
    ));
}

#[test]
fn recursive_nominal_origins_are_finite_and_keep_generic_declaration_scope() {
    let package = package_key(b"app");
    let declarations = "enum Tree<T> { Leaf(T), Branch(Tree<T>, Tree<T>), }";
    let main = "agent Worker(value: Tree<i32>) -> Tree<i32> { return value; } flow inspect() -> unit { let definition = ^Worker; return; }";
    let first = catalog(
        &format!("module app; {declarations} type Extra = string; {main}"),
        package,
    );
    let second = catalog(
        &format!("module app; type Extra = string; {declarations} {main}"),
        package,
    );
    let bridge = bridge(&first, &second);
    assert!(bridge.tables.forward.len() > 0);
    assert!(bridge.tables.forward.values().all(Option::is_some));
    assert!(bridge.tables.forward.len() < 128);
}

#[test]
fn executable_scope_groups_round_trip_using_the_checked_base() {
    let package = package_key(b"scope-groups");
    let common = owner(package, "common");
    let extended = owner(package, "extended");
    let from = TypeId(1);
    let to = TypeId(2);
    let checked = BTreeMap::from([
        ((common.clone(), from), Some(to)),
        ((extended.clone(), from), None),
    ]);
    let mut runtime = checked.clone();
    runtime.insert((extended.clone(), to), Some(from));
    let checked = Arc::new(ScopedTypes::from(checked));
    let mut runtime = ScopedTypes::from(runtime);
    runtime.keep_changes(&checked);
    assert_eq!(runtime.len(), 2);

    let mut restored = etas_hir::with_hir_image_mode(etas_hir::HirImageMode::Runtime, || {
        let config = bincode::config::standard();
        let bytes = bincode::serde::encode_to_vec(&runtime, config).unwrap();
        bincode::serde::decode_from_slice::<ScopedTypes, _>(&bytes, config)
            .unwrap()
            .0
    });
    restored.bind_checked(&checked);
    assert_eq!(restored.get(&common, from), Some(&Some(to)));
    assert_eq!(
        restored.for_owner(&extended),
        &[(from, None), (to, Some(from))]
    );
}
