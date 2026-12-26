use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

mod archive;
use archive::ShapeArchive;

use etas_types::{
    PrimitiveType, TrustWrapper, Type, TypeId, TypeInterner, TypeStore, applied_representation,
    facts::symbols::StdIterableItemFact, ty::TypeLookupIndex,
};

use super::record::RecordAbiLayout;
use super::wrapper_walk::WrapperWalkLimits;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AbiShape {
    Primitive(PrimitiveType),
    Array(TypeId),
    List(TypeId),
    Map {
        key: TypeId,
        value: TypeId,
    },
    Set(TypeId),
    Range(TypeId),
    Slice(TypeId),
    Option(TypeId),
    Result {
        ok: TypeId,
        err: TypeId,
    },
    Iterable(TypeId),
    Record(Box<RecordAbiLayout>),
    Tuple(Box<[TypeId]>),
    Enum(Box<super::enum_layout::EnumAbiLayout>),
    Nominal {
        representation: TypeId,
    },
    Refined {
        base: TypeId,
    },
    Trust {
        wrapper: TrustWrapper,
        inner: TypeId,
    },
    Unsupported(Box<str>),
}

#[derive(Clone, Debug, Default)]
pub struct PureAbiProjector {
    shapes: HashMap<TypeId, AbiShape>,
    archive: Option<Arc<ShapeArchive>>,
    wrapper_walks: WrapperWalkLimits,
    nominal_identities: HashSet<TypeId>,
}

impl serde::Serialize for PureAbiProjector {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Stored<'a> {
            shapes: &'a ShapeArchive,
            wrapper_walks: &'a WrapperWalkLimits,
            #[serde(serialize_with = "etas_utils::serde_ordered::set")]
            nominal_identities: &'a HashSet<TypeId>,
        }
        let encoded;
        let shapes = match &self.archive {
            Some(archive) => archive.as_ref(),
            None => {
                encoded = ShapeArchive::encode(&self.shapes).map_err(serde::ser::Error::custom)?;
                &encoded
            }
        };
        Stored {
            shapes,
            wrapper_walks: &self.wrapper_walks,
            nominal_identities: &self.nominal_identities,
        }
        .serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for PureAbiProjector {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Stored {
            shapes: ShapeArchive,
            wrapper_walks: WrapperWalkLimits,
            nominal_identities: HashSet<TypeId>,
        }
        let stored = Stored::deserialize(deserializer)?;
        Ok(Self {
            shapes: HashMap::new(),
            archive: Some(Arc::new(stored.shapes)),
            wrapper_walks: stored.wrapper_walks,
            nominal_identities: stored.nominal_identities,
        })
    }
}

impl PureAbiProjector {
    pub(crate) fn primitives(store: &TypeStore) -> Self {
        let shapes = store
            .iter()
            .filter_map(|(id, ty)| match ty {
                Type::Primitive(kind) => Some((id, AbiShape::Primitive(*kind))),
                _ => None,
            })
            .collect();
        Self {
            shapes,
            ..Self::default()
        }
    }

    pub(crate) fn covers_checked_store(&self, count: usize) -> bool {
        if count == 0 {
            return true;
        }
        if let Some(archive) = &self.archive {
            return archive.covers_checked_store(count);
        }
        (0..count).all(|i| self.shapes.contains_key(&TypeId(i as u32)))
    }

    pub fn build(
        store: &TypeStore,
        layouts: &HashMap<TypeId, etas_types::EnumLayoutFact>,
    ) -> Result<Self, String> {
        Self::build_with_known_std_types(store, layouts, &etas_types::KnownStdTypes::default())
    }

    pub fn build_with_known_std_types(
        store: &TypeStore,
        layouts: &HashMap<TypeId, etas_types::EnumLayoutFact>,
        known: &etas_types::KnownStdTypes,
    ) -> Result<Self, String> {
        let mut interner = TypeInterner::from_store(store.clone());
        let mut lookup = TypeLookupIndex::new(store);
        let mut representations = HashMap::new();
        let mut enums = HashMap::new();
        let mut cursor = 0_u32;
        while let Some(ty) = interner.store().get(TypeId(cursor)).cloned() {
            if matches!(ty, Type::Nominal(_) | Type::Applied { .. }) {
                if let Some(representation) = applied_representation(&mut interner, TypeId(cursor))
                    .map_err(|error| error.to_string())?
                {
                    representations.insert(TypeId(cursor), representation);
                }
            }
            let enum_instance = match &ty {
                Type::Enum(_) => Some((TypeId(cursor), Vec::new())),
                Type::Applied { constructor, args }
                    if matches!(
                        interner.store().get(TypeId(constructor.0)),
                        Some(Type::Enum(_))
                    ) =>
                {
                    Some((TypeId(constructor.0), args.clone()))
                }
                _ => None,
            };
            if let Some((owner, args)) = enum_instance {
                let Some(layout) = layouts.get(&owner) else {
                    enums.insert(
                        TypeId(cursor),
                        AbiShape::Unsupported(
                            format!("enum {owner:?} has no checked payload layout").into(),
                        ),
                    );
                    cursor += 1;
                    continue;
                };
                if !layout.type_params.is_empty() && args.is_empty() {
                    enums.insert(
                        TypeId(cursor),
                        AbiShape::Unsupported("unapplied generic enum constructor".into()),
                    );
                } else {
                    lookup.include_appended_types(interner.store());
                    enums.insert(
                        TypeId(cursor),
                        AbiShape::Enum(Box::new(super::enum_layout::EnumAbiLayout::build(
                            layout,
                            &args,
                            interner.store(),
                            &lookup,
                        )?)),
                    );
                }
            }
            cursor += 1;
        }

        let store = interner.into_store();
        let nominal_identities = store
            .iter()
            .filter_map(|(id, ty)| {
                let nominal = match ty {
                    Type::Nominal(_) | Type::Enum(_) => true,
                    Type::Applied { constructor, .. } => {
                        matches!(
                            store.get(TypeId(constructor.0)),
                            Some(Type::Nominal(_) | Type::Enum(_))
                        )
                    }
                    _ => false,
                };
                nominal.then_some(id)
            })
            .collect();
        let shapes = store
            .iter()
            .map(|(id, ty)| {
                let shape = match ty {
                    Type::Primitive(primitive) => AbiShape::Primitive(*primitive),
                    Type::Array(inner) => AbiShape::Array(*inner),
                    Type::List(inner) => AbiShape::List(*inner),
                    Type::Map { key, value } => AbiShape::Map {
                        key: *key,
                        value: *value,
                    },
                    Type::Set(inner) => AbiShape::Set(*inner),
                    Type::Range { index } => AbiShape::Range(*index),
                    Type::Slice(inner) => AbiShape::Slice(*inner),
                    Type::Option(inner) => AbiShape::Option(*inner),
                    Type::Result { ok, err } => AbiShape::Result { ok: *ok, err: *err },
                    Type::Applied { constructor, args }
                        if known
                            .intrinsic_only_constructors
                            .contains(&TypeId(constructor.0))
                            && known.iterables.contains_key(&TypeId(constructor.0)) =>
                    {
                        let fact = &known.iterables[&TypeId(constructor.0)];
                        if fact.arity != args.len() {
                            return Err(format!(
                                "intrinsic-only iterable constructor {:?} expects {} arguments, got {}",
                                constructor,
                                fact.arity,
                                args.len()
                            ));
                        }
                        match fact.item {
                            StdIterableItemFact::Element { parameter } => {
                                AbiShape::Iterable(*args.get(parameter).ok_or_else(|| {
                                    format!(
                                        "intrinsic-only iterable constructor {:?} has invalid element parameter {parameter}",
                                        constructor
                                    )
                                })?)
                            }
                            StdIterableItemFact::Entry { .. } => {
                                return Err(
                                    "intrinsic-only entry iterables require a checked tuple result type"
                                        .into(),
                                );
                            }
                        }
                    }
                    Type::Record(record) => match RecordAbiLayout::build(&record.fields) {
                        Ok(layout) => AbiShape::Record(Box::new(layout)),
                        Err(message) => AbiShape::Unsupported(message.into()),
                    },
                    Type::Tuple(elements) => AbiShape::Tuple(elements.clone().into_boxed_slice()),
                    Type::Enum(_) => enums
                        .remove(&id)
                        .ok_or_else(|| format!("enum {id:?} has no prepared ABI layout"))?,
                    Type::Applied { constructor, .. }
                        if matches!(store.get(TypeId(constructor.0)), Some(Type::Enum(_))) =>
                    {
                        enums.remove(&id).ok_or_else(|| {
                            format!("applied enum {id:?} has no prepared ABI layout")
                        })?
                    }
                    Type::Nominal(_) | Type::Applied { .. } => representations
                        .get(&id)
                        .copied()
                        .map(|representation| AbiShape::Nominal { representation })
                        .unwrap_or_else(|| {
                            AbiShape::Unsupported(
                                "nominal type has no checked representation".into(),
                            )
                        }),
                    Type::Refined { base, .. } => AbiShape::Refined { base: *base },
                    Type::Trust { wrapper, inner } => AbiShape::Trust {
                        wrapper: *wrapper,
                        inner: *inner,
                    },
                    Type::Function(_) => AbiShape::Unsupported(
                        "function values have no pure intrinsic ABI".into(),
                    ),
                    unsupported => AbiShape::Unsupported(format!("{unsupported:?}").into()),
                };
                Ok((id, shape))
            })
            .collect::<Result<_, String>>()?;
        let wrapper_walks = WrapperWalkLimits::build(&shapes);
        Ok(Self {
            shapes,
            archive: None,
            wrapper_walks,
            nominal_identities,
        })
    }

    pub(crate) fn archive_backing_bytes(&self) -> usize {
        self.archive
            .as_ref()
            .map_or(0, |archive| archive.backing_bytes())
    }

    pub fn shape(&self, ty: TypeId) -> Option<&AbiShape> {
        self.shapes
            .get(&ty)
            .or_else(|| self.archive.as_ref()?.get(ty))
    }

    pub(super) fn wrapper_steps(&self, ty: TypeId) -> Option<usize> {
        self.wrapper_walks.get(ty)
    }

    pub(super) fn has_nominal_identity(&self, ty: TypeId) -> bool {
        self.nominal_identities.contains(&ty)
    }
}
