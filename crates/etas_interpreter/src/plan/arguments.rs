use std::collections::HashMap;

use etas_utils::{Pass, PassContext, PassManager, PassResult};

use super::context::{PlanContext, plan_pass};

/// Compiled default expressions keyed by their public reference or local parameter.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, etas_core::RetainedSize)]
pub(crate) struct CallArgumentTable {
    default_generics: HashMap<etas_hir::SymbolId, Result<Box<[super::GenericParameter]>, String>>,
    owner_parameters: HashMap<etas_hir::HirItemId, Box<[super::GenericParameter]>>,
    default_units: std::collections::BTreeMap<
        etas_code::descriptor::ParameterDefaultInfo,
        etas_frontend::code::parameter_defaults::ParameterDefaultUnit,
    >,
    source_defaults: HashMap<etas_hir::SymbolId, etas_code::descriptor::ParameterDefaultInfo>,
}

impl CallArgumentTable {
    pub(crate) fn default_generics(
        &self,
        parameter: etas_hir::SymbolId,
    ) -> Result<&[super::GenericParameter], String> {
        self.default_generics
            .get(&parameter)
            .ok_or("default has no lowered generic interface")?
            .as_ref()
            .map(Box::as_ref)
            .map_err(Clone::clone)
    }
    pub(crate) fn owner_parameters(
        &self,
        owner: etas_hir::HirItemId,
    ) -> &[super::GenericParameter] {
        self.owner_parameters.get(&owner).map_or(&[], Box::as_ref)
    }

    pub(crate) fn default_unit(
        &self,
        reference: &etas_code::descriptor::ParameterDefaultInfo,
    ) -> Option<&etas_frontend::code::parameter_defaults::ParameterDefaultUnit> {
        self.default_units.get(reference)
    }

    pub(crate) fn source_default_reference(
        &self,
        parameter: etas_hir::SymbolId,
    ) -> Option<&etas_code::descriptor::ParameterDefaultInfo> {
        self.source_defaults.get(&parameter)
    }
}

pub(super) struct BuildCallArgumentsPass;

impl Pass<PlanContext<'_>> for BuildCallArgumentsPass {
    fn descriptor(&self) -> etas_utils::PassDescriptor {
        plan_pass("interpreter.plan.build_call_arguments")
    }

    fn run(
        &mut self,
        context: &mut PlanContext<'_>,
        _: &PassContext<PlanContext<'_>>,
        _: &mut PassManager<PlanContext<'_>>,
    ) -> PassResult {
        let default_units =
            match etas_frontend::code::parameter_defaults::for_program(context.project) {
                Ok(units) => units,
                Err(error) => return PassResult::failed(error.to_string()),
            };
        let source_defaults = default_units
            .iter()
            .map(|(reference, unit)| (unit.parameter, reference.clone()))
            .collect();
        let default_generics = default_units
            .values()
            .map(|unit| {
                (
                    unit.parameter,
                    native_generics(context.project, unit)
                        .map(|params| params.iter().map(super::GenericParameter::from).collect()),
                )
            })
            .collect();
        let owner_parameters = context
            .project
            .types
            .type_impl_methods
            .values()
            .map(|method| {
                (
                    method.body,
                    method
                        .owner_params
                        .iter()
                        .map(super::GenericParameter::from)
                        .collect(),
                )
            })
            .collect();
        context.arguments = Some(CallArgumentTable {
            default_generics,
            owner_parameters,
            default_units,
            source_defaults,
        });
        PassResult::unchanged()
    }
}

#[cfg(test)]
mod tests {
    use crate::testing::{allocation::measure, project::checked_project};
    use etas_hir::HirArg;
    use std::sync::Arc;

    #[test]
    fn call_descriptor_ownership_is_per_site_and_acquisition_is_allocation_free() {
        let checked = checked_project(
            "module app.main; flow f(value: i32) -> i32 { return value; } flow main() -> i32 { return f(value = 1) + f(value = 2); }",
        );
        let mut sites = checked
            .hir
            .exprs
            .iter()
            .filter_map(|(_, expr)| expr.call_arguments());
        let first_site = sites.next().unwrap();
        let (alias, cost) = measure(|| first_site.shared());
        let first = first_site.shared();
        let other = sites.next().unwrap().shared();
        assert!(sites.next().is_none());
        drop(sites);
        assert!(!Arc::ptr_eq(&first, &other));
        let HirArg::Named {
            value: first_value, ..
        } = &first[0]
        else {
            panic!("named argument")
        };
        let HirArg::Named {
            value: other_value, ..
        } = &other[0]
        else {
            panic!("named argument")
        };
        assert_ne!(first_value, other_value);

        assert!(Arc::ptr_eq(&first, &alias));
        assert_eq!(cost.count, 0);
        assert_eq!(cost.bytes, 0);
        let discarded = Arc::downgrade(&other);
        drop(other);
        drop(checked);
        assert!(discarded.upgrade().is_none());
        assert!(Arc::ptr_eq(&first, &alias));
    }
}

fn native_generics<'a>(
    checked: &'a etas_frontend::CheckedProgram,
    unit: &etas_frontend::code::parameter_defaults::ParameterDefaultUnit,
) -> Result<&'a [etas_types::CallableGenericParam], String> {
    if let Some(signature) = checked.types.item_signatures.get(&unit.owner) {
        let callable = match signature {
            etas_types::ItemSignature::Flow(signature)
            | etas_types::ItemSignature::Tool(signature) => Some(signature),
            etas_types::ItemSignature::Agent(signature) => signature.callable(),
            etas_types::ItemSignature::TopLevelLet(_) => None,
        };
        if let Some(callable) = callable {
            return Ok(&callable.generic_params);
        }
    }
    match &checked.hir.items[unit.owner] {
        etas_hir::HirItem::Spec(spec) => {
            let symbol = spec.items.iter().find_map(|item| match item {
                etas_hir::HirSpecItem::FlowSignature(signature)
                    if signature.params.contains(&unit.parameter) =>
                {
                    Some(signature.symbol)
                }
                _ => None,
            });
            checked
                .types
                .spec_signatures
                .get(&spec.symbol)
                .and_then(|spec| {
                    spec.methods
                        .iter()
                        .find(|method| method.source_symbol() == symbol)
                })
                .and_then(|method| method.signature.as_ref())
                .map(|signature| signature.generic_params.as_slice())
        }
        etas_hir::HirItem::Effect(effect) => effect
            .body
            .actions()
            .iter()
            .find(|action| action.params.contains(&unit.parameter))
            .and_then(|action| checked.types.action_signatures.get(&action.symbol))
            .map(|signature| signature.generic_params.as_slice()),
        etas_hir::HirItem::Impl(implementation) => {
            implementation.items.iter().find_map(|item| match item {
                etas_hir::HirImplItem::Action(action)
                    if action.params.contains(&unit.parameter) =>
                {
                    checked
                        .types
                        .action_signatures
                        .get(&action.symbol)
                        .map(|signature| signature.generic_params.as_slice())
                }
                _ => None,
            })
        }
        _ => None,
    }
    .ok_or_else(|| "default expression has no defining generic signature".into())
}
