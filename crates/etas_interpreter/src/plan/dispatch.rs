use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use etas_builtin::PureIntrinsicRegistry;
use etas_frontend::{CheckedCallableRoot, CheckedProject};
use etas_hir::{HirExpr, HirExprId, HirItemId, ResolveResult, SymbolDef, SymbolId};
use etas_std::{IntrinsicDispatch, StdIntrinsicId};
use etas_utils::{Pass, PassContext, PassManager, PassResult};

use crate::intrinsic::{
    dispatch::{CheckedStdIntrinsicCall, StdCallable, StdIntrinsicIdentity},
    pure::PureAbiProjector,
    registry::StdIntrinsicHandlerRegistry,
};
pub(crate) mod access;
mod agent_entries;
mod agents;
mod applications;
mod argument_slots;
mod resource_selectors;
pub(crate) use applications::NativeApplication;
mod bindings;
mod call_dictionaries;
mod call_graph;
mod callable_checks;
mod host_actions;
pub(super) use call_graph::CallableSites;
pub(super) use callable_checks::CallableContracts;
mod checked_actions;
mod checked_calls;
mod checked_definition_ops;
mod checked_signatures;
mod direct_calls;
pub(crate) mod enum_values;
pub(crate) mod handler_sites;
pub(crate) use direct_calls::DirectCall;
pub(crate) mod declarations;
mod default_actions;
mod effect_relations;
mod effect_rows;
mod forwarded_actions;
mod methods;
pub(crate) use methods::MethodDispatchPlan;
mod source_declarations;
pub(crate) mod tasks;
mod value_equalities;
pub(crate) mod value_sites;
pub(crate) use value_equalities::Target as ValueEqualityTarget;

use super::context::{PlanContext, plan_pass};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
pub struct IntrinsicDispatchTable {
    program: Arc<ProgramDispatch>,
    reflection_required: bool,
    reachable_intrinsics: HashSet<StdIntrinsicId>,
    #[serde(skip)]
    pub pure_registry: PureIntrinsicRegistry,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Default)]
struct ProgramDispatch {
    effect_registry: Arc<etas_effects::EffectRegistry>,
    selector_relations: effect_relations::SelectorRelations,
    tasks: tasks::TaskTables,
    agents: agents::AgentTables,
    value_sites: value_sites::ValueSites,
    source_declarations: source_declarations::SourceDeclarations,
    resource_selectors: resource_selectors::ResourceSelectors,
    agent_entries: agent_entries::AgentEntries,
    value_equalities: value_equalities::ValueEqualities,
    value_bindings: bindings::BindingLayouts,
    type_operands: super::type_operands::TypeOperands,
    declarations: declarations::Declarations,
    native_applications: applications::NativeApplications,
    storage: super::storage::StorageLayouts,
    host_codecs: Arc<super::host_codecs::HostCodecs>,
    accesses: access::AccessSites,
    graph: call_graph::CallGraph,
    checkpoint_body: bool,
    foreign_methods: HashSet<etas_code::MethodId>,
    contracts: CallableContracts,
    handlers_by_site: handler_sites::HandlerSites,
    source_actions: HashMap<HirExprId, Result<super::checked_action::ActionSite, String>>,
    direct_calls: direct_calls::DirectCalls,
    call_bindings: call_dictionaries::CallDictionaries,
    argument_slots: HashMap<HirExprId, argument_slots::ArgumentSlots>,
    methods: Arc<methods::MethodDispatchPlan>,
    compiler_actions: HashMap<etas_effects::ActionRef, forwarded_actions::CheckedCompilerAction>,
    forwarded_actions: HashMap<StdIntrinsicId, forwarded_actions::CheckedForwardedAction>,
    default_actions: HashMap<HirExprId, default_actions::CheckedDefaultAction>,
    default_action_intrinsics: HashSet<StdIntrinsicId>,
    std_methods: HashMap<HirExprId, CheckedStdIntrinsicCall>,
    std_type_members: HashSet<HirExprId>,
    std_call_origins: HashMap<HirExprId, CheckedStdIntrinsicCall>,
    pure_abi: Arc<PureAbiProjector>,
    native_abis: Vec<(
        StdIntrinsicId,
        etas_std::IntrinsicDispatch,
        etas_std::LoweringHint,
    )>,
    #[serde(skip)]
    handlers: StdIntrinsicHandlerRegistry,
    std_intrinsics: HashMap<SymbolId, StdIntrinsicIdentity>,
    enums: enum_values::EnumValues,
    native_actions: host_actions::HostActions,
    model_text: Option<Result<super::checked_action::CheckedActionAbi, String>>,
    imported_intrinsics: HashMap<StdIntrinsicId, IntrinsicDispatch>,
    callable_roots: HashMap<IntrinsicCallableAbi, HirExprId>,
    std_callable_origins: HashSet<HirExprId>,
    map_exprs: HashSet<HirExprId>,
    brace_literals: HashMap<HirExprId, BraceLiteralShape>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq, Hash)]
struct IntrinsicCallableAbi {
    intrinsic: u32,
    input: Vec<etas_types::TypeId>,
    output: etas_types::TypeId,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub(crate) struct StdEnumConstructor {
    pub name: String,
    pub arity: usize,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BraceLiteralShape {
    Record,
    Map,
}

impl IntrinsicDispatchTable {
    pub(crate) fn callable_checks(
        &self,
        root: CheckedCallableRoot,
    ) -> Result<callable_checks::CallableChecks, String> {
        self.program.contracts.checks(root)
    }
    pub(super) fn contracts(&self) -> &CallableContracts {
        &self.program.contracts
    }
    pub(crate) fn escaping_effects(
        &self,
        root: CheckedCallableRoot,
    ) -> Result<&etas_effects::EffectRow, String> {
        self.program.contracts.escaping(root)
    }
    #[cfg(test)]
    pub(crate) fn for_project(project: &CheckedProject) -> Result<Self, Vec<String>> {
        let root = project
            .entry
            .map(CheckedCallableRoot::Item)
            .ok_or_else(|| {
                vec!["intrinsic dispatch has no selected checked execution entry".into()]
            })?;
        Self::for_program(project)?
            .select_callable(root)
            .map_err(|error| vec![error])
    }

    fn for_program(project: &CheckedProject) -> Result<Self, Vec<String>> {
        Self::for_program_with_layouts(project, None)
    }

    fn for_program_with_layouts(
        project: &CheckedProject,
        installed: Option<&super::installed::InstalledDispatch>,
    ) -> Result<Self, Vec<String>> {
        for (call, symbol) in &project.types.source_flow_calls {
            let Some(HirExpr::Call { callee, .. }) = project.hir.exprs.get(*call) else {
                return Err(vec![
                    "source overload selection has no call expression".into(),
                ]);
            };
            let Some(HirExpr::Path(path)) = project.hir.exprs.get(*callee) else {
                return Err(vec![
                    "source overload selection has no declaration path".into(),
                ]);
            };
            let ResolveResult::Resolved(root) = path.resolution else {
                return Err(vec![
                    "source overload selection has no resolved declaration".into(),
                ]);
            };
            if !project
                .hir
                .flow_overload_group(root)
                .is_some_and(|group| group.contains(symbol))
                || !matches!(project.symbols.get(*symbol).map(|symbol| &symbol.def),
                    Some(SymbolDef::Item { item }) if matches!(project.hir.items.get(*item), Some(etas_hir::HirItem::Flow(_))))
            {
                return Err(vec![
                    "source overload selection differs from its declaration group".into(),
                ]);
            }
        }
        for (call, selected) in &project.types.library_flow_calls {
            if !matches!(project.hir.exprs.get(*call), Some(HirExpr::Call { .. }))
                || !project
                    .std_registry
                    .flow_body_binding(selected.symbol, selected.overload)
                    .is_some_and(|body| body.callable == selected.callable)
            {
                return Err(vec![
                    "library overload selection differs from its checked body binding".into(),
                ]);
            }
        }
        let methods = match installed.filter(|image| {
            image.type_count == project.type_store.len()
                && image.method_count == project.types.methods.entries().count()
        }) {
            Some(image) => image.methods.clone(),
            None => Arc::new(
                methods::MethodDispatchPlan::prepare(project).map_err(|error| vec![error])?,
            ),
        };
        let facts = project
            .compiler_effects()
            .map_err(|reason| vec![reason.to_owned()])?;
        checked_actions::validate(project, facts).map_err(|error| vec![error])?;
        checked_definition_ops::validate(project).map_err(|error| vec![error])?;
        let handlers = StdIntrinsicHandlerRegistry::build(&project.std_registry);
        let mut std_intrinsics = HashMap::new();
        let mut enum_constructors = HashMap::new();
        let mut imported_intrinsics = HashMap::new();
        let mut errors = Vec::new();
        for symbol in project.symbols.iter() {
            let SymbolDef::ImportAlias { path, .. } = &symbol.def else {
                continue;
            };
            if let Some(source) = project.hir.canonical_source_symbol(symbol.id)
                && source != symbol.id
                && matches!(project.symbols.get(source).map(|symbol| &symbol.def), Some(SymbolDef::Item { item }) if matches!(project.hir.items.get(*item), Some(etas_hir::HirItem::Flow(_))))
            {
                continue;
            }
            if let Some(target) = project.hir.canonical_source_symbol(symbol.id)
                && let Some(source) = project.symbols.get(target)
                && matches!(
                    source.def,
                    SymbolDef::EnumVariant { .. } | SymbolDef::ExternalEnumVariant { .. }
                )
            {
                let (_, _, variant) = project
                    .types
                    .enum_constructor(&project.type_store, source)
                    .ok_or_else(|| {
                        vec![format!(
                            "source enum alias {} has no checked constructor layout",
                            path.join(".")
                        )]
                    })?;
                enum_constructors.insert(
                    symbol.id,
                    StdEnumConstructor {
                        name: variant.name.clone(),
                        arity: variant.fields.len(),
                    },
                );
                continue;
            }
            if let Some(std_symbol) = project.std_registry.lookup_qualified(path)
                && (std_symbol.enum_owner.is_some()
                    || (std_symbol.kind == etas_std::StdSymbolKind::Constructor
                        && (project.std_registry.body_binding(std_symbol.id).is_some()
                            || (project.hir.source_import_targets.contains_key(&symbol.id)
                                && matches!(project.types.symbol_types.get(&symbol.id),
                                    Some(etas_types::SymbolTypeFact::Flow { signature })
                                        if signature.params.is_empty())))))
            {
                let Some(etas_types::SymbolTypeFact::Flow { signature }) =
                    project.types.symbol_types.get(&symbol.id)
                else {
                    errors.push(format!(
                        "standard enum constructor {} has no checked signature",
                        path.join(".")
                    ));
                    continue;
                };
                enum_constructors.insert(
                    symbol.id,
                    StdEnumConstructor {
                        name: std_symbol.name.clone(),
                        arity: signature.params.len(),
                    },
                );
                continue;
            }
            let Some(descriptor) = project
                .std_registry
                .lookup_qualified(path)
                .and_then(|std_symbol| std_symbol.intrinsic.as_ref())
            else {
                continue;
            };
            if let Err(error) = handlers.validate_descriptor(descriptor) {
                errors.push(error);
                continue;
            }
            if let Some(existing) = imported_intrinsics.insert(descriptor.id, descriptor.dispatch)
                && existing != descriptor.dispatch
            {
                errors.push(format!(
                    "standard intrinsic {} is imported with conflicting {:?} and {:?} dispatch categories",
                    descriptor.id.0, existing, descriptor.dispatch
                ));
                continue;
            }
            std_intrinsics.insert(
                symbol.id,
                StdIntrinsicIdentity {
                    intrinsic: descriptor.id,
                    dispatch: descriptor.dispatch,
                },
            );
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let (std_methods, std_type_members) =
            checked_signatures::lower(project, &handlers, &mut imported_intrinsics)
                .map_err(|error| vec![error])?;
        let origins = checked_calls::lower(project, &std_intrinsics, &std_methods)
            .map_err(|error| vec![error])?;
        let std_call_origins = origins.calls;
        let forwarded_actions =
            forwarded_actions::lower(project, &imported_intrinsics).map_err(|error| vec![error])?;
        let compiler_actions =
            forwarded_actions::lower_compilers(project).map_err(|error| vec![error])?;
        let (default_actions, default_action_intrinsics) =
            default_actions::lower(project, facts, &imported_intrinsics, &std_call_origins)
                .map_err(|error| vec![error])?;
        let mut callable_roots = HashMap::new();
        let mut std_callable_origins = HashSet::new();
        for (expr, fact) in &facts.std_callable_values {
            project
                .checked_callable_effects(CheckedCallableRoot::StdReference(*expr))
                .map_err(|error| vec![error.to_string()])?;
            let Some(etas_types::Type::Function(signature)) =
                project.type_store.get(fact.flow_type)
            else {
                return Err(vec![
                    "standard callable root has no checked function type".into(),
                ]);
            };
            std_callable_origins.insert(*expr);
            let key = IntrinsicCallableAbi {
                intrinsic: fact.intrinsic,
                input: signature.input.clone(),
                output: signature.output,
            };
            let previous = callable_roots.entry(key).or_insert(*expr);
            *previous = (*previous).min(*expr);
        }
        let mut map_exprs = HashSet::new();
        let mut brace_literals = HashMap::new();
        for (expr, ty) in project.types.expr_types.iter() {
            match project.type_store.get(*ty) {
                Some(etas_types::Type::Record(_)) => {
                    brace_literals.insert(*expr, BraceLiteralShape::Record);
                }
                Some(etas_types::Type::Map { .. }) => {
                    map_exprs.insert(*expr);
                    brace_literals.insert(*expr, BraceLiteralShape::Map);
                }
                _ => {}
            }
        }

        // Only PureKernel calls cross this ABI. Host actions use their own codecs.
        let pure_abi = if !imported_intrinsics
            .values()
            .any(|&kind| kind == IntrinsicDispatch::PureKernel)
        {
            Arc::default()
        } else if origins.primitive_pure_operands
            && checked_calls::primitive_contracts(project, &imported_intrinsics, &callable_roots)
        {
            Arc::new(PureAbiProjector::primitives(&project.type_store))
        } else if let Some(image) = installed.filter(|image| {
            image.type_count == project.type_store.len()
                && image.pure_abi.covers_checked_store(image.type_count)
        }) {
            image.pure_abi.clone()
        } else {
            Arc::new(
                PureAbiProjector::build_with_known_std_types(
                    &project.type_store,
                    &project.types.enum_layouts,
                    &project.types.known_std_types,
                )
                .map_err(|error| {
                    vec![format!(
                        "checked pure intrinsic ABI projection failed: {error}"
                    )]
                })?,
            )
        };

        let type_operands = super::type_operands::TypeOperands::lower(
            &project.type_store,
            &project.types.known_std_types,
            project.hir.source_standard_types,
            |id| crate::control::GenericBindings::is_checked_parameter(project, id),
        );
        let value_equalities = value_equalities::ValueEqualities::lower(project, &type_operands)
            .map_err(|error| vec![error])?;
        let call_bindings = call_dictionaries::CallDictionaries::lower(project, &type_operands)?;
        let argument_slots = argument_slots::lower(project);
        let declarations =
            declarations::Declarations::lower(project, &argument_slots, &std_callable_origins);
        let native_applications = applications::NativeApplications::lower(project, &declarations)
            .map_err(|error| vec![error])?;
        let enums = enum_values::EnumValues::lower(project, enum_constructors, &type_operands)
            .map_err(|error| vec![error])?;
        let lowering_inputs = project
            .execution_lowering_inputs()
            .map_err(|error| vec![error])?;
        let bound_specs = std::cell::OnceCell::new();
        let summaries = project
            .compiler_item_summaries()
            .map_err(|e| vec![e.to_owned()])?;
        let source_actions = facts
            .performed_actions
            .iter()
            .map(|(&expr, fact)| {
                let layout = argument_slots
                    .get(&expr)
                    .map(|layout| (layout.supplied.len(), layout.arity));
                (
                    expr,
                    super::checked_action::lower_source_action(
                        project,
                        expr,
                        fact,
                        layout,
                        &lowering_inputs,
                        &type_operands,
                        &bound_specs,
                    ),
                )
            })
            .collect();
        let selector_relations = effect_relations::SelectorRelations::lower(
            project,
            facts,
            summaries,
            &type_operands,
            &lowering_inputs,
        )
        .map_err(|error| vec![error])?;

        Ok(Self {
            reflection_required: false,
            reachable_intrinsics: HashSet::new(),
            pure_registry: PureIntrinsicRegistry,
            program: Arc::new(ProgramDispatch {
                effect_registry: project.effect_registry.clone(),
                selector_relations,
                tasks: tasks::TaskTables::lower(project),
                agents: agents::AgentTables::lower(project),
                value_sites: value_sites::ValueSites::lower(project),
                source_declarations: source_declarations::SourceDeclarations::lower(project),
                resource_selectors: resource_selectors::ResourceSelectors::lower(project),
                agent_entries: agent_entries::AgentEntries::lower(project, &type_operands),
                value_equalities,
                value_bindings: bindings::BindingLayouts::lower(project).map_err(|reason| vec![reason])?,
                checkpoint_body: project.reachability.analysis_items.iter().any(|item| {
                    matches!(project.hir.items.get(*item), Some(etas_hir::HirItem::Flow(flow))
                        if matches!(flow.body, etas_hir::HirFlowBody::Runtime { role: etas_std::StdExecutionRole::Checkpoint, .. }))
                }),
                foreign_methods: project.foreign_methods().cloned().collect(),
                graph: call_graph::CallGraph::lower(project, facts, summaries, &std_methods, &std_intrinsics),
                contracts: CallableContracts::lower(project, facts, summaries),
                handlers_by_site: handler_sites::HandlerSites::lower(project, facts, &type_operands),
                direct_calls: direct_calls::DirectCalls::lower(project)
                    .map_err(|reason| vec![reason])?,
                call_bindings,
                argument_slots,
                declarations,
                native_applications,
                storage: super::storage::StorageLayouts::lower(project).map_err(|reason| vec![reason])?,
                source_actions,
                methods,
                native_abis: project.std_registry.symbols().filter_map(|symbol| symbol.intrinsic.as_ref())
                    .map(|descriptor| (descriptor.id, descriptor.dispatch, descriptor.lowering.clone())).collect(),
                compiler_actions,
                forwarded_actions,
                default_actions,
                default_action_intrinsics,
                std_methods,
                std_type_members,
                std_call_origins,
                pure_abi,
                handlers,
                std_intrinsics,
                host_codecs: Arc::new(super::host_codecs::HostCodecs::lower(project)),
                accesses: access::AccessSites::lower(project).map_err(|e|vec![e])?,
                type_operands,
                enums,
                model_text: super::checked_action::lower_model_text(project),
                native_actions: host_actions::HostActions::lower(project, facts),
                imported_intrinsics,
                callable_roots,
                std_callable_origins,
                map_exprs,
                brace_literals,
            }),
        })
    }

    pub(super) fn restore(&mut self, _project: &CheckedProject) -> Result<(), String> {
        self.restore_runtime();
        Ok(())
    }
    pub(super) fn restore_runtime(&mut self) {
        let program = Arc::get_mut(&mut self.program).expect("freshly decoded dispatch");
        program.handlers = StdIntrinsicHandlerRegistry::from_abis(
            program
                .native_abis
                .iter()
                .map(|(id, dispatch, lowering)| (*id, *dispatch, lowering)),
        );
    }
    pub(super) fn installed_dispatch(
        &self,
    ) -> (Arc<methods::MethodDispatchPlan>, Arc<PureAbiProjector>) {
        (self.program.methods.clone(), self.program.pure_abi.clone())
    }

    #[cfg(test)]
    pub(super) fn select_callable(&self, root: CheckedCallableRoot) -> Result<Self, String> {
        let sites = self.callable_sites(root)?;
        Ok(self.select_sites(&sites))
    }

    pub(super) fn callable_sites(
        &self,
        root: CheckedCallableRoot,
    ) -> Result<CallableSites, String> {
        self.callable_checks(root)?;
        self.program.graph.select(root)
    }

    pub(super) fn select_sites(&self, sites: &CallableSites) -> Self {
        Self {
            program: self.program.clone(),
            reflection_required: sites.reflection,
            reachable_intrinsics: sites.intrinsics.clone(),
            pure_registry: PureIntrinsicRegistry,
        }
    }

    pub fn std_intrinsic(&self, symbol: SymbolId) -> Option<StdIntrinsicIdentity> {
        self.program.std_intrinsics.get(&symbol).copied()
    }

    /// The HIR producer constructs its concrete value before an implicit pack.
    pub(crate) fn producer_type(&self, expr: HirExprId) -> Option<etas_types::TypeId> {
        self.program
            .methods
            .pack(expr)
            .map(|pack| pack.source_type)
            .or_else(|| self.value_type(expr))
    }

    pub(crate) fn accesses(&self) -> &access::AccessSites {
        &self.program.accesses
    }

    pub(crate) fn host_codecs(&self) -> &super::host_codecs::HostCodecs {
        &self.program.host_codecs
    }

    pub(super) fn shared_host_codecs(&self) -> Arc<super::host_codecs::HostCodecs> {
        self.program.host_codecs.clone()
    }

    pub(crate) fn storage(&self) -> &super::storage::StorageLayouts {
        &self.program.storage
    }

    pub(crate) fn type_operands(&self) -> &super::type_operands::TypeOperands {
        &self.program.type_operands
    }

    pub(crate) fn value_bindings(&self) -> &bindings::BindingLayouts {
        &self.program.value_bindings
    }

    pub(crate) fn method_layouts(&self) -> &MethodDispatchPlan {
        &self.program.methods
    }

    pub(crate) fn autonomous_main(
        &self,
        ty: etas_types::TypeId,
    ) -> Result<Option<&agent_entries::AgentEntry>, String> {
        self.program.agent_entries.get(ty)
    }

    pub(crate) fn pty_action(&self, action: &etas_effects::ActionRef) -> bool {
        self.program.resource_selectors.pty_action(action)
    }

    pub(crate) fn memory_selector_matches(
        &self,
        selector: &[etas_types::EffectArgRef],
        region: &str,
        path: &[String],
    ) -> Option<bool> {
        self.program
            .resource_selectors
            .memory_matches(selector, region, path)
    }

    pub(crate) fn value_equality(
        &self,
        receiver: etas_types::TypeId,
    ) -> Result<Option<&value_equalities::ValueEquality>, &'static str> {
        self.program.value_equalities.get(receiver)
    }

    pub(crate) fn method(&self, expr: HirExprId) -> Option<&methods::MethodCallSite> {
        self.program.methods.call(expr)
    }

    pub(crate) fn policy_member(&self, item: HirItemId) -> Option<&etas_types::SpecMethodIdentity> {
        self.program.methods.policy_member(item)
    }

    pub(crate) fn policy_witness(
        &self,
        project: &super::RuntimeProgram,
        object: crate::value::ExistentialEvidence<'_>,
        member: &etas_types::SpecMethodIdentity,
    ) -> Result<
        (
            etas_types::method::MethodTarget,
            crate::control::GenericBindings,
        ),
        String,
    > {
        self.program
            .methods
            .policy_witness(project, self.type_operands(), object, member)
    }

    pub(crate) fn source_action_site(
        &self,
        expr: HirExprId,
    ) -> Result<&super::checked_action::ActionSite, String> {
        self.program
            .source_actions
            .get(&expr)
            .ok_or("action origin is not a checked perform/inference expression")?
            .as_ref()
            .map_err(Clone::clone)
    }

    pub(crate) fn default_call_interface(
        &self,
        expr: HirExprId,
        reference: &etas_code::descriptor::ParameterDefaultInfo,
    ) -> Option<&declarations::CallInterface> {
        if !self.argument_slots(expr)?.defaults.iter().any(|arg| {
            matches!(&arg.source, etas_types::ParameterDefaultRef::External { reference: checked } if checked == reference)
        }) {
            return None;
        }
        self.program.declarations.default_interface(expr)
    }

    pub(crate) fn tool_interface(&self, symbol: SymbolId) -> Option<&declarations::ToolInterface> {
        self.program.declarations.tool(symbol)
    }

    pub(crate) fn entry_parameters(&self, item: HirItemId) -> Option<&[etas_types::TypeId]> {
        self.program.declarations.entry_parameters(item)
    }

    pub(crate) fn entry_abi(&self, item: HirItemId) -> Option<declarations::EntryAbi<'_>> {
        self.program.declarations.entry(item)
    }

    pub(crate) fn native_application(
        &self,
        root: CheckedCallableRoot,
        bindings: &crate::control::GenericBindings,
        foreign_template: bool,
    ) -> Result<Option<NativeApplication>, String> {
        self.program.native_applications.verify(
            &self.program.declarations,
            self.type_operands(),
            root,
            bindings,
            foreign_template,
            true,
        )
    }

    pub(crate) fn verify_callable_application(
        &self,
        root: CheckedCallableRoot,
        bindings: &crate::control::GenericBindings,
    ) -> Result<(), String> {
        self.program
            .native_applications
            .verify(
                &self.program.declarations,
                self.type_operands(),
                root,
                bindings,
                false,
                false,
            )
            .map(|_| ())
    }

    pub(crate) fn agent_component(&self, item: HirItemId) -> Option<etas_types::TypeId> {
        self.program.declarations.agent_component(item)
    }

    pub(crate) fn callable_type(&self, expr: HirExprId) -> Option<etas_types::TypeId> {
        self.program.declarations.callable_type(expr)
    }

    pub(crate) fn argument_slots(&self, call: HirExprId) -> Option<&argument_slots::ArgumentSlots> {
        self.program.argument_slots.get(&call)
    }

    pub(crate) fn checked_call_bindings(
        &self,
        call: HirExprId,
        caller: &crate::control::GenericBindings,
    ) -> Result<crate::control::CheckedCallBindings, String> {
        self.program
            .call_bindings
            .resolve(call, caller, self.type_operands())
    }

    pub(crate) fn resolve_method(
        &self,
        project: &super::RuntimeProgram,
        call: HirExprId,
        bindings: &crate::control::GenericBindings,
        object: Option<crate::value::ExistentialEvidence<'_>>,
    ) -> Result<methods::ResolvedMethodCall<'_>, String> {
        self.program.methods.resolve(
            project,
            call,
            bindings,
            object,
            self.checked_call_bindings(call, bindings)?,
            self.type_operands(),
        )
    }

    pub(crate) fn saved_call_bindings(
        &self,
        project: &super::RuntimeProgram,
        call: HirExprId,
        bindings: &crate::control::GenericBindings,
    ) -> Result<crate::control::CheckedCallBindings, String> {
        if self
            .program
            .methods
            .has_static_witness(call, bindings, self.type_operands())?
        {
            Ok(self.resolve_method(project, call, bindings, None)?.bindings)
        } else {
            self.checked_call_bindings(call, bindings)
        }
    }

    pub(crate) fn is_foreign_method(&self, method: &etas_code::MethodId) -> bool {
        self.program.foreign_methods.contains(method)
    }

    pub(crate) fn intrinsic_callable_root(
        &self,
        identity: StdIntrinsicIdentity,
        input: &[etas_types::TypeId],
        output: etas_types::TypeId,
    ) -> Result<CheckedCallableRoot, String> {
        self.validate_std_intrinsic(identity)?;
        self.intrinsic_reference_root(identity.intrinsic, input, output)
    }

    /// Resolves a checked reference identity, not permission to execute it.
    pub(crate) fn intrinsic_reference_root(
        &self,
        intrinsic: StdIntrinsicId,
        input: &[etas_types::TypeId],
        output: etas_types::TypeId,
    ) -> Result<CheckedCallableRoot, String> {
        self.program
            .callable_roots
            .get(&IntrinsicCallableAbi {
                intrinsic: intrinsic.0,
                input: input.to_vec(),
                output,
            })
            .copied()
            .map(CheckedCallableRoot::StdReference)
            .ok_or_else(|| {
                "standard callable has no checked reference and effect summary for its ABI".into()
            })
    }

    pub(crate) fn std_callable_root(
        &self,
        call: &CheckedStdIntrinsicCall,
    ) -> Result<CheckedCallableRoot, String> {
        self.validate_std_call_origin(call.origin, call.identity)?;
        if !self.program.std_callable_origins.contains(&call.origin) {
            return Err("standard callable origin has no checked reference effect summary".into());
        }
        Ok(CheckedCallableRoot::StdReference(call.origin))
    }

    pub(crate) fn std_method(&self, expr: HirExprId) -> Option<&CheckedStdIntrinsicCall> {
        self.program.std_methods.get(&expr)
    }

    pub(crate) fn std_type_member(&self, expr: HirExprId) -> Option<&CheckedStdIntrinsicCall> {
        self.program
            .std_type_members
            .contains(&expr)
            .then(|| self.program.std_methods.get(&expr))
            .flatten()
    }

    pub(super) fn may_checkpoint(&self) -> bool {
        self.program.checkpoint_body
            || self
                .program
                .imported_intrinsics
                .contains_key(&StdIntrinsicId(etas_std::intrinsic::runtime::CHECKPOINT))
    }

    pub(crate) fn reflection_required(&self) -> bool {
        self.reflection_required
    }

    pub(crate) fn enum_constructor(&self, symbol: SymbolId) -> Option<&StdEnumConstructor> {
        self.program.enums.constructor(symbol)
    }

    pub(crate) fn native_actions(&self) -> &host_actions::HostActions {
        &self.program.native_actions
    }

    pub(crate) fn enums(&self) -> &enum_values::EnumValues {
        &self.program.enums
    }

    pub(crate) fn model_text(&self) -> Result<super::checked_action::CheckedActionAbi, String> {
        self.program
            .model_text
            .clone()
            .ok_or("missing checked ModelText.delta ABI")?
    }

    pub fn resolve_std_callable(
        &self,
        identity: StdIntrinsicIdentity,
    ) -> Result<StdCallable, String> {
        self.validate_std_intrinsic(identity)?;
        self.program
            .handlers
            .executable(identity.intrinsic, identity.dispatch)
    }

    pub fn validate_std_intrinsic(&self, identity: StdIntrinsicIdentity) -> Result<(), String> {
        let Some(imported_dispatch) = self
            .program
            .imported_intrinsics
            .get(&identity.intrinsic)
            .copied()
        else {
            return Err(format!(
                "standard intrinsic {} is not imported by the current checked interpreter plan",
                identity.intrinsic.0
            ));
        };
        if imported_dispatch != identity.dispatch {
            return Err(format!(
                "standard intrinsic {} dispatch mismatch: current plan uses {:?}, checkpoint/call target declares {:?}",
                identity.intrinsic.0, imported_dispatch, identity.dispatch
            ));
        }
        if !self.reachable_intrinsics.contains(&identity.intrinsic) {
            return Err(format!(
                "standard intrinsic {} is not reachable from the current checked interpreter entry",
                identity.intrinsic.0
            ));
        }
        if !self
            .program
            .handlers
            .contains(identity.intrinsic, identity.dispatch)
        {
            return Err(format!(
                "standard intrinsic {} has no {:?} handler in the current interpreter plan",
                identity.intrinsic.0, identity.dispatch
            ));
        }
        Ok(())
    }

    pub fn validate_pure_intrinsic(&self, intrinsic: StdIntrinsicId) -> Result<(), String> {
        self.validate_std_intrinsic(StdIntrinsicIdentity {
            intrinsic,
            dispatch: IntrinsicDispatch::PureKernel,
        })
    }

    pub fn pure_abi(&self) -> &PureAbiProjector {
        &self.program.pure_abi
    }

    pub fn is_map_expr(&self, expr: HirExprId) -> bool {
        self.program.map_exprs.contains(&expr)
    }

    pub fn brace_literal_shape(&self, expr: HirExprId) -> Option<BraceLiteralShape> {
        self.program.brace_literals.get(&expr).copied()
    }
}

pub(super) struct BuildIntrinsicDispatchTablePass;

impl Pass<PlanContext<'_>> for BuildIntrinsicDispatchTablePass {
    fn descriptor(&self) -> etas_utils::PassDescriptor {
        plan_pass("interpreter.plan.build_intrinsic_dispatch")
    }

    fn run(
        &mut self,
        context: &mut PlanContext<'_>,
        _pass_context: &PassContext<PlanContext<'_>>,
        _manager: &mut PassManager<PlanContext<'_>>,
    ) -> PassResult {
        match IntrinsicDispatchTable::for_program_with_layouts(
            context.project,
            context.installed_layouts.as_deref(),
        ) {
            Ok(dispatch) => context.dispatch = Some(dispatch),
            Err(errors) => {
                let span = crate::diagnostics::primary_span(context.project);
                for error in errors {
                    context.push_missing_fact(span, &error);
                }
            }
        }
        PassResult::unchanged()
    }
}

#[cfg(test)]
mod tests {
    use super::IntrinsicDispatchTable;

    #[test]
    fn imported_runtime_intrinsic_without_handler_fails_closed() {
        let checked = crate::testing::project::checked_project(
            r#"
module app.main;

import std.runtime.time.now;

flow main() -> unit {
  return;
}
"#,
        );
        let errors = IntrinsicDispatchTable::for_project(&checked)
            .expect_err("imported runtime intrinsic without a handler must fail closed");
        assert!(
            errors.iter().any(|error| {
                error.contains("std.runtime.time.now")
                    && error.contains("no registered Runtime handler")
            }),
            "{errors:?}"
        );
    }

    #[test]
    fn imported_but_entry_unreachable_intrinsic_is_not_checkpoint_executable() {
        let checked = crate::testing::project::checked_project(
            r#"
module app.main;

import std.io.println;

flow unused() -> unit ![Console, Error<IOError>] {
  println("unreachable");
}

flow main() -> unit {
  return;
}
"#,
        );
        let dispatch = IntrinsicDispatchTable::for_project(&checked).expect("plan should build");
        let identity = checked
            .symbols
            .iter()
            .find_map(|symbol| dispatch.std_intrinsic(symbol.id))
            .expect("println import should have an intrinsic identity");
        let error = dispatch
            .validate_std_intrinsic(identity)
            .expect_err("entry-unreachable intrinsic must not be checkpoint executable");
        assert!(error.contains("not reachable"), "{error}");
    }
}
