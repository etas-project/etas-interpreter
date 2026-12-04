use super::*;
use std::collections::HashMap;

pub(crate) fn validate_snapshot_signature<'a>(
    checked: &CheckedProgram,
    dispatch: &crate::plan::IntrinsicDispatchTable,
    root: CheckedCallableRoot,
    expected: &FlowType,
    bindings: &crate::control::GenericBindings,
    specs: impl FnOnce() -> &'a etas_types::SpecFacts,
) -> Result<(), String> {
    dispatch.native_application(root, bindings, false)?;
    if let CheckedCallableRoot::Item(item) = root
        && !dispatch.entry_abi(item).is_some_and(|entry| entry.native)
    {
        let callable = match checked.types.item_signatures.get(&item) {
            Some(
                etas_types::ItemSignature::Flow(callable)
                | etas_types::ItemSignature::Tool(callable),
            ) => Some(callable),
            Some(etas_types::ItemSignature::Agent(agent)) => agent.callable(),
            _ => None,
        }
        .ok_or("checkpoint callable has no checked item signature")?;
        for name in bindings.rows.keys() {
            if !callable.generic_params.iter().any(|param| {
                param.name == *name && param.kind == etas_types::CallableGenericParamKind::Effect
            }) {
                return Err(
                    "checkpoint callable has an unknown or wrong-kind effect-row argument".into(),
                );
            }
        }
        for param in &callable.generic_params {
            if param.kind == etas_types::CallableGenericParamKind::Effect
                && !bindings.rows.contains_key(&param.name)
            {
                return Err("checkpoint callable is missing a checked effect-row argument".into());
            }
        }
        if callable
            .generic_params
            .iter()
            .any(|parameter| !parameter.bounds.is_empty())
        {
            validate_bounds(
                checked,
                &callable.generic_params,
                checked.hir.items[item].span(),
                bindings,
                specs(),
            )?;
        }
    }
    validate_execution_signature_bindings(dispatch, root, expected, bindings)?;
    super::effects::validate_snapshot_effects(
        checked,
        dispatch.escaping_effects(root)?,
        expected,
        bindings,
    )
}

pub(crate) fn validate_bounds(
    checked: &CheckedProgram,
    generics: &[etas_types::CallableGenericParam],
    span: etas_core::Span,
    bindings: &HashMap<String, TypeId>,
    specs: &etas_types::SpecFacts,
) -> Result<(), String> {
    let mut engine = etas_types::TypeSubstitutionEngine::existing(&checked.type_store, bindings);
    let mut obligations = Vec::new();
    for param in generics {
        if param.bounds.is_empty() {
            continue;
        }
        let actual = *bindings
            .get(&param.name)
            .ok_or("checkpoint callable is missing a bounded generic argument")?;
        for bound in &param.bounds {
            obligations.push(etas_types::SpecObligation {
                ty: actual,
                spec: bound.spec.clone(),
                args: bound
                    .args
                    .iter()
                    .map(|ty| engine.substitute(*ty).map_err(|error| error.to_string()))
                    .collect::<Result<_, _>>()?,
                span,
            });
        }
    }
    if !obligations.is_empty() {
        let report = etas_types::solver::spec_solver::solve_spec_obligations(
            &checked.type_store,
            specs,
            &obligations,
            bindings,
        );
        if let Some(failure) = report.failures.first() {
            return Err(format!(
                "checkpoint callable violates a checked spec bound: {}",
                failure.message
            ));
        }
    }
    Ok(())
}
