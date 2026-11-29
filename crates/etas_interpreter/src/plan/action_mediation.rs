use std::collections::BTreeSet;

use etas_effects::{ActionRef, Effect, EffectSummary};
use etas_hir::HirItem;
use etas_utils::{Pass, PassContext, PassManager, PassResult};

use crate::diagnostics::item_span;

use super::context::{PlanContext, plan_pass};

#[derive(Clone, Debug, Default)]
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

    fn include_summary(&mut self, summary: &EffectSummary) {
        self.requested_actions
            .extend(action_refs(&summary.requested_actions));
        self.default_actions
            .extend(action_refs(&summary.default_actions));
    }
}

pub(super) struct ComputeEntryActionMediationPass;

impl Pass<PlanContext<'_>> for ComputeEntryActionMediationPass {
    fn descriptor(&self) -> etas_utils::PassDescriptor {
        plan_pass("interpreter.plan.compute_entry_action_mediation")
    }

    fn run(
        &mut self,
        context: &mut PlanContext<'_>,
        _pass_context: &PassContext<PlanContext<'_>>,
        _manager: &mut PassManager<PlanContext<'_>>,
    ) -> PassResult {
        let Some(entry) = context.entry.map(|entry| entry.item) else {
            return PassResult::unchanged();
        };
        let Some(root) = context.requested_root else {
            return PassResult::unchanged();
        };
        let summary = match context.project.checked_callable_effects(root) {
            Ok(summary) => summary,
            Err(error) => {
                context.push_missing_fact(item_span(context.project, entry), &error.to_string());
                return PassResult::unchanged();
            }
        };
        let mut table = ActionMediationTable::default();
        table.include_summary(summary);
        for scope in context.project.concurrency.owners.values() {
            for branch in &scope.branches {
                table.include_summary(&branch.behavior);
            }
        }
        let standard_actions = context
            .project
            .effects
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
        for (item, hir_item) in context.project.hir.items.iter() {
            if !matches!(hir_item, HirItem::TopLevelLet(_)) {
                continue;
            }
            if let Some(summary) = context.project.effects.item_effects.get(&item) {
                table.include_summary(summary);
            }
        }
        context.action_mediation = Some(table);
        PassResult::unchanged()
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
