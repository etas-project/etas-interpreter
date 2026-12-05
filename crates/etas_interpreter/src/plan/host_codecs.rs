//! Host decoders operate on a finite graph of value layouts. Recursive payloads
//! refer back to a codec slot. Only nominal result tags retain a HIR type ID.
use crate::value::source_map::MapLayout;
use etas_types::{PrimitiveType, TrustWrapper, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;

mod agent_step;
mod contracts;
mod filesystem;
mod lower;
mod schema;
pub(crate) use agent_step::StepAbi;
pub(crate) use contracts::NativeCollection;

pub(crate) type Slot = u32;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct HostCodecs {
    schema_overrides: BTreeMap<Slot, schema::SchemaOverride>,
    pub(crate) context_policy: Option<TypeId>,
    pub(crate) retention_policy: Option<TypeId>,
    pub(crate) code: CodecRows,
    pub(crate) type_count: u32,
    pub(crate) memory_intents: std::collections::HashMap<TypeId, [TypeId; 2]>,
    pub(crate) json_type: Option<TypeId>,
    pub(crate) step: StepAbi,
    pub(crate) filesystem: filesystem::FilesystemLayouts,
    pub(crate) contracts: contracts::ContractLayouts,
    opaque: Vec<TypeId>,
    labels: Vec<Box<str>>,
    fields: Vec<(u32, Slot)>,
    elements: Vec<Slot>,
    variants: Vec<(u32, Range<u32>)>,
    named_variants: BTreeMap<u32, Range<u32>>,
    variant_names: Vec<u32>,
    maps: Vec<SourceMap>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SourceMap {
    pub ty: TypeId,
    pub representation: Slot,
    pub key: Slot,
    pub value: Slot,
    pub layout: Option<MapLayout>,
}

pub(crate) struct EnumVariantLayout<'a> {
    pub(crate) fields: &'a [Slot],
    names: Option<&'a [u32]>,
    labels: &'a [Box<str>],
}

impl EnumVariantLayout<'_> {
    pub(crate) fn names(&self) -> Option<impl Iterator<Item = &str>> {
        self.names
            .map(|names| names.iter().map(|&id| self.labels[id as usize].as_ref()))
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub(crate) enum Sequence {
    Array,
    List,
    Slice,
    Set,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Codec {
    Unsupported,
    Opaque,
    Primitive(PrimitiveType),
    Integer,
    Sequence(Sequence, Slot),
    Map(Slot, Slot),
    Tuple(Range<u32>),
    Record(Range<u32>),
    Nominal(TypeId, Slot),
    SourceMap(u32),
    Enum(TypeId, Range<u32>),
    Option(Slot),
    Result(Slot, Slot),
    Trust(TrustWrapper, Slot),
    Alias(Slot),
    Message(Slot),
    Range(Slot),
    Refined(Slot),
}

#[derive(Debug)]
pub(crate) enum CodecRows {
    Compiled(Vec<Codec>),
    Installed(crate::paged_table::PagedTable<Codec>),
}

impl Default for CodecRows {
    fn default() -> Self {
        Self::Compiled(Vec::new())
    }
}
impl Serialize for CodecRows {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Compiled(rows) => crate::paged_table::PagedTable::<Codec>::encode(rows.iter())
                .map_err(serde::ser::Error::custom)?
                .serialize(s),
            Self::Installed(rows) => rows.serialize(s),
        }
    }
}
impl<'de> Deserialize<'de> for CodecRows {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        crate::paged_table::PagedTable::deserialize(d).map(Self::Installed)
    }
}
impl CodecRows {
    pub(crate) fn get(&self, slot: usize) -> Option<&Codec> {
        match self {
            Self::Compiled(rows) => rows.get(slot),
            Self::Installed(rows) => rows.get(slot),
        }
    }
}

impl HostCodecs {
    pub(crate) fn primitive(&self, ty: TypeId) -> Option<PrimitiveType> {
        match self.code.get(ty.0 as usize)? {
            Codec::Primitive(kind) => Some(*kind),
            _ => None,
        }
    }

    pub(crate) fn list_layout(&self, owner: TypeId) -> Option<(TypeId, bool)> {
        let slot = self.code.get(owner.0 as usize)?;
        let (layout, nominal) = match slot {
            Codec::Nominal(_, repr) => (self.code.get(*repr as usize)?, true),
            _ => (slot, false),
        };
        match layout {
            Codec::Sequence(Sequence::List, element) if *element < self.type_count => {
                Some((TypeId(*element), nominal))
            }
            _ => None,
        }
    }

    pub(crate) fn is_source_map(&self, ty: TypeId) -> bool {
        matches!(self.code.get(ty.0 as usize), Some(Codec::SourceMap(_)))
    }

    pub(crate) fn record_layout(&self, mut slot: Slot) -> Option<(Slot, &Range<u32>)> {
        loop {
            match self.code.get(slot as usize)? {
                Codec::Nominal(_, repr) | Codec::Alias(repr) => slot = *repr,
                Codec::Record(fields) => return Some((slot, fields)),
                _ => return None,
            }
        }
    }

    pub(crate) fn field_type(&self, owner: TypeId, field: &str) -> Option<TypeId> {
        let (_, layout) = self.record_layout(owner.0)?;
        let (_, slot) = self.fields(layout).find(|(name, _)| *name == field)?;
        (slot < self.type_count).then_some(TypeId(slot))
    }

    pub(crate) fn record_fields(&self, owner: TypeId) -> Result<Vec<(&str, TypeId)>, String> {
        let (_, fields) = self
            .record_layout(owner.0)
            .ok_or("value has no lowered record layout")?;
        self.fields(fields)
            .map(|(name, slot)| {
                if slot >= self.type_count {
                    return Err("record field has no materialized type operand".into());
                }
                Ok((name, TypeId(slot)))
            })
            .collect()
    }

    pub(crate) fn sequence_element(&self, ty: TypeId) -> Option<TypeId> {
        let mut slot = ty.0;
        loop {
            match self.code.get(slot as usize)? {
                Codec::Alias(inner) | Codec::Nominal(_, inner) => slot = *inner,
                Codec::Sequence(_, element) if *element < self.type_count => {
                    return Some(TypeId(*element));
                }
                _ => return None,
            }
        }
    }

    pub(crate) fn required_field(&self, owner: TypeId, name: &str) -> Result<TypeId, String> {
        self.field_type(owner, name)
            .ok_or_else(|| format!("model response has no checked field `{name}`"))
    }

    pub(crate) fn capability_slot(&self, owner: TypeId, field: &str) -> Result<TypeId, String> {
        self.field_type(owner, field)
            .filter(|ty| self.opaque.binary_search(ty).is_ok())
            .ok_or_else(|| format!("source capability has no checked opaque `{field}` field"))
    }

    pub(crate) fn fields(
        &self,
        r: &Range<u32>,
    ) -> impl ExactSizeIterator<Item = (&str, Slot)> + Clone {
        self.fields[r.start as usize..r.end as usize]
            .iter()
            .map(|(name, slot)| (self.labels[*name as usize].as_ref(), *slot))
    }
    pub(crate) fn elements(&self, r: &Range<u32>) -> &[Slot] {
        &self.elements[r.start as usize..r.end as usize]
    }
    pub(crate) fn variant(&self, r: &Range<u32>, name: &str) -> Option<&[Slot]> {
        let (_, fields) = self.find_variant(r, name)?;
        Some(self.elements(fields))
    }

    fn find_variant(&self, range: &Range<u32>, name: &str) -> Option<(u32, &Range<u32>)> {
        let (offset, (_, fields)) = self.variants[range.start as usize..range.end as usize]
            .iter()
            .enumerate()
            .find(|(_, (id, _))| self.labels[*id as usize].as_ref() == name)?;
        Some((range.start + offset as u32, fields))
    }

    pub(crate) fn enum_variant(&self, ty: TypeId, name: &str) -> Option<EnumVariantLayout<'_>> {
        let Codec::Enum(_, variants) = self.code.get(ty.0 as usize)? else {
            return None;
        };
        let (index, fields) = self.find_variant(variants, name)?;
        Some(EnumVariantLayout {
            fields: self.elements(fields),
            names: self
                .named_variants
                .get(&index)
                .map(|range| &self.variant_names[range.start as usize..range.end as usize]),
            labels: &self.labels,
        })
    }

    pub(crate) fn nominal_payload(&self, ty: TypeId) -> Option<TypeId> {
        let slot = match self.code.get(ty.0 as usize)? {
            Codec::Nominal(_, slot) => *slot,
            Codec::SourceMap(map) => self.source_map(*map).representation,
            _ => return None,
        };
        (slot < self.type_count).then_some(TypeId(slot))
    }
    pub(crate) fn map_layout(&self, ty: TypeId) -> Result<&MapLayout, String> {
        let Some(Codec::SourceMap(index)) = self.code.get(ty.0 as usize) else {
            return Err("source Map has no lowered storage layout".into());
        };
        self.source_map(*index)
            .layout
            .as_ref()
            .ok_or_else(|| "source Map has no concrete storage layout".into())
    }
    pub(crate) fn source_map(&self, index: u32) -> &SourceMap {
        &self.maps[index as usize]
    }
}
