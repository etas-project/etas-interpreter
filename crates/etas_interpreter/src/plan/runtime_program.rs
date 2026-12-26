//! Immutable execution ownership. Compiler sessions are inputs to lowering;
//! none of their analysis stores belongs to an executable program.
use etas_frontend::CheckedProject;
use etas_hir::{HirItemId, HirProgram, HirRevision};
use std::sync::Arc;

pub type RuntimeProgram = Arc<RuntimeProgramData>;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct RuntimeProgramData {
    pub hir: HirRevision,
    pub entry: Option<HirItemId>,
    pub(crate) known_std_types: crate::eval::KnownStdTypes,
    pub compiler_version: String,
    pub optimization_level: etas_frontend::OptimizationLevel,
    argument_arrays: Vec<HirItemId>,
    console_items: Vec<HirItemId>,
    trace_clauses: std::collections::BTreeMap<HirItemId, Vec<etas_effects::TraceSpecClauseFact>>,
    pub(crate) primary_span: etas_core::Span,
    pub(crate) layouts: Arc<super::types::PreparedLayouts>,
    pub(crate) residual: Arc<super::residual::PreparedResidualPlans>,
    pub(crate) revision_required: bool,
    pub effect_registry: Arc<etas_effects::EffectRegistry>,
    #[serde(skip)]
    pub(crate) prepared: std::sync::OnceLock<std::sync::Weak<super::PreparedProgram>>,
    pub(crate) kernels: Arc<etas_frontend::kernels::ArithmeticPrograms>,
    pub(crate) external_tool_schemas: Vec<etas_frontend::ProjectExternalToolSchemaInput>,
    pub(crate) identity: crate::orchestration::identity::RuntimeCompilationIdentity,
    #[serde(deserialize_with = "super::constant_tables::ConstantTables::deserialize_image")]
    pub(crate) constant_tables: super::constant_tables::ConstantTables,
}

impl std::ops::Deref for RuntimeProgramData {
    type Target = HirProgram;
    fn deref(&self) -> &Self::Target {
        &self.hir
    }
}

impl RuntimeProgramData {
    pub(super) fn lower(
        project: &CheckedProject,
        mut layouts: super::types::PreparedLayouts,
        residual: Arc<super::residual::PreparedResidualPlans>,
    ) -> RuntimeProgram {
        let (constant_tables, lowered) =
            super::constant_tables::ConstantTables::lower(project, &layouts);
        let hir = project.hir.without_lowered_expressions(&lowered);
        if !lowered.is_empty() {
            layouts.expression_routes.remove_folded(&lowered);
            layouts
                .numeric_literals
                .editable()
                .retain(|id, _| !lowered.contains(id));
        }
        Arc::new(Self {
            hir,
            constant_tables,
            entry: project.entry,
            known_std_types: crate::eval::KnownStdTypes::from_checked(project),
            compiler_version: project.compiler_version.clone(),
            optimization_level: project.compile_options.optimization_level,
            argument_arrays: project
                .hir
                .items
                .iter()
                .filter_map(|(item, _)| project.entry_accepts_string_array(item).then_some(item))
                .collect(),
            console_items: project
                .hir
                .items
                .iter()
                .filter_map(|(item, _)| project.entry_uses_console(item).then_some(item))
                .collect(),
            trace_clauses: project
                .hir
                .items
                .iter()
                .filter_map(|(item, _)| {
                    let clauses = project.entry_trace_clauses(item);
                    (!clauses.is_empty()).then(|| (item, clauses.to_vec()))
                })
                .collect(),
            primary_span: crate::diagnostics::primary_span(project),
            layouts: Arc::new(layouts),
            residual,
            revision_required: project.definition_sources.requires_revision_context(),
            effect_registry: project.effect_registry.clone(),
            prepared: Default::default(),
            kernels: project.kernels.clone(),
            external_tool_schemas: project.external_tool_schemas.clone(),
            identity: crate::orchestration::identity::RuntimeCompilationIdentity::lower(project),
        })
    }

    pub fn entry_accepts_string_array(&self, item: HirItemId) -> bool {
        self.argument_arrays.binary_search(&item).is_ok()
    }
    pub fn entry_uses_console(&self, item: HirItemId) -> bool {
        self.console_items.binary_search(&item).is_ok()
    }
    pub fn entry_trace_clauses(&self, item: HirItemId) -> &[etas_effects::TraceSpecClauseFact] {
        self.trace_clauses.get(&item).map_or(&[], Vec::as_slice)
    }
    pub(crate) fn restore_runtime(&mut self) {
        Arc::get_mut(&mut self.layouts)
            .expect("newly loaded execution layouts")
            .dispatch
            .restore_runtime();
        self.residual.bind_runtime_owner(&self.hir);
    }
    pub(crate) fn prepared(&self) -> Result<Arc<super::PreparedProgram>, String> {
        self.prepared
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| "runtime program has no active executable preparation".into())
    }
    pub(crate) fn dispatch(&self) -> &super::IntrinsicDispatchTable {
        &self.layouts.dispatch
    }
}
