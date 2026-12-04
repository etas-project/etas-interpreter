use std::collections::HashMap;

use etas_utils::{Pass, PassContext, PassManager, PassResult};

use super::context::{PlanContext, plan_pass};

/// Compiled default expressions keyed by their public reference or local parameter.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, etas_core::RetainedSize)]
pub(crate) struct CallArgumentTable {
    default_units: std::collections::BTreeMap<
        etas_code::descriptor::ParameterDefaultInfo,
        etas_frontend::code::parameter_defaults::ParameterDefaultUnit,
    >,
    source_defaults: HashMap<etas_hir::SymbolId, etas_code::descriptor::ParameterDefaultInfo>,
}

impl CallArgumentTable {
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
        context.arguments = Some(CallArgumentTable {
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
