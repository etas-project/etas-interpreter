use std::sync::Arc;

use super::RevisionTypeBridge;
use crate::{
    control::CallTarget,
    value::{AgentRevisionValue, CheckedExecutionProgram, InterpValue, ScopedCallableValue},
};
use etas_frontend::CheckedProgram;
use etas_types::TypeId;

#[derive(Clone, Debug)]
pub(crate) enum RevisionProjection {
    Candidate(Arc<RevisionTypeBridge>),
    Original(Arc<RevisionTypeBridge>),
}

impl RevisionProjection {
    pub(super) fn prepared_callable_projection(
        &self,
        types: (TypeId, TypeId),
    ) -> Option<super::CallableValueProjection> {
        let layout = match self {
            Self::Candidate(bridge) => bridge.direction(true).callable_layout(types),
            Self::Original(bridge) => bridge.direction(false).callable_layout(types),
        }?;
        Some(super::CallableValueProjection::new(
            self.source().clone(),
            self.target().clone(),
            types.0,
            types.1,
            layout.source_signature.clone(),
            layout.target_signature.clone(),
            Some(self.clone()),
        ))
    }

    pub(crate) fn project_linked_callable(
        &self,
        item: etas_hir::HirItemId,
        types: (TypeId, TypeId),
        execution: &CheckedExecutionProgram,
    ) -> Result<CallTarget, String> {
        let projection = self
            .prepared_callable_projection(types)
            .ok_or("callable has no linked value projection")?;
        ScopedCallableValue::project(execution, CallTarget::FlowItem(item), projection)
    }

    pub(crate) fn foreign_method(
        &self,
        identity: &etas_code::MethodId,
        execution: &CheckedExecutionProgram,
    ) -> Result<CallTarget, String> {
        let (item, types) = match self {
            Self::Candidate(bridge) => bridge.direction(true).foreign_method(identity),
            Self::Original(bridge) => bridge.direction(false).foreign_method(identity),
        }?;
        self.project_linked_callable(item, types, execution)
    }

    pub(crate) fn foreign_method_item(
        &self,
        identity: &etas_code::MethodId,
    ) -> Option<etas_hir::HirItemId> {
        match self {
            Self::Candidate(bridge) => bridge.direction(true).foreign_method_item(identity),
            Self::Original(bridge) => bridge.direction(false).foreign_method_item(identity),
        }
    }

    pub(super) fn is_foreign_template(&self, item: etas_hir::HirItemId) -> bool {
        match self {
            Self::Candidate(bridge) => bridge.direction(true).is_foreign_template(item),
            Self::Original(bridge) => bridge.direction(false).is_foreign_template(item),
        }
    }

    pub(crate) fn has_foreign_methods(&self) -> bool {
        match self {
            Self::Candidate(bridge) => bridge.direction(true).has_foreign_methods(),
            Self::Original(bridge) => bridge.direction(false).has_foreign_methods(),
        }
    }

    pub(crate) fn checkpoint(
        &self,
        context: &mut crate::eval::machine::snapshot::CaptureContext,
    ) -> Result<crate::orchestration::CheckedProjectionSnapshot, String> {
        use crate::orchestration::{
            CallableProjectionOrigin, CheckedProjectionSnapshot, CheckpointCodeRevision,
        };
        let (origin, to_candidate) = if let Some(library) = self.standard_library_owner() {
            let to_candidate = Arc::ptr_eq(self.target(), &library.program);
            let owner = if to_candidate {
                self.source()
            } else {
                self.target()
            };
            (
                CallableProjectionOrigin::StandardLibrary {
                    owner: Box::new(context.program_reference(owner)?),
                },
                to_candidate,
            )
        } else {
            let owner = self
                .runtime_owner()
                .ok_or("action projection has no pinned revision owner")?;
            let external = owner
                .saved_external_type_bridge()
                .is_some_and(|bridge| self.uses_bridge(bridge));
            if !external && !self.uses_bridge(owner.type_bridge()) {
                return Err("action projection has an unowned checked bridge".into());
            }
            context.bind_revision(&owner);
            (
                CallableProjectionOrigin::Revision {
                    revision: Box::new(CheckpointCodeRevision::for_revision(&owner)),
                    external,
                },
                Arc::ptr_eq(self.target(), owner.program()),
            )
        };
        Ok(CheckedProjectionSnapshot {
            origin,
            to_candidate,
        })
    }

    pub(crate) fn uses_bridge(&self, expected: &Arc<RevisionTypeBridge>) -> bool {
        match self {
            Self::Candidate(bridge) | Self::Original(bridge) => Arc::ptr_eq(bridge, expected),
        }
    }
    pub(crate) fn runtime_owner(&self) -> Option<Arc<crate::api::code::PreparedCodeRevision>> {
        match self {
            Self::Candidate(bridge) | Self::Original(bridge) => bridge.runtime_owner(),
        }
    }
    pub(crate) fn standard_library_owner(&self) -> Option<&Arc<etas_frontend::StandardLibrary>> {
        match self {
            Self::Candidate(bridge) | Self::Original(bridge) => bridge.standard_library_owner(),
        }
    }
    pub(super) fn comparator_identity(&self) -> Option<(TypeId, TypeId)> {
        match self {
            Self::Candidate(bridge) => bridge.comparator_identity(),
            Self::Original(bridge) => bridge.comparator_identity().map(|(from, to)| (to, from)),
        }
    }

    pub(super) fn representations(
        &self,
        from: TypeId,
        to: TypeId,
    ) -> Result<(TypeId, TypeId), super::RevisionValueFailure> {
        use super::projection::CheckedValueTypes;
        if let Some((source, target)) = self.value_layouts() {
            let left = source
                .nominal_payload(from)
                .ok_or(super::RevisionValueFailure::MissingRepresentation)?;
            let right = target
                .nominal_payload(to)
                .ok_or(super::RevisionValueFailure::MissingRepresentation)?;
            return Ok((left, right));
        }
        // Keys and results always use the bridge's original -> candidate order.
        let (bridge, key) = match self {
            Self::Candidate(bridge) => (bridge, (from, to)),
            Self::Original(bridge) => (bridge, (to, from)),
        };
        let mut cache = bridge.representations.lock().unwrap();
        let pair = match cache.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let resolve = |program, ty| {
                    CheckedValueTypes::resolve_representation(
                        program,
                        bridge.type_lookup(program),
                        ty,
                    )
                };
                let pair = (
                    resolve(bridge.original_program(), key.0)?,
                    resolve(bridge.candidate_program(), key.1)?,
                );
                *entry.insert(pair)
            }
        };
        Ok(match self {
            Self::Candidate(_) => pair,
            Self::Original(_) => (pair.1, pair.0),
        })
    }

    pub(super) fn value_layouts(
        &self,
    ) -> Option<(
        &crate::plan::host_codecs::HostCodecs,
        &crate::plan::host_codecs::HostCodecs,
    )> {
        let (bridge, candidate) = match self {
            Self::Candidate(bridge) => (bridge, true),
            Self::Original(bridge) => (bridge, false),
        };
        let (original, compiled) = bridge.value_layouts.as_ref()?;
        Some(if candidate {
            (original, compiled)
        } else {
            (compiled, original)
        })
    }
    pub(crate) fn source(&self) -> &CheckedProgram {
        match self {
            Self::Candidate(bridge) => bridge.original_program(),
            Self::Original(bridge) => bridge.candidate_program(),
        }
    }
    pub(crate) fn target(&self) -> &CheckedProgram {
        match self {
            Self::Candidate(bridge) => bridge.candidate_program(),
            Self::Original(bridge) => bridge.original_program(),
        }
    }
    pub(crate) fn runtime_type(&self, ty: TypeId) -> Result<TypeId, String> {
        match self {
            Self::Candidate(bridge) => bridge.runtime_to_candidate(self.source(), ty),
            Self::Original(bridge) => bridge.runtime_to_original(self.source(), ty),
        }
        .map_err(|error| error.to_string())
    }

    pub(crate) fn source_method(&self, item: etas_hir::HirItemId) -> Option<&etas_code::MethodId> {
        match self {
            Self::Candidate(bridge) => bridge.native_method(item, false),
            Self::Original(bridge) => bridge.native_method(item, true),
        }
    }

    pub(crate) fn type_in_scope(
        &self,
        scope: &etas_code::descriptor::GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, String> {
        match self {
            Self::Candidate(bridge) => bridge.runtime_to_candidate_scoped(self.source(), scope, ty),
            Self::Original(bridge) => bridge.runtime_to_original_scoped(self.source(), scope, ty),
        }
        .map_err(|error| error.to_string())
    }

    pub(crate) fn callable_type(&self, ty: TypeId) -> Result<TypeId, String> {
        match self {
            Self::Candidate(bridge) => bridge.callable_projection_type(self.source(), ty, true),
            Self::Original(bridge) => bridge.callable_projection_type(self.source(), ty, false),
        }
        .map_err(|error| error.to_string())
    }

    pub(crate) fn value_in_scope(
        &self,
        scope: &etas_code::descriptor::GenericOwner,
        ty: TypeId,
        value: crate::value::InterpValue,
        execution: &crate::value::CheckedExecutionProgram,
    ) -> Result<crate::value::InterpValue, String> {
        let kind = value.kind_name();
        match self {
            Self::Candidate(bridge) => {
                bridge.value_to_candidate_scoped(self.source(), scope, ty, value, execution)
            }
            Self::Original(bridge) => {
                bridge.value_to_original_scoped(self.source(), scope, ty, value, execution)
            }
        }
        .map_err(|error| self.value_error(error, kind, execution))
    }
    pub(crate) fn action(
        &self,
        action: &etas_effects::ActionRef,
    ) -> Result<etas_effects::ActionRef, String> {
        match self {
            Self::Candidate(bridge) => bridge
                .action_to_candidate(self.source(), action)
                .map(|pair| pair.candidate.clone()),
            Self::Original(bridge) => bridge
                .action_to_original(self.source(), action)
                .map(|pair| pair.original.clone()),
        }
        .map_err(|error| error.to_string())
    }

    pub(crate) fn corresponding_action(
        &self,
        action: &etas_effects::ActionRef,
    ) -> Option<etas_effects::ActionRef> {
        match self {
            Self::Candidate(bridge) => bridge.corresponding_action(action, true),
            Self::Original(bridge) => bridge.corresponding_action(action, false),
        }
    }

    pub(crate) fn reversed(&self) -> Self {
        match self {
            Self::Candidate(bridge) => Self::Original(bridge.clone()),
            Self::Original(bridge) => Self::Candidate(bridge.clone()),
        }
    }

    pub(crate) fn effect_row(
        &self,
        row: etas_types::EffectRowRef,
    ) -> Result<etas_types::EffectRowRef, String> {
        match self {
            Self::Candidate(bridge) => bridge.runtime_row_to_candidate(self.source(), row),
            Self::Original(bridge) => bridge.runtime_row_to_original(self.source(), row),
        }
        .map_err(|error| error.to_string())
    }

    pub(crate) fn value(
        &self,
        ty: TypeId,
        value: crate::value::InterpValue,
        execution: &crate::value::CheckedExecutionProgram,
    ) -> Result<(TypeId, crate::value::InterpValue), String> {
        let target = self.runtime_type(ty)?;
        Ok((target, self.linked_value((ty, target), value, execution)?))
    }

    pub(crate) fn linked_value(
        &self,
        (ty, target): (TypeId, TypeId),
        value: InterpValue,
        execution: &CheckedExecutionProgram,
    ) -> Result<InterpValue, String> {
        let kind = value.kind_name();
        super::convert_scoped(
            self.source(),
            self.target(),
            ty,
            target,
            value,
            Some(execution),
            Some(self.clone()),
        )
        .map_err(|error| self.value_error(error, kind, execution))
    }

    fn value_error(
        &self,
        error: super::RevisionValueBridgeError,
        kind: &str,
        execution: &crate::value::CheckedExecutionProgram,
    ) -> String {
        if let super::RevisionValueBridgeError::Value {
            source,
            target,
            failure,
        } = &error
        {
            use etas_types::ty::display_type;
            let actual = match failure {
                super::RevisionValueFailure::WrongNominalIdentity { actual } => {
                    format!(
                        ", actual {}",
                        display_type(&self.source().type_store, *actual)
                    )
                }
                _ => String::new(),
            };
            return format!(
                "{error}; source type {}, target type {}{actual}, root value kind {kind}, \
                 execution root {:?}, source standard types {}, target standard types {}",
                display_type(&self.source().type_store, *source),
                display_type(&self.target().type_store, *target),
                execution.plan.root,
                self.source().hir.source_standard_types,
                self.target().hir.source_standard_types,
            );
        }
        error.to_string()
    }

    pub(super) fn agent(
        &self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        from: TypeId,
        to: TypeId,
        value: AgentRevisionValue,
    ) -> Result<AgentRevisionValue, String> {
        let (bridge, candidate) = match self {
            Self::Candidate(bridge) => (bridge, true),
            Self::Original(bridge) => (bridge, false),
        };
        let (expected_source, expected_target) = if candidate {
            (bridge.original_program(), bridge.candidate_program())
        } else {
            (bridge.candidate_program(), bridge.original_program())
        };
        if !Arc::ptr_eq(source, expected_source) || !Arc::ptr_eq(target, expected_target) {
            return Err("agent projection disagrees with its checked revision edge".into());
        }
        value.project_checked(source, target, from, to, candidate.then(|| bridge.clone()))
    }
}
