use super::*;
use etas_frontend::CheckedCallableRoot;
use etas_types::{CallableSignature, ItemSignature};

fn flow(signature: &CallableSignature) -> FlowType {
    FlowType {
        input: signature.params.clone(),
        output: signature.output,
        effects: signature.effects.clone(),
    }
}

pub(super) fn interface(
    checked: &CheckedProject,
    plan: &InterpreterPlan,
    target: &Target,
    bindings: &Bindings,
    allowed: &Option<EffectRowRef>,
) -> Result<Interface, String> {
    let (root, signature, component, bindings) = match target {
        Target::FlowItem(item) | Target::ToolItem(item) => {
            match (target, checked.hir.items.get(*item)) {
                (Target::FlowItem(_), Some(etas_hir::HirItem::Flow(_)))
                | (Target::ToolItem(_), Some(etas_hir::HirItem::Tool(_))) => (),
                _ => return Err("callable kind differs from its checked item".into()),
            };
            let signature = plan
                .dispatch
                .entry_abi(*item)
                .ok_or("callable input has no lowered entry signature")?
                .signature();
            (
                CheckedCallableRoot::Item(*item),
                signature,
                None,
                bindings.clone(),
            )
        }
        Target::AgentItem(item) => {
            return agent_interface(checked, plan, *item, bindings, allowed);
        }
        Target::AgentRevision(agent) => {
            if !std::sync::Arc::ptr_eq(agent.source_program(), checked) || !agent.is_default_entry()
            {
                return Err("agent input belongs to a different checked program or method".into());
            }
            return agent_interface(checked, plan, agent.source_agent()?, bindings, allowed);
        }
        Target::Lambda { expr, captured } => {
            if plan.closures.get(*expr).is_none() {
                return Err("lambda input has no checked capture layout".into());
            }
            let signature = plan
                .dispatch
                .callable_type(*expr)
                .and_then(|ty| plan.dispatch.type_operands().function(ty))
                .ok_or("lambda input has no lowered signature")?;
            let mut bindings = bindings.clone();
            for (name, ty) in captured.generic_bindings().iter() {
                bindings.entry(name.clone()).or_insert(*ty);
            }
            for (parameter, ty) in &captured.generic_bindings().parameters {
                bindings.parameters.entry(*parameter).or_insert(*ty);
            }
            for (name, row) in &captured.generic_bindings().rows {
                bindings
                    .rows
                    .entry(name.clone())
                    .or_insert_with(|| row.clone());
            }
            (
                CheckedCallableRoot::Lambda(*expr),
                signature,
                None,
                bindings,
            )
        }
        Target::PureIntrinsic(call) => {
            let root = plan.dispatch.intrinsic_callable_root(
                crate::intrinsic::dispatch::StdIntrinsicIdentity {
                    intrinsic: call.intrinsic,
                    dispatch: etas_std::IntrinsicDispatch::PureKernel,
                },
                &call.parameter_types,
                call.result_type,
            )?;
            (
                root,
                FlowType {
                    input: call.parameter_types.clone(),
                    output: call.result_type,
                    effects: None,
                },
                None,
                bindings.clone(),
            )
        }
        Target::StdIntrinsic(call) => {
            let root = plan.dispatch.std_callable_root(call)?;
            let mut bindings = bindings.clone();
            for step in &call.substitutions {
                bindings.types.extend(step.types.iter().cloned());
                bindings.parameters.extend(step.parameters.iter().copied());
                bindings.rows.extend(step.rows.iter().cloned());
            }
            (
                root,
                FlowType {
                    input: call.parameter_types.clone(),
                    output: call.result_type,
                    effects: None,
                },
                None,
                bindings,
            )
        }
        Target::Scoped(value) => {
            if !std::sync::Arc::ptr_eq(value.presented_program(), checked) {
                return Err("scoped callable input belongs to a different checked program".into());
            }
            let signature = value.presented_signature();
            row_compatible(checked, signature, allowed)?;
            return Ok(Interface {
                signature: Some(signature.clone()),
                component: None,
            });
        }
        Target::EnumVariant(symbol) => {
            let Some(signature) = plan.dispatch.enums().signature(*symbol) else {
                return Err("constructor input has no checked signature".into());
            };
            let span = checked
                .symbols
                .get(*symbol)
                .ok_or("constructor input symbol is missing")?
                .definition_span;
            if signature
                .generics
                .iter()
                .any(|parameter| !parameter.bounds.is_empty())
            {
                crate::value::validate_snapshot_bounds(
                    checked,
                    &signature.generics,
                    span,
                    bindings,
                    plan.checked_spec_facts(),
                )?;
            }
            return Ok(Interface {
                signature: Some(
                    plan.dispatch
                        .type_operands()
                        .instantiate(bindings)
                        .flow(&signature.flow)?,
                ),
                component: None,
            });
        }
        Target::DerivedResponseDecoder(callable) => {
            let layout = crate::value::source_schema::decoder_signature(checked, *callable)?;
            return Ok(Interface {
                signature: Some(layout.signature.clone()),
                component: None,
            });
        }
        Target::NominalConstructor(ty) => {
            let representation = crate::plan::code::CheckedValueTypes::default()
                .representation(checked, *ty)
                .map_err(|error| {
                    format!("constructor input has no checked representation: {error:?}")
                })?;
            return Ok(Interface {
                signature: Some(FlowType {
                    input: vec![representation],
                    output: *ty,
                    effects: None,
                }),
                component: Some(*ty),
            });
        }
        Target::Composed(_)
        | Target::Specialized { .. }
        | Target::Limited { .. }
        | Target::BoundMethod { .. } => {
            return Err("callable input has an unprocessed wrapper".into());
        }
    };
    let signature = plan
        .dispatch
        .type_operands()
        .instantiate(&bindings)
        .flow(&signature)?;
    crate::value::validate_snapshot_signature(
        checked,
        &plan.dispatch,
        root,
        &FlowType {
            effects: allowed.clone(),
            ..signature.clone()
        },
        &bindings,
        || plan.checked_spec_facts(),
    )?;
    Ok(Interface {
        signature: Some(signature),
        component,
    })
}

fn agent_interface(
    checked: &CheckedProject,
    plan: &InterpreterPlan,
    item: etas_hir::HirItemId,
    bindings: &Bindings,
    allowed: &Option<EffectRowRef>,
) -> Result<Interface, String> {
    let Some(ItemSignature::Agent(agent)) = checked.types.item_signatures.get(&item) else {
        return Err("agent input has no checked component identity".into());
    };
    let signature = agent
        .callable()
        .map(|signature| {
            plan.dispatch
                .type_operands()
                .instantiate(bindings)
                .flow(&flow(signature))
        })
        .transpose()?;
    if let Some(signature) = &signature {
        crate::value::validate_snapshot_signature(
            checked,
            &plan.dispatch,
            CheckedCallableRoot::Item(item),
            &FlowType {
                effects: allowed.clone(),
                ..signature.clone()
            },
            bindings,
            || plan.checked_spec_facts(),
        )?;
    }
    Ok(Interface {
        signature,
        component: Some(agent.component),
    })
}

fn row_compatible(
    checked: &CheckedProject,
    signature: &FlowType,
    allowed: &Option<EffectRowRef>,
) -> Result<(), String> {
    if let Some(allowed) = allowed {
        let actual = signature
            .effects
            .as_ref()
            .ok_or("scoped callable input has no checked effect row")?;
        let row = |row| {
            etas_effects::validate::resolve_checked_type_row(
                &checked.type_store,
                &checked.effect_registry,
                row,
            )
        };
        if !(etas_effects::EffectCoverage {
            registry: &checked.effect_registry,
            types: &checked.type_store,
        })
        .row_covers(&row(allowed)?, &row(actual)?)
        {
            return Err("callable input effects exceed its checked slot".into());
        }
    }
    Ok(())
}
