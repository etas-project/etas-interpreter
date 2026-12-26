use etas_code::{MethodId, descriptor::GenericOwner};
use etas_frontend::{
    CheckedProgram,
    code::definition::{DefinitionCatalog, NativeTypeCorrespondence},
};
use etas_types::{
    CheckedSpecRef, EffectArgRef, EffectRowRef, Type, TypeId, TypeSubstitutionEngine,
    TypeSubstitutionError,
    ty::{TypeLookupIndex, TypeRelocationInput},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::OnceLock,
};

use super::{RevisionTypeBridgeError as Error, foreign_method_abi::ForeignMethodAbi};
use crate::plan::code::value_bridge::CallableProjectionLayout;
use etas_hir::HirItemId;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RuntimeTypeBridge {
    pub forward: Direction,
    pub backward: Direction,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(in crate::plan::code) struct Direction {
    correspondence: NativeTypeCorrespondence,
    spec_identities: HashMap<CheckedSpecRef, CheckedSpecRef>,
    #[serde(skip)]
    target_types: OnceLock<TypeLookupIndex>,
    checked_types: HashMap<TypeId, Option<TypeId>>,
    relocation_types: HashMap<TypeId, TypeId>,
    // Local TypeIds form a dense index. Zero denotes a type the linker could
    // not relocate in this direction, while mapped IDs are stored plus one.
    relocated: Box<[u32]>,
    scoped_types: super::ScopedTypes,
    effect_parameters: BTreeMap<etas_code::descriptor::GenericOwner, HashMap<String, String>>,
    callable_layouts: BTreeMap<(TypeId, TypeId), CallableProjectionLayout>,
    foreign_methods: BTreeMap<MethodId, LinkedForeignMethod>,
    foreign_templates: BTreeSet<HirItemId>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LinkedForeignMethod {
    item: HirItemId,
    types: Result<(TypeId, TypeId), String>,
}

impl RuntimeTypeBridge {
    pub fn new(
        original: &DefinitionCatalog,
        candidate: &DefinitionCatalog,
        forward: &BTreeMap<(etas_code::descriptor::GenericOwner, TypeId), Option<TypeId>>,
        backward: &BTreeMap<(etas_code::descriptor::GenericOwner, TypeId), Option<TypeId>>,
    ) -> Result<Self, Error> {
        let original_specs = existential_specs(original);
        let candidate_specs = existential_specs(candidate);
        Ok(Self {
            forward: Direction::new(
                original,
                candidate,
                forward,
                spec_correspondence(&original_specs, &candidate_specs),
            )?,
            backward: Direction::new(
                candidate,
                original,
                backward,
                spec_correspondence(&candidate_specs, &original_specs),
            )?,
        })
    }

    pub(super) fn keep_scope_changes(
        &mut self,
        forward: &super::ScopedTypes,
        backward: &super::ScopedTypes,
    ) {
        self.forward.scoped_types.keep_changes(forward);
        self.backward.scoped_types.keep_changes(backward);
    }

    pub(super) fn bind_checked_scopes(
        &mut self,
        forward: &std::sync::Arc<super::ScopedTypes>,
        backward: &std::sync::Arc<super::ScopedTypes>,
    ) {
        self.forward.scoped_types.bind_checked(forward);
        self.backward.scoped_types.bind_checked(backward);
    }

    pub(super) fn release_link_indexes(&mut self) {
        self.forward.target_types.take();
        self.backward.target_types.take();
    }
}

// Local spec symbols are revision-specific. The checked linker can represent a
// foreign existential bound with its canonical definition in the other revision.
type ExistentialSpecs =
    BTreeMap<etas_code::DefinitionKey, std::collections::BTreeSet<CheckedSpecRef>>;

fn existential_specs(catalog: &DefinitionCatalog) -> ExistentialSpecs {
    let mut specs = ExistentialSpecs::new();
    for (_, ty) in catalog.checked_program().type_store.iter() {
        if let etas_types::Type::Existential { bounds } = ty {
            for bound in bounds {
                if let Ok(identity) = catalog.native_spec_identity(&bound.spec) {
                    specs
                        .entry(identity.clone())
                        .or_default()
                        .insert(bound.spec.clone());
                }
            }
        }
    }
    specs
}

fn spec_correspondence(
    source: &ExistentialSpecs,
    target: &ExistentialSpecs,
) -> HashMap<CheckedSpecRef, CheckedSpecRef> {
    let mut result = HashMap::new();
    for (identity, sources) in source {
        if let Some(targets) = target.get(identity) {
            for source in sources {
                if let Some(target) = targets.get(source).or_else(|| targets.first()) {
                    result.insert(source.clone(), target.clone());
                }
            }
        }
    }
    result
}

impl Direction {
    fn new(
        source: &DefinitionCatalog,
        target: &DefinitionCatalog,
        checked: &BTreeMap<(etas_code::descriptor::GenericOwner, TypeId), Option<TypeId>>,
        spec_identities: HashMap<CheckedSpecRef, CheckedSpecRef>,
    ) -> Result<Self, Error> {
        let mut scoped_types = checked.clone();
        let mut effect_parameters = BTreeMap::<_, HashMap<_, _>>::new();
        let mut foreign_items = BTreeMap::new();
        let mut foreign_templates = BTreeSet::new();
        for (library, owner, reverse) in [
            (target.checked_program(), source.checked_program(), false),
            (source.checked_program(), target.checked_program(), true),
        ] {
            for identity in library.foreign_methods() {
                let (origin, _, _) = library
                    .foreign_method(identity)
                    .expect("listed checked foreign method");
                if !std::sync::Arc::ptr_eq(origin.hir.shared_program(), owner.hir.shared_program())
                {
                    continue;
                }
                let method = crate::plan::code::checked_foreign_method(library, owner, identity)
                    .map_err(Error::InvalidRuntimeInterface)?;
                if !reverse {
                    foreign_items.insert(identity.clone(), method.item);
                    if !method.source.signature.generic_params.is_empty()
                        || matches!(owner.items.get(method.item), Some(etas_hir::HirItem::Flow(flow))
                            if owner.types.type_impl_methods.get(&flow.symbol)
                                .is_some_and(|method| !method.owner_params.is_empty()))
                    {
                        foreign_templates.insert(method.item);
                    }
                }
                for (from, to, scope) in [
                    (
                        &method.source.owner_params,
                        &method.imported.owner_params,
                        etas_code::descriptor::GenericOwner::Implementation(
                            identity.implementation().clone(),
                        ),
                    ),
                    (
                        &method.source.signature.generic_params,
                        &method.imported.signature.generic_params,
                        etas_code::descriptor::GenericOwner::Method(identity.clone()),
                    ),
                ] {
                    if from.len() != to.len() || from.iter().zip(to).any(|(a, b)| a.kind != b.kind)
                    {
                        return Err(Error::InvalidRuntimeInterface(
                            "foreign method changed its checked binder shape".into(),
                        ));
                    }
                    for (from, to) in from.iter().zip(to) {
                        let (from, to) = if reverse { (to, from) } else { (from, to) };
                        if from.kind == etas_types::CallableGenericParamKind::Type {
                            for scope in [
                                scope.clone(),
                                etas_code::descriptor::GenericOwner::Method(identity.clone()),
                            ] {
                                let key = (scope, from.subject);
                                if scoped_types
                                    .get(&key)
                                    .copied()
                                    .flatten()
                                    .is_some_and(|previous| previous != to.subject)
                                {
                                    return Err(Error::InvalidRuntimeInterface("foreign method conflicts with an existing checked binder correspondence".into()));
                                }
                                scoped_types.insert(key, Some(to.subject));
                            }
                        } else {
                            effect_parameters
                                .entry(scope.clone())
                                .or_default()
                                .insert(from.name.clone(), to.name.clone());
                        }
                    }
                }
            }
        }
        // A bundled method's impl binders are not callable-owned binders.
        // Relate them through the checked canonical method import as well.
        for (owner, importer, reverse) in [(source, target, false), (target, source, true)] {
            for imported in &importer.checked_program().types.external_methods {
                let callable = etas_code::CallableId::method(imported.identity.clone());
                let Some(item) = owner.item_owner(&callable) else {
                    continue;
                };
                let Some(authored) = owner
                    .checked_program()
                    .types
                    .type_impl_methods
                    .values()
                    .find(|method| method.body == item)
                else {
                    continue;
                };
                for (from, to) in authored.owner_params.iter().zip(&imported.owner_params) {
                    if from.kind != etas_types::CallableGenericParamKind::Type {
                        continue;
                    }
                    let (from, to) = if reverse { (to, from) } else { (from, to) };
                    for scope in [
                        etas_code::descriptor::GenericOwner::Implementation(
                            imported.identity.implementation().clone(),
                        ),
                        etas_code::descriptor::GenericOwner::Method(imported.identity.clone()),
                    ] {
                        scoped_types.insert((scope, from.subject), Some(to.subject));
                    }
                }
            }
        }
        let mut checked_types = HashMap::new();
        for ((_, ty), target) in &scoped_types {
            if let Some(target) = target {
                checked_types
                    .entry(*ty)
                    .and_modify(|previous| {
                        if *previous != Some(*target) {
                            *previous = None;
                        }
                    })
                    .or_insert(Some(*target));
            }
        }
        let correspondence =
            NativeTypeCorrespondence::build(source, target).map_err(Error::Projection)?;
        let mut relocation_types = correspondence.declarations().clone();
        for (source, target) in &checked_types {
            if let Some(target) = target {
                relocation_types.entry(*source).or_insert(*target);
            }
        }
        for parameter in &source.descriptors().data().binders {
            if parameter.kind != etas_code::descriptor::GenericParameterKind::EffectRow {
                continue;
            }
            if let Some(to) = target.descriptors().data().binders.iter().find(|to| {
                to.owner == parameter.owner
                    && to.position == parameter.position
                    && to.kind == parameter.kind
            }) {
                effect_parameters
                    .entry(parameter.owner.clone())
                    .or_default()
                    .insert(parameter.name.clone(), to.name.clone());
            }
        }
        let source_store = &source.checked_program().type_store;
        let target_store = &target.checked_program().type_store;
        let index = TypeLookupIndex::new(target_store);
        let mut relocation = TypeSubstitutionEngine::relocating(TypeRelocationInput {
            source: source_store,
            target: target_store,
            declaration_types: &relocation_types,
            target_types: &index,
            effect_names: correspondence.effect_names(),
        })
        .with_spec_identities(&spec_identities);
        let relocated = source_store
            .iter()
            .map(|(ty, _)| relocation.substitute(ty).map_or(0, |mapped| mapped.0 + 1))
            .collect();
        let mut direction = Self {
            spec_identities,
            scoped_types: scoped_types.into(),
            effect_parameters,
            correspondence,
            target_types: OnceLock::from(index),
            checked_types,
            relocation_types,
            relocated,
            callable_layouts: BTreeMap::new(),
            foreign_methods: BTreeMap::new(),
            foreign_templates,
        };
        if !foreign_items.is_empty() {
            let source = source.checked_program();
            let target = target.checked_program();
            let items: HashSet<_> = foreign_items.values().copied().collect();
            let abis =
                ForeignMethodAbi::lower(source, &items).map_err(Error::InvalidRuntimeInterface)?;
            for (identity, item) in foreign_items {
                let types = abis.get(item).and_then(|ty| {
                    direction.link_callable(
                        source,
                        target,
                        &GenericOwner::Method(identity.clone()),
                        ty,
                    )
                });
                direction
                    .foreign_methods
                    .insert(identity, LinkedForeignMethod { item, types });
            }
        }
        Ok(direction)
    }

    pub(super) fn compiled_type(&self, ty: TypeId) -> Result<TypeId, Error> {
        if let Some(mapped) = self.correspondence.declarations().get(&ty) {
            return Ok(*mapped);
        }
        if let Some(mapped) = self.checked_types.get(&ty) {
            return mapped.ok_or_else(|| {
                Error::InvalidRuntimeInterface("conflicting compiled type correspondence".into())
            });
        }
        self.linked_type(ty).ok_or_else(|| {
            Error::InvalidRuntimeInterface(format!("type {ty:?} has no compiled relocation"))
        })
    }
    pub(super) fn compiled_scoped(
        &self,
        scope: &GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        if let Some(mapped) = self.scoped_types.get(scope, ty) {
            return mapped.ok_or_else(|| Error::MissingType {
                scope: scope.clone(),
                ty,
            });
        }
        self.compiled_type(ty)
    }
    pub(super) fn compiled_row(&self, mut row: EffectRowRef) -> Result<EffectRowRef, Error> {
        if let Some(tail) = row.tail {
            return Err(Error::RuntimeType(TypeSubstitutionError::OpenEffectRow(
                tail,
            )));
        }
        for effect in &mut row.effects {
            effect.name = self
                .correspondence
                .effect_names()
                .get(&effect.name)
                .cloned()
                .ok_or_else(|| {
                    Error::RuntimeType(TypeSubstitutionError::MissingEffectIdentity(
                        effect.name.clone(),
                    ))
                })?;
            for argument in &mut effect.args {
                if let EffectArgRef::Type(ty) = argument {
                    *ty = self.compiled_type(*ty)?;
                }
            }
        }
        Ok(row)
    }
    pub(in crate::plan::code) fn callable_layout(
        &self,
        types: (TypeId, TypeId),
    ) -> Option<&CallableProjectionLayout> {
        self.callable_layouts.get(&types)
    }

    pub(in crate::plan::code) fn foreign_method(
        &self,
        identity: &MethodId,
    ) -> Result<(HirItemId, (TypeId, TypeId)), String> {
        let method = self
            .foreign_methods
            .get(identity)
            .ok_or("library method has no linked source origin")?;
        let types = method.types.as_ref().map_err(Clone::clone)?;
        Ok((method.item, *types))
    }

    pub(in crate::plan::code) fn foreign_method_item(
        &self,
        identity: &MethodId,
    ) -> Option<HirItemId> {
        self.foreign_methods.get(identity).map(|method| method.item)
    }

    pub(in crate::plan::code) fn is_foreign_template(&self, item: HirItemId) -> bool {
        self.foreign_templates.contains(&item)
    }

    pub(in crate::plan::code) fn has_foreign_methods(&self) -> bool {
        !self.foreign_methods.is_empty()
    }

    pub(super) fn link_callable(
        &mut self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        scope: &GenericOwner,
        from: TypeId,
    ) -> Result<(TypeId, TypeId), String> {
        let to = self
            .get_in_scope(source, target, scope, from)
            .map_err(|error| error.to_string())?;
        let layout = match (source.type_store.get(from), target.type_store.get(to)) {
            (Some(Type::Function(left)), Some(Type::Function(right)))
                if left.input.len() == right.input.len() =>
            {
                CallableProjectionLayout {
                    source_signature: left.clone(),
                    target_signature: right.clone(),
                }
            }
            _ => return Err("linked callable projection has inconsistent function layouts".into()),
        };
        self.callable_layouts.insert((from, to), layout);
        Ok((from, to))
    }

    pub(super) fn lookup(&self, target: &CheckedProgram) -> &TypeLookupIndex {
        self.target_types
            .get_or_init(|| TypeLookupIndex::for_checked(&target.type_store))
    }

    fn linked_type(&self, ty: TypeId) -> Option<TypeId> {
        self.relocated
            .get(ty.0 as usize)?
            .checked_sub(1)
            .map(TypeId)
    }

    fn relocate_uncached(
        &self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        ty: TypeId,
    ) -> Result<TypeId, TypeSubstitutionError> {
        TypeSubstitutionEngine::relocating(TypeRelocationInput {
            source: &source.type_store,
            target: &target.type_store,
            declaration_types: &self.relocation_types,
            target_types: self.lookup(target),
            effect_names: self.correspondence.effect_names(),
        })
        .with_spec_identities(&self.spec_identities)
        .substitute(ty)
    }

    pub fn get(
        &self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        if let Some(mapped) = self.correspondence.declarations().get(&ty) {
            return Ok(*mapped);
        }
        if let Some(mapped) = self.checked_types.get(&ty) {
            return mapped.ok_or_else(|| {
                Error::InvalidRuntimeInterface(
                    "runtime type has conflicting checked descriptor correspondences".into(),
                )
            });
        }
        if let Some(mapped) = self.linked_type(ty) {
            return Ok(mapped);
        }
        // Reconstruct the checked diagnostic for a failed relocation.
        self.relocate_uncached(source, target, ty)
            .map_err(|error| relocation_error(source, target, ty, None, error))
    }

    pub fn get_in_scope(
        &self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        scope: &etas_code::descriptor::GenericOwner,
        ty: TypeId,
    ) -> Result<TypeId, Error> {
        if let Some(mapped) = self.scoped_types.get(scope, ty) {
            return mapped.ok_or_else(|| Error::MissingType {
                scope: scope.clone(),
                ty,
            });
        }
        if let Some(mapped) = self.correspondence.declarations().get(&ty) {
            return Ok(*mapped);
        }
        let mut declarations = self.correspondence.declarations().clone();
        for (from, to) in self.scoped_types.for_owner(scope) {
            if let Some(to) = to {
                declarations.entry(*from).or_insert(*to);
            }
        }
        let empty = HashMap::new();
        TypeSubstitutionEngine::relocating(TypeRelocationInput {
            source: &source.type_store,
            target: &target.type_store,
            declaration_types: &declarations,
            target_types: self.lookup(target),
            effect_names: self.correspondence.effect_names(),
        })
        .with_spec_identities(&self.spec_identities)
        .with_relocated_effect_parameters(self.effect_parameters.get(scope).unwrap_or(&empty))
        .substitute(ty)
        .map_err(|error| relocation_error(source, target, ty, Some(scope), error))
    }

    pub fn row(
        &self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        mut row: EffectRowRef,
    ) -> Result<EffectRowRef, Error> {
        if let Some(tail) = row.tail {
            return Err(Error::RuntimeType(TypeSubstitutionError::OpenEffectRow(
                tail,
            )));
        }
        for effect in &mut row.effects {
            effect.name = self
                .correspondence
                .effect_names()
                .get(&effect.name)
                .cloned()
                .ok_or_else(|| {
                    Error::RuntimeType(TypeSubstitutionError::MissingEffectIdentity(
                        effect.name.clone(),
                    ))
                })?;
            for arg in &mut effect.args {
                if let EffectArgRef::Type(ty) = arg {
                    *ty = match self.linked_type(*ty) {
                        Some(mapped) => mapped,
                        None => self
                            .relocate_uncached(source, target, *ty)
                            .map_err(Error::RuntimeType)?,
                    };
                }
            }
        }
        Ok(row)
    }

    pub fn get_with_parameters(
        &self,
        source: &CheckedProgram,
        target: &CheckedProgram,
        ty: TypeId,
        parameters: &[(TypeId, TypeId)],
        effect_parameters: &HashMap<String, String>,
    ) -> Result<TypeId, Error> {
        let mut declarations = self.correspondence.declarations().clone();
        for (from, to) in parameters {
            if declarations
                .insert(*from, *to)
                .is_some_and(|previous| previous != *to)
            {
                return Err(Error::InvalidRuntimeInterface(
                    "generic action parameter conflicts with a type declaration".into(),
                ));
            }
        }
        TypeSubstitutionEngine::relocating(TypeRelocationInput {
            source: &source.type_store,
            target: &target.type_store,
            declaration_types: &declarations,
            target_types: self.lookup(target),
            effect_names: self.correspondence.effect_names(),
        })
        .with_spec_identities(&self.spec_identities)
        .with_relocated_effect_parameters(effect_parameters)
        .substitute(ty)
        .map_err(Error::RuntimeType)
    }
}

fn relocation_error(
    source: &CheckedProgram,
    target: &CheckedProgram,
    ty: TypeId,
    scope: Option<&etas_code::descriptor::GenericOwner>,
    error: etas_types::TypeSubstitutionError,
) -> Error {
    let etas_types::TypeSubstitutionError::UnmaterializedType(missing) = &error else {
        return Error::RuntimeType(error);
    };
    let constructor = match missing {
        etas_types::Type::Applied { constructor, .. } => {
            target.type_store.get(TypeId(constructor.0))
        }
        _ => None,
    };
    Error::InvalidRuntimeInterface(format!(
        "type relocation {:?} -> {:?}, source {ty:?} {:?}, scope {scope:?}: {error}; target constructor {constructor:?}",
        source.compile_options.standard_library_mode,
        target.compile_options.standard_library_mode,
        source.type_store.get(ty),
    ))
}
