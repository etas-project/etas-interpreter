use crate::plan::IntrinsicDispatchTable;
use etas_types::TypeId;

use super::super::{HostJsonSupportValue as Json, InterpValue as Value, NumericValue};

/// The public ADT and the optimized JSON tree have one observable value model.
/// Only the checked canonical JsonValue constructor may call this adapter.
pub(crate) fn construct(
    name: &str,
    fields: Vec<Value>,
    dispatch: &IntrinsicDispatchTable,
) -> Result<Json, String> {
    let invalid = || format!("JSON `{name}` constructor payload differs from its checked variant");
    let mut fields = fields.into_iter();
    let value = match (name, fields.next()) {
        ("Null", None) => Json::Null,
        ("Bool", Some(Value::Bool(value))) => Json::Bool(value),
        ("Number", Some(Value::Number(NumericValue::F64(bits)))) => Json::NumberBits(bits),
        ("String", Some(Value::String(value))) => Json::String(value),
        ("Array", Some(Value::Array(values))) => Json::Array(
            values
                .into_values()
                .into_iter()
                .map(|value| match value {
                    Value::Json(value) => Ok(value),
                    _ => Err(invalid()),
                })
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        ),
        ("Object", Some(values)) => Json::Object(object_value(values, dispatch)?),
        (_, value) => {
            return Err(format!(
                "{}: received {}",
                invalid(),
                value.as_ref().map_or("no payload", Value::kind_name)
            ));
        }
    };
    if fields.next().is_some() {
        return Err(invalid());
    }
    Ok(value)
}

/// Project one layer only. Recursive children retain their shared JSON storage.
pub(crate) fn project(
    value: &Json,
    dispatch: &IntrinsicDispatchTable,
) -> Result<(&'static str, Vec<Value>), String> {
    Ok(match value {
        Json::Null => ("Null", vec![]),
        Json::Bool(value) => ("Bool", vec![Value::Bool(*value)]),
        Json::NumberBits(bits) => ("Number", vec![Value::Number(NumericValue::F64(*bits))]),
        Json::String(value) => ("String", vec![Value::String(value.clone())]),
        Json::Array(values) => (
            "Array",
            vec![Value::Array(
                values
                    .iter()
                    .cloned()
                    .map(Value::Json)
                    .collect::<Vec<_>>()
                    .into(),
            )],
        ),
        Json::Object(fields) => {
            let entries = fields.iter().map(|(key, value)| {
                (
                    Value::String(key.as_str().into()),
                    Value::Json(value.clone()),
                )
            });
            let value = match source_object_map(dispatch) {
                Some(ty) => {
                    if let Some(value) = fields.source(ty) {
                        return Ok(("Object", vec![Value::Nominal { ty, value }]));
                    }
                    dispatch.host_codecs().map_layout(ty)?.from_entries(entries)
                }
                None => Value::Map(entries.collect::<Vec<_>>().into()),
            };
            ("Object", vec![value])
        }
    })
}

fn source_object_map(dispatch: &IntrinsicDispatchTable) -> Option<TypeId> {
    let map = payload_type(dispatch, "Object")?;
    dispatch.type_operands().applied(map).map(|_| map)
}

pub(crate) fn payload_type(dispatch: &IntrinsicDispatchTable, name: &str) -> Option<TypeId> {
    let json = dispatch.known_types().json_value?;
    let variant = dispatch.host_codecs().enum_variant(json, name)?;
    let [payload] = variant.fields else {
        return None;
    };
    (*payload < dispatch.host_codecs().type_count).then_some(TypeId(*payload))
}

fn object_value(
    value: Value,
    dispatch: &IntrinsicDispatchTable,
) -> Result<super::JsonObject, String> {
    let invalid_entry = || "JSON Object map entry requires a string and JsonValue".to_owned();
    match value {
        Value::Map(values) => values
            .into_values()
            .into_iter()
            .map(|(key, value)| json_entry(&key, &value))
            .collect::<Option<Vec<_>>>()
            .map(super::JsonObject::from)
            .ok_or_else(invalid_entry),
        Value::Nominal { ty, value } => {
            let expected = source_object_map(dispatch);
            if Some(ty) != expected {
                return Err(format!(
                    "JSON Object expects checked Map type {expected:?}, received {ty:?} {:?}",
                    dispatch.type_label(ty)
                ));
            }
            let entries = crate::value::source_map::entries(value.as_ref())?
                .into_iter()
                .map(|(key, value)| json_entry(key, value))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(invalid_entry)?;
            Ok(super::JsonObject::from_source(entries, ty, value))
        }
        value => Err(format!(
            "JSON Object requires Map, received {}",
            value.kind_name()
        )),
    }
}

fn json_entry(key: &Value, value: &Value) -> Option<(String, Json)> {
    match (key, value) {
        (Value::String(key), Value::Json(value)) => Some((key.to_string(), value.clone())),
        _ => None,
    }
}
