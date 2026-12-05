mod prepared;
use super::*;
use crate::value::{ListValue, MapValue, RecordValue, SetValue};
#[cfg(test)]
use etas_types::Type;
use etas_types::{PrimitiveType, TypeId};

pub(super) mod number;
#[cfg(test)]
mod number_tests;
mod projection;
mod record;
mod source_map;

pub(crate) fn interp_to_host_value(value: &InterpValue) -> Result<HostValue, String> {
    etas_host::value::projection::project_to_host_value(&projection::BorrowedValue(value))
        .map_err(|error| error.message)
}

pub(super) fn interp_to_bounded_host_value(
    value: &InterpValue,
    budget: &mut etas_host::ValueBudget<'_>,
) -> Result<HostValue, etas_host::HostError> {
    etas_host::value::projection::project_to_host_value_bounded(
        &projection::BorrowedValue(value),
        budget,
    )
}

/// Project a native map or the checked Etas Map record to a host map.
pub(in crate::eval) fn checked_map_to_host(
    value: &InterpValue,
    codecs: &crate::plan::host_codecs::HostCodecs,
    limits: &etas_host::StorageLimits,
) -> Result<HostValue, String> {
    let source_map = matches!(value,InterpValue::Nominal{ty,..} if codecs.is_source_map(*ty));
    let wire = if source_map {
        etas_host::value::projection::project_to_host_value_bounded(
            &source_map::SourceMap(value),
            &mut limits.value_budget(),
        )
    } else {
        interp_to_bounded_host_value(value, &mut limits.value_budget())
    }
    .map_err(|error| error.message)?;
    match wire {
        wire @ HostValue::Map(_) => Ok(wire),
        _ => Err("host projection requires a checked map".into()),
    }
}

pub(super) fn interp_to_host_json_string(
    value: &InterpValue,
) -> Result<String, etas_host::HostError> {
    etas_host::value::json::project_to_json_string(&projection::BorrowedValue(value))
}

fn interp_value_kind(value: &InterpValue) -> &'static str {
    match value {
        InterpValue::Agent(_) => "scoped Agent reference",
        InterpValue::WorkspacePath(_) => "workspace path",
        InterpValue::SyntaxBlock(_) => "structured syntax",
        InterpValue::CodeMetadata(_) => "compiler descriptor metadata",
        InterpValue::AgentDefinition(_) => "agent definition",
        InterpValue::CallableDefinition(_) => "callable definition",
        InterpValue::Slice(_) => "slice",
        InterpValue::Set(_) => "set",
        InterpValue::OrderedSet(_) => "ordered set",
        InterpValue::Range(_) => "range",
        InterpValue::Prompt(_) => "prompt",
        InterpValue::Provenance(_) => "provenance",
        InterpValue::ModelResponse(_) => "model response",
        InterpValue::Command { .. } => "command",
        InterpValue::CommandResult { .. } => "command result",
        InterpValue::Callable(_) => "callable",
        InterpValue::Handler { .. } => "handler",
        InterpValue::HostHandle(_) => "host handle",
        InterpValue::ResourceHandle { .. } => "resource handle",
        InterpValue::MemoryStore { .. } => "memory store",
        InterpValue::MemorySelection { .. } => "memory selection",
        _ => "interpreter value",
    }
}

fn host_value_kind(value: &HostValue) -> &'static str {
    match value {
        HostValue::Unit => "unit",
        HostValue::Bool(_) => "bool",
        HostValue::Int(_) => "int",
        HostValue::UInt(_) => "uint",
        HostValue::Float(_) => "float",
        HostValue::String(_) => "string",
        HostValue::Bytes(_) => "bytes",
        HostValue::List(_) => "list",
        HostValue::Map(_) => "map",
        HostValue::Record(_) => "record",
        HostValue::Variant { .. } => "variant",
        HostValue::Json(_) => "json",
    }
}

#[cfg(test)]
pub(crate) fn host_to_typed_interp_value(
    value: HostValue,
    ty: TypeId,
    store: &etas_types::TypeStore,
) -> Result<InterpValue, String> {
    crate::plan::host_codecs::HostCodecs::from_store(store).decode(value, ty)
}

#[cfg(test)]
pub(crate) fn host_to_checked_interp_value(
    value: HostValue,
    ty: TypeId,
    checked: &crate::plan::RuntimeProgram,
    limits: &etas_host::StorageLimits,
) -> Result<InterpValue, String> {
    checked
        .dispatch()
        .host_codecs()
        .decode_limited(value, ty, limits)
}

fn message_role_from_host(role: etas_host::SessionMessageRole) -> crate::value::MessageRoleValue {
    match role {
        etas_host::SessionMessageRole::System => crate::value::MessageRoleValue::System,
        etas_host::SessionMessageRole::User => crate::value::MessageRoleValue::User,
        etas_host::SessionMessageRole::Assistant => crate::value::MessageRoleValue::Assistant,
        etas_host::SessionMessageRole::Tool => crate::value::MessageRoleValue::Tool,
    }
}

pub(crate) fn host_value_to_json_interp_value(
    value: HostValue,
) -> Result<InterpValue, etas_host::HostError> {
    let json = etas_host::host_value_to_json(&value)?;
    Ok(InterpValue::Json(host_json_support_value_from_serde(json)?))
}

pub(crate) fn host_json_support_value_from_serde(
    value: serde_json::Value,
) -> Result<crate::value::HostJsonSupportValue, etas_host::HostError> {
    Ok(match value {
        serde_json::Value::Null => crate::value::HostJsonSupportValue::Null,
        serde_json::Value::Bool(value) => crate::value::HostJsonSupportValue::Bool(value),
        serde_json::Value::Number(value) => {
            let Some(value) = value.as_f64() else {
                return Err(etas_host::HostError::new(
                    etas_host::HostErrorCode::SchemaMismatch,
                    "JSON number cannot be represented as host f64",
                ));
            };
            crate::value::HostJsonSupportValue::NumberBits(value.to_bits())
        }
        serde_json::Value::String(value) => {
            crate::value::HostJsonSupportValue::String(value.into())
        }
        serde_json::Value::Array(values) => crate::value::HostJsonSupportValue::Array(
            values
                .into_iter()
                .map(host_json_support_value_from_serde)
                .collect::<Result<crate::value::JsonArray, _>>()?,
        ),
        serde_json::Value::Object(entries) => crate::value::HostJsonSupportValue::Object(
            entries
                .into_iter()
                .map(|(name, value)| Ok((name, host_json_support_value_from_serde(value)?)))
                .collect::<Result<crate::value::JsonObject, etas_host::HostError>>()?,
        ),
    })
}

fn host_json_to_host_layer(value: etas_host::HostJsonValue) -> Result<HostValue, String> {
    Ok(match value {
        etas_host::HostJsonValue::Null => HostValue::Unit,
        etas_host::HostJsonValue::Bool(value) => HostValue::Bool(value),
        // JSON has one number kind; choose its runtime representation only
        // after reaching the checked leaf type, including nominal payloads.
        etas_host::HostJsonValue::Number(value) if value.is_finite() => {
            HostValue::Json(etas_host::HostJsonValue::Number(value))
        }
        etas_host::HostJsonValue::Number(_) => {
            return Err("JSON number is not finite".to_owned());
        }
        etas_host::HostJsonValue::String(value) => HostValue::String(value),
        etas_host::HostJsonValue::Array(values) => {
            HostValue::List(values.into_iter().map(HostValue::Json).collect())
        }
        etas_host::HostJsonValue::Object(entries) => HostValue::Record(
            entries
                .into_iter()
                .map(|(name, value)| (name, HostValue::Json(value)))
                .collect(),
        ),
    })
}

fn decode_integer_host_value(value: HostValue) -> Result<InterpValue, String> {
    match value {
        HostValue::Json(etas_host::HostJsonValue::Number(value)) => {
            number::decode_json(value, PrimitiveType::I32)
                .map(InterpValue::Number)
                .ok_or_else(|| "JSON number does not fit the checked literal type".to_owned())
        }
        HostValue::Int(value) => crate::value::NumericValue::from_signed(value, PrimitiveType::I32)
            .map(InterpValue::Number)
            .ok_or_else(|| "host integer does not fit the checked literal type".to_owned()),
        HostValue::UInt(value) => i128::try_from(value)
            .ok()
            .and_then(|value| crate::value::NumericValue::from_signed(value, PrimitiveType::I32))
            .map(InterpValue::Number)
            .ok_or_else(|| "host unsigned integer does not fit i32 literal type".to_owned()),
        value => Err(format!(
            "expected integer host value, received {}",
            host_value_kind(&value)
        )),
    }
}

fn decode_primitive_host_value(
    value: HostValue,
    primitive: PrimitiveType,
) -> Result<InterpValue, String> {
    let kind = host_value_kind(&value);
    let decoded = match (primitive, value) {
        (primitive, HostValue::Json(etas_host::HostJsonValue::Number(value))) => {
            number::decode_json(value, primitive).map(InterpValue::Number)
        }
        (PrimitiveType::Bool, HostValue::Bool(value)) => Some(InterpValue::Bool(value)),
        (PrimitiveType::String, HostValue::String(value)) => {
            Some(InterpValue::String(value.into()))
        }
        (PrimitiveType::Bytes, HostValue::Bytes(value)) => Some(InterpValue::Bytes(value.into())),
        (PrimitiveType::Unit, HostValue::Unit) => Some(InterpValue::Unit),
        (PrimitiveType::Char, HostValue::String(value)) => {
            let mut chars = value.chars();
            let Some(first) = chars.next() else {
                return Err("host char string is empty".to_owned());
            };
            chars
                .next()
                .is_none()
                .then_some(InterpValue::String(first.to_string().into()))
        }
        (
            primitive @ (PrimitiveType::I8
            | PrimitiveType::I16
            | PrimitiveType::I32
            | PrimitiveType::I64
            | PrimitiveType::I128
            | PrimitiveType::ISize),
            HostValue::Int(value),
        ) => crate::value::NumericValue::from_signed(value, primitive).map(InterpValue::Number),
        (
            primitive @ (PrimitiveType::U8
            | PrimitiveType::U16
            | PrimitiveType::U32
            | PrimitiveType::U64
            | PrimitiveType::U128
            | PrimitiveType::USize),
            HostValue::UInt(value),
        ) => crate::value::NumericValue::from_unsigned(value, primitive).map(InterpValue::Number),
        (
            primitive @ (PrimitiveType::U8
            | PrimitiveType::U16
            | PrimitiveType::U32
            | PrimitiveType::U64
            | PrimitiveType::U128
            | PrimitiveType::USize),
            HostValue::Int(value),
        ) if value >= 0 => crate::value::NumericValue::from_unsigned(value as u128, primitive)
            .map(InterpValue::Number),
        (primitive @ (PrimitiveType::F32 | PrimitiveType::F64), HostValue::Float(value)) => {
            number::decode_float(value, primitive).map(InterpValue::Number)
        }
        _ => None,
    };
    decoded.ok_or_else(|| {
        format!(
            "host {kind} value is not representable as {}",
            primitive.source_name()
        )
    })
}

fn numeric_to_host_value(value: crate::value::NumericValue) -> Option<HostValue> {
    if let Some(value) = value.as_i128() {
        Some(HostValue::Int(value))
    } else if let Some(value) = value.as_u128() {
        Some(HostValue::UInt(value))
    } else {
        value
            .as_f64()
            .filter(|value| value.is_finite())
            .map(HostValue::Float)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::NumericValue;
    use etas_types::{NominalTypeRef, Type};

    #[test]
    fn typed_host_codec_restores_every_numeric_width() {
        let mut store = etas_types::TypeStore::new();
        let cases = [
            (PrimitiveType::I8, NumericValue::I8(i8::MIN)),
            (PrimitiveType::I16, NumericValue::I16(i16::MIN)),
            (PrimitiveType::I32, NumericValue::I32(i32::MIN)),
            (PrimitiveType::I64, NumericValue::I64(i64::MIN)),
            (PrimitiveType::I128, NumericValue::I128(i128::MIN)),
            (PrimitiveType::ISize, NumericValue::ISize(i64::MIN)),
            (PrimitiveType::U8, NumericValue::U8(u8::MAX)),
            (PrimitiveType::U16, NumericValue::U16(u16::MAX)),
            (PrimitiveType::U32, NumericValue::U32(u32::MAX)),
            (PrimitiveType::U64, NumericValue::U64(u64::MAX)),
            (PrimitiveType::U128, NumericValue::U128(u128::MAX)),
            (PrimitiveType::USize, NumericValue::USize(u64::MAX)),
            (PrimitiveType::F32, NumericValue::F32((-0.0_f32).to_bits())),
            (PrimitiveType::F64, NumericValue::F64((-0.0_f64).to_bits())),
        ];

        for (primitive, number) in cases {
            let ty = store.intern(Type::Primitive(primitive));
            let host = interp_to_host_value(&InterpValue::Number(number))
                .expect("finite numeric value must be host encodable");
            assert_eq!(
                host_to_typed_interp_value(host, ty, &store),
                Ok(InterpValue::Number(number))
            );
        }
    }

    #[test]
    fn typed_host_codec_preserves_nominal_identity() {
        let mut store = etas_types::TypeStore::new();
        let string = store.intern(Type::Primitive(PrimitiveType::String));
        let nominal = store.intern(Type::Nominal(NominalTypeRef {
            read_only_erased_view: false,
            name: "app.main.UserId".to_owned(),
            params: Vec::new(),
            representation: Some(string),
        }));

        assert_eq!(
            host_to_typed_interp_value(HostValue::String("u1".to_owned()), nominal, &store),
            Ok(InterpValue::Nominal {
                ty: nominal,
                value: crate::value::SharedValue::new(InterpValue::String("u1".to_owned().into())),
            })
        );
    }

    #[test]
    fn typed_host_codec_scopes_nested_generic_arguments_and_preserves_applied_identity() {
        let mut types = etas_types::TypeInterner::new();
        let boolean = types.primitive(PrimitiveType::Bool);
        let param = types.intern(Type::Named(etas_types::NamedTypeRef {
            source_parameter: None,
            name: "T".into(),
        }));
        let inner = types.intern(Type::Nominal(NominalTypeRef {
            read_only_erased_view: false,
            name: "app.Inner".into(),
            params: vec!["T".into()],
            representation: Some(param),
        }));
        let list_param = types.intern(Type::List(param));
        let applied_inner = types.intern(Type::Applied {
            constructor: etas_types::TypeConstructorId(inner.0),
            args: vec![list_param],
        });
        let outer = types.intern(Type::Nominal(NominalTypeRef {
            read_only_erased_view: false,
            name: "app.Outer".into(),
            params: vec!["T".into()],
            representation: Some(applied_inner),
        }));
        let applied_outer = types.intern(Type::Applied {
            constructor: etas_types::TypeConstructorId(outer.0),
            args: vec![boolean],
        });
        let list_bool = types.intern(Type::List(boolean));
        let concrete_inner = types.intern(Type::Applied {
            constructor: etas_types::TypeConstructorId(inner.0),
            args: vec![list_bool],
        });
        let host = HostValue::List(vec![HostValue::Bool(true)]);
        let value = host_to_typed_interp_value(host.clone(), applied_outer, types.store()).unwrap();
        assert_eq!(
            value,
            InterpValue::Nominal {
                ty: applied_outer,
                value: crate::value::SharedValue::new(InterpValue::Nominal {
                    ty: concrete_inner,
                    value: crate::value::SharedValue::new(InterpValue::List(
                        vec![InterpValue::Bool(true)].into()
                    )),
                })
            }
        );
        let unresolved = types.intern(Type::Applied {
            constructor: etas_types::TypeConstructorId(outer.0),
            args: vec![param],
        });
        assert!(host_to_typed_interp_value(host, unresolved, types.store()).is_err());
    }

    #[test]
    fn typed_host_codec_preserves_message_envelope_without_session() {
        let mut store = etas_types::TypeStore::new();
        let string = store.intern(Type::Primitive(PrimitiveType::String));
        let message_ty = store.intern(Type::Message(string));
        let expected = InterpValue::Message(crate::value::MessageValue {
            id: "message-1".to_owned(),
            from: Some("agent-a".to_owned()),
            to: Some("agent-b".to_owned()),
            role: crate::value::MessageRoleValue::Assistant,
            session: None,
            created_at: "2026-07-18T00:00:00Z".to_owned(),
            payload: InterpValue::String("hello".to_owned().into()).into(),
            provenance: None,
        });

        let host = interp_to_host_value(&expected).expect("Message envelope must encode");
        assert_eq!(
            host_to_typed_interp_value(host, message_ty, &store),
            Ok(expected)
        );
    }
}
