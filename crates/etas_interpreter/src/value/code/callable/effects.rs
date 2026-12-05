use etas_effects::{Effect, EffectCoverage};
use etas_types::FlowType;

pub(super) fn validate_snapshot_effects(
    checked: &etas_frontend::CheckedProgram,
    dispatch: &crate::plan::IntrinsicDispatchTable,
    escaping: &etas_effects::EffectRow,
    signature: &FlowType,
    bindings: &crate::control::GenericBindings,
) -> Result<(), String> {
    let Some(expected) = &signature.effects else {
        return Ok(());
    };
    let mut substitution = dispatch.type_operands().instantiate(bindings);
    let expected = substitution
        .substitute_effect_row(expected)
        .map_err(|error| error.to_string())?;
    let allowed = etas_effects::validate::resolve_abi_type_row(
        dispatch,
        &checked.effect_registry,
        &expected,
    )?;
    let mut actual = escaping.clone();
    let mut effects = etas_effects::EffectSet::new();
    for effect in actual.effects.iter() {
        effects.insert(match effect {
            Effect::Error(ty) => Effect::Error(
                substitution
                    .substitute(*ty)
                    .map_err(|error| error.to_string())?,
            ),
            Effect::Applied { tag, args } => Effect::Applied {
                tag: *tag,
                args: args
                    .iter()
                    .map(|ty| {
                        substitution
                            .substitute(*ty)
                            .map_err(|error| error.to_string())
                    })
                    .collect::<Result<_, _>>()?,
            },
            Effect::AppliedAction(action) => {
                let mut action = action.clone();
                for arg in &mut action.args {
                    if let etas_types::EffectArgRef::Type(ty) = arg {
                        *ty = substitution
                            .substitute(*ty)
                            .map_err(|error| error.to_string())?;
                    }
                }
                Effect::AppliedAction(action)
            }
            other => other.clone(),
        });
    }
    actual.effects = effects;
    if let Some(open) = actual.open {
        for (name, row) in &bindings.rows {
            if etas_effects::effect_var_id_from_name(name) == open {
                let row = substitution
                    .substitute_effect_row(row)
                    .map_err(|error| error.to_string())?;
                let bound = etas_effects::validate::resolve_abi_type_row(
                    dispatch,
                    &checked.effect_registry,
                    &row,
                )?;
                actual.effects.union_assign(&bound.effects);
                actual.open = bound.open;
                break;
            }
        }
    }
    if !(EffectCoverage {
        registry: &checked.effect_registry,
        types: &checked.type_store,
    })
    .row_covers(&allowed, &actual)
    {
        return Err(
            "checkpoint native callable effects exceed its checked function interface".into(),
        );
    }
    Ok(())
}
