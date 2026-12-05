//! Host schema emission walks the same frozen layout graph as value codecs.
use super::{Codec, HostCodecs, Slot};
use etas_host::{HostFieldSchema, HostSchema, HostVariantSchema};
use etas_types::{PrimitiveType, TypeId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum SchemaOverride {
    Alias(Slot),
    String,
    Json,
}

impl HostCodecs {
    pub(crate) fn schema(&self, ty: TypeId, depth: usize) -> Result<HostSchema, String> {
        self.schema_slot(ty.0, depth)
    }

    fn schema_slot(&self, slot: Slot, depth: usize) -> Result<HostSchema, String> {
        if depth > 16 {
            return Err("tool schema type nesting exceeds interpreter host schema limit".into());
        }
        if let Some(operation) = self.schema_overrides.get(&slot) {
            return match operation {
                SchemaOverride::Alias(inner) => self.schema_slot(*inner, depth + 1),
                SchemaOverride::String => Ok(HostSchema::String),
                SchemaOverride::Json => Ok(HostSchema::Json),
            };
        }
        let child = |slot| self.schema_slot(slot, depth + 1);
        Ok(
            match self
                .code
                .get(slot as usize)
                .ok_or("host schema has no emitted value layout")?
            {
                Codec::Primitive(primitive) => match primitive {
                    PrimitiveType::Bool => HostSchema::Bool,
                    PrimitiveType::I8
                    | PrimitiveType::I16
                    | PrimitiveType::I32
                    | PrimitiveType::I64
                    | PrimitiveType::I128
                    | PrimitiveType::ISize => HostSchema::Int,
                    PrimitiveType::U8
                    | PrimitiveType::U16
                    | PrimitiveType::U32
                    | PrimitiveType::U64
                    | PrimitiveType::U128
                    | PrimitiveType::USize => HostSchema::UInt,
                    PrimitiveType::F32 | PrimitiveType::F64 => HostSchema::Float,
                    PrimitiveType::String | PrimitiveType::Char => HostSchema::String,
                    PrimitiveType::Bytes => HostSchema::Bytes,
                    PrimitiveType::Unit | PrimitiveType::Never => HostSchema::Unit,
                },
                Codec::Integer => HostSchema::Int,
                Codec::Sequence(_, inner) => HostSchema::List(Box::new(child(*inner)?)),
                Codec::Map(key, value) => HostSchema::Map {
                    key: Box::new(child(*key)?),
                    value: Box::new(child(*value)?),
                },
                Codec::Tuple(fields) => HostSchema::Record(
                    self.elements(fields)
                        .iter()
                        .enumerate()
                        .map(|(index, &slot)| {
                            Ok(HostFieldSchema {
                                name: index.to_string(),
                                schema: child(slot)?,
                                optional: false,
                            })
                        })
                        .collect::<Result<_, String>>()?,
                ),
                Codec::Record(fields) => HostSchema::Record(
                    self.fields(fields)
                        .map(|(name, slot)| {
                            Ok(HostFieldSchema {
                                name: name.into(),
                                schema: child(slot)?,
                                optional: false,
                            })
                        })
                        .collect::<Result<_, String>>()?,
                ),
                Codec::Nominal(_, representation)
                | Codec::Alias(representation)
                | Codec::Message(representation)
                | Codec::Refined(representation)
                | Codec::Trust(_, representation) => return child(*representation),
                Codec::SourceMap(map) => return child(self.source_map(*map).representation),
                Codec::Enum(_, variants) => HostSchema::Variant(
                    self.variants[variants.start as usize..variants.end as usize]
                        .iter()
                        .map(|(name, fields)| {
                            Ok(HostVariantSchema {
                                name: self.labels[*name as usize].to_string(),
                                fields: self
                                    .elements(fields)
                                    .iter()
                                    .map(|&slot| child(slot))
                                    .collect::<Result<_, _>>()?,
                            })
                        })
                        .collect::<Result<_, String>>()?,
                ),
                Codec::Option(inner) => HostSchema::Variant(vec![
                    HostVariantSchema {
                        name: "None".into(),
                        fields: vec![],
                    },
                    HostVariantSchema {
                        name: "Some".into(),
                        fields: vec![child(*inner)?],
                    },
                ]),
                Codec::Result(ok, err) => HostSchema::Variant(vec![
                    HostVariantSchema {
                        name: "Ok".into(),
                        fields: vec![child(*ok)?],
                    },
                    HostVariantSchema {
                        name: "Err".into(),
                        fields: vec![child(*err)?],
                    },
                ]),
                Codec::Opaque => {
                    return Err(format!(
                        "type {:?} has no representation for its host schema",
                        TypeId(slot)
                    ));
                }
                Codec::Unsupported | Codec::Range(_) => {
                    return Err(format!(
                        "type {:?} has no executable Host schema",
                        TypeId(slot)
                    ));
                }
            },
        )
    }
}
