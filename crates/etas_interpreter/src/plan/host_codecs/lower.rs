use super::*;
use etas_frontend::CheckedProject;
use etas_types::{
    EnumLayoutFact, Type, TypeStore, TypeSubstitutionEngine,
    ty::{CanonicalTypeParameterIdentity, TypeLookupIndex, canonical_parameters_for_application},
};
use std::collections::HashMap;

struct Dictionary {
    named: HashMap<String, TypeId>,
    canonical: HashMap<CanonicalTypeParameterIdentity, TypeId>,
}

struct Builder<'a> {
    store: &'a TypeStore,
    enums: &'a HashMap<TypeId, EnumLayoutFact>,
    map: Option<TypeId>,
    lookup: TypeLookupIndex,
    dictionaries: HashMap<TypeId, Dictionary>,
    // Structural representations can be decoded even when the compiler never
    // needed to intern their specialized record or tuple as a language type.
    scoped: HashMap<(TypeId, TypeId), Slot>,
    pending: Vec<(Slot, TypeId, Option<TypeId>)>,
    names: HashMap<String, u32>,
    code: Vec<Codec>,
    table: HostCodecs,
}

impl HostCodecs {
    pub(crate) fn lower(project: &CheckedProject) -> Self {
        let map = project
            .hir
            .source_standard_types
            .then(|| crate::eval::resolve_std_type(project, &["std", "collections", "Map"]))
            .flatten();
        let intent =
            crate::eval::resolve_std_type(project, &["std", "memory", "MemoryWriteIntent"]);
        let mut table = Self::from_types(
            &project.type_store,
            &project.types.enum_layouts,
            project.types.known_std_types.json_value,
            map,
            intent,
        );
        let session_policy = |role, name| {
            project
                .types
                .known_std_types
                .runtime_type(role)
                .or_else(|| {
                    crate::eval::resolve_std_type(project, &["std", "agent", "session", name])
                })
        };
        table.context_policy =
            session_policy(etas_std::RuntimeTypeRole::ContextPolicy, "ContextPolicy");
        table.retention_policy = session_policy(
            etas_std::RuntimeTypeRole::RetentionPolicy,
            "RetentionPolicy",
        );
        table
            .opaque
            .extend(project.types.known_std_types.opaque_values.iter().copied());
        table.opaque.sort_unstable();
        table.step = StepAbi::lower(project, &table);
        table.filesystem = super::filesystem::FilesystemLayouts::lower(project);
        table.contracts = super::contracts::ContractLayouts::lower(project);
        table
    }

    #[cfg(test)]
    pub(crate) fn from_store(store: &TypeStore) -> Self {
        Self::from_types(store, &HashMap::new(), None, None, None)
    }

    fn from_types(
        store: &TypeStore,
        enums: &HashMap<TypeId, EnumLayoutFact>,
        json: Option<TypeId>,
        map: Option<TypeId>,
        intent: Option<TypeId>,
    ) -> Self {
        let mut builder = Builder {
            store,
            enums,
            map,
            lookup: TypeLookupIndex::new(store),
            dictionaries: HashMap::new(),
            scoped: HashMap::new(),
            pending: Vec::new(),
            names: HashMap::new(),
            code: vec![Codec::Unsupported; store.len()],
            table: Self::default(),
        };
        builder.table.json_type = json;
        builder.table.type_count = store.len() as u32;
        for (id, shape) in store.iter() {
            if let Type::Applied { constructor, args } = shape
                && Some(TypeId(constructor.0)) == intent
                && let [k, v] = args.as_slice()
            {
                builder.table.memory_intents.insert(id, [*k, *v]);
            }
            let op = builder.operation(id.0, id, None);
            builder.code[id.0 as usize] = op;
        }
        while let Some((slot, ty, scope)) = builder.pending.pop() {
            let op = builder.operation(slot, ty, scope);
            builder.code[slot as usize] = op;
        }
        builder.table.code = CodecRows::from_rows(&builder.code);
        builder.table
    }
}

impl Builder<'_> {
    fn label(&mut self, name: &str) -> u32 {
        if let Some(id) = self.names.get(name) {
            return *id;
        }
        let id = self.table.labels.len() as u32;
        self.table.labels.push(name.into());
        self.names.insert(name.to_owned(), id);
        id
    }

    fn slot(&mut self, ty: TypeId, scope: Option<TypeId>) -> Slot {
        let Some(owner) = scope else { return ty.0 };
        if let Some(slot) = self.scoped.get(&(ty, owner)) {
            return *slot;
        }
        let dict = &self.dictionaries[&owner];
        if let Ok(id) =
            TypeSubstitutionEngine::existing_indexed(self.store, &self.lookup, &dict.named)
                .with_canonical_parameters(&dict.canonical)
                .substitute(ty)
        {
            self.scoped.insert((ty, owner), id.0);
            return id.0;
        }
        let slot = self.code.len() as u32;
        self.code.push(Codec::Unsupported);
        self.scoped.insert((ty, owner), slot);
        self.pending.push((slot, ty, scope));
        slot
    }

    fn elements(&mut self, children: &[TypeId], scope: Option<TypeId>) -> Range<u32> {
        let start = self.table.elements.len() as u32;
        for &child in children {
            let slot = self.slot(child, scope);
            self.table.elements.push(slot);
        }
        start..self.table.elements.len() as u32
    }

    fn dictionary(
        &mut self,
        instance: TypeId,
        owner: TypeId,
        params: &[String],
        args: &[TypeId],
    ) -> Option<TypeId> {
        if params.len() != args.len() {
            return None;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = self.dictionaries.entry(instance)
        {
            entry.insert(Dictionary {
                named: params.iter().cloned().zip(args.iter().copied()).collect(),
                canonical: canonical_parameters_for_application(self.store, owner, args).ok()?,
            });
        }
        Some(instance)
    }

    fn enum_layout(&mut self, ty: TypeId, owner: TypeId, args: &[TypeId]) -> Codec {
        let Some(layout) = self.enums.get(&owner) else {
            return Codec::Unsupported;
        };
        if args.len() != layout.type_params.len() {
            return Codec::Unsupported;
        }
        let scope = if args.is_empty() {
            None
        } else {
            let Some(scope) = self.dictionary(ty, owner, &layout.type_params, args) else {
                return Codec::Unsupported;
            };
            Some(scope)
        };
        let start = self.table.variants.len() as u32;
        for variant in &layout.variants {
            let name = self.label(&variant.name);
            let fields = self.elements(&variant.fields, scope);
            if let Some(names) = &variant.field_names {
                let start = self.table.variant_names.len() as u32;
                for name in names {
                    let id = self.label(name);
                    self.table.variant_names.push(id);
                }
                self.table.named_variants.insert(
                    self.table.variants.len() as u32,
                    start..self.table.variant_names.len() as u32,
                );
            }
            self.table.variants.push((name, fields));
        }
        Codec::Enum(ty, start..self.table.variants.len() as u32)
    }

    fn operation(&mut self, slot: Slot, ty: TypeId, scope: Option<TypeId>) -> Codec {
        let Some(shape) = self.store.get(ty) else {
            return Codec::Unsupported;
        };
        let schema_override = match shape {
            Type::Prompt | Type::PromptPart => Some(super::schema::SchemaOverride::String),
            Type::Named(named) if named.name.rsplit('.').next() == Some("JsonValue") => {
                Some(super::schema::SchemaOverride::Json)
            }
            Type::MemorySelection(inner) | Type::MemoryRegion(inner) => Some(
                super::schema::SchemaOverride::Alias(self.slot(*inner, scope)),
            ),
            _ => None,
        };
        if let Some(operation) = schema_override {
            self.table.schema_overrides.insert(slot, operation);
        }
        match shape {
            Type::Primitive(kind) => Codec::Primitive(*kind),
            Type::IntegerLiteral { .. } => Codec::Integer,
            Type::Array(elem) => Codec::Sequence(Sequence::Array, self.slot(*elem, scope)),
            Type::List(elem) => Codec::Sequence(Sequence::List, self.slot(*elem, scope)),
            Type::Slice(elem) => Codec::Sequence(Sequence::Slice, self.slot(*elem, scope)),
            Type::Set(elem) => Codec::Sequence(Sequence::Set, self.slot(*elem, scope)),
            Type::Tuple(elems) => Codec::Tuple(self.elements(elems, scope)),
            Type::Map { key, value } => {
                Codec::Map(self.slot(*key, scope), self.slot(*value, scope))
            }
            Type::Record(record) => {
                let start = self.table.fields.len() as u32;
                for f in &record.fields {
                    let name = self.label(&f.name);
                    let child = self.slot(f.ty, scope);
                    self.table.fields.push((name, child));
                }
                Codec::Record(start..self.table.fields.len() as u32)
            }
            Type::Nominal(n) => n.representation.map_or(Codec::Opaque, |repr| {
                Codec::Nominal(ty, self.slot(repr, scope))
            }),
            Type::Enum(_) => self.enum_layout(ty, ty, &[]),
            Type::Applied { constructor, args } if scope.is_none() => {
                let owner = TypeId(constructor.0);
                match self.store.get(owner) {
                    Some(Type::Enum(_)) => self.enum_layout(ty, owner, args),
                    Some(Type::Nominal(n)) => {
                        let Some(repr) = n.representation else {
                            return Codec::Opaque;
                        };
                        let Some(scope) = self.dictionary(ty, owner, &n.params, args) else {
                            return Codec::Unsupported;
                        };
                        let representation = self.slot(repr, Some(scope));
                        if self.map == Some(owner)
                            && let [key, value] = args.as_slice()
                        {
                            let id = self.table.maps.len() as u32;
                            self.table.maps.push(SourceMap {
                                ty,
                                representation,
                                key: key.0,
                                value: value.0,
                                layout: MapLayout::lower(self.store, ty, Some(&self.lookup)).ok(),
                            });
                            Codec::SourceMap(id)
                        } else {
                            Codec::Nominal(ty, representation)
                        }
                    }
                    _ => Codec::Unsupported,
                }
            }
            Type::Option(inner) => Codec::Option(self.slot(*inner, scope)),
            Type::Result { ok, err } => {
                Codec::Result(self.slot(*ok, scope), self.slot(*err, scope))
            }
            Type::Trust { wrapper, inner } => Codec::Trust(*wrapper, self.slot(*inner, scope)),
            Type::Schema(inner) => Codec::Alias(self.slot(*inner, scope)),
            Type::Message(inner) => Codec::Message(self.slot(*inner, scope)),
            Type::Range { index } => Codec::Range(self.slot(*index, scope)),
            Type::Refined { base, .. } => Codec::Refined(self.slot(*base, scope)),
            _ => Codec::Unsupported,
        }
    }
}
