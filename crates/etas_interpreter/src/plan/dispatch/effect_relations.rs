//! Directional selector compatibility is a finite compiler result. Rows with
//! the same admitted targets share their storage; execution performs ID lookups.
use super::IntrinsicDispatchTable;
use crate::control::GenericBindings;
use etas_effects::{Effect, EffectRow, EffectSummary};
use etas_frontend::{CheckedExecutionBindings, CheckedProject, ExecutionLoweringInputs};
use etas_hir::HirItemId;
use etas_types::{Assignable, EffectArgRef, EffectRowRef, Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct SelectorRelations {
    ids: Box<[TypeId]>,
    rows: Box<[u32]>,
    admitted: Vec<Box<[TypeId]>>,
}

fn effect_types(effect: &Effect, types: &mut BTreeSet<TypeId>) {
    match effect {
        Effect::Error(ty) => {
            types.insert(*ty);
        }
        Effect::Applied { args, .. } => types.extend(args),
        Effect::AppliedAction(action) => {
            types.extend(action.args.iter().filter_map(|arg| match arg {
                EffectArgRef::Type(ty) => Some(*ty),
                _ => None,
            }))
        }
        _ => {}
    }
}

fn row_types(row: &EffectRowRef, types: &mut BTreeSet<TypeId>) {
    types.extend(
        row.effects
            .iter()
            .flat_map(|effect| &effect.args)
            .filter_map(|arg| match arg {
                EffectArgRef::Type(ty) => Some(*ty),
                _ => None,
            }),
    );
}

fn summary_rows(summary: &EffectSummary) -> [&EffectRow; 3] {
    [
        &summary.escaping_effects,
        &summary.requested_actions,
        &summary.default_actions,
    ]
}

fn bindings(environment: CheckedExecutionBindings) -> GenericBindings {
    GenericBindings {
        types: environment.types.into_iter().collect(),
        parameters: environment.parameters.into_iter().collect(),
        rows: environment.rows.into_iter().collect(),
    }
}

fn instantiated_types(
    effect: &Effect,
    environment: &GenericBindings,
    operands: &crate::plan::type_operands::TypeOperands,
    types: &mut BTreeSet<TypeId>,
) -> Result<(), String> {
    let mut raw = BTreeSet::new();
    effect_types(effect, &mut raw);
    types.extend(&raw);
    let mut instance = operands.instantiate(environment);
    for ty in raw {
        // An abstract callable/interface is retained as a dictionary template.
        // Its concrete invocations are enumerated by the compiler's closure.
        types.insert(instance.substitute(ty)?);
    }
    for row in environment.rows.values() {
        row_types(row, types);
    }
    Ok(())
}

impl SelectorRelations {
    pub(super) fn lower(
        project: &CheckedProject,
        facts: &etas_effects::EffectFacts,
        summaries: &HashMap<HirItemId, EffectSummary>,
        operands: &crate::plan::type_operands::TypeOperands,
        inputs: &ExecutionLoweringInputs,
    ) -> Result<Self, String> {
        let mut types = BTreeSet::new();
        for row in operands.effect_rows() {
            row_types(row, &mut types);
        }
        for instance in project.checked_callable_instances() {
            for argument in instance.arguments {
                match argument {
                    etas_types::CallableGenericArg::Type(ty) => {
                        types.insert(ty);
                    }
                    etas_types::CallableGenericArg::EffectRow(row) => row_types(&row, &mut types),
                }
            }
            types.extend(instance.owner_bindings.iter().map(|(_, ty)| *ty));
        }
        for (&owner, summary) in summaries {
            for row in summary_rows(summary) {
                for effect in row.effects.iter() {
                    effect_types(effect, &mut types);
                    for environment in inputs.owner_bindings(owner) {
                        instantiated_types(effect, &bindings(environment), operands, &mut types)?;
                    }
                }
            }
        }
        for (&expr, action) in &facts.performed_actions {
            effect_types(&action.invocation, &mut types);
            for environment in inputs.at(expr)? {
                let mut environment = bindings(environment);
                if let Some(inference) = project.types.agent_inferences.get(&expr) {
                    let signature = &project.types.action_signatures[&inference.action_symbol];
                    let [context, output] = signature.generic_params.as_slice() else {
                        unreachable!("checked inference parameters");
                    };
                    environment.types.insert(
                        context.name.clone(),
                        project.types.agent_methods[&inference.method].context_type,
                    );
                    environment
                        .types
                        .insert(output.name.clone(), inference.output);
                }
                instantiated_types(&action.invocation, &environment, operands, &mut types)?;
            }
        }
        for (&arm, effect) in &facts.handler_action_effects {
            effect_types(effect, &mut types);
            let mut owner = project.hir.index().handler_arm_owner.get(&arm).copied();
            while let Some(current) = owner {
                match current {
                    etas_hir::HirOwner::Expr(expr) => {
                        for environment in inputs.at(expr)? {
                            instantiated_types(
                                effect,
                                &bindings(environment),
                                operands,
                                &mut types,
                            )?;
                        }
                        break;
                    }
                    etas_hir::HirOwner::Block(block) => {
                        owner = project.hir.index().block_owner.get(&block).copied()
                    }
                    etas_hir::HirOwner::Body(body) => {
                        owner = project.hir.index().body_owner.get(&body).copied()
                    }
                    _ => break,
                }
            }
        }
        for fact in facts.std_action_calls.values() {
            effect_types(&fact.invocation, &mut types);
        }
        for fact in facts.handler_values.values() {
            for row in [&fact.handled, &fact.produced] {
                for effect in row.effects.iter() {
                    effect_types(effect, &mut types);
                }
            }
        }
        let ids = types.into_iter().collect::<Box<[_]>>();
        let relation = etas_types::TypeRelation::new(&project.type_store);
        let mut rows = Vec::with_capacity(ids.len());
        let mut admitted = Vec::new();
        let mut row_ids = HashMap::new();
        for &from in &ids {
            let targets = ids
                .iter()
                .copied()
                .filter(|&to| {
                    from != to
                        && outer_candidate(&project.type_store, from, to)
                        && relation.assignable(from, to).is_ok()
                })
                .collect::<Box<[_]>>();
            let next = admitted.len() as u32;
            let id = *row_ids.entry(targets.clone()).or_insert_with(|| {
                admitted.push(targets);
                next
            });
            rows.push(id);
        }
        Ok(Self {
            ids,
            rows: rows.into_boxed_slice(),
            admitted,
        })
    }

    fn covers(&self, from: TypeId, to: TypeId) -> bool {
        if from == to {
            return true;
        }
        let row = self
            .ids
            .binary_search(&from)
            .expect("lowered selector relation source");
        self.ids
            .binary_search(&to)
            .expect("lowered selector relation target");
        self.admitted[self.rows[row] as usize]
            .binary_search(&to)
            .is_ok()
    }
}

// Only reject structurally impossible pairs here; the compiler's relation is
// authoritative for every remaining candidate, including variables and erasure.
fn outer_candidate(store: &etas_types::TypeStore, from: TypeId, to: TypeId) -> bool {
    let (Some(from), Some(to)) = (store.get(from), store.get(to)) else {
        return false;
    };
    if std::mem::discriminant(from) == std::mem::discriminant(to) {
        return true;
    }
    matches!(
        (from, to),
        (Type::Var(_), _)
            | (_, Type::Var(_))
            | (Type::Primitive(etas_types::PrimitiveType::Never), _)
            | (Type::IntegerLiteral { .. }, Type::Primitive(_))
            | (Type::Primitive(_), Type::IntegerLiteral { .. })
            | (Type::Applied { .. }, Type::Nominal(_))
    ) || matches!(to, Type::Named(name) if matches!(name.name.as_str(), "Index" | "LengthInput" | "EmptinessInput"))
}

impl etas_effects::EffectTypeRelation for IntrinsicDispatchTable {
    fn effect_type_assignable(&self, from: TypeId, to: TypeId) -> bool {
        self.program.selector_relations.covers(from, to)
    }
}

impl IntrinsicDispatchTable {
    pub(crate) fn effect_registry(&self) -> &etas_effects::EffectRegistry {
        &self.program.effect_registry
    }
    pub(crate) fn effect_coverage(&self) -> etas_effects::EffectCoverage<'_, Self> {
        etas_effects::EffectCoverage {
            registry: &self.program.effect_registry,
            types: self,
        }
    }
}
