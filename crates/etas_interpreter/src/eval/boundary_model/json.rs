use super::*;
use crate::plan::host_codecs::{Codec, HostCodecs, Sequence, Slot};
mod view;
use view::{JsonRef, valid_host_json};

impl HostCodecs {
    pub(in crate::eval) fn model_json_text(
        &self,
        value: &serde_json::Value,
        ty: TypeId,
    ) -> Option<InterpValue> {
        self.decode_model_json(JsonRef::Serde(value), ty.0)
    }

    pub(in crate::eval) fn model_json_value(
        &self,
        value: &etas_host::HostJsonValue,
        ty: TypeId,
    ) -> Option<InterpValue> {
        if !valid_host_json(value) {
            return None;
        }
        self.decode_model_json(JsonRef::Host(value), ty.0)
    }

    fn decode_model_json(&self, value: JsonRef<'_>, slot: Slot) -> Option<InterpValue> {
        match self.code.get(slot as usize)? {
            Codec::Primitive(kind) => json_to_primitive(value, *kind),
            Codec::Sequence(kind, elem) => {
                let items = value
                    .as_array()?
                    .iter()
                    .map(|v| self.decode_model_json(v, *elem))
                    .collect::<Option<Vec<_>>>()?;
                Some(match kind {
                    Sequence::Array => InterpValue::Array(items.into()),
                    Sequence::List => InterpValue::List(items.into()),
                    Sequence::Slice => InterpValue::Slice(SliceValue::new(items)),
                    Sequence::Set => InterpValue::Set(items.into()),
                })
            }
            Codec::Tuple(range) => {
                let values = value.as_array()?;
                let types = self.elements(range);
                if values.len() != types.len() {
                    return None;
                }
                let values = values
                    .iter()
                    .zip(types)
                    .map(|(v, s)| self.decode_model_json(v, *s))
                    .collect::<Option<Vec<_>>>()?;
                Some(InterpValue::Tuple(values.into()))
            }
            Codec::Record(range) => {
                let obj = value.as_object()?;
                let fields = self
                    .fields(range)
                    .map(|(name, s)| {
                        Some((name.to_owned(), self.decode_model_json(obj.get(name)?, s)?))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(InterpValue::Record(fields.into()))
            }
            Codec::Nominal(ty, repr) => self.model_nominal(value, *ty, *repr),
            Codec::SourceMap(id) => {
                let map = self.source_map(*id);
                self.model_nominal(value, map.ty, map.representation)
            }
            Codec::Map(key, elem) => self.model_map(value, *key, *elem),
            Codec::Enum(ty, range) => {
                let object;
                let (name, fields) = if let Some(name) = value.as_str() {
                    (name, None)
                } else {
                    object = value.as_object()?;
                    if object.iter().len() != 2 {
                        return None;
                    }
                    (
                        object.get("name")?.as_str()?,
                        Some(object.get("fields")?.as_array()?),
                    )
                };
                let layout = self.variant(range, name)?;
                if fields.map_or(0, |f| f.len()) != layout.len() {
                    return None;
                }
                let payload = fields
                    .into_iter()
                    .flat_map(|f| f.iter())
                    .zip(layout)
                    .map(|(v, s)| self.decode_model_json(v, *s))
                    .collect::<Option<Vec<_>>>()?;
                Some(InterpValue::Nominal {
                    ty: *ty,
                    value: InterpValue::Variant {
                        name: name.to_owned().into(),
                        fields: payload.into(),
                    }
                    .into(),
                })
            }
            Codec::Option(inner) => {
                if value.is_null() {
                    Some(InterpValue::OptionNone)
                } else {
                    Some(InterpValue::OptionSome(
                        self.decode_model_json(value, *inner)?.into(),
                    ))
                }
            }
            Codec::Result(ok, err) => {
                let object = value.as_object()?;
                let (name, child, value) = if let Some(v) = object.get("Ok") {
                    ("Ok", *ok, v)
                } else {
                    ("Err", *err, object.get("Err")?)
                };
                Some(InterpValue::Variant {
                    name: name.into(),
                    fields: vec![self.decode_model_json(value, child)?].into(),
                })
            }
            Codec::Trust(wrapper @ etas_types::TrustWrapper::Untrusted, inner) => {
                Some(InterpValue::Trust {
                    wrapper: *wrapper,
                    value: self.decode_model_json(value, *inner)?.into(),
                })
            }
            Codec::Alias(inner) | Codec::Message(inner) => self.decode_model_json(value, *inner),
            Codec::Unsupported
            | Codec::Opaque
            | Codec::Integer
            | Codec::Trust(_, _)
            | Codec::Range(_)
            | Codec::Refined(_) => None,
        }
    }

    fn model_nominal(&self, value: JsonRef<'_>, ty: TypeId, repr: Slot) -> Option<InterpValue> {
        Some(InterpValue::Nominal {
            ty,
            value: self.decode_model_json(value, repr)?.into(),
        })
    }

    fn model_map(&self, value: JsonRef<'_>, key: Slot, elem: Slot) -> Option<InterpValue> {
        let pair = |k: JsonRef<'_>, v: JsonRef<'_>| {
            Some((
                self.decode_model_json(k, key)?,
                self.decode_model_json(v, elem)?,
            ))
        };
        let entries = if let Some(object) = value.as_object() {
            object
                .iter()
                .map(|(k, v)| pair(JsonRef::String(k), v))
                .collect::<Option<Vec<_>>>()?
        } else {
            value
                .as_array()?
                .iter()
                .map(|entry| {
                    if let Some(array) = entry.as_array() {
                        if array.len() != 2 {
                            return None;
                        }
                        pair(array.get(0)?, array.get(1)?)
                    } else {
                        let obj = entry.as_object()?;
                        pair(obj.get("key")?, obj.get("value")?)
                    }
                })
                .collect::<Option<Vec<_>>>()?
        };
        Some(InterpValue::Map(MapValue::new(entries)))
    }
}
fn json_to_primitive(value: JsonRef<'_>, primitive: PrimitiveType) -> Option<InterpValue> {
    match primitive {
        PrimitiveType::Bool => value.as_bool().map(InterpValue::Bool),
        PrimitiveType::String => value
            .as_str()
            .map(|value| InterpValue::String(value.to_owned().into())),
        PrimitiveType::Char => value
            .as_str()
            .and_then(|value| {
                let mut chars = value.chars();
                let ch = chars.next()?;
                chars.next().is_none().then_some(ch)
            })
            .map(|ch| InterpValue::String(ch.to_string().into())),
        PrimitiveType::Unit => value.is_null().then_some(InterpValue::Unit),
        PrimitiveType::Bytes => value
            .as_str()
            .map(|value| InterpValue::Bytes(value.as_bytes().to_vec().into())),
        primitive @ (PrimitiveType::I8
        | PrimitiveType::I16
        | PrimitiveType::I32
        | PrimitiveType::I64
        | PrimitiveType::I128
        | PrimitiveType::ISize) => signed_integer(value, primitive),
        primitive @ (PrimitiveType::U8
        | PrimitiveType::U16
        | PrimitiveType::U32
        | PrimitiveType::U64
        | PrimitiveType::U128
        | PrimitiveType::USize) => unsigned_integer(value, primitive),
        primitive @ (PrimitiveType::F32 | PrimitiveType::F64) => value
            .as_f64()
            .and_then(|value| super::super::host_value::number::decode_float(value, primitive))
            .map(InterpValue::Number),
        PrimitiveType::Never => None,
    }
}

fn signed_integer(value: JsonRef<'_>, primitive: PrimitiveType) -> Option<InterpValue> {
    let value = value.as_i64()? as i128;
    crate::value::NumericValue::from_signed(value, primitive).map(InterpValue::Number)
}

fn unsigned_integer(value: JsonRef<'_>, primitive: PrimitiveType) -> Option<InterpValue> {
    let value = value.as_u64()? as u128;
    crate::value::NumericValue::from_unsigned(value, primitive).map(InterpValue::Number)
}
