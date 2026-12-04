use super::InterpValue;
use crate::plan::host_codecs::HostCodecs;
use etas_types::TypeId;

pub(crate) fn construct(
    ty: TypeId,
    name: &str,
    fields: Vec<InterpValue>,
    layouts: &HostCodecs,
) -> Result<InterpValue, String> {
    if arity(layouts, ty, name)? != fields.len() {
        return Err("enum constructor differs from its checked payload arity".into());
    }
    Ok(InterpValue::Nominal {
        ty,
        value: InterpValue::Variant {
            name: name.into(),
            fields: fields.into(),
        }
        .into(),
    })
}

/// A projection of a checked enum envelope, never an implicit nominal conversion.
pub(crate) fn payload<'a>(
    value: &'a InterpValue,
    expected: TypeId,
    layouts: &HostCodecs,
) -> Result<(&'a str, &'a [InterpValue]), String> {
    let InterpValue::Nominal { ty, value } = value else {
        return Err("enum value is missing its checked owner identity".into());
    };
    if *ty != expected {
        return Err("enum value has a different checked owner identity".into());
    }
    let InterpValue::Variant { name, fields } = value.as_ref() else {
        return Err("checked enum envelope has no constructor payload".into());
    };
    if arity(layouts, expected, name)? != fields.len() {
        return Err("enum payload differs from its checked constructor arity".into());
    }
    Ok((name, fields))
}

fn arity(layouts: &HostCodecs, ty: TypeId, name: &str) -> Result<usize, String> {
    let variant = layouts
        .enum_variant(ty, name)
        .ok_or_else(|| format!("enum constructor `{name}` has no checked layout"))?;
    Ok(variant.fields.len())
}
