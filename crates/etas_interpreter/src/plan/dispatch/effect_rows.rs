//! Checked row decoding uses frozen operand properties, not compiler types.
use super::IntrinsicDispatchTable;

impl etas_effects::validate::EffectOperandTypes for IntrinsicDispatchTable {
    fn contains_type(&self, ty: etas_types::TypeId) -> bool {
        self.type_operands().contains(ty)
    }

    fn is_memory_place(&self, ty: etas_types::TypeId) -> bool {
        self.program.resource_selectors.memory_place_type(ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etas_types::{EffectArgRef, EffectRef, EffectRowRef};
    use std::sync::Arc;

    #[test]
    fn restored_effect_row_abi_does_not_retain_compiler_analysis() {
        let checked = crate::testing::project::checked_project(
            "module app.main;
             effect E { action probe<T>(value: T) -> unit; }
             flow main() -> unit { perform E.probe<i32>(43); }",
        );
        let int = checked
            .type_store
            .iter()
            .find_map(|(id, ty)| {
                matches!(
                    ty,
                    etas_types::Type::Primitive(etas_types::PrimitiveType::I32)
                )
                .then_some(id)
            })
            .unwrap();
        let row = EffectRowRef {
            effects: vec![EffectRef {
                name: "E.probe".into(),
                args: vec![EffectArgRef::Type(int)],
            }],
            tail: None,
        };
        let expected = etas_effects::validate::resolve_checked_type_row(
            &checked.type_store,
            &checked.effect_registry,
            &row,
        )
        .unwrap();
        let registry = checked.effect_registry.clone();
        let weak = Arc::downgrade(&checked);
        let types = Arc::downgrade(&checked.types);
        let store = Arc::downgrade(&checked.type_store);
        let effects = Arc::downgrade(&checked.effects);
        let dispatch = IntrinsicDispatchTable::for_project(&checked).unwrap();
        let bytes = crate::plan::pipeline::encode(&dispatch).unwrap();
        drop(dispatch);
        drop(checked);
        assert!(weak.upgrade().is_none());
        assert!(types.upgrade().is_none());
        assert!(store.upgrade().is_none());
        assert!(effects.upgrade().is_none());
        let dispatch: IntrinsicDispatchTable = crate::plan::pipeline::decode(&bytes).unwrap();
        assert_eq!(
            etas_effects::validate::resolve_abi_type_row(&dispatch, &registry, &row).unwrap(),
            expected
        );
    }
}
