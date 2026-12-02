use std::sync::{Arc, OnceLock};

use etas_frontend::CheckedProgram;
use etas_types::{EffectArgRef, FlowType, TypeId};

use super::{RevisionValueBridgeError, convert_scoped};
use crate::value::{CheckedExecutionProgram, InterpValue};

/// A child projection of a proven frozen interface. Construction is private to
/// the value walker; callers cannot authorize a type pair by matching shapes.
#[derive(Debug)]
pub(crate) struct CallableValueProjection {
    source: CheckedProgram,
    target: CheckedProgram,
    from: TypeId,
    to: TypeId,
    source_signature: FlowType,
    target_signature: FlowType,
    revision: Option<super::RevisionProjection>,
    revision_owner: Option<Arc<crate::api::code::PreparedCodeRevision>>,
    typed_errors: OnceLock<Result<Box<[(TypeId, TypeId)]>, String>>,
}

impl CallableValueProjection {
    pub(crate) fn is_checked_method_template(
        &self,
        root: etas_frontend::CheckedCallableRoot,
    ) -> Result<bool, String> {
        let etas_frontend::CheckedCallableRoot::Item(item) = root else {
            return Ok(false);
        };
        for identity in self.target.foreign_methods() {
            let (origin, owner, _) = self
                .target
                .foreign_method(identity)
                .expect("listed foreign method");
            if owner != item
                || !Arc::ptr_eq(
                    origin.hir.shared_program(),
                    self.source.hir.shared_program(),
                )
            {
                continue;
            }
            let method =
                crate::plan::code::checked_foreign_method(&self.target, &self.source, identity)?;
            return Ok(!method.source.signature.generic_params.is_empty()
                || matches!(self.source.items.get(item), Some(etas_hir::HirItem::Flow(flow))
                    if self.source.types.type_impl_methods.get(&flow.symbol)
                        .is_some_and(|method| !method.owner_params.is_empty())));
        }
        Ok(false)
    }
    pub(crate) fn action_projection(&self) -> Result<Option<super::RevisionProjection>, String> {
        match &self.revision {
            Some(edge) => Ok(Some(edge.clone())),
            None if Arc::ptr_eq(&self.source, &self.target) => Ok(None),
            None => Err("callable action projection has no checked revision edge".into()),
        }
    }
    pub(super) fn new(
        source: CheckedProgram,
        target: CheckedProgram,
        from: TypeId,
        to: TypeId,
        source_signature: FlowType,
        target_signature: FlowType,
        revision: Option<super::RevisionProjection>,
    ) -> Self {
        let revision_owner = revision.as_ref().and_then(|edge| match edge {
            super::RevisionProjection::Candidate(bridge)
            | super::RevisionProjection::Original(bridge) => bridge.runtime_owner(),
        });
        Self {
            source,
            target,
            from,
            to,
            source_signature,
            target_signature,
            revision,
            revision_owner,
            typed_errors: OnceLock::new(),
        }
    }

    pub(crate) fn revision_owner(&self) -> Option<&Arc<crate::api::code::PreparedCodeRevision>> {
        self.revision_owner.as_ref()
    }

    pub(crate) fn restore_checked(
        edge: super::RevisionProjection,
        from: TypeId,
        to: TypeId,
    ) -> Result<Self, String> {
        if edge.callable_type(from)? != to {
            return Err(
                "checkpoint callable projection differs from its checked type bridge".into(),
            );
        }
        let source = edge.source().clone();
        let target = edge.target().clone();
        let (Some(etas_types::Type::Function(left)), Some(etas_types::Type::Function(right))) =
            (source.type_store.get(from), target.type_store.get(to))
        else {
            return Err(
                "checkpoint callable projection does not name checked function types".into(),
            );
        };
        Ok(Self::new(
            source.clone(),
            target.clone(),
            from,
            to,
            left.clone(),
            right.clone(),
            Some(edge),
        ))
    }
    pub(crate) fn source(&self) -> (&CheckedProgram, TypeId) {
        (&self.source, self.from)
    }
    pub(crate) fn target(&self) -> (&CheckedProgram, TypeId) {
        (&self.target, self.to)
    }
    pub(crate) fn signature(&self) -> &FlowType {
        &self.source_signature
    }
    pub(crate) fn reverses(&self, previous: &Self) -> bool {
        Arc::ptr_eq(&self.source, &previous.target)
            && Arc::ptr_eq(&self.target, &previous.source)
            && self.from == previous.to
            && self.to == previous.from
    }
    pub(crate) fn argument_to_source(
        &self,
        index: usize,
        value: InterpValue,
        execution: &CheckedExecutionProgram,
    ) -> Result<InterpValue, RevisionValueBridgeError> {
        let Some((&target, &source)) = self
            .target_signature
            .input
            .get(index)
            .zip(self.source_signature.input.get(index))
        else {
            return Err(super::error(
                self.from,
                self.to,
                super::RevisionValueFailure::InconsistentLayout,
            ));
        };
        convert_scoped(
            &self.target,
            &self.source,
            target,
            source,
            value,
            Some(execution),
            self.revision
                .as_ref()
                .map(super::RevisionProjection::reversed),
        )
    }
    pub(crate) fn result_to_target(
        &self,
        value: InterpValue,
        execution: &CheckedExecutionProgram,
    ) -> Result<InterpValue, RevisionValueBridgeError> {
        convert_scoped(
            &self.source,
            &self.target,
            self.source_signature.output,
            self.target_signature.output,
            value,
            Some(execution),
            self.revision.clone(),
        )
    }

    pub(crate) fn argument_to_target(
        &self,
        index: usize,
        value: InterpValue,
        execution: &CheckedExecutionProgram,
    ) -> Result<InterpValue, RevisionValueBridgeError> {
        let Some((&source, &target)) = self
            .source_signature
            .input
            .get(index)
            .zip(self.target_signature.input.get(index))
        else {
            return Err(super::error(
                self.from,
                self.to,
                super::RevisionValueFailure::InconsistentLayout,
            ));
        };
        convert_scoped(
            &self.source,
            &self.target,
            source,
            target,
            value,
            Some(execution),
            self.revision.clone(),
        )
    }

    pub(crate) fn error_to_target(
        &self,
        error_type: TypeId,
        value: InterpValue,
        execution: &CheckedExecutionProgram,
    ) -> Result<(TypeId, InterpValue), RevisionValueBridgeError> {
        let target_type = self.project_typed_error(error_type).map_err(|reason| {
            super::error(
                self.from,
                self.to,
                super::RevisionValueFailure::InvalidCallable(reason),
            )
        })?;
        let value = convert_scoped(
            &self.source,
            &self.target,
            error_type,
            target_type,
            value,
            Some(execution),
            self.revision.clone(),
        )?;
        Ok((target_type, value))
    }

    fn project_typed_error(&self, error_type: TypeId) -> Result<TypeId, String> {
        let pairs = self.typed_errors.get_or_init(|| self.checked_error_pairs());
        let pairs = pairs.as_ref().map_err(Clone::clone)?;
        pairs
            .iter()
            .find_map(|(from, to)| (*from == error_type).then_some(*to))
            .ok_or_else(|| {
                self.error_context(&format!(
                    "typed error {error_type:?} is absent from the checked callable row"
                ))
            })
    }

    fn error_context(&self, reason: &str) -> String {
        format!(
            "{reason}; frozen_descriptor={:?}; source_type={:?}, source_row={:?}; target_type={:?}, target_row={:?}",
            self.revision_owner.as_ref().map(|owner| owner.identity()),
            self.from,
            self.source_signature.effects,
            self.to,
            self.target_signature.effects,
        )
    }

    fn checked_error_pairs(&self) -> Result<Box<[(TypeId, TypeId)]>, String> {
        let invalid = |reason: &str| self.error_context(reason);
        let (source, target) = self
            .source_signature
            .effects
            .as_ref()
            .zip(self.target_signature.effects.as_ref())
            .ok_or_else(|| {
                invalid("typed error projection requires checked callable effect rows")
            })?;
        if source.tail.is_some()
            || target.tail.is_some()
            || source.effects.len() != target.effects.len()
        {
            return Err(invalid(
                "typed error projection requires closed, corresponding callable rows",
            ));
        }
        // Compare in one checked namespace. User effect spellings become sealed
        // identities in the SDK, and a target row may list its members differently.
        let mapped = match &self.revision {
            Some(edge) => edge
                .effect_row(source.clone())
                .map_err(|reason| invalid(&reason))?,
            None if Arc::ptr_eq(&self.source, &self.target) => source.clone(),
            None => {
                return Err(invalid(
                    "callable error projection has no checked revision edge",
                ));
            }
        };
        let mut unmatched: Vec<_> = target.effects.iter().collect();
        for effect in &mapped.effects {
            let Some(index) = unmatched
                .iter()
                .position(|candidate| **candidate == *effect)
            else {
                return Err(invalid("projected callable effect identities disagree"));
            };
            unmatched.swap_remove(index);
        }
        if mapped.tail.is_some() || !unmatched.is_empty() {
            return Err(invalid("projected callable effect rows do not correspond"));
        }
        // Relocation preserves each original member's position in a closed row.
        // Cache only checked Error payload pairs; ordinary calls do no extra work.
        let mut pairs = Vec::new();
        for (from, to) in source.effects.iter().zip(&mapped.effects) {
            if from.name != "Error" {
                continue;
            }
            let ([EffectArgRef::Type(from)], [EffectArgRef::Type(to)]) =
                (from.args.as_slice(), to.args.as_slice())
            else {
                return Err(invalid(
                    "projected Error row has no single checked type selector",
                ));
            };
            if pairs
                .iter()
                .any(|(previous, target)| previous == from && target != to)
            {
                return Err(invalid("typed error has ambiguous callable projection"));
            }
            pairs.push((*from, *to));
        }
        Ok(pairs.into_boxed_slice())
    }
}
