use crate::control::GenericBindings;
use etas_types::TypeId;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use etas_core::Diagnostic;

use crate::api::EntryPoint;

use super::{
    ActionMediationTable, GlobalTable, HostRequirementTable, IntrinsicDispatchTable, ResourceTable,
    SlotLayoutTable,
};

#[derive(Clone, Debug)]
pub struct InterpreterPlan {
    pub(crate) runtime: super::RuntimeProgram,
    pub(crate) standard_library: Option<Arc<super::standard_library::StandardLibraryProgram>>,
    pub(super) prepared: Arc<PreparedProgram>,
    pub(super) program: super::RuntimeProgram,
    pub root: etas_frontend::CheckedCallableRoot,
    pub(crate) known_std_types: crate::eval::KnownStdTypes,
    pub entry: EntryPoint,
    pub slots: Arc<SlotLayoutTable>,
    pub(crate) frames: Arc<super::frames::FrameLayoutTable>,
    pub(crate) arguments: Arc<super::arguments::CallArgumentTable>,
    pub closures: Arc<super::ClosureLayoutTable>,
    pub named_variants: Arc<super::NamedVariantLayoutTable>,
    pub records: Arc<super::RecordLayoutTable>,
    pub globals: Arc<GlobalTable>,
    pub resources: Arc<ResourceTable>,
    pub dispatch: IntrinsicDispatchTable,
    pub host_requirements: HostRequirementTable,
    pub action_mediation: ActionMediationTable,
    pub(crate) residual: Arc<super::residual::PreparedResidualPlans>,
    pub(crate) residual_installation: super::residual::ResidualInstallationEvidence,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug)]
pub(super) struct CallablePlan {
    pub entry: EntryPoint,
    pub dispatch: IntrinsicDispatchTable,
    pub host_requirements: HostRequirementTable,
    pub action_mediation: ActionMediationTable,
    pub installation: super::residual::ResidualInstallationEvidence,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub(crate) enum ExpressionRoute<Loop = Box<super::scalar_loop::ScalarLoop>> {
    Literal,
    Shallow,
    Local(etas_hir::SymbolId),
    ToolReference,
    ScalarLoop(Loop),
}

/// Checked program-wide data has no executable root or invocation authority.
#[derive(Debug)]
pub(crate) struct PreparedProgram {
    pub(crate) runtime: super::RuntimeProgram,
    pub(super) native_applications: Mutex<HashMap<etas_hir::HirItemId, GenericBindings>>,
    pub(super) callable_plans: Mutex<
        HashMap<
            (
                std::mem::Discriminant<etas_frontend::CheckedCallableRoot>,
                u32,
            ),
            CallablePlan,
        >,
    >,
    // Type IDs belong to this program. Each key includes the full type and effect environment.
    pub(super) materializations: Mutex<HashMap<TypeId, Vec<(GenericBindings, TypeId)>>>,
    pub(super) standard_library: Option<Arc<super::standard_library::StandardLibraryProgram>>,
    pub(super) program: super::RuntimeProgram,
    pub(super) known_std_types: crate::eval::KnownStdTypes,
    pub(super) layouts: Arc<PreparedLayouts>,
    pub(super) residual: Arc<super::residual::PreparedResidualPlans>,
    pub(super) diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct PreparedLayouts {
    pub(super) coverage:
        std::collections::BTreeMap<etas_frontend::CheckedCallableRoot, Result<(), Vec<Diagnostic>>>,
    pub(crate) expression_routes: super::expression_routes::ExpressionRoutes,
    pub(crate) numeric_literals: etas_hir::ImageIdMap<
        etas_hir::HirExprId,
        (etas_types::TypeId, etas_types::numeric::NumericValue),
    >,
    pub(super) slots: Arc<SlotLayoutTable>,
    pub(super) frames: Arc<super::frames::FrameLayoutTable>,
    pub(super) arguments: Arc<super::arguments::CallArgumentTable>,
    pub(super) closures: Arc<super::ClosureLayoutTable>,
    pub(super) named_variants: Arc<super::NamedVariantLayoutTable>,
    pub(super) records: Arc<super::RecordLayoutTable>,
    pub(super) globals: Arc<GlobalTable>,
    pub(super) resources: Arc<ResourceTable>,
    pub(super) dispatch: IntrinsicDispatchTable,
}

impl std::ops::Deref for PreparedProgram {
    type Target = PreparedLayouts;
    fn deref(&self) -> &Self::Target {
        &self.layouts
    }
}

impl PreparedProgram {
    pub(crate) fn from_runtime(
        runtime: super::RuntimeProgram,
        standard_library: Option<Arc<super::standard_library::StandardLibraryProgram>>,
        diagnostics: Vec<Diagnostic>,
    ) -> Arc<Self> {
        let prepared = Arc::new(Self {
            layouts: runtime.layouts.clone(),
            program: runtime.clone(),
            known_std_types: runtime.known_std_types,
            residual: runtime.residual.clone(),
            runtime: runtime.clone(),
            standard_library,
            diagnostics,
            native_applications: Default::default(),
            callable_plans: Default::default(),
            materializations: Default::default(),
        });
        runtime
            .prepared
            .set(Arc::downgrade(&prepared))
            .expect("loaded runtime has one preparation owner");
        prepared
    }

    pub(crate) fn dispatch_table(&self) -> &IntrinsicDispatchTable {
        &self.layouts.dispatch
    }

    pub(crate) fn verify_native_application(
        &self,
        item: etas_hir::HirItemId,
        bindings: &GenericBindings,
    ) -> Result<(), String> {
        if self.native_applications.lock().unwrap().get(&item) == Some(bindings) {
            return Ok(());
        }
        self.dispatch
            .native_application(
                etas_frontend::CheckedCallableRoot::Item(item),
                bindings,
                false,
            )?
            .ok_or("specialized method has no checked native application")?;
        self.native_applications
            .lock()
            .unwrap()
            .insert(item, bindings.clone());
        Ok(())
    }

    pub(crate) fn construct_enum(
        &self,
        ty: TypeId,
        name: &str,
        fields: Vec<crate::value::InterpValue>,
    ) -> Result<crate::value::InterpValue, String> {
        crate::value::enum_value::construct(ty, name, fields, self.dispatch.host_codecs())
    }

    pub(crate) fn enum_payload<'a>(
        &self,
        value: &'a crate::value::InterpValue,
        owner: TypeId,
    ) -> Result<(&'a str, &'a [crate::value::InterpValue]), String> {
        crate::value::enum_value::payload(value, owner, self.dispatch.host_codecs())
    }

    pub(crate) fn materialized_type(
        &self,
        ty: TypeId,
        bindings: &GenericBindings,
    ) -> Result<TypeId, String> {
        if let Some(fixed) = self.dispatch.type_operands().fixed(ty, bindings) {
            return Ok(fixed);
        }
        // Keep the common instantiations of a declaration together. An
        // alternating pair of callers should not evict one another on each call.
        let mut cache = self.materializations.lock().unwrap();
        let entries = cache.entry(ty).or_default();
        if let Some((_, result)) = entries.iter().rev().find(|(key, _)| key == bindings) {
            return Ok(*result);
        }
        drop(cache);
        let result = self
            .dispatch
            .type_operands()
            .instantiate(bindings)
            .substitute(ty)?;
        let mut cache = self.materializations.lock().unwrap();
        let entries = cache.entry(ty).or_default();
        if !entries.iter().any(|(key, _)| key == bindings) {
            if entries.len() == 4 {
                entries.remove(0);
            }
            entries.push((bindings.clone(), result));
        }
        Ok(result)
    }
}

impl InterpreterPlan {
    pub fn runtime_program(&self) -> &super::RuntimeProgram {
        &self.runtime
    }
    pub fn entry_arguments_from_strings(
        &self,
        args: Vec<String>,
    ) -> Vec<crate::value::InterpValue> {
        if !self.runtime.entry_accepts_string_array(self.entry.item) {
            return Vec::new();
        }
        vec![crate::value::InterpValue::Array(
            args.into_iter()
                .map(|text| crate::value::InterpValue::String(text.into()))
                .collect::<Vec<_>>()
                .into(),
        )]
    }
}
