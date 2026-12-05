use super::CheckedActionAbi;
use crate::value::CheckedExecutionProgram;
use etas_hir::{HirExpr, HirExprId, ResolveResult};
use etas_types::{EffectRowRef, TypeId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ActionSite {
    Raise(TypeId),
    Closed(CheckedActionAbi),
    Open(Box<ActionTemplate>),
}

impl ActionSite {
    pub(crate) fn invocation(&self) -> Option<&etas_effects::Effect> {
        match self {
            Self::Raise(_) => None,
            Self::Closed(abi) => Some(&abi.effect),
            Self::Open(template) => Some(&template.abi.effect),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ActionTemplate {
    abi: CheckedActionAbi,
    types: Vec<(String, TypeId, TypeId)>,
    rows: Vec<(String, EffectRowRef)>,
    bounds: crate::plan::type_operands::BoundProof,
    inference: Option<InferenceOperands>,
}

#[derive(Debug, Serialize, Deserialize)]
struct InferenceOperands {
    context: TypeId,
    method_context: TypeId,
    prompt: TypeId,
    schema: TypeId,
    output: TypeId,
}

pub(crate) fn lower(
    checked: &etas_frontend::CheckedProject,
    expr: HirExprId,
    fact: &etas_effects::PerformedActionFact,
    layout: Option<(usize, usize)>,
    lowering: &etas_frontend::ExecutionLoweringInputs,
    operands: &crate::plan::type_operands::TypeOperands,
    specs: &std::cell::OnceCell<etas_types::SpecFacts>,
) -> Result<ActionSite, String> {
    let (action, args) = match checked.hir.exprs.get(expr) {
        Some(HirExpr::Perform { action, args, .. }) => (action, Some(args)),
        Some(HirExpr::Infer { action, .. }) => (action, None),
        _ => return Err("action origin is not a checked perform/inference expression".into()),
    };
    let ResolveResult::Resolved(symbol) = action.action_symbol else {
        return Err("perform has no checked action symbol".into());
    };
    if fact.expr != expr || fact.action_symbol != Some(symbol) || fact.action != action.action {
        return Err("perform invocation disagrees with its checked action fact".into());
    }
    if let Some(args) = args
        && !args
            .iter()
            .map(|arg| match arg {
                etas_hir::HirArg::Positional(id) | etas_hir::HirArg::Named { value: id, .. } => *id,
            })
            .eq(fact.args.iter().copied())
    {
        return Err("perform payload differs from its checked argument descriptors".into());
    }
    if let etas_effects::Effect::Error(ty) = fact.invocation {
        return Ok(ActionSite::Raise(ty));
    }
    let signature = checked
        .types
        .action_signatures
        .get(&symbol)
        .ok_or("perform has no checked action signature")?;
    let (parameters, output, generic_params, returns_never) =
        match checked.types.action_calls.get(&expr) {
            Some(selected) => (
                &selected.signature.params,
                selected.signature.output,
                &selected.signature.generic_params,
                matches!(
                    checked.type_store.get(selected.signature.output),
                    Some(etas_types::Type::Primitive(
                        etas_types::PrimitiveType::Never
                    ))
                ),
            ),
            None => (
                &signature.params,
                signature.output,
                &signature.generic_params,
                signature.returns_never,
            ),
        };
    if !fact.invocation.is_action()
        || !fact
            .summary
            .requested_actions
            .effects
            .contains(&fact.invocation)
    {
        return Err("perform invocation disagrees with its checked action fact".into());
    }
    if let Some(args) = args {
        let (supplied, arity) = layout.unwrap_or((args.len(), args.len()));
        if supplied != args.len() || arity != parameters.len() {
            return Err("perform payload differs from its checked argument descriptors".into());
        }
    }
    let mut types = Vec::new();
    let mut rows = Vec::new();
    if args.is_some()
        && let Some(instance) = checked.types.generic_instantiations.get(&expr)
    {
        for (name, ty) in &instance.type_bindings {
            let parameter = generic_params
                .iter()
                .find(|p| p.kind == etas_types::CallableGenericParamKind::Type && p.name == *name)
                .ok_or("action origin references an undeclared type parameter")?;
            types.push((name.clone(), parameter.subject, *ty));
        }
        for (name, row) in &instance.effect_row_bindings {
            if !generic_params
                .iter()
                .any(|p| p.kind == etas_types::CallableGenericParamKind::Effect && p.name == *name)
            {
                return Err("action origin references an undeclared effect parameter".into());
            }
            rows.push((name.clone(), row.clone()));
        }
    }
    let inference = if args.is_none() {
        let inference = checked
            .types
            .agent_inferences
            .get(&expr)
            .ok_or("inference origin has no checked schema/output fact")?;
        if inference.action_symbol != symbol {
            return Err("inference origin disagrees with its checked schema or action".into());
        }
        let [context, _] = generic_params.as_slice() else {
            return Err("inference origin has no checked context/output parameters".into());
        };
        let method = checked
            .types
            .agent_methods
            .get(&inference.method)
            .ok_or("inference origin has no checked method context")?;
        Some(InferenceOperands {
            context: context.subject,
            method_context: method.context_type,
            prompt: *checked
                .types
                .expr_types
                .get(&inference.prompt)
                .ok_or("inference has no prompt type")?,
            schema: inference.schema,
            output: inference.output,
        })
    } else {
        None
    };
    let abi = CheckedActionAbi {
        effect: fact.invocation.clone(),
        parameters: parameters.clone(),
        output,
        returns_never,
    };
    let empty = crate::control::GenericBindings::default();
    let check = empty.substitution(&checked.type_store);
    let selector_closed = match &abi.effect {
        etas_effects::Effect::AppliedAction(instance) => {
            instance.args.iter().all(|arg| match arg {
                etas_types::EffectArgRef::Type(ty) => check.validate_closed_argument(*ty).is_ok(),
                _ => true,
            })
        }
        _ => true,
    };
    if generic_params.is_empty()
        && inference.is_none()
        && selector_closed
        && abi
            .parameters
            .iter()
            .chain([&output])
            .all(|ty| check.validate_closed_argument(*ty).is_ok())
    {
        return Ok(ActionSite::Closed(abi));
    }
    let mut template = ActionTemplate {
        abi,
        types,
        rows,
        inference,
        bounds: crate::plan::type_operands::BoundProof::recipe(generic_params),
    };
    if !template.bounds.is_empty() {
        for environment in lowering.at(expr)? {
            let mut outer = crate::control::GenericBindings {
                types: environment.types.into_iter().collect(),
                parameters: environment.parameters.into_iter().collect(),
                rows: environment.rows.into_iter().collect(),
            };
            if let Some(inference) = &template.inference {
                let [context, output] = generic_params.as_slice() else {
                    unreachable!("checked inference binders");
                };
                outer
                    .types
                    .insert(context.name.clone(), inference.method_context);
                outer.types.insert(output.name.clone(), inference.output);
            }
            let bindings = template_bindings(&template, operands, &outer)?;
            if !template.bounds.admit(
                checked,
                generic_params,
                &bindings,
                operands,
                specs,
                action.span,
            )? {
                return Err("source action instance has no checked spec-bound witness".into());
            }
        }
    }
    Ok(ActionSite::Open(Box::new(template)))
}

fn template_bindings(
    template: &ActionTemplate,
    operands: &crate::plan::type_operands::TypeOperands,
    outer: &crate::control::GenericBindings,
) -> Result<crate::control::GenericBindings, String> {
    let mut caller = operands.instantiate(outer);
    let mut bindings = outer.clone();
    for (name, parameter, ty) in &template.types {
        let actual = caller.substitute(*ty)?;
        if !operands.closed(actual) {
            return Err(format!(
                "action origin generic argument is not closed: {actual:?}"
            ));
        }
        bindings.types.insert(name.clone(), actual);
        bindings.parameters.insert(*parameter, actual);
    }
    for (name, row) in &template.rows {
        let actual = caller.substitute_effect_row(row)?;
        if !operands.closed_row(&actual) {
            return Err("action origin generic effect argument is not closed".into());
        }
        bindings.rows.insert(name.clone(), actual);
    }
    Ok(bindings)
}

pub(crate) fn source_action(
    execution: &CheckedExecutionProgram,
    expr: HirExprId,
    bindings: &crate::control::GenericBindings,
) -> Result<CheckedActionAbi, String> {
    let operands = execution.plan.dispatch.type_operands();
    if bindings
        .types
        .iter()
        .any(|(name, ty)| name.is_empty() || !operands.contains(*ty))
    {
        return Err("action origin has an invalid checked type binding".into());
    }
    if bindings.parameters.iter().any(|(parameter, argument)| {
        !operands.is_parameter(*parameter) || !operands.contains(*argument)
    }) {
        return Err("action origin has an invalid checked owner binding".into());
    }
    let template = match execution.plan.dispatch.source_action_site(expr)? {
        ActionSite::Raise(_) => return Err("Error.raise has no resumable action ABI".into()),
        ActionSite::Closed(abi) => return Ok(abi.clone()),
        ActionSite::Open(template) => template,
    };
    let mut caller = operands.instantiate(bindings);
    let action_bindings = template_bindings(template, operands, bindings)?;
    template.bounds.verify(&action_bindings, operands)?;
    let mut instance = operands.instantiate(&action_bindings);
    let mut substitute = |ty| instance.substitute(ty);
    let mut effect = template.abi.effect.clone();
    if let etas_effects::Effect::AppliedAction(instance) = &mut effect {
        for arg in &mut instance.args {
            if let etas_types::EffectArgRef::Type(ty) = arg {
                *ty = caller.substitute(*ty).map_err(|e| e.to_string())?;
            }
        }
    }
    let abi = CheckedActionAbi {
        effect,
        parameters: template
            .abi
            .parameters
            .iter()
            .map(|ty| substitute(*ty))
            .collect::<Result<_, _>>()?,
        output: substitute(template.abi.output)?,
        returns_never: template.abi.returns_never,
    };
    if let Some(inference) = &template.inference {
        if substitute(inference.context)? != inference.method_context {
            return Err("inference origin disagrees with its checked method context".into());
        }
        if abi.parameters != [inference.prompt, inference.schema] || abi.output != inference.output
        {
            return Err(
                "inference action origin disagrees with its checked payload/output facts".into(),
            );
        }
    }
    Ok(abi)
}
