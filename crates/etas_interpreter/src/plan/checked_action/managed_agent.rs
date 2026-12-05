use super::CheckedActionAbi;
use crate::{control::managed_agent::ManagedAgentOrigin, value::CheckedExecutionProgram};
use etas_types::EffectArgRef;

pub(crate) fn managed_agent(
    execution: &CheckedExecutionProgram,
    origin: &ManagedAgentOrigin,
) -> Result<CheckedActionAbi, String> {
    let checked = &execution.checked;
    let (selector, output) = match origin {
        ManagedAgentOrigin::Create { expr, bindings } => {
            if !matches!(
                checked.hir.exprs.get(*expr),
                Some(etas_hir::HirExpr::Record(_))
            ) {
                return Err("managed create origin is not a checked construction".into());
            }
            let ty = execution
                .plan
                .dispatch
                .producer_type(*expr)
                .ok_or("managed create has no checked instance type")?;
            let ty = execution
                .plan
                .dispatch
                .type_operands()
                .instantiate(bindings)
                .substitute(ty)
                .map_err(|error| error.to_string())?;
            if !execution.plan.dispatch.is_active_agent(ty) {
                return Err("managed create does not construct an active type".into());
            }
            (ty, ty)
        }
        ManagedAgentOrigin::Call {
            item,
            receiver,
            bindings,
        } => {
            let Some(etas_hir::HirItem::Flow(flow)) = checked.hir.items.get(*item) else {
                return Err("managed call origin is not a checked method".into());
            };
            let method = execution
                .plan
                .dispatch
                .agent_method(flow.symbol)
                .ok_or("managed call has no Agent method identity")?;
            let signature = execution
                .plan
                .dispatch
                .entry_abi(*item)
                .ok_or("managed call has no checked method signature")?;
            let mut substitution = execution
                .plan
                .dispatch
                .type_operands()
                .instantiate(bindings);
            let receiver_type = signature
                .params
                .first()
                .ok_or("managed method has no checked receiver parameter")?;
            let component = substitution
                .substitute(*receiver_type)
                .map_err(|error| error.to_string())?;
            if method.body != *item
                || component != *receiver
                || !execution.plan.dispatch.is_active_agent(component)
            {
                return Err("managed call receiver differs from its checked method".into());
            }
            (
                method.context_type,
                substitution
                    .substitute(signature.output)
                    .map_err(|error| error.to_string())?,
            )
        }
    };
    let action = checked
        .effect_registry
        .action_by_name(&format!("Agentic.{}", origin.name()))
        .ok_or("managed Agent boundary has no checked carried action")?;
    let abi = CheckedActionAbi {
        effect: etas_effects::Effect::AppliedAction(etas_effects::ActionInstanceRef {
            action,
            args: vec![EffectArgRef::Type(selector)],
        }),
        parameters: Vec::new(),
        output,
        returns_never: false,
    };
    abi.require_mediation(execution)?;
    Ok(abi)
}
