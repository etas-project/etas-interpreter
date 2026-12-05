//! Runtime ABI of a compiler-derived decoder for an installed source Schema<T>.
use super::InterpValue;
use crate::plan::IntrinsicDispatchTable;
use etas_types::{FlowType, TypeId};

pub(crate) struct DecoderSignature {
    pub output: TypeId,
    pub error: TypeId,
    pub signature: FlowType,
}

pub(crate) fn layout(
    dispatch: &IntrinsicDispatchTable,
    schema: TypeId,
) -> Result<(TypeId, TypeId), String> {
    let decoder = dispatch
        .host_codecs()
        .field_type(schema, "decoder")
        .ok_or("lowered Schema has no decoder record")?;
    let callable = dispatch
        .host_codecs()
        .field_type(decoder, "decode")
        .ok_or("lowered ResponseDecode has no decode field")?;
    Ok((decoder, callable))
}

pub(crate) fn decoder_signature(
    dispatch: &IntrinsicDispatchTable,
    callable: TypeId,
) -> Result<DecoderSignature, String> {
    let signature = dispatch
        .type_operands()
        .function(callable)
        .ok_or("derived decoder has no lowered callable signature")?;
    let (output, error, _) = dispatch
        .type_operands()
        .result(signature.output)
        .ok_or("derived decoder has no lowered Result layout")?;
    let response = dispatch.resolve_type(&["std", "agent", "schema", "ModelResponse"]);
    let schema_error = dispatch.resolve_type(&["std", "runtime", "error", "SchemaError"]);
    if let [input] = signature.input.as_slice()
        && Some(*input) == response
        && Some(error) == schema_error
        && signature
            .effects
            .as_ref()
            .is_some_and(|row| row.effects.is_empty() && row.tail.is_none())
    {
        Ok(DecoderSignature {
            output,
            error,
            signature,
        })
    } else {
        Err("derived decoder disagrees with its lowered ResponseDecode ABI".into())
    }
}

pub(crate) fn matches_output(
    dispatch: &IntrinsicDispatchTable,
    value: &InterpValue,
    output: TypeId,
) -> bool {
    match value {
        InterpValue::Schema(actual) => *actual == output,
        InterpValue::Nominal { ty, .. } => {
            dispatch
                .type_operands()
                .applied(*ty)
                .is_some_and(|(constructor, args)| {
                    args == [output.0]
                        && dispatch.resolve_type(&["std", "agent", "schema", "Schema"])
                            == Some(constructor)
                })
        }
        _ => false,
    }
}
