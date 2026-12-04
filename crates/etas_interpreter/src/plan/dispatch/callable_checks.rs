use etas_frontend::{CheckedCallableRoot as Root, CheckedProject};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct CallableChecks {
    pub requires_residual: bool,
    pub non_suspending: bool,
    pure: bool,
}

impl CallableChecks {
    pub(crate) fn require_pure(self) -> Result<(), String> {
        if self.pure {
            Ok(())
        } else {
            Err("collection comparison must be pure: host actions, open effects and nonlocal execution are not allowed".into())
        }
    }
}

pub(super) fn lower(project: &CheckedProject) -> BTreeMap<Root, CallableChecks> {
    let facts = &project.effects;
    let roots = facts
        .item_effects
        .keys()
        .copied()
        .map(Root::Item)
        .chain(facts.latent_effects.keys().copied().map(Root::Lambda))
        .chain(
            facts
                .std_callable_values
                .keys()
                .copied()
                .map(Root::StdReference),
        );
    roots
        .filter_map(|root| {
            let summary = project.checked_callable_effects(root).ok()?;
            let pure = summary.escaping_effects.is_empty()
                && summary.requested_actions.is_empty()
                && summary.default_actions.is_empty()
                && summary
                    .requirements
                    .iter()
                    .all(|r| matches!(r, etas_effects::RequirementFact::Limit(_)))
                && summary.trace_spec_obligations.iter().next().is_none()
                && summary.residual_checks.is_empty()
                && summary.determinism == etas_effects::Determinism::Deterministic
                && summary.support == etas_effects::InterpreterSupport::LocalOnly;
            Some((
                root,
                CallableChecks {
                    pure,
                    requires_residual: !summary.residual_checks.is_empty(),
                    non_suspending: project
                        .checked_callable_suspension(root)
                        .ok()?
                        .proven_non_suspending(),
                },
            ))
        })
        .collect()
}
