//! Execution operands for handler values, applications, and error captures.
use super::IntrinsicDispatchTable;
use etas_effects::{Effect, EffectRow};
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirHandlerArmId, HirPat, ResolveResult, SymbolId};
use etas_types::{CallableGenericParamKind, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct HandlerSites {
    literals: HashMap<HirExprId, Literal>,
    applications: HashMap<HirExprId, Application>,
    compatible_literals: Vec<Box<[HirExprId]>>,
    actions: HashMap<HirHandlerArmId, ArmSite>,
    captures: HashMap<HirExprId, Capture>,
    continuations: HashMap<SymbolId, ContinuationLayout>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Literal {
    pub(crate) arms: Vec<(HirHandlerArmId, Option<SymbolId>)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Application {
    pub(crate) handler: HirExprId,
    contract: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Capture {
    pub(crate) result_type: etas_types::TypeId,
    pub(crate) conversions: Vec<etas_effects::ErrorConversionFact>,
}

/// Checked binder operands used both to allocate a continuation and to relocate its frame.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct ContinuationLayout {
    pub(crate) arm: HirHandlerArmId,
    pub(crate) owner_scope: etas_hir::ScopeId,
    pub(crate) value_type: TypeId,
    pub(crate) action_output: TypeId,
}

#[derive(Debug, Serialize, Deserialize)]
struct ArmSite {
    effect: Option<Effect>,
    pattern: Option<HandlerPattern>,
    request: Option<Box<HandlerRequestLayout>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HandlerPattern {
    pub(crate) action_symbol: SymbolId,
    pub(crate) selectors: Vec<etas_types::EffectArgRef>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HandlerRequestLayout {
    pub parameters: Box<[TypeId]>,
    pub output: TypeId,
    pub names: Box<[(String, TypeId, bool)]>,
    pub bindings: crate::plan::type_operands::RequestBindings,
    pub ignores_abi: bool,
}

impl HandlerRequestLayout {
    pub(crate) fn generic(&self) -> bool {
        !self.names.is_empty()
    }

    fn lower(
        project: &CheckedProject,
        id: HirHandlerArmId,
        operands: &crate::plan::type_operands::TypeOperands,
    ) -> Option<Box<Self>> {
        let arm = project.hir.handler_arms.get(id)?;
        let request = project.types.handler_actions.get(&id)?;
        let signature = project
            .types
            .action_signatures
            .get(&request.action_symbol)?;
        let mut allowed: Vec<_> = signature
            .generic_params
            .iter()
            .filter(|param| param.kind == CallableGenericParamKind::Type)
            .map(|param| param.subject)
            .collect();
        if let Some(deferred) = project.types.deferred_handler_instantiations.get(&id) {
            allowed.extend(
                deferred
                    .parameters
                    .iter()
                    .filter(|p| p.parametric)
                    .map(|p| p.rigid),
            );
        }
        allowed.sort_unstable();
        allowed.dedup();
        let names = signature
            .generic_params
            .iter()
            .map(|param| {
                (
                    param.name.clone(),
                    param.subject,
                    !crate::control::GenericBindings::is_checked_parameter(project, param.subject),
                )
            })
            .collect();
        let rows: Vec<_> = signature
            .generic_params
            .iter()
            .filter(|param| param.kind == CallableGenericParamKind::Effect)
            .map(|param| param.name.clone())
            .collect();
        let ignores_abi = project
            .hir
            .handler_ignores_request_abi(arm, || Ok::<_, std::convert::Infallible>(()))
            .unwrap();
        Some(Box::new(Self {
            parameters: request.params.clone().into_boxed_slice(),
            output: request.output,
            bindings: crate::plan::type_operands::RequestBindings::lower(
                request.params.iter().copied().chain([request.output]),
                &allowed,
                &rows,
                operands,
            ),
            names,
            ignores_abi,
        }))
    }
}

impl HandlerSites {
    pub(super) fn lower(
        project: &CheckedProject,
        facts: &etas_effects::EffectFacts,
        operands: &crate::plan::type_operands::TypeOperands,
    ) -> Self {
        let continuations: HashMap<_, _> = project
            .types
            .continuation_bindings
            .iter()
            .filter_map(|(&symbol, binding)| {
                let arm = project.hir.handler_arms.get(binding.arm)?;
                let HirPat::Binding { symbol: binder, .. } =
                    project.hir.pats.get(arm.continuation?)?
                else {
                    return None;
                };
                let etas_types::SymbolTypeFact::Local { ty, .. } =
                    project.types.symbol_types.get(&symbol)?
                else {
                    return None;
                };
                (symbol == *binder && binding.symbol == symbol && binding.owner_scope == arm.scope)
                    .then_some((
                        symbol,
                        ContinuationLayout {
                            arm: binding.arm,
                            owner_scope: arm.scope,
                            value_type: *ty,
                            action_output: binding.action_output,
                        },
                    ))
            })
            .collect();
        let literals: HashMap<_, _> = facts
            .handler_values
            .iter()
            .filter_map(|(&expr, fact)| {
                let HirExpr::Handler { handlers, .. } = project.hir.exprs.get(expr)? else {
                    return None;
                };
                if handlers.len() != fact.arms.len() {
                    return None;
                }
                let arms = handlers
                    .iter()
                    .zip(&fact.arms)
                    .map(|(&id, fact)| {
                        let arm = project.hir.handler_arms.get(id)?;
                        let symbol = match arm.action.action_symbol {
                            ResolveResult::Resolved(symbol) => Some(symbol),
                            _ => None,
                        };
                        if symbol != fact.action.action_symbol
                            || arm.action.action != fact.action.action
                            || !arm
                                .action
                                .effect
                                .path
                                .segments
                                .iter()
                                .map(|s| &s.name)
                                .eq(&fact.action.effect_segments)
                            || project.hir.blocks.get(arm.body).is_none()
                            || !project.types.handler_actions.contains_key(&id)
                        {
                            return None;
                        }
                        let continuation = if let Some(pattern) = arm.continuation {
                            let HirPat::Binding { symbol, .. } = project.hir.pats.get(pattern)?
                            else {
                                return None;
                            };
                            if continuations.get(symbol)?.arm != id {
                                return None;
                            }
                            Some(*symbol)
                        } else {
                            None
                        };
                        Some((id, continuation))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((expr, Literal { arms }))
            })
            .collect();
        // Each distinct checked row pair is compared only during lowering.
        // Application sites share the resulting finite literal-ID set.
        let mut literal_contracts: HashMap<_, Vec<HirExprId>> = HashMap::new();
        for (&expr, fact) in &facts.handler_values {
            if literals.contains_key(&expr) {
                literal_contracts
                    .entry((&fact.handled, &fact.produced))
                    .or_default()
                    .push(expr);
            }
        }
        let coverage = etas_effects::EffectCoverage {
            registry: &project.effect_registry,
            types: project.type_store.as_ref(),
        };
        let mut contracts = HashMap::new();
        let mut compatible_literals = Vec::new();
        let applications = facts
            .handle_applications
            .iter()
            .map(|(&expr, application)| {
                let etas_effects::HandlerValueRef::Expr { expr: handler } = application.handler;
                let contract = *contracts
                    .entry((&application.handled, &application.produced))
                    .or_insert_with(|| {
                        let mut accepted = Vec::new();
                        for (&(handled, produced), ids) in &literal_contracts {
                            if handler_rows_compatible(&coverage, &application.handled, handled)
                                && coverage.row_covers(&application.produced, produced)
                            {
                                accepted.extend_from_slice(ids);
                            }
                        }
                        accepted.sort_unstable();
                        let id = compatible_literals.len() as u32;
                        compatible_literals.push(accepted.into_boxed_slice());
                        id
                    });
                (expr, Application { handler, contract })
            })
            .collect();
        let captures = facts
            .try_captures
            .iter()
            .map(|(&expr, capture)| {
                (
                    expr,
                    Capture {
                        result_type: capture.result_type,
                        conversions: capture.conversions.clone(),
                    },
                )
            })
            .collect();
        let mut actions: HashMap<_, _> = facts
            .handler_action_effects
            .iter()
            .map(|(&id, effect)| {
                (
                    id,
                    ArmSite {
                        effect: Some(effect.clone()),
                        request: HandlerRequestLayout::lower(project, id, operands),
                        pattern: None,
                    },
                )
            })
            .collect();
        for (&id, pattern) in &project.types.handler_actions {
            actions
                .entry(id)
                .or_insert(ArmSite {
                    effect: None,
                    request: None,
                    pattern: None,
                })
                .pattern = Some(HandlerPattern {
                action_symbol: pattern.action_symbol,
                selectors: pattern.selectors.clone(),
            });
        }
        Self {
            literals,
            applications,
            compatible_literals,
            captures,
            continuations,
            actions,
        }
    }
}

impl IntrinsicDispatchTable {
    pub(crate) fn handler_literal_matches(
        &self,
        literal: HirExprId,
        application: &Application,
    ) -> bool {
        self.program.handlers_by_site.compatible_literals[application.contract as usize]
            .binary_search(&literal)
            .is_ok()
    }
    pub(crate) fn handler_literal(&self, expr: HirExprId) -> Option<&Literal> {
        self.program.handlers_by_site.literals.get(&expr)
    }
    pub(crate) fn handler_application(&self, expr: HirExprId) -> Option<&Application> {
        self.program.handlers_by_site.applications.get(&expr)
    }
    pub(crate) fn handler_action(&self, arm: HirHandlerArmId) -> Option<&Effect> {
        self.program
            .handlers_by_site
            .actions
            .get(&arm)
            .and_then(|site| site.effect.as_ref())
    }
    pub(crate) fn handler_pattern(&self, arm: HirHandlerArmId) -> Option<&HandlerPattern> {
        self.program
            .handlers_by_site
            .actions
            .get(&arm)?
            .pattern
            .as_ref()
    }
    pub(crate) fn handler_request(&self, arm: HirHandlerArmId) -> Option<&HandlerRequestLayout> {
        self.program
            .handlers_by_site
            .actions
            .get(&arm)?
            .request
            .as_deref()
    }
    pub(crate) fn continuation_layout(&self, binder: SymbolId) -> Option<ContinuationLayout> {
        self.program
            .handlers_by_site
            .continuations
            .get(&binder)
            .copied()
    }
    pub(crate) fn try_capture(&self, expr: HirExprId) -> Option<&Capture> {
        self.program.handlers_by_site.captures.get(&expr)
    }
}

fn handler_rows_compatible(
    coverage: &etas_effects::EffectCoverage<'_>,
    application: &EffectRow,
    value: &EffectRow,
) -> bool {
    if application.effects.is_empty() {
        return value.effects.is_empty();
    }
    !value.effects.is_empty()
        && (coverage.row_covers(application, value) || coverage.row_covers(value, application))
}
