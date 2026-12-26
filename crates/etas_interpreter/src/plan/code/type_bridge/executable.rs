//! Executable revision correspondence. All relocation and interface decisions
//! were made by the compiler builder; no compiler owner is retained here.
use super::{ActionPair, BridgeTables, RevisionTypeBridgeError as Error, runtime::Direction};
use crate::plan::RuntimeProgram;
use etas_code::descriptor::GenericOwner;
use etas_types::{EffectRowRef, TypeId};
use std::sync::{Arc, OnceLock, Weak};

#[derive(Debug)]
pub(crate) struct RuntimeLibraryOwner {
    pub program: RuntimeProgram,
}

pub struct RevisionTypeBridge {
    original: RuntimeProgram,
    candidate: RuntimeProgram,
    pub(crate) tables: BridgeTables,
    library: Option<Arc<RuntimeLibraryOwner>>,
    owner: OnceLock<Weak<crate::api::code::RuntimeCodeRevision>>,
}

impl std::fmt::Debug for RevisionTypeBridge {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("RevisionTypeBridge")
            .field("types", &self.tables.forward.len())
            .finish_non_exhaustive()
    }
}

impl RevisionTypeBridge {
    pub(super) fn new(
        original: RuntimeProgram,
        candidate: RuntimeProgram,
        mut tables: BridgeTables,
        library: Option<Arc<RuntimeLibraryOwner>>,
    ) -> Self {
        tables.runtime_types.release_link_indexes();
        tables.bind_checked_scopes();
        Self {
            original,
            candidate,
            tables,
            library,
            owner: OnceLock::new(),
        }
    }
    pub(crate) fn from_installed_runtime(
        original: RuntimeProgram,
        candidate: RuntimeProgram,
        tables: BridgeTables,
    ) -> Self {
        let library = Some(Arc::new(RuntimeLibraryOwner {
            program: candidate.clone(),
        }));
        Self::new(original, candidate, tables, library)
    }
    pub fn original_program(&self) -> &RuntimeProgram {
        &self.original
    }
    pub fn candidate_program(&self) -> &RuntimeProgram {
        &self.candidate
    }
    pub(crate) fn standard_library_owner(&self) -> Option<&Arc<RuntimeLibraryOwner>> {
        self.library.as_ref()
    }
    pub(crate) fn bind_runtime_owner(&self, owner: &Arc<crate::api::code::RuntimeCodeRevision>) {
        self.owner.get_or_init(|| Arc::downgrade(owner));
    }
    pub(crate) fn runtime_owner(&self) -> Option<Arc<crate::api::code::RuntimeCodeRevision>> {
        self.owner.get().and_then(Weak::upgrade)
    }
    pub(in crate::plan::code) fn direction(&self, forward: bool) -> &Direction {
        if forward {
            &self.tables.runtime_types.forward
        } else {
            &self.tables.runtime_types.backward
        }
    }
    fn source(&self, source: &RuntimeProgram, forward: bool) -> Result<&Direction, Error> {
        let expected = if forward {
            &self.original
        } else {
            &self.candidate
        };
        if !Arc::ptr_eq(source, expected) {
            return Err(Error::WrongProgram);
        }
        Ok(self.direction(forward))
    }
    pub(crate) fn runtime_to_candidate(
        &self,
        source: &RuntimeProgram,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        self.source(source, true)?.compiled_type(ty)
    }
    pub(crate) fn runtime_to_original(
        &self,
        source: &RuntimeProgram,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        self.source(source, false)?.compiled_type(ty)
    }
    pub(crate) fn runtime_to_candidate_scoped(
        &self,
        source: &RuntimeProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        self.source(source, true)?.compiled_scoped(scope, ty)
    }
    pub(crate) fn runtime_to_original_scoped(
        &self,
        source: &RuntimeProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        self.source(source, false)?.compiled_scoped(scope, ty)
    }
    pub(crate) fn runtime_row_to_candidate(
        &self,
        source: &RuntimeProgram,
        row: EffectRowRef,
    ) -> Result<EffectRowRef, Error> {
        self.source(source, true)?.compiled_row(row)
    }
    pub(crate) fn runtime_row_to_original(
        &self,
        source: &RuntimeProgram,
        row: EffectRowRef,
    ) -> Result<EffectRowRef, Error> {
        self.source(source, false)?.compiled_row(row)
    }
    pub fn to_candidate(
        &self,
        source: &RuntimeProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        self.source(source, true)?;
        self.tables
            .forward
            .get(scope, ty)
            .copied()
            .flatten()
            .ok_or_else(|| Error::MissingType {
                scope: scope.clone(),
                ty,
            })
    }
    pub fn to_original(
        &self,
        source: &RuntimeProgram,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        self.source(source, false)?;
        self.tables
            .backward
            .get(scope, ty)
            .copied()
            .flatten()
            .ok_or_else(|| Error::MissingType {
                scope: scope.clone(),
                ty,
            })
    }
    pub(crate) fn callable_projection_type(
        &self,
        source: &RuntimeProgram,
        ty: TypeId,
        forward: bool,
    ) -> Result<TypeId, Error> {
        let direction = self.source(source, forward)?;
        let scopes = if forward {
            &self.tables.original_templates
        } else {
            &self.tables.candidate_templates
        };
        match scopes.get(&ty) {
            Some(scope) => direction.compiled_scoped(scope, ty),
            None => direction.compiled_type(ty),
        }
    }
    pub(crate) fn action_to_candidate(
        &self,
        source: &RuntimeProgram,
        action: &etas_effects::ActionRef,
    ) -> Result<&Arc<ActionPair>, Error> {
        self.source(source, true)?;
        self.tables.actions.to_candidate(action)
    }
    pub(crate) fn action_to_original(
        &self,
        source: &RuntimeProgram,
        action: &etas_effects::ActionRef,
    ) -> Result<&Arc<ActionPair>, Error> {
        self.source(source, false)?;
        self.tables.actions.to_original(action)
    }
    pub(crate) fn corresponding_action(
        &self,
        action: &etas_effects::ActionRef,
        forward: bool,
    ) -> Option<etas_effects::ActionRef> {
        self.tables.actions.corresponding_action(action, forward)
    }
    pub(in crate::plan::code) fn comparator_identity(&self) -> Option<(TypeId, TypeId)> {
        self.tables.comparator_identity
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
            .find_map(|(id, owner)| (*owner == item).then(|| id.as_method()).flatten())
    }
}
