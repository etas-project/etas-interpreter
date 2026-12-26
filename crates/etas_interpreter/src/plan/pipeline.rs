use std::sync::Arc;

use etas_core::{Diagnostic, Severity};
use etas_frontend::{CheckedCallableRoot, CheckedProject};
use etas_utils::{PassControl, PassManager, Pipeline};

use crate::{
    api::{PlanOptions, PlanResult},
    diagnostics,
};

use super::{
    InterpreterPlan, PreparedProgram,
    arguments::BuildCallArgumentsPass,
    captures::BuildClosureLayoutsPass,
    context::PlanContext,
    dispatch::BuildIntrinsicDispatchTablePass,
    entry::BuildEntryPlanPass,
    frames::BuildFrameLayoutsPass,
    globals::BuildGlobalTablePass,
    records::BuildRecordLayoutsPass,
    residual::{
        BindResidualSitesPass, UsePreparedResidualPlansPass, ValidateResidualPlansPass,
        VerifyResidualCoveragePass,
    },
    resources::BuildResourceHandleTablePass,
    slots::BuildSlotLayoutPass,
    validate::ValidateCheckedProjectPass,
    variants::BuildNamedVariantLayoutsPass,
};

/// Generate an entry image without constructing a host or executing the program.
pub fn encode_runnable_entry(
    project: &CheckedProject,
    diagnostics: &[Diagnostic],
    profile: &etas_utils::ProfileHandle,
) -> Result<Vec<u8>, String> {
    let prepared = prepare_program(project)
        .map_err(|errors| format!("cannot prepare entry layouts: {errors:?}"))?;
    let entry = project.entry.ok_or("checked program has no entry")?;
    prepared
        .select_callable(CheckedCallableRoot::Item(entry))
        .map_err(|errors| format!("cannot prepare entry: {errors:?}"))?;
    encode_runtime_program(project, &prepared, diagnostics, profile)
}

fn encode_runtime_program(
    project: &CheckedProject,
    prepared: &Arc<PreparedProgram>,
    diagnostics: &[Diagnostic],
    profile: &etas_utils::ProfileHandle,
) -> Result<Vec<u8>, String> {
    let entry = project.entry.ok_or("runtime image has no entry")?;
    let selected = prepared
        .select_callable(CheckedCallableRoot::Item(entry))
        .map_err(|errors| format!("runtime image entry is invalid: {errors:?}"))?;
    let compiler_context = if selected.dispatch.reflection_required() {
        Some(etas_frontend::CompilerContextImage::for_program(project)?)
    } else {
        None
    };
    let sources = project
        .sources
        .sources
        .iter()
        .map(|source| etas_frontend::SourceInput {
            id: source.id,
            path: source.path.clone(),
            text: source.text().to_owned(),
            kind: etas_frontend::SourceKind::VirtualGenerated,
        })
        .collect();
    super::image::encode(prepared, diagnostics, compiler_context, sources)
}

pub fn build_plan(project: &CheckedProject, _options: PlanOptions) -> PlanResult {
    build_plan_for_entry(project, project.entry)
}

pub(crate) fn build_plan_for_entry(
    project: &CheckedProject,
    entry: Option<etas_hir::HirItemId>,
) -> PlanResult {
    build_plan_with_residual_binding(project, entry, project.residual_plans().binding())
}

/// Plans `entry` of a program whose residual plans are bound outside it.
pub(crate) fn build_plan_with_residual_binding(
    project: &CheckedProject,
    entry: Option<etas_hir::HirItemId>,
    residual_binding: Option<&etas_frontend::CheckedResidualBinding>,
) -> PlanResult {
    let result = entry
        .ok_or_else(|| {
            vec![diagnostics::missing_entry(
                diagnostics::primary_span(project),
                "checked project does not contain a resolved entry item",
            )]
        })
        .and_then(|entry| {
            prepare_program_with_residual_binding(project, residual_binding)?
                .select_callable(CheckedCallableRoot::Item(entry))
        });
    match result {
        Ok(plan) => PlanResult {
            diagnostics: plan.diagnostics.clone(),
            plan: Some(plan),
        },
        Err(diagnostics) => PlanResult {
            plan: None,
            diagnostics,
        },
    }
}

pub(crate) fn prepare_program(
    project: &CheckedProject,
) -> Result<Arc<PreparedProgram>, Vec<Diagnostic>> {
    prepare_program_with_residual_binding(project, project.residual_plans().binding())
}

/// Prepares a program whose residual plans are bound outside it, such as an
/// emitted candidate bound to its frozen-contract revision.
pub(crate) fn prepare_program_with_residual_binding(
    project: &CheckedProject,
    residual_binding: Option<&etas_frontend::CheckedResidualBinding>,
) -> Result<Arc<PreparedProgram>, Vec<Diagnostic>> {
    prepare_program_with_layouts(project, residual_binding, None)
}

pub(super) fn prepare_program_with_layouts(
    project: &CheckedProject,
    residual_binding: Option<&etas_frontend::CheckedResidualBinding>,
    installed: Option<super::installed::InstalledLayouts>,
) -> Result<Arc<PreparedProgram>, Vec<Diagnostic>> {
    if let Some(prepared) = super::compiler_links::find(project, residual_binding) {
        return Ok(prepared);
    }
    if let Some(cache) = etas_frontend::RunPreparationCache::for_owner(project) {
        let profile = project
            .standard_library
            .as_ref()
            .map(|std| std.profile.clone())
            .unwrap_or_else(etas_utils::ProfileHandle::disabled);
        if let Some(layouts) = cache.decode_plan(false, decode) {
            profile.counter("interpreter.entry_plan_cache_hit", 1);
            return restore_layouts(project, layouts, residual_binding);
        }
        profile.counter("interpreter.entry_plan_cache_hit", 0);
    }
    if project.methods_in_prepared_layouts() {
        return Err(vec![diagnostics::missing_checked_fact(
            diagnostics::primary_span(project),
            "cannot restore the executable method layout for this entry",
        )]);
    }
    let mut context = PlanContext::new(project);
    context.residual_binding = residual_binding.cloned();
    // Layout/ABI preparation must not select main or require analysis of a
    // merely reflected declaration.
    context.requested_root = None;
    if let Some(installed) = installed {
        installed.apply(&mut context);
        run_pipeline(
            &mut Pipeline::new("interpreter.plan.load_installed_layouts")
                .pass(ValidateCheckedProjectPass)
                .pass(BuildRecordLayoutsPass)
                .pass(BuildIntrinsicDispatchTablePass)
                .pass(ValidateResidualPlansPass)
                .pass(BindResidualSitesPass),
            &mut context,
        );
    } else {
        run_pipeline(&mut layout_pipeline(), &mut context);
    }
    if context
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
    {
        return Err(context.diagnostics);
    }
    let (
        Some(slots),
        Some(frames),
        Some(arguments),
        Some(closures),
        Some(named_variants),
        Some(records),
        Some(globals),
        Some(resources),
        Some(dispatch),
        Some(residual),
    ) = (
        context.slots,
        context.frames,
        context.arguments,
        context.closures,
        context.named_variants,
        context.records,
        context.globals,
        context.resources,
        context.dispatch,
        context.residual,
    )
    else {
        return Err(vec![diagnostics::missing_checked_fact(
            diagnostics::primary_span(project),
            "interpreter program preparation is missing layout or ABI artifacts",
        )]);
    };
    let numeric_literals = super::arithmetic::numeric_literals(project);
    let layouts = super::types::PreparedLayouts {
        coverage: Default::default(),
        expression_routes: expression_routes(project, &numeric_literals).into(),
        numeric_literals: numeric_literals.into(),
        slots: Arc::new(slots),
        frames: Arc::new(frames),
        arguments: Arc::new(arguments),
        closures: Arc::new(closures),
        named_variants: Arc::new(named_variants),
        records: Arc::new(records),
        globals: Arc::new(globals),
        resources: Arc::new(resources),
        dispatch,
    };
    let prepared = bind_layouts(project, layouts, residual, context.diagnostics)?;
    if let Some(cache) = etas_frontend::RunPreparationCache::for_owner(project)
        && cache.can_write()
        && prepared.diagnostics.is_empty()
        && let Ok(bytes) = encode_runtime_program(
            project,
            &prepared,
            cache.entry_diagnostics(),
            &etas_utils::ProfileHandle::disabled(),
        )
    {
        cache.write_execution_image(
            &etas_frontend::CachedRunEntry::dependency_sources(project),
            &bytes,
        );
    }
    Ok(prepared)
}

/// Wire identity for layouts that include method targets, ABIs and packing witnesses.
pub const METHOD_LAYOUT_FORMAT: [u8; 8] = *b"ETASPL43";

pub(super) fn encode<T: serde::Serialize>(value: &T) -> Option<Vec<u8>> {
    let mut bytes = METHOD_LAYOUT_FORMAT.to_vec();
    bincode::serde::encode_into_std_write(value, &mut bytes, bincode::config::standard()).ok()?;
    Some(bytes)
}

thread_local! {
    static LAYOUT_VERSION: std::cell::Cell<u8> = const { std::cell::Cell::new(43) };
}

pub(super) fn pooled_call_sites() -> bool {
    LAYOUT_VERSION.get() >= 43
}

pub(super) fn legacy_layout() -> bool {
    LAYOUT_VERSION.get() == 38
}

pub(super) fn legacy_record_layouts() -> bool {
    LAYOUT_VERSION.get() < 40
}

pub(super) fn legacy_witness_layouts() -> bool {
    LAYOUT_VERSION.get() < 41
}

pub(super) fn with_layout_version<T>(version: u8, read: impl FnOnce() -> T) -> T {
    struct Restore(u8);
    impl Drop for Restore {
        fn drop(&mut self) {
            LAYOUT_VERSION.set(self.0);
        }
    }
    let _restore = Restore(LAYOUT_VERSION.replace(version));
    read()
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let (version, bytes) = if let Some(bytes) = bytes.strip_prefix(&METHOD_LAYOUT_FORMAT) {
        (43, bytes)
    } else if let Some(bytes) = bytes.strip_prefix(b"ETASPL42") {
        (42, bytes)
    } else if let Some(bytes) = bytes.strip_prefix(b"ETASPL41") {
        (41, bytes)
    } else if let Some(bytes) = bytes.strip_prefix(b"ETASPL40") {
        (40, bytes)
    } else if let Some(bytes) = bytes.strip_prefix(b"ETASPL39") {
        (39, bytes)
    } else {
        (38, bytes.strip_prefix(b"ETASPL38")?)
    };
    with_layout_version(version, || {
        let (value, used) = etas_code::DefinitionKey::with_shared_decoding(|| {
            bincode::serde::decode_from_slice(
                bytes,
                bincode::config::standard().with_limit::<536870912>(),
            )
        })
        .ok()?;
        (used == bytes.len()).then_some(value)
    })
}

pub(super) fn restore_layouts(
    project: &CheckedProject,
    mut layouts: super::types::PreparedLayouts,
    residual_binding: Option<&etas_frontend::CheckedResidualBinding>,
) -> Result<Arc<PreparedProgram>, Vec<Diagnostic>> {
    layouts.dispatch.restore(project).map_err(|reason| {
        vec![diagnostics::missing_checked_fact(
            diagnostics::primary_span(project),
            reason,
        )]
    })?;
    let mut context = PlanContext::new(project);
    context.requested_root = None;
    context.contracts = Some(layouts.dispatch.contracts());
    context.residual_binding = residual_binding.cloned();
    run_pipeline(
        &mut Pipeline::new("interpreter.plan.bind_cached_layouts")
            .pass(ValidateResidualPlansPass)
            .pass(BindResidualSitesPass),
        &mut context,
    );
    if context
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return Err(context.diagnostics);
    }
    let residual = context.residual.expect("residual binding completed");
    let diagnostics = context.diagnostics;
    bind_layouts(project, layouts, residual, diagnostics)
}

fn bind_layouts(
    project: &CheckedProject,
    mut layouts: super::types::PreparedLayouts,
    residual: super::residual::PreparedResidualPlans,
    diagnostics: Vec<Diagnostic>,
) -> Result<Arc<PreparedProgram>, Vec<Diagnostic>> {
    let residual = Arc::new(residual);
    if layouts.coverage.is_empty() {
        layouts.coverage = layouts
            .dispatch
            .contracts()
            .roots()
            .map(|root| {
                (
                    root,
                    lower_callable_coverage(project, &layouts.dispatch, &residual, root),
                )
            })
            .collect();
    }
    let runtime = super::RuntimeProgramData::lower(project, layouts, residual.clone());
    let layouts = runtime.layouts.clone();
    let standard_library = super::standard_library::StandardLibraryProgram::prepare(
        project, &runtime,
    )
    .map_err(|reason| {
        vec![diagnostics::missing_checked_fact(
            diagnostics::primary_span(project),
            reason,
        )]
    })?;
    let prepared = Arc::new(PreparedProgram {
        runtime: runtime.clone(),
        layouts,
        callable_plans: Default::default(),
        native_applications: Default::default(),
        materializations: Default::default(),
        standard_library,
        program: runtime.clone(),
        known_std_types: crate::eval::KnownStdTypes::from_checked(project),
        residual,
        diagnostics,
    });
    runtime
        .prepared
        .set(Arc::downgrade(&prepared))
        .expect("new runtime program preparation");
    super::compiler_links::bind(project, &prepared);
    Ok(prepared)
}

fn expression_routes(
    project: &CheckedProject,
    literals: &super::arithmetic::NumericLiterals,
) -> std::collections::HashMap<etas_hir::HirExprId, super::types::ExpressionRoute> {
    use super::types::ExpressionRoute;
    use etas_hir::{HirExpr, ResolveResult, SymbolDef};
    let leaf = |id| {
        matches!(
            project.hir.exprs.get(id),
            Some(HirExpr::Literal(_) | HirExpr::Path(_))
        )
    };
    let mut routes: std::collections::HashMap<_, _> = project
        .hir
        .exprs
        .iter()
        .filter_map(|(id, expr)| {
            let route = if project
                .types
                .std_intrinsic_calls
                .get(&id)
                .is_some_and(|call| call.intrinsic == etas_std::intrinsic::runtime::TOOL_REFERENCE)
                || etas_types::source_execution::call_target(&project.hir, &project.types, id)
                    == Some(etas_std::StdExecutionRole::ToolReference)
            {
                ExpressionRoute::ToolReference
            } else if project.types.existential_packs.contains_key(&id) {
                return None;
            } else {
                match expr {
                    HirExpr::Literal(_) => ExpressionRoute::Literal,
                    // An operand which can itself call or suspend must first
                    // return to the machine to establish its continuation.
                    HirExpr::Binary { lhs, rhs, .. } if leaf(*lhs) && leaf(*rhs) => {
                        ExpressionRoute::Shallow
                    }
                    HirExpr::Unary { expr, .. } | HirExpr::Field { base: expr, .. }
                        if leaf(*expr) =>
                    {
                        ExpressionRoute::Shallow
                    }
                    HirExpr::Path(path)
                        if matches!(path.resolution, ResolveResult::PartiallyResolved(_))
                            && !project.types.bound_method_values.contains_key(&id) =>
                    {
                        ExpressionRoute::Shallow
                    }
                    HirExpr::Path(path) if !project.types.bound_method_values.contains_key(&id) => {
                        let ResolveResult::Resolved(symbol) = path.resolution else {
                            return None;
                        };
                        match project.hir.symbols.get(symbol)?.def {
                            SymbolDef::Param { .. }
                            | SymbolDef::Local { .. }
                            | SymbolDef::PatternBinding { .. } => ExpressionRoute::Local(symbol),
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            };
            Some((id, route))
        })
        .collect();
    if project
        .compile_options
        .optimization_level
        .enables(etas_frontend::OptimizationLevel::O2)
    {
        for (_, stmt) in project.hir.stmts.iter() {
            if let etas_hir::HirStmt::While { cond, body, .. } = stmt
                && let Some(plan) =
                    super::scalar_loop::ScalarLoop::prepare(project, literals, *cond, *body)
            {
                routes.insert(*cond, ExpressionRoute::ScalarLoop(Box::new(plan)));
            }
        }
    }
    routes
}

impl PreparedProgram {
    pub(crate) fn parameter_default(
        &self,
        reference: &etas_code::descriptor::ParameterDefaultInfo,
    ) -> Option<&etas_frontend::code::parameter_defaults::ParameterDefaultUnit> {
        self.arguments.default_unit(reference)
    }

    pub(crate) fn select_parameter_default(
        self: &Arc<Self>,
        reference: &etas_code::descriptor::ParameterDefaultInfo,
    ) -> Result<InterpreterPlan, Vec<Diagnostic>> {
        let unit = self.parameter_default(reference).ok_or_else(|| {
            vec![diagnostics::missing_checked_fact(
                diagnostics::primary_span(&self.program),
                "parameter default has no matching authored expression revision",
            )]
        })?;
        self.select_callable(CheckedCallableRoot::ParameterDefault(unit.parameter))
    }
    pub(crate) fn standard_library(
        &self,
    ) -> Option<&Arc<super::standard_library::StandardLibraryProgram>> {
        self.standard_library.as_ref()
    }
    pub(crate) fn checked(&self) -> &super::RuntimeProgram {
        &self.program
    }

    pub(crate) fn select_snapshot_callable(
        self: &Arc<Self>,
        ty: etas_types::TypeId,
        target: &crate::orchestration::CallTargetSnapshot,
    ) -> Result<Arc<InterpreterPlan>, String> {
        let root = crate::value::ScopedCallableValue::snapshot_root(&self.dispatch, target)?;
        let plan = Arc::new(self.select_callable(root).map_err(|errors| {
            format!("checkpoint execution root has no current checked plan: {errors:?}")
        })?);
        crate::value::ScopedCallableValue::checked_snapshot_root(
            &crate::value::CheckedExecutionProgram {
                checked: self.program.clone(),
                plan: plan.clone(),
                definitions: None,
                revision: None,
                foreign: None,
            },
            ty,
            target,
        )?;
        Ok(plan)
    }

    pub(crate) fn select_callable(
        self: &Arc<Self>,
        root: CheckedCallableRoot,
    ) -> Result<InterpreterPlan, Vec<Diagnostic>> {
        let index = match root {
            CheckedCallableRoot::Item(id) => id.0,
            CheckedCallableRoot::Lambda(id) | CheckedCallableRoot::StdReference(id) => id.0,
            CheckedCallableRoot::ParameterDefault(id) => id.0,
        };
        let key = (std::mem::discriminant(&root), index);
        let cached = self
            .callable_plans
            .lock()
            .expect("callable plans")
            .get(&key)
            .cloned();
        let selected = match cached {
            Some(selected) => selected,
            None => {
                let selected = self.prepare_callable(root)?;
                self.callable_plans
                    .lock()
                    .expect("callable plans")
                    .insert(key, selected.clone());
                selected
            }
        };
        Ok(InterpreterPlan {
            runtime: self.runtime.clone(),
            standard_library: self.standard_library.clone(),
            prepared: self.clone(),
            program: self.program.clone(),
            root,
            entry: selected.entry,
            dispatch: selected.dispatch,
            host_requirements: selected.host_requirements,
            action_mediation: selected.action_mediation,
            residual: self.residual.clone(),
            residual_installation: selected.installation,
            diagnostics: selected.diagnostics,
            known_std_types: self.known_std_types,
            slots: self.slots.clone(),
            frames: self.frames.clone(),
            arguments: self.arguments.clone(),
            closures: self.closures.clone(),
            named_variants: self.named_variants.clone(),
            records: self.records.clone(),
            globals: self.globals.clone(),
            resources: self.resources.clone(),
        })
    }

    fn prepare_callable(
        &self,
        root: CheckedCallableRoot,
    ) -> Result<super::types::CallablePlan, Vec<Diagnostic>> {
        let missing = |reason: String| {
            vec![diagnostics::missing_checked_fact(
                self.runtime
                    .hir
                    .items
                    .get(self.runtime.entry.unwrap_or(etas_hir::HirItemId(0)))
                    .map(etas_hir::HirItem::span)
                    .unwrap_or_else(|| {
                        etas_core::Span::empty(etas_core::SourceId(0), etas_core::TextSize::ZERO)
                    }),
                reason,
            )]
        };
        self.coverage
            .get(&root)
            .ok_or_else(|| missing("callable has no compiled coverage proof".into()))?
            .as_ref()
            .map_err(Clone::clone)?;
        let sites = self.dispatch.callable_sites(root).map_err(&missing)?;
        let contracts = self.dispatch.contracts();
        let checks = contracts.checks(root).map_err(&missing)?;
        let host_requirements = super::HostRequirementTable {
            entry: Some(
                contracts
                    .support(checks)
                    .map_err(|reason| missing(reason.into()))?
                    .clone(),
            ),
            service_check: sites.service_check,
        };
        let action_mediation = contracts
            .mediation(checks)
            .map_err(|reason| missing(reason.into()))?
            .clone();
        let installation = super::residual::ResidualInstallationEvidence::after_coverage(
            &self.runtime.hir,
            root,
            self.residual.clone(),
        )
        .map_err(&missing)?;
        Ok(super::types::CallablePlan {
            entry: crate::api::EntryPoint { item: checks.owner },
            dispatch: self.dispatch.select_sites(&sites),
            host_requirements,
            action_mediation,
            installation,
            diagnostics: self.diagnostics.clone(),
        })
    }
}

/// Consume compiler proof objects while the lowering session is alive. Runtime
/// entry selection only reads the emitted result and creates invocation state.
fn lower_callable_coverage(
    project: &CheckedProject,
    dispatch: &super::IntrinsicDispatchTable,
    residual: &Arc<super::residual::PreparedResidualPlans>,
    root: CheckedCallableRoot,
) -> Result<(), Vec<Diagnostic>> {
    let mut context = PlanContext::new(project);
    context.requested_root = Some(root);
    let sites = dispatch.callable_sites(root).map_err(|reason| {
        vec![diagnostics::missing_checked_fact(
            diagnostics::primary_span(project),
            reason,
        )]
    })?;
    context.callable_sites = Some(&sites);
    context.contracts = Some(dispatch.contracts());
    context.prepared_residual = Some(residual.clone());
    run_pipeline(
        &mut Pipeline::new("interpreter.plan.lower_entry_coverage")
            .pass(UsePreparedResidualPlansPass)
            .pass(BuildEntryPlanPass)
            .pass(VerifyResidualCoveragePass),
        &mut context,
    );
    if context
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
    {
        return Err(context.diagnostics);
    }
    context.residual_installation.ok_or_else(|| {
        vec![diagnostics::missing_checked_fact(
            diagnostics::primary_span(project),
            "callable coverage did not produce installation evidence",
        )]
    })?;
    Ok(())
}

impl InterpreterPlan {
    /// The installed SDK retains declarations outside the linked execution closure.
    /// Only analyzed bodies can execute, including SDK helpers and callback targets.
    pub(crate) fn may_checkpoint(&self) -> bool {
        self.prepared.dispatch.may_checkpoint()
            || self
                .standard_library
                .as_ref()
                .is_some_and(|sdk| sdk.prepared().dispatch.may_checkpoint())
    }

    pub(crate) fn prepared_program(&self) -> &Arc<PreparedProgram> {
        &self.prepared
    }

    pub(crate) fn select_entry(
        &self,
        project: &super::RuntimeProgram,
        entry: etas_hir::HirItemId,
    ) -> Result<Self, Vec<Diagnostic>> {
        self.select_callable(project, CheckedCallableRoot::Item(entry))
    }

    /// Selects an exact checked root while sharing program layouts and ABI data.
    pub fn select_callable(
        &self,
        project: &super::RuntimeProgram,
        root: CheckedCallableRoot,
    ) -> Result<Self, Vec<Diagnostic>> {
        if !Arc::ptr_eq(project, &self.program) {
            return Err(vec![diagnostics::missing_checked_fact(
                diagnostics::primary_span(project),
                "callable selection cannot reuse another checked program's plan",
            )]);
        }
        self.prepared.select_callable(root)
    }
}

fn run_pipeline<'a>(pipeline: &mut Pipeline<PlanContext<'a>>, context: &mut PlanContext<'a>) {
    let mut manager = PassManager::new();
    let profile = context
        .project
        .standard_library
        .as_ref()
        .map(|library| library.profile.clone())
        .unwrap_or_default();
    manager.config_mut().collect_timing = profile.is_enabled();
    let run = manager.run_pipeline(pipeline, context);
    for record in &run.records {
        if let Some(timing) = &record.timing {
            profile.counter(
                format!("interpreter.pass.{}.duration_ns", record.pass),
                timing.duration.as_nanos() as u64,
            );
        }
    }
    if let PassControl::Failed(failure) = run.control {
        context.push_missing_fact(
            diagnostics::primary_span(context.project),
            &format!("interpreter plan pipeline failed: {}", failure.message,),
        );
    }
}

fn layout_pipeline<'a>() -> Pipeline<PlanContext<'a>> {
    Pipeline::new("interpreter.plan.prepare_program")
        .pass(ValidateCheckedProjectPass)
        .pass(BuildSlotLayoutPass)
        .pass(BuildFrameLayoutsPass)
        .pass(BuildCallArgumentsPass)
        .pass(BuildClosureLayoutsPass)
        .pass(BuildNamedVariantLayoutsPass)
        .pass(BuildRecordLayoutsPass)
        .pass(BuildGlobalTablePass)
        .pass(BuildResourceHandleTablePass)
        .pass(BuildIntrinsicDispatchTablePass)
        .pass(ValidateResidualPlansPass)
        .pass(BindResidualSitesPass)
}
