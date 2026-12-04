use std::collections::{BTreeSet, HashMap};

use etas_effects::{ActionRef, Effect, EffectSummary};
use etas_hir::{HirItem, HirItemId};

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ActionMediationTable {
    pub requested_actions: BTreeSet<ActionRef>,
    pub default_actions: BTreeSet<ActionRef>,
}

impl ActionMediationTable {
    pub fn requires_action(&self, action: &ActionRef) -> bool {
        self.requested_actions.contains(action) || self.default_actions.contains(action)
    }

    pub fn has_default_action(&self, action: &ActionRef) -> bool {
        self.default_actions.contains(action)
    }

    // A stored callback can execute through the SDK under a generic callable plan.
    // Its concrete action contract belongs to the caller that supplied the callback.
    pub(crate) fn check_with_owners<'a>(
        &self,
        mut program: &'a etas_frontend::CheckedProgram,
        mut foreign: Option<&'a crate::value::ForeignExecutionLink>,
        action: &ActionRef,
        accepts: impl Fn(&Self, &ActionRef) -> bool,
    ) -> bool {
        if accepts(self, action) {
            return true;
        }
        let mut action = action.clone();
        while let Some(link) = foreign {
            if !std::sync::Arc::ptr_eq(link.projection.source(), program)
                || !std::sync::Arc::ptr_eq(link.projection.target(), &link.owner.checked)
            {
                return false;
            }
            let Ok(projected) = link.projection.action(&action) else {
                return false;
            };
            action = projected;
            if accepts(&link.owner.plan.action_mediation, &action) {
                return true;
            }
            program = &link.owner.checked;
            foreign = link.owner.foreign.as_deref();
        }
        false
    }

    pub(super) fn include_summary(&mut self, summary: &EffectSummary) {
        self.requested_actions
            .extend(action_refs(&summary.requested_actions));
        self.default_actions
            .extend(action_refs(&summary.default_actions));
    }
}

impl ActionMediationTable {
    pub(super) fn program_actions(
        project: &etas_frontend::CheckedProject,
        facts: &etas_effects::EffectFacts,
        summaries: &HashMap<HirItemId, EffectSummary>,
    ) -> Self {
        let mut table = Self::default();
        for scope in project.concurrency.owners.values() {
            for branch in &scope.branches {
                table.include_summary(&branch.behavior);
            }
        }
        let standard_actions = facts
            .std_action_calls
            .values()
            .filter_map(|fact| match &fact.invocation {
                Effect::Action(action) => Some(action.clone()),
                Effect::AppliedAction(instance) => Some(instance.action.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        table
            .requested_actions
            .extend(standard_actions.iter().cloned());
        table.default_actions.extend(standard_actions);
        for (item, hir_item) in project.hir.items.iter() {
            if !matches!(hir_item, HirItem::TopLevelLet(_)) {
                continue;
            }
            if let Some(summary) = summaries.get(&item) {
                table.include_summary(summary);
            }
        }
        table
    }
}

fn action_refs(row: &etas_effects::EffectRow) -> BTreeSet<ActionRef> {
    row.effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Action(action) => Some(action.clone()),
            Effect::AppliedAction(action) => Some(action.action.clone()),
            _ => None,
        })
        .collect()
}
