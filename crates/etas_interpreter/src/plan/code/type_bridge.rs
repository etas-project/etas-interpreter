use std::collections::{BTreeMap, HashMap};

use etas_code::{
    CodeFingerprint,
    descriptor::{GenericOwner, TypeInfoRef},
};
use etas_frontend::{
    CheckedProgram,
    code::{definition::DefinitionCatalog, service::CheckedCandidate},
};
use etas_types::{ItemSignature, TypeId};

mod executable;
pub use executable::RevisionTypeBridge;
pub(crate) use executable::RuntimeLibraryOwner;
mod actions;
mod foreign_method_abi;
mod runtime;
mod scoped;
use scoped::ScopedTypes;
#[cfg(test)]
mod tests;
pub(crate) use actions::ActionPair;

#[derive(Debug)]
pub enum RevisionTypeBridgeError {
    WrongProgram,
    Projection(etas_frontend::code::descriptor::ProjectionError),
    AmbiguousType { scope: GenericOwner, ty: TypeId },
    MissingType { scope: GenericOwner, ty: TypeId },
    MissingCallable(etas_code::CallableId),
    InconsistentInterface(etas_code::CallableId),
    InconsistentDefinition(etas_code::DefinitionKey),
    AmbiguousAgentType(TypeId),
    InvalidRuntimeInterface(String),
    RuntimeType(etas_types::TypeSubstitutionError),
}

impl std::fmt::Display for RevisionTypeBridgeError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "checked revision type correspondence failed: {self:?}")
    }
}
impl std::error::Error for RevisionTypeBridgeError {}

/// Native checked correspondence under the unchanged frozen interface. The
/// descriptor fingerprints index nodes; they do not grant assignability or
/// authorize a caller-supplied graph as executable evidence.
pub struct CompilerRevisionTypeBridge {
    pub(super) representations: std::sync::Mutex<HashMap<(TypeId, TypeId), (TypeId, TypeId)>>,
    pub(super) value_layouts: Option<(
        std::sync::Arc<crate::plan::host_codecs::HostCodecs>,
        std::sync::Arc<crate::plan::host_codecs::HostCodecs>,
    )>,
    standard_library: Option<std::sync::Arc<etas_frontend::StandardLibrary>>,
    original: CheckedProgram,
    candidate: CheckedProgram,
    pub(crate) tables: BridgeTables,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct BridgeTables {
    forward: std::sync::Arc<ScopedTypes>,
    backward: std::sync::Arc<ScopedTypes>,
    original_callables: BTreeMap<etas_code::CallableId, etas_hir::HirItemId>,
    candidate_callables: BTreeMap<etas_code::CallableId, etas_hir::HirItemId>,
    original_agents: BTreeMap<TypeId, etas_hir::HirItemId>,
    candidate_agents: BTreeMap<TypeId, etas_hir::HirItemId>,
    comparator_identity: Option<(TypeId, TypeId)>,
    original_templates: HashMap<TypeId, GenericOwner>,
    candidate_templates: HashMap<TypeId, GenericOwner>,
    runtime_types: runtime::RuntimeTypeBridge,
    actions: actions::ActionBridge,
}

impl BridgeTables {
    fn bind_checked_scopes(&mut self) {
        self.runtime_types
            .bind_checked_scopes(&self.forward, &self.backward);
    }
}

impl std::fmt::Debug for CompilerRevisionTypeBridge {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("RevisionTypeBridge")
            .field("forward_types", &self.tables.forward.len())
            .field("backward_types", &self.tables.backward.len())
            .field("original_callables", &self.tables.original_callables.len())
            .field(
                "candidate_callables",
                &self.tables.candidate_callables.len(),
            )
            .finish_non_exhaustive()
    }
}

impl CompilerRevisionTypeBridge {
    pub(crate) fn into_runtime(
        self,
        original: crate::plan::RuntimeProgram,
        candidate: crate::plan::RuntimeProgram,
    ) -> Result<RevisionTypeBridge, RevisionTypeBridgeError> {
        let owns = |compiler: &CheckedProgram, runtime: &crate::plan::RuntimeProgram| {
            std::sync::Arc::ptr_eq(compiler.hir.shared_program(), runtime.hir.shared_program())
                || crate::plan::compiler_links::matches(compiler, runtime)
        };
        if !owns(&self.original, &original) || !owns(&self.candidate, &candidate) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        let library = self.standard_library.as_ref().map(|_| {
            std::sync::Arc::new(RuntimeLibraryOwner {
                program: candidate.clone(),
            })
        });
        Ok(RevisionTypeBridge::new(
            original,
            candidate,
            self.tables,
            library,
        ))
    }

    pub(crate) fn from_installed_tables(
        owner: &CheckedProgram,
        library: &std::sync::Arc<etas_frontend::StandardLibrary>,
        mut tables: BridgeTables,
    ) -> Self {
        tables.bind_checked_scopes();
        Self {
            original: owner.clone(),
            candidate: library.program.clone(),
            standard_library: Some(library.clone()),
            tables,
            representations: Default::default(),
            value_layouts: None,
        }
    }

    pub(crate) fn with_value_layouts(
        mut self,
        original: std::sync::Arc<crate::plan::host_codecs::HostCodecs>,
        candidate: std::sync::Arc<crate::plan::host_codecs::HostCodecs>,
    ) -> Self {
        self.value_layouts = Some((original, candidate));
        self
    }

    pub(crate) fn for_standard_library(
        original: &DefinitionCatalog,
        library: &DefinitionCatalog,
        owner: &std::sync::Arc<etas_frontend::StandardLibrary>,
        installed_fingerprints: Option<&super::super::installed::InstalledTypeFingerprints>,
    ) -> Result<Self, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(library.checked_program(), &owner.program)
            || !original
                .checked_program()
                .standard_library
                .as_ref()
                .is_some_and(|selected| std::sync::Arc::ptr_eq(selected, owner))
        {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        let mut bridge =
            Self::catalog_correspondence_prepared(original, library, installed_fingerprints)?;
        bridge.standard_library = Some(owner.clone());
        Ok(bridge)
    }
    pub(crate) fn from_catalogs(
        candidate: &CheckedCandidate,
        original: &DefinitionCatalog,
        compiled: &DefinitionCatalog,
    ) -> Result<Self, RevisionTypeBridgeError> {
        let bridge = Self::catalog_correspondence(original, compiled)?;
        if candidate.identity().kind() == etas_code::DefinitionKind::Agent {
            let component = |catalog: &DefinitionCatalog| {
                catalog
                    .agent_component(candidate.identity())
                    .ok_or_else(|| {
                        RevisionTypeBridgeError::InconsistentDefinition(
                            candidate.identity().clone(),
                        )
                    })
            };
            let (source, target) = (component(original)?, component(compiled)?);
            let owner = GenericOwner::Declaration(candidate.identity().clone());
            if bridge.to_candidate(&bridge.original, &owner, source)? != target
                || bridge.to_original(&bridge.candidate, &owner, target)? != source
            {
                return Err(RevisionTypeBridgeError::InconsistentDefinition(
                    candidate.identity().clone(),
                ));
            }
        }
        for (callable, _) in original.native_callables() {
            let owner = callable
                .as_method()
                .map(|method| GenericOwner::Method(method.clone()))
                .or_else(|| {
                    callable
                        .as_declaration()
                        .map(|declaration| GenericOwner::Declaration(declaration.clone()))
                })
                .ok_or_else(|| RevisionTypeBridgeError::MissingCallable(callable.clone()))?;
            let signature = |catalog: &DefinitionCatalog| {
                let item = catalog.item_owner(callable)?;
                match catalog.checked_program().types.item_signatures.get(&item)? {
                    ItemSignature::Flow(signature) | ItemSignature::Tool(signature) => {
                        Some(signature.clone())
                    }
                    ItemSignature::Agent(signature) => signature.callable().cloned(),
                    ItemSignature::TopLevelLet(_) => None,
                }
            };
            let left = signature(original)
                .ok_or_else(|| RevisionTypeBridgeError::MissingCallable(callable.clone()))?;
            let right = signature(compiled)
                .ok_or_else(|| RevisionTypeBridgeError::MissingCallable(callable.clone()))?;
            if left.params.len() != right.params.len()
                || left.generic_params.len() != right.generic_params.len()
            {
                return Err(RevisionTypeBridgeError::InconsistentInterface(
                    callable.clone(),
                ));
            }
            for (from, to) in left
                .params
                .iter()
                .zip(&right.params)
                .chain(std::iter::once((&left.output, &right.output)))
            {
                if bridge.to_candidate(&bridge.original, &owner, *from)? != *to
                    || bridge.to_original(&bridge.candidate, &owner, *to)? != *from
                {
                    return Err(RevisionTypeBridgeError::InconsistentInterface(
                        callable.clone(),
                    ));
                }
            }
        }
        Ok(bridge)
    }

    pub(crate) fn from_external_application(
        candidate: &CheckedCandidate,
        definitions: &etas_frontend::code::definition::NativeDefinitionStore,
        definition: &etas_code::definition::DefinitionRef,
        compiled: &DefinitionCatalog,
    ) -> Result<Self, RevisionTypeBridgeError> {
        if !candidate.matches_external_definition(definitions, definition)
            || !std::sync::Arc::ptr_eq(compiled.checked_program(), candidate.program())
        {
            return Err(RevisionTypeBridgeError::InconsistentDefinition(
                candidate.identity().clone(),
            ));
        }
        let view = definitions
            .resolve(definition)
            .map_err(|error| RevisionTypeBridgeError::InvalidRuntimeInterface(error.to_string()))?;
        let application = view.external_application().ok_or_else(|| {
            RevisionTypeBridgeError::InconsistentDefinition(candidate.identity().clone())
        })?;
        if !std::sync::Arc::ptr_eq(
            application.program(),
            definitions.catalog().checked_program(),
        ) || application.callable().as_declaration() != Some(candidate.identity())
        {
            return Err(RevisionTypeBridgeError::InconsistentDefinition(
                candidate.identity().clone(),
            ));
        }
        Self::catalog_correspondence(definitions.catalog(), compiled)
    }

    fn catalog_correspondence(
        original: &DefinitionCatalog,
        compiled: &DefinitionCatalog,
    ) -> Result<Self, RevisionTypeBridgeError> {
        let mut bridge = Self::catalog_correspondence_prepared(original, compiled, None)?;
        bridge.release_link_indexes();
        Ok(bridge)
    }

    fn catalog_correspondence_prepared(
        original: &DefinitionCatalog,
        compiled: &DefinitionCatalog,
        installed: Option<&super::super::installed::InstalledTypeFingerprints>,
    ) -> Result<Self, RevisionTypeBridgeError> {
        let original_keys = fingerprints(original)?;
        let compiled_keys = match installed {
            Some(keys) => compiled
                .native_type_origins()
                .iter()
                .map(|origin| {
                    let fingerprint =
                        match keys
                            .get(&origin.scope)
                            .and_then(|scope| scope.get(&origin.local))
                        {
                            Some(fingerprint) => *fingerprint,
                            // Linking can append caller-specific generic instances.
                            // Their types are the only SDK-side additions to index.
                            None => compiled
                                .descriptors()
                                .type_fingerprint(origin.descriptor)
                                .map_err(|error| {
                                    RevisionTypeBridgeError::Projection(
                                etas_frontend::code::descriptor::ProjectionError::Descriptor(error)
                            )
                                })?,
                        };
                    Ok((origin.descriptor, fingerprint))
                })
                .collect::<Result<HashMap<_, _>, RevisionTypeBridgeError>>()?,
            None => fingerprints(compiled)?,
        };
        let forward = correspond(original, &original_keys, compiled, &compiled_keys)?;
        let backward = correspond(compiled, &compiled_keys, original, &original_keys)?;
        let mut runtime_types =
            runtime::RuntimeTypeBridge::new(original, compiled, &forward, &backward)?;
        let forward = std::sync::Arc::new(ScopedTypes::from(forward));
        let backward = std::sync::Arc::new(ScopedTypes::from(backward));
        runtime_types.keep_scope_changes(&forward, &backward);
        runtime_types.bind_checked_scopes(&forward, &backward);
        let actions = actions::ActionBridge::new(original, compiled, &runtime_types)?;
        Ok(Self {
            representations: Default::default(),
            value_layouts: None,
            standard_library: None,
            original: original.checked_program().clone(),
            candidate: compiled.checked_program().clone(),
            tables: BridgeTables {
                original_templates: template_scopes(original),
                candidate_templates: template_scopes(compiled),
                forward,
                backward,
                original_callables: original
                    .native_callables()
                    .map(|(id, item)| (id.clone(), item))
                    .collect(),
                candidate_callables: compiled
                    .native_callables()
                    .map(|(id, item)| (id.clone(), item))
                    .collect(),
                original_agents: agent_items(original)?,
                candidate_agents: agent_items(compiled)?,
                comparator_identity: {
                    let path = &["std", "collections", "ComparatorIdentity"];
                    crate::eval::resolve_std_type(original.checked_program(), path).zip(
                        crate::eval::resolve_std_type(compiled.checked_program(), path),
                    )
                },
                runtime_types,
                actions,
            },
        })
    }

    pub(super) fn comparator_identity(&self) -> Option<(TypeId, TypeId)> {
        self.tables.comparator_identity
    }

    pub(crate) fn link_sdk_callable(
        &mut self,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<(TypeId, TypeId), String> {
        self.tables
            .runtime_types
            .backward
            .link_callable(&self.candidate, &self.original, scope, ty)
    }

    pub(crate) fn release_link_indexes(&mut self) {
        self.tables.runtime_types.release_link_indexes();
    }

    pub(super) fn direction(&self, to_candidate: bool) -> &runtime::Direction {
        if to_candidate {
            &self.tables.runtime_types.forward
        } else {
            &self.tables.runtime_types.backward
        }
    }

    pub fn original_program(&self) -> &CheckedProgram {
        &self.original
    }

    pub(crate) fn native_method(
        &self,
        item: etas_hir::HirItemId,
        candidate: bool,
    ) -> Option<&etas_code::MethodId> {
        let callables = if candidate {
            &self.tables.candidate_callables
        } else {
            &self.tables.original_callables
        };
        callables
            .iter()
            .find_map(|(identity, owner)| (*owner == item).then(|| identity.as_method()).flatten())
    }

    pub(crate) fn standard_library_owner(
        &self,
    ) -> Option<&std::sync::Arc<etas_frontend::StandardLibrary>> {
        self.standard_library.as_ref()
    }
    pub(super) fn type_lookup(
        &self,
        program: &CheckedProgram,
    ) -> Option<&etas_types::ty::TypeLookupIndex> {
        if std::sync::Arc::ptr_eq(program, &self.original) {
            Some(self.tables.runtime_types.backward.lookup(program))
        } else if std::sync::Arc::ptr_eq(program, &self.candidate) {
            Some(self.tables.runtime_types.forward.lookup(program))
        } else {
            None
        }
    }

    pub fn candidate_program(&self) -> &CheckedProgram {
        &self.candidate
    }

    pub(crate) fn runtime_to_candidate(
        &self,
        source: &CheckedProgram,
        ty: TypeId,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.original) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .runtime_types
            .forward
            .get(source, &self.candidate, ty)
    }

    pub(crate) fn runtime_to_original(
        &self,
        source: &CheckedProgram,
        ty: TypeId,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.candidate) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .runtime_types
            .backward
            .get(source, &self.original, ty)
    }

    /// Callable snapshots may retain a checked generic declaration template.
    /// Its row binders are related by that declaration's frozen interface.
    pub(crate) fn callable_projection_type(
        &self,
        source: &CheckedProgram,
        ty: TypeId,
        to_candidate: bool,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        let (expected, target, callables, direction) = if to_candidate {
            (
                &self.original,
                &self.candidate,
                &self.tables.original_callables,
                &self.tables.runtime_types.forward,
            )
        } else {
            (
                &self.candidate,
                &self.original,
                &self.tables.candidate_callables,
                &self.tables.runtime_types.backward,
            )
        };
        if !std::sync::Arc::ptr_eq(source, expected) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        let scope = checked_callable_template_scope(source, callables, ty);
        match scope {
            Some(scope) => direction.get_in_scope(source, target, &scope, ty),
            None => direction.get(source, target, ty),
        }
    }

    pub(crate) fn runtime_to_candidate_scoped(
        &self,
        source: &CheckedProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.original) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .runtime_types
            .forward
            .get_in_scope(source, &self.candidate, scope, ty)
    }

    pub(crate) fn runtime_to_original_scoped(
        &self,
        source: &CheckedProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.candidate) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .runtime_types
            .backward
            .get_in_scope(source, &self.original, scope, ty)
    }

    pub(crate) fn runtime_row_to_candidate(
        &self,
        source: &CheckedProgram,
        row: etas_types::EffectRowRef,
    ) -> Result<etas_types::EffectRowRef, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.original) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .runtime_types
            .forward
            .row(source, &self.candidate, row)
    }

    pub(crate) fn runtime_row_to_original(
        &self,
        source: &CheckedProgram,
        row: etas_types::EffectRowRef,
    ) -> Result<etas_types::EffectRowRef, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.candidate) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .runtime_types
            .backward
            .row(source, &self.original, row)
    }

    pub(crate) fn action_to_candidate(
        &self,
        source: &CheckedProgram,
        action: &etas_effects::ActionRef,
    ) -> Result<&std::sync::Arc<ActionPair>, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.original) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables.actions.to_candidate(action)
    }

    pub(crate) fn corresponding_action(
        &self,
        action: &etas_effects::ActionRef,
        forward: bool,
    ) -> Option<etas_effects::ActionRef> {
        self.tables.actions.corresponding_action(action, forward)
    }

    pub(crate) fn action_to_original(
        &self,
        source: &CheckedProgram,
        action: &etas_effects::ActionRef,
    ) -> Result<&std::sync::Arc<ActionPair>, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.candidate) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables.actions.to_original(action)
    }

    pub(crate) fn candidate_callable(
        &self,
        id: &etas_code::CallableId,
    ) -> Option<etas_hir::HirItemId> {
        self.tables.candidate_callables.get(id).copied()
    }

    pub(crate) fn original_callable(
        &self,
        id: &etas_code::CallableId,
    ) -> Option<etas_hir::HirItemId> {
        self.tables.original_callables.get(id).copied()
    }

    pub(crate) fn original_agent(&self, ty: TypeId) -> Option<etas_hir::HirItemId> {
        self.tables.original_agents.get(&ty).copied()
    }

    pub(crate) fn candidate_agent(&self, ty: TypeId) -> Option<etas_hir::HirItemId> {
        self.tables.candidate_agents.get(&ty).copied()
    }

    pub fn to_candidate(
        &self,
        source: &CheckedProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.original) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .forward
            .get(scope, ty)
            .copied()
            .flatten()
            .ok_or_else(|| RevisionTypeBridgeError::MissingType {
                scope: scope.clone(),
                ty,
            })
    }
    pub fn to_original(
        &self,
        source: &CheckedProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, RevisionTypeBridgeError> {
        if !std::sync::Arc::ptr_eq(source, &self.candidate) {
            return Err(RevisionTypeBridgeError::WrongProgram);
        }
        self.tables
            .backward
            .get(scope, ty)
            .copied()
            .flatten()
            .ok_or_else(|| RevisionTypeBridgeError::MissingType {
                scope: scope.clone(),
                ty,
            })
    }
}

fn agent_items(
    catalog: &DefinitionCatalog,
) -> Result<BTreeMap<TypeId, etas_hir::HirItemId>, RevisionTypeBridgeError> {
    let mut agents = BTreeMap::new();
    for (item, signature) in catalog.checked_program().types.item_signatures.iter() {
        if let ItemSignature::Agent(signature) = signature
            && agents.insert(signature.component, *item).is_some()
        {
            return Err(RevisionTypeBridgeError::AmbiguousAgentType(
                signature.component,
            ));
        }
    }
    Ok(agents)
}

pub(crate) fn fingerprints(
    catalog: &DefinitionCatalog,
) -> Result<HashMap<TypeInfoRef, CodeFingerprint>, RevisionTypeBridgeError> {
    let mut keys = HashMap::new();
    for origin in catalog.native_type_origins() {
        if let std::collections::hash_map::Entry::Vacant(entry) = keys.entry(origin.descriptor) {
            entry.insert(
                catalog
                    .descriptors()
                    .type_fingerprint(origin.descriptor)
                    .map_err(|error| {
                        RevisionTypeBridgeError::Projection(
                            etas_frontend::code::descriptor::ProjectionError::Descriptor(error),
                        )
                    })?,
            );
        }
    }
    Ok(keys)
}

fn correspond(
    from: &DefinitionCatalog,
    from_keys: &HashMap<TypeInfoRef, CodeFingerprint>,
    to: &DefinitionCatalog,
    to_keys: &HashMap<TypeInfoRef, CodeFingerprint>,
) -> Result<BTreeMap<(GenericOwner, TypeId), Option<TypeId>>, RevisionTypeBridgeError> {
    // Linked and imported signatures can use different local IDs for the
    // same checked declaration binder. Normalize those IDs before comparing
    // structural types that contain them; unrelated structural collisions
    // must still fail closed.
    let store = &to.checked_program().type_store;
    let mut declared_parameters = BTreeMap::new();
    for (callable, item) in to.native_callables() {
        let owner = match callable.as_method() {
            Some(method) => GenericOwner::Method(method.clone()),
            None => GenericOwner::Declaration(
                callable
                    .as_declaration()
                    .ok_or_else(|| RevisionTypeBridgeError::MissingCallable(callable.clone()))?
                    .clone(),
            ),
        };
        let signature = match to.checked_program().types.item_signatures.get(&item) {
            Some(ItemSignature::Flow(signature) | ItemSignature::Tool(signature)) => {
                Some(signature)
            }
            Some(ItemSignature::Agent(agent)) => agent.callable(),
            _ => None,
        };
        if let Some(signature) = signature {
            for (position, parameter) in signature.generic_params.iter().enumerate() {
                declared_parameters.insert((owner.clone(), position as u32), parameter.subject);
            }
        }
    }
    let mut parameters = BTreeMap::new();
    for origin in to.native_type_origins() {
        if let Some(etas_code::descriptor::TypeInfo::Parameter(reference)) =
            to.descriptors().type_info(origin.descriptor)
        {
            let key = (origin.scope.clone(), key(to_keys, origin.descriptor)?);
            let selected = parameters.entry(key).or_insert(origin.local);
            let binder = to.descriptors().binder(*reference).ok_or_else(|| {
                RevisionTypeBridgeError::MissingType {
                    scope: origin.scope.clone(),
                    ty: origin.local,
                }
            })?;
            if let Some(declared) =
                declared_parameters.get(&(binder.owner.clone(), binder.position))
            {
                *selected = *declared;
            } else if store.parameter_identity(origin.local).is_some() {
                *selected = origin.local;
            }
        }
    }
    let mut aliases: BTreeMap<GenericOwner, HashMap<TypeId, TypeId>> = BTreeMap::new();
    for origin in to.native_type_origins() {
        if let Some(parameter) =
            parameters.get(&(origin.scope.clone(), key(to_keys, origin.descriptor)?))
        {
            aliases
                .entry(origin.scope.clone())
                .or_default()
                .insert(origin.local, *parameter);
        }
    }
    let empty_names = HashMap::new();
    let mut targets = BTreeMap::new();
    for origin in to.native_type_origins() {
        let key = (origin.scope.clone(), key(to_keys, origin.descriptor)?);
        if let Some(previous) = targets.get_mut(&key) {
            if *previous == origin.local {
                continue;
            }
            if let Some(parameters) = aliases.get(&origin.scope) {
                let mut substitution =
                    etas_types::TypeSubstitutionEngine::existing(store, &empty_names)
                        .with_type_parameters(parameters);
                if let (Ok(left), Ok(right)) = (
                    substitution.substitute(*previous),
                    substitution.substitute(origin.local),
                ) {
                    if left == right {
                        *previous = left;
                        continue;
                    }
                }
            }
            return Err(RevisionTypeBridgeError::AmbiguousType {
                scope: origin.scope.clone(),
                ty: origin.local,
            });
        } else {
            targets.insert(key, origin.local);
        }
    }
    from.native_type_origins()
        .iter()
        .map(|origin| {
            let target = targets
                .get(&(origin.scope.clone(), key(from_keys, origin.descriptor)?))
                .copied();
            Ok(((origin.scope.clone(), origin.local), target))
        })
        .collect()
}

fn key(
    keys: &HashMap<TypeInfoRef, CodeFingerprint>,
    ty: TypeInfoRef,
) -> Result<CodeFingerprint, RevisionTypeBridgeError> {
    keys.get(&ty).copied().ok_or_else(|| {
        RevisionTypeBridgeError::Projection(
            etas_frontend::code::descriptor::ProjectionError::Invalid(
                "native type origin has no checked descriptor identity".into(),
            ),
        )
    })
}

fn checked_callable_template_scope(
    source: &CheckedProgram,
    callables: &BTreeMap<etas_code::CallableId, etas_hir::HirItemId>,
    ty: TypeId,
) -> Option<GenericOwner> {
    let etas_types::Type::Function(flow) = source.type_store.get(ty)? else {
        return None;
    };
    let matches = |signature: &etas_types::CallableSignature| {
        !signature.generic_params.is_empty()
            && signature.params == flow.input
            && signature.output == flow.output
            && signature.effects == flow.effects
    };
    for (callable, item) in callables {
        let signature = match source.types.item_signatures.get(item) {
            Some(ItemSignature::Flow(signature) | ItemSignature::Tool(signature)) => signature,
            _ => continue,
        };
        if matches(signature) {
            return callable
                .as_declaration()
                .map(|definition| GenericOwner::Declaration(definition.clone()))
                .or_else(|| {
                    callable
                        .as_method()
                        .map(|method| GenericOwner::Method(method.clone()))
                });
        }
    }
    for (symbol, signature) in &source.types.std_callable_signatures {
        if matches(signature) {
            let callable = &source.std_registry.body_binding(*symbol)?.callable;
            return callable
                .as_declaration()
                .map(|definition| GenericOwner::Declaration(definition.clone()));
        }
    }
    None
}

fn template_scopes(catalog: &DefinitionCatalog) -> HashMap<TypeId, GenericOwner> {
    let project = catalog.checked_program();
    let owner = |callable: &etas_code::CallableId| {
        callable
            .as_declaration()
            .map(|definition| GenericOwner::Declaration(definition.clone()))
            .or_else(|| {
                callable
                    .as_method()
                    .map(|method| GenericOwner::Method(method.clone()))
            })
    };
    let mut signatures = HashMap::new();
    let mut add = |signature: &etas_types::CallableSignature, scope: Option<GenericOwner>| {
        if signature.generic_params.is_empty() {
            return;
        }
        if let Some(scope) = scope {
            let flow = etas_types::FlowType {
                input: signature.params.clone(),
                output: signature.output,
                effects: signature.effects.clone(),
            };
            signatures.entry(flow).or_insert(scope);
        }
    };
    for (callable, item) in catalog.native_callables() {
        if let Some(ItemSignature::Flow(signature) | ItemSignature::Tool(signature)) =
            project.types.item_signatures.get(&item)
        {
            add(signature, owner(callable));
        }
    }
    for (symbol, signature) in &project.types.std_callable_signatures {
        add(
            signature,
            project
                .std_registry
                .body_binding(*symbol)
                .and_then(|binding| owner(&binding.callable)),
        );
    }
    project
        .type_store
        .iter()
        .filter_map(|(ty, data)| {
            let etas_types::Type::Function(signature) = data else {
                return None;
            };
            Some((ty, signatures.get(signature)?.clone()))
        })
        .collect()
}
