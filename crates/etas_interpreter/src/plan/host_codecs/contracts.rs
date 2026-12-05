//! Representation rules that apply to live and checkpoint values. Ordinary
//! value shapes are shared with the host codec graph.
use etas_frontend::CheckedProject;
use etas_std::RuntimeTypeRole as Role;
use etas_types::{Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct ContractLayouts {
    neutral_identities: Vec<u64>,
    neutral_templates: BTreeMap<TypeId, NeutralTemplate>,
    pub(crate) money: Option<TypeId>,
    pub(crate) trusted_evidence: Option<TypeId>,
    pub(crate) retained_definition: Option<TypeId>,
    pub(crate) retained_syntax: Option<TypeId>,
    pub(crate) legacy_index_error: Option<TypeId>,
    pub(crate) console_error: Option<TypeId>,
    collections: BTreeMap<TypeId, NativeCollection>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct NeutralTemplate {
    pub generic: bool,
    pub fields: Option<Box<[TypeId]>>,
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
            neutral_identities: {
                let mut bits = vec![0; project.type_store.len().div_ceil(64)];
                for (ty, _) in project.type_store.iter() {
                    if neutral_identity(project, ty) {
                        bits[ty.0 as usize / 64] |= 1 << (ty.0 % 64);
                    }
                }
                bits
            },
            neutral_templates: project
                .type_store
                .iter()
                .filter_map(|(ty, data)| {
                    Some((
                        ty,
                        match data {
                            Type::Nominal(nominal) => NeutralTemplate {
                                generic: !nominal.params.is_empty(),
                                fields: nominal
                                    .representation
                                    .map(|ty| vec![ty].into_boxed_slice()),
                            },
                            Type::Enum(_) => {
                                let layout = project.types.enum_layouts.get(&ty);
                                NeutralTemplate {
                                    generic: layout
                                        .is_some_and(|layout| !layout.type_params.is_empty()),
                                    fields: layout.map(|layout| {
                                        layout
                                            .variants
                                            .iter()
                                            .flat_map(|variant| variant.fields.iter().copied())
                                            .collect()
                                    }),
                                }
                            }
                            _ => return None,
                        },
                    ))
                })
                .collect(),
            money: known.runtime_type(Role::Money),
            trusted_evidence: crate::value::source_prompt::evidence_type_id(project),
            retained_definition: compiler_retained_field(
                project,
                known
                    .code
                    .agent_definition
                    .or(known.code.callable_definition),
            ),
            retained_syntax: compiler_retained_field(project, known.code.syntax_block),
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

    pub(crate) fn neutral_identity(&self, ty: TypeId) -> bool {
        self.neutral_identities
            .get(ty.0 as usize / 64)
            .is_some_and(|bits| bits & (1 << (ty.0 % 64)) != 0)
    }

    pub(crate) fn neutral_template(&self, ty: TypeId) -> Option<&NeutralTemplate> {
        self.neutral_templates.get(&ty)
    }
}

impl super::HostCodecs {
    pub(crate) fn matches_unit(
        &self,
        ty: TypeId,
        mut value: &crate::value::InterpValue,
    ) -> Result<bool, String> {
        use super::Codec;
        let mut slot = ty.0;
        let mut visited = std::collections::HashSet::new();
        while visited.insert(slot) {
            match self.code.get(slot as usize) {
                Some(Codec::Primitive(etas_types::PrimitiveType::Unit)) => {
                    return Ok(matches!(value, crate::value::InterpValue::Unit));
                }
                Some(Codec::Nominal(owner, representation)) => {
                    let crate::value::InterpValue::Nominal { ty, value: inner } = value else {
                        return Ok(false);
                    };
                    if ty != owner {
                        return Ok(false);
                    }
                    value = inner;
                    slot = *representation;
                }
                _ => return Err("unit pattern has no checked unit projection".into()),
            }
        }
        Err("unit pattern has no checked unit projection".into())
    }
}

fn neutral_identity(checked: &etas_frontend::CheckedProject, ty: TypeId) -> bool {
    use etas_std::RuntimeTypeRole as R;
    let known = &checked.types.known_std_types;
    let store = &checked.type_store;
    if etas_types::source_execution::is_scoped_handle(store, known, ty) {
        return false;
    }
    let constructor = match store.get(ty) {
        Some(Type::Applied { constructor, .. }) => TypeId(constructor.0),
        _ => ty,
    };
    if matches!(store.get(constructor), Some(Type::Nominal(nominal))
        if matches!(nominal.name.as_str(), "std.memory.MemoryRegion" | "std.memory.Store"))
    {
        return false;
    }
    if let Some(role) = known.runtime_role(store, ty) {
        return matches!(
            role,
            R::JsonValue
                | R::Deque
                | R::Queue
                | R::Stack
                | R::PriorityQueue
                | R::OrderedMap
                | R::OrderedSet
                | R::Money
                | R::SessionId
                | R::ContextPolicy
                | R::RetentionPolicy
                | R::Limit
        );
    }
    if known.message == Some(constructor) || known.opaque_values.contains(&constructor) {
        return false;
    }
    match store.get(ty) {
        Some(
            Type::Primitive(_)
            | Type::IntegerLiteral { .. }
            | Type::Array(_)
            | Type::List(_)
            | Type::Slice(_)
            | Type::Tuple(_)
            | Type::Map { .. }
            | Type::Set(_)
            | Type::Record(_)
            | Type::Enum(_)
            | Type::Nominal(_)
            | Type::Option(_)
            | Type::Result { .. },
        ) => true,
        Some(Type::Applied { constructor, .. }) => neutral_identity(checked, TypeId(constructor.0)),
        Some(Type::Refined { base, .. }) => neutral_identity(checked, *base),
        _ => false,
    }
}

fn compiler_retained_field(project: &CheckedProject, owner: Option<TypeId>) -> Option<TypeId> {
    let Type::Nominal(owner) = project.type_store.get(owner?)? else {
        return None;
    };
    let Type::Record(fields) = project.type_store.get(owner.representation?)? else {
        return None;
    };
    fields
        .fields
        .iter()
        .find(|field| field.name == "retained")
        .map(|field| field.ty)
}
