//! The fixed collection equality is selected while lowering. Execution passes
//! its receiver dictionary to the ordinary Etas method body.
use etas_frontend::CheckedProject;
use etas_hir::HirItemId;
use etas_types::{Type, TypeId, TypeSubstitutionEngine};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct ValueEqualities {
    entries: HashMap<TypeId, Selection>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Selection {
    Body(ValueEquality),
    Missing,
    Ambiguous,
    Invalid,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ValueEquality {
    pub(crate) target: Target,
    pub(crate) bindings: Box<[(TypeId, TypeId)]>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Target {
    Source(HirItemId),
    External(etas_code::MethodId),
}

fn owner(id: TypeId, ty: &Type) -> TypeId {
    match ty {
        Type::Applied { constructor, .. } => TypeId(constructor.0),
        _ => id,
    }
}

impl ValueEqualities {
    pub(super) fn lower(project: &CheckedProject) -> Result<Self, String> {
        let mut result = Self::default();
        if !project.hir.source_standard_types {
            return Ok(result);
        }
        let store = &project.type_store;
        let mut methods = HashMap::<_, Vec<_>>::new();
        for (method, _) in project.types.value_equality_methods() {
            let ty = store
                .get(method.receiver_type)
                .ok_or("value equality method has no receiver type")?;
            methods
                .entry(owner(method.receiver_type, ty))
                .or_default()
                .push(method);
        }
        let names = HashMap::new();
        let validation = TypeSubstitutionEngine::existing(store, &names);
        for (receiver, ty) in store.iter() {
            let constructor = owner(receiver, ty);
            if !store.nominal_identity(constructor).is_some_and(|identity| {
                etas_std::source_value_equality_owner(identity.module(), identity.declaration())
            }) {
                continue;
            }
            match validation.validate_closed_argument(receiver) {
                Err(
                    etas_types::TypeSubstitutionError::UnresolvedType(_)
                    | etas_types::TypeSubstitutionError::OpenEffectRow(_),
                ) => continue,
                Err(error) => return Err(error.to_string()),
                Ok(()) => (),
            }
            let mut selected = Selection::Missing;
            for method in methods.get(&constructor).into_iter().flatten() {
                let Some(bindings) = etas_types::solver::spec_solver::match_implementation_subject(
                    store,
                    &method.owner_params,
                    method.receiver_type,
                    receiver,
                ) else {
                    continue;
                };
                if !matches!(selected, Selection::Missing) {
                    selected = Selection::Ambiguous;
                    break;
                }
                let target = match &method.target {
                    etas_types::method::MethodTarget::Source { callable, .. } => {
                        Target::Source(*callable)
                    }
                    etas_types::method::MethodTarget::External { identity } => {
                        Target::External(identity.clone())
                    }
                    _ => {
                        selected = Selection::Invalid;
                        continue;
                    }
                };
                let mut bindings = bindings.into_iter().collect::<Vec<_>>();
                bindings.sort_unstable();
                selected = Selection::Body(ValueEquality {
                    target,
                    bindings: bindings.into_boxed_slice(),
                });
            }
            result.entries.insert(receiver, selected);
        }
        Ok(result)
    }

    pub(super) fn get(&self, receiver: TypeId) -> Result<Option<&ValueEquality>, &'static str> {
        match self.entries.get(&receiver) {
            None => Ok(None),
            Some(Selection::Body(body)) => Ok(Some(body)),
            Some(Selection::Missing) => {
                Err("standard collection has no checked source equality body")
            }
            Some(Selection::Ambiguous) => Err("source value equality has multiple checked bodies"),
            Some(Selection::Invalid) => Err("value equality must have a checked Etas body"),
        }
    }
}
