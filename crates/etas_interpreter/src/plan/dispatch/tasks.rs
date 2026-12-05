//! Coordinator decisions and worker ABIs. Effect analysis is consumed here;
//! branch traces, conflict derivations and rejected inference candidates are not
//! part of the executable scheduling data.
use super::IntrinsicDispatchTable;
use etas_frontend::{
    CheckedProject, CpuCallableOrigin, CpuFreezeContract, ResourceGuardCallablePlan,
};
use etas_hir::{HirExprId, HirItemId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Scheduling {
    Concurrent,
    Serialize,
    RuntimeGuard,
    Reject,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct TaskSite {
    pub decision: Scheduling,
    pub concurrency_limit: Option<u32>,
    pub resource_guards: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CpuEntry {
    pub eligible: bool,
    pub freeze_contract: Option<CpuFreezeContract>,
    pub origin: Option<CpuCallableOrigin>,
    pub estimated_work: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct TaskTables {
    sites: HashMap<HirExprId, TaskSite>,
    resource_callables: HashMap<HirItemId, ResourceGuardCallablePlan>,
    resource_closures: HashMap<HirExprId, ResourceGuardCallablePlan>,
    cpu_callables: HashMap<HirItemId, CpuEntry>,
    cpu_closures: HashMap<HirExprId, CpuEntry>,
}

impl TaskTables {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let sites = project
            .concurrency
            .sites
            .iter()
            .map(|(&id, site)| {
                use etas_frontend::SchedulingDecision as S;
                let decision = match site.decision {
                    S::Concurrent => Scheduling::Concurrent,
                    S::Serialize => Scheduling::Serialize,
                    S::RuntimeGuard(_) => Scheduling::RuntimeGuard,
                    S::Reject => Scheduling::Reject,
                };
                let resource_guards = matches!(decision, Scheduling::RuntimeGuard)
                    || site.branches.iter().any(|branch| {
                        branch
                            .actions
                            .iter()
                            .chain(branch.effects.effects.iter())
                            .any(|effect| match effect {
                                etas_effects::Effect::AppliedAction(action) => {
                                    action.action.tag == etas_effects::MEMORY_TAG
                                        && action.action.action != etas_effects::MEMORY_READ_ACTION
                                }
                                etas_effects::Effect::Action(action) => {
                                    action.tag == etas_effects::MEMORY_TAG
                                        && action.action != etas_effects::MEMORY_READ_ACTION
                                }
                                etas_effects::Effect::Tag(tag)
                                | etas_effects::Effect::Applied { tag, .. } => {
                                    *tag == etas_effects::MEMORY_TAG
                                }
                                _ => false,
                            })
                    });
                (
                    id,
                    TaskSite {
                        decision,
                        concurrency_limit: site.concurrency_limit,
                        resource_guards,
                    },
                )
            })
            .collect();
        let cpu = |fact: &etas_frontend::CpuParallelEligibilityFact| CpuEntry {
            eligible: fact.eligible,
            freeze_contract: fact.freeze_contract.clone(),
            origin: fact.origin.clone(),
            estimated_work: fact.estimated_work,
        };
        Self {
            sites,
            resource_callables: project.concurrency.resource_callables.clone(),
            resource_closures: project.concurrency.resource_closures.clone(),
            cpu_callables: project
                .cpu_parallel
                .callables
                .iter()
                .map(|(&id, fact)| (id, cpu(fact)))
                .collect(),
            cpu_closures: project
                .cpu_parallel
                .closures
                .iter()
                .map(|(&id, fact)| (id, cpu(fact)))
                .collect(),
        }
    }
}

impl IntrinsicDispatchTable {
    pub(crate) fn task_site(&self, expr: HirExprId) -> Option<&TaskSite> {
        self.program.tasks.sites.get(&expr)
    }
    pub(crate) fn task_callable_resources(
        &self,
        item: HirItemId,
    ) -> Option<&ResourceGuardCallablePlan> {
        self.program.tasks.resource_callables.get(&item)
    }
    pub(crate) fn task_closure_resources(
        &self,
        expr: HirExprId,
    ) -> Option<&ResourceGuardCallablePlan> {
        self.program.tasks.resource_closures.get(&expr)
    }
    pub(crate) fn cpu_callable(&self, item: HirItemId) -> Option<&CpuEntry> {
        self.program.tasks.cpu_callables.get(&item)
    }
    pub(crate) fn cpu_closure(&self, expr: HirExprId) -> Option<&CpuEntry> {
        self.program.tasks.cpu_closures.get(&expr)
    }
}
