use crate::plan::ActionMediationTable;
use etas_code::residual::identity::ResidualObligationRef;
use etas_effects::{EffectRow, InterpreterSupport};
use etas_frontend::{CheckedCallableRoot as Root, CheckedProject};
use etas_hir::HirItemId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct CallableChecks {
    pub owner: HirItemId,
    support: Option<usize>,
    actions: usize,
    escaping: usize,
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

#[derive(Debug, Default, Serialize, Deserialize)]
pub(in crate::plan) struct CallableContracts {
    roots: BTreeMap<Root, CallableChecks>,
    missing_summaries: BTreeSet<Root>,
    invalid_roots: BTreeMap<Root, String>,
    residual: BTreeMap<Root, Box<[ResidualObligationRef]>>,
    approval_targets:
        BTreeMap<HirItemId, Result<Option<etas_code::descriptor::EffectTargetInfo>, String>>,
    support: Vec<InterpreterSupport>,
    actions: Vec<ActionMediationTable>,
    escaping: Vec<EffectRow>,
}

impl CallableContracts {
    pub(in crate::plan) fn roots(&self) -> impl Iterator<Item = Root> + '_ {
        self.roots.keys().copied()
    }

    pub(in crate::plan) fn checks(&self, root: Root) -> Result<CallableChecks, String> {
        self.roots.get(&root).copied().ok_or_else(|| {
            use etas_frontend::CheckedReachabilityError as E;
            if let Some(reason) = self.invalid_roots.get(&root) {
                return reason.clone();
            }
            match root {
                Root::Item(id) if self.missing_summaries.contains(&root) => E::MissingAnalysis(id),
                Root::Item(id) => E::InvalidEntry(id),
                Root::Lambda(id) if self.missing_summaries.contains(&root) => {
                    E::MissingLambdaAnalysis(id)
                }
                Root::Lambda(id) => E::InvalidLambda(id),
                Root::StdReference(id) => E::InvalidStdReference(id),
                Root::ParameterDefault(id) => E::InvalidParameterDefault(id),
            }
            .to_string()
        })
    }
    pub(in crate::plan) fn residual(&self, root: Root) -> &[ResidualObligationRef] {
        self.residual.get(&root).map_or(&[], AsRef::as_ref)
    }
    pub(in crate::plan) fn residual_owner_approval(
        &self,
        owner: HirItemId,
    ) -> Result<Option<&etas_code::descriptor::EffectTargetInfo>, String> {
        self.approval_targets
            .get(&owner)
            .ok_or("residual owner has no checked action footprint")?
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }

    pub(in crate::plan) fn support(
        &self,
        checks: CallableChecks,
    ) -> Result<&InterpreterSupport, &'static str> {
        checks
            .support
            .and_then(|i| self.support.get(i))
            .ok_or("selected callable has missing or inconsistent interpreter-support facts")
    }
    pub(in crate::plan) fn mediation(
        &self,
        checks: CallableChecks,
    ) -> Result<&ActionMediationTable, &'static str> {
        self.actions
            .get(checks.actions)
            .ok_or("missing lowered action mediation contract")
    }
    pub(in crate::plan) fn escaping(&self, root: Root) -> Result<&EffectRow, String> {
        self.escaping
            .get(self.checks(root)?.escaping)
            .ok_or_else(|| "missing lowered escaping effect row".into())
    }
    pub(super) fn lower(
        project: &CheckedProject,
        facts: &etas_effects::EffectFacts,
        summaries: &HashMap<HirItemId, etas_effects::EffectSummary>,
    ) -> Self {
        let mut table = Self::default();
        let mut escape_index = HashMap::new();
        let mut action_index = HashMap::new();
        let common = ActionMediationTable::program_actions(project, facts, summaries);
        for item in project.types.item_signatures.keys() {
            let root = Root::Item(*item);
            if !summaries.contains_key(item) && project.checked_callable_owner(root).is_ok() {
                table.missing_summaries.insert(root);
            }
        }
        for (expr, data) in project.hir.exprs.iter() {
            if matches!(data, etas_hir::HirExpr::Lambda { .. })
                && !facts.latent_effects.contains_key(&expr)
            {
                table.missing_summaries.insert(Root::Lambda(expr));
            }
        }
        let roots = summaries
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
        for root in roots.chain(
            project
                .hir
                .parameter_defaults
                .keys()
                .copied()
                .map(Root::ParameterDefault),
        ) {
            let summary = match project.checked_callable_effects(root) {
                Ok(summary) => summary,
                Err(error) => {
                    table.invalid_roots.insert(root, error.to_string());
                    continue;
                }
            };
            let Ok(owner) = project.checked_callable_owner(root) else {
                continue;
            };
            let escaping = *escape_index
                .entry(&summary.escaping_effects)
                .or_insert_with(|| {
                    table.escaping.push(summary.escaping_effects.clone());
                    table.escaping.len() - 1
                });
            let support = if matches!(root, Root::Item(item) if facts.interpreter_support.items.get(&item)!=Some(&summary.support))
            {
                None
            } else {
                Some(
                    table
                        .support
                        .iter()
                        .position(|s| *s == summary.support)
                        .unwrap_or_else(|| {
                            table.support.push(summary.support.clone());
                            table.support.len() - 1
                        }),
                )
            };
            let mut local = ActionMediationTable::default();
            local.include_summary(summary);
            let actions = *action_index.entry(local.clone()).or_insert_with(|| {
                local
                    .default_actions
                    .extend(common.default_actions.iter().cloned());
                local
                    .requested_actions
                    .extend(common.requested_actions.iter().cloned());
                table.actions.push(local);
                table.actions.len() - 1
            });
            if !summary.residual_checks.is_empty() {
                table
                    .residual
                    .insert(root, summary.residual_checks.iter().cloned().collect());
            }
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
            table.roots.insert(
                root,
                CallableChecks {
                    owner,
                    escaping,
                    support,
                    actions,
                    pure,
                    requires_residual: !summary.residual_checks.is_empty(),
                    non_suspending: project
                        .checked_callable_suspension(root)
                        .is_ok_and(|s| s.proven_non_suspending()),
                },
            );
        }
        let plans = project.residual_plans();
        for item in plans.items() {
            let Some(summary) = summaries.get(&item) else {
                continue;
            };
            let approval = summary
                .requested_actions
                .effects
                .iter()
                .chain(summary.default_actions.effects.iter())
                .filter(|effect| {
                    effect.is_action()
                        && crate::control::residual::is_standard_approval(
                            &project.effect_registry,
                            effect,
                        )
                })
                .try_fold(None, |_, effect| {
                    plans
                        .canonical_action(project, item, effect)
                        .map(|label| Some(label.target))
                        .map_err(|e| format!("approval action identity: {e:?}"))
                });
            table.approval_targets.insert(item, approval);
        }
        table
    }
}
