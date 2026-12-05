//! Canonical labels for every concrete action in the compiled execution
//! closure, including actions handled inside a callee. A monitor must observe
//! those actions even when they are outside its owner's advertised footprint.
use crate::control::GenericBindings;
use etas_effects::{Effect, EffectSummary};
use etas_types::EffectArgRef;
use std::collections::{BTreeMap, BTreeSet};

fn effects(summary: &EffectSummary) -> impl Iterator<Item = &Effect> {
    summary
        .requested_actions
        .effects
        .iter()
        .chain(summary.default_actions.effects.iter())
        .chain(summary.handled_actions.effects.iter())
}

pub(super) fn lower(
    project: &etas_frontend::CheckedProject,
) -> Result<BTreeMap<Effect, etas_code::contract::CanonicalEffect>, String> {
    let plans = project.residual_plans();
    let Some(owner) = plans.items().next() else {
        return Ok(BTreeMap::new());
    };
    let inputs = project.execution_lowering_inputs()?;
    let facts = project.compiler_effects()?;
    let mut actions = BTreeSet::new();
    let mut include = |effect: &Effect,
                       environment: etas_frontend::CheckedExecutionBindings|
     -> Result<(), String> {
        if !effect.is_action() {
            return Ok(());
        }
        let bindings = GenericBindings {
            types: environment.types.into_iter().collect(),
            parameters: environment.parameters.into_iter().collect(),
            rows: environment.rows.into_iter().collect(),
        };
        let mut effect = effect.clone();
        if let Effect::AppliedAction(instance) = &mut effect {
            let mut substitution = bindings.substitution(&project.type_store);
            for argument in &mut instance.args {
                match argument {
                    EffectArgRef::Type(ty) => {
                        *ty = substitution
                            .substitute(*ty)
                            .map_err(|e| format!("monitor selector instantiation: {e:?}"))?;
                        // Open definitions are dictionary templates. Their closed
                        // applications are supplied separately by the compiler.
                        if substitution.validate_closed_argument(*ty).is_err() {
                            return Ok(());
                        }
                    }
                    EffectArgRef::Wildcard => return Ok(()),
                    _ => {}
                }
            }
        }
        actions.insert(effect);
        Ok(())
    };
    for (&item, summary) in project.compiler_item_summaries()? {
        for effect in effects(summary) {
            include(effect, Default::default())?;
            for bindings in inputs.owner_bindings(item) {
                include(effect, bindings)?;
            }
        }
    }
    for (&expr, action) in &facts.performed_actions {
        include(&action.invocation, Default::default())?;
        for mut bindings in inputs.at(expr)? {
            if let Some(inference) = project.types.agent_inferences.get(&expr) {
                let signature = &project.types.action_signatures[&inference.action_symbol];
                let [context, output] = signature.generic_params.as_slice() else {
                    unreachable!("checked inference parameters")
                };
                bindings.types.push((
                    context.name.clone(),
                    project.types.agent_methods[&inference.method].context_type,
                ));
                bindings.types.push((output.name.clone(), inference.output));
            }
            include(&action.invocation, bindings)?;
        }
    }
    for (&expr, action) in &facts.std_action_calls {
        include(&action.invocation, Default::default())?;
        for bindings in inputs.at(expr)? {
            include(&action.invocation, bindings)?;
        }
    }
    actions
        .into_iter()
        .map(|effect| {
            plans
                .canonical_action(project, owner, &effect)
                .map(|label| (effect, label))
                .map_err(|error| format!("monitor action label cannot be lowered: {error:?}"))
        })
        .collect()
}
