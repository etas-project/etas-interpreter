//! Representation rules that apply to live and checkpoint values. Ordinary
//! value shapes are shared with the host codec graph.
use etas_frontend::CheckedProject;
use etas_std::RuntimeTypeRole as Role;
use etas_types::{Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct ContractLayouts {
    pub(crate) money: Option<TypeId>,
    pub(crate) trusted_evidence: Option<TypeId>,
    pub(crate) legacy_index_error: Option<TypeId>,
    pub(crate) console_error: Option<TypeId>,
    collections: BTreeMap<TypeId, NativeCollection>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum NativeCollection {
    Sequence {
        role: Role,
        element: TypeId,
    },
    Entries {
        role: Role,
        key: TypeId,
        value: TypeId,
    },
}

impl ContractLayouts {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let known = &project.types.known_std_types;
        let mut roles = BTreeMap::new();
        for (&role, &ty) in &known.runtime_types {
            roles.entry(ty).or_insert(role);
        }
        let collections = project
            .type_store
            .iter()
            .filter_map(|(ty, shape)| {
                let Type::Applied { constructor, args } = shape else {
                    return None;
                };
                let role = *roles.get(&TypeId(constructor.0))?;
                let layout = match (role, args.as_slice()) {
                    (Role::Stack | Role::Queue | Role::Deque | Role::OrderedSet, [element]) => {
                        NativeCollection::Sequence {
                            role,
                            element: *element,
                        }
                    }
                    (Role::OrderedMap, [key, value]) | (Role::PriorityQueue, [value, key]) => {
                        NativeCollection::Entries {
                            role,
                            key: *key,
                            value: *value,
                        }
                    }
                    _ => return None,
                };
                Some((ty, layout))
            })
            .collect();
        let console_error = crate::eval::resolve_std_type(project, &["std", "io", "IOError"])
            .filter(|ty| known.opaque_values.contains(ty));
        Self {
            money: known.runtime_type(Role::Money),
            trusted_evidence: crate::value::source_prompt::evidence_type_id(project),
            legacy_index_error: (!project.hir.source_standard_types)
                .then_some(known.index_error)
                .flatten(),
            console_error,
            collections,
        }
    }

    pub(crate) fn collection(&self, ty: TypeId) -> Option<NativeCollection> {
        self.collections.get(&ty).copied()
    }
}
