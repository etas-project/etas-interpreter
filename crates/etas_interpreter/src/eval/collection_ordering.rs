use super::*;
pub(crate) use crate::value::ordered::default_order;

/// Purity is checked against the executable target, not merely its escaping row:
/// default-handled actions and checkpoint orchestration are also forbidden.
pub(crate) fn validate_comparator(
    checked: &CheckedProject,
    plan: &InterpreterPlan,
    target: &CallTarget,
) -> Result<(), String> {
    let mut pending = vec![(
        target.clone(),
        None::<crate::value::CheckedExecutionProgram>,
    )];
    let mut visited = std::collections::HashSet::new();
    while let Some((target, owner)) = pending.pop() {
        let checked = owner.as_ref().map_or(checked, |owner| &owner.checked);
        let plan = owner.as_ref().map_or(plan, |owner| owner.plan.as_ref());
        let root = match target {
            CallTarget::FlowItem(item) | CallTarget::ToolItem(item) => {
                etas_frontend::CheckedCallableRoot::Item(item)
            }
            CallTarget::Lambda { expr, .. } => etas_frontend::CheckedCallableRoot::Lambda(expr),
            CallTarget::PureIntrinsic(call) => plan.dispatch.intrinsic_reference_root(
                call.intrinsic,
                &call.parameter_types,
                call.result_type,
            )?,
            CallTarget::StdIntrinsic(call) => plan.dispatch.std_callable_root(&call)?,
            CallTarget::Scoped(value) => {
                pending.push((value.target(), Some(value.program().clone())));
                continue;
            }
            CallTarget::Specialized { target, .. }
            | CallTarget::Limited { target, .. }
            | CallTarget::BoundMethod { target, .. } => {
                if target.shared_identity().is_none_or(|key| {
                    visited.insert((std::sync::Arc::as_ptr(checked) as usize, 0, key as usize))
                }) {
                    pending.push(((*target).clone(), owner));
                }
                continue;
            }
            CallTarget::Composed(children) => {
                if children.shared_identity().is_some_and(|key| {
                    !visited.insert((std::sync::Arc::as_ptr(checked) as usize, 1, key as usize))
                }) {
                    continue;
                }
                for child in children.iter() {
                    pending.push((child.clone(), owner.clone()));
                }
                continue;
            }
            _ => return Err("collection comparison requires a checked pure flow".into()),
        };
        plan.dispatch.callable_checks(root)?.require_pure()?;
    }
    Ok(())
}

impl EvalContext<'_> {
    pub(super) fn validate_collection_comparator(&self, target: &CallTarget) -> Result<(), String> {
        validate_comparator(self.checked, self.plan, target)
    }
}
