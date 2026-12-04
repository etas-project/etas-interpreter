//! Finite instance keys admitted by the compiler. A runtime lookup cannot
//! admit a new type argument or implementation-owner binding.
use super::declarations::Declarations;
use crate::control::GenericBindings;
use etas_frontend::{CheckedCallableRoot, CheckedProject};
use etas_hir::HirItemId;
use etas_types::{CallableGenericArg, CallableGenericParamKind, EffectRowRef, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct NativeApplications {
    instances: BTreeSet<ApplicationKey>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct ApplicationKey {
    owner: HirItemId,
    arguments: Box<[Argument]>,
    owner_arguments: Box<[TypeId]>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Argument {
    Type(TypeId),
    Row(EffectRowRef),
}

/// Execution keeps only the selected instance's substitutions. Compiler
/// reflection can reconstruct its own checked application on demand.
#[derive(Debug)]
pub(crate) struct NativeApplication {
    pub(crate) owner: HirItemId,
    pub(crate) bindings: GenericBindings,
}

fn normalized_row(row: &EffectRowRef) -> EffectRowRef {
    let mut row = row.clone();
    row.effects.sort_unstable();
    row.effects.dedup();
    row
}

impl NativeApplications {
    pub(super) fn lower(
        project: &CheckedProject,
        declarations: &Declarations,
    ) -> Result<Self, String> {
        let mut table = Self::default();
        for instance in project.checked_callable_instances() {
            let Some(entry) = declarations.entry(instance.owner) else {
                continue;
            };
            if instance.arguments.len() != entry.generic_params.len()
                || instance.owner_bindings.len() != entry.owner_params.len()
                || entry.owner_params.iter().any(|parameter| {
                    !instance
                        .owner_bindings
                        .iter()
                        .any(|(key, _)| key == parameter)
                })
            {
                // Witness discovery also records internal environments (for
                // example a spec's Self binder). Export only complete keys for
                // this callable's ABI; those environments cannot authorize a
                // callable application.
                continue;
            }
            let owner_arguments = entry
                .owner_params
                .iter()
                .map(|parameter| {
                    instance
                        .owner_bindings
                        .iter()
                        .find(|(key, _)| key == parameter)
                        .map(|(_, value)| *value)
                        .ok_or_else(|| {
                            "native instance has no implementation-owner binding".to_owned()
                        })
                })
                .collect::<Result<_, _>>()?;
            let arguments = instance
                .arguments
                .into_iter()
                .map(|argument| match argument {
                    CallableGenericArg::Type(ty) => Argument::Type(ty),
                    CallableGenericArg::EffectRow(row) => Argument::Row(normalized_row(&row)),
                })
                .collect();
            table.instances.insert(ApplicationKey {
                owner: instance.owner,
                arguments,
                owner_arguments,
            });
        }
        Ok(table)
    }

    pub(super) fn verify(
        &self,
        declarations: &Declarations,
        operands: &crate::plan::type_operands::TypeOperands,
        root: CheckedCallableRoot,
        bindings: &GenericBindings,
        foreign_template: bool,
        native_only: bool,
    ) -> Result<Option<NativeApplication>, String> {
        let Some(owner) = declarations.application_owner(root)? else {
            return Ok(None);
        };
        let entry = declarations
            .entry(owner)
            .expect("lowered application owner");
        if native_only && !entry.native {
            return Ok(None);
        }
        if bindings.is_empty() && (foreign_template || entry.standard_template) {
            return Ok(None);
        }
        if bindings.types.len() + bindings.rows.len() != entry.generic_params.len() {
            return Err(
                "native application differs from its declared generic argument count".into(),
            );
        }
        let arguments = entry
            .generic_params
            .iter()
            .map(|parameter| match parameter.kind {
                CallableGenericParamKind::Type => {
                    let ty = *bindings
                        .types
                        .get(&parameter.name)
                        .ok_or("native application is missing a type argument")?;
                    if !operands.closed(ty) {
                        return Err("native application type argument is not closed".into());
                    }
                    Ok(Argument::Type(ty))
                }
                CallableGenericParamKind::Effect => {
                    let row = bindings
                        .rows
                        .get(&parameter.name)
                        .ok_or("native application is missing an Effect-row argument")?;
                    if !operands.closed_row(row) {
                        return Err("native application Effect-row argument is not closed".into());
                    }
                    Ok(Argument::Row(normalized_row(row)))
                }
            })
            .collect::<Result<Box<[_]>, String>>()?;
        let owner_arguments = entry
            .owner_params
            .iter()
            .map(|parameter| {
                bindings.parameters.get(parameter).copied().ok_or_else(|| {
                    format!("native application is missing owner parameter {parameter:?}")
                })
            })
            .collect::<Result<Box<[_]>, _>>()?;
        if (!arguments.is_empty() || !owner_arguments.is_empty())
            && !self.instances.contains(&ApplicationKey {
                owner,
                arguments,
                owner_arguments,
            })
        {
            return Err(format!(
                "native application was not prepared by this checked program: {owner:?}"
            ));
        }
        Ok(Some(NativeApplication {
            owner,
            bindings: bindings.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn compiled_phantom_instance_keys_survive_releasing_the_compiler() {
        let checked = crate::testing::project::checked_project(
            "module app.main;
             type Allowed; type Unchecked;
             flow phantom<R>() -> i32 ![] { return 43; }
             flow main() -> i32 ![] { return phantom<Allowed>(); }",
        );
        let item = checked
            .hir
            .items
            .iter()
            .find_map(|(item, node)| {
                matches!(node, etas_hir::HirItem::Flow(flow)
                if checked.symbols.get(flow.symbol).is_some_and(|symbol| symbol.name == "phantom"))
                .then_some(item)
            })
            .unwrap();
        let nominal = |name| {
            let symbol = checked
                .symbols
                .iter()
                .find(|symbol| symbol.name == name)
                .unwrap();
            match checked.types.symbol_types[&symbol.id] {
                etas_types::SymbolTypeFact::NominalType { constructor, .. } => {
                    TypeId(constructor.0)
                }
                _ => unreachable!(),
            }
        };
        let allowed = nominal("Allowed");
        let unchecked = nominal("Unchecked");
        let weak = Arc::downgrade(&checked);
        let types = Arc::downgrade(&checked.types);
        let store = Arc::downgrade(&checked.type_store);
        let effects = Arc::downgrade(&checked.effects);
        let dispatch = super::super::IntrinsicDispatchTable::for_project(&checked).unwrap();
        let bytes = crate::plan::pipeline::encode(&dispatch).unwrap();
        drop(dispatch);
        drop(checked);
        assert!(weak.upgrade().is_none());
        assert!(types.upgrade().is_none());
        assert!(store.upgrade().is_none());
        assert!(effects.upgrade().is_none());
        let dispatch: super::super::IntrinsicDispatchTable =
            crate::plan::pipeline::decode(&bytes).unwrap();
        let bindings = |ty| GenericBindings {
            types: [("R".into(), ty)].into_iter().collect(),
            ..Default::default()
        };
        let selected = dispatch
            .native_application(CheckedCallableRoot::Item(item), &bindings(allowed), false)
            .unwrap()
            .unwrap();
        assert_eq!(selected.owner, item);
        assert!(
            dispatch
                .native_application(CheckedCallableRoot::Item(item), &bindings(unchecked), false,)
                .is_err()
        );
    }
}
