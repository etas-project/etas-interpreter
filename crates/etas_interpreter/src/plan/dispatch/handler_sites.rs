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
    actions: HashMap<HirHandlerArmId, ArmSite>,
    captures: HashMap<HirExprId, Capture>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Literal {
    pub(crate) arms: Vec<(HirHandlerArmId, Option<SymbolId>)>,
    pub(crate) handled: EffectRow,
    pub(crate) produced: EffectRow,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Application {
    pub(crate) handler: HirExprId,
    pub(crate) handled: EffectRow,
    pub(crate) produced: EffectRow,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Capture {
    pub(crate) result_type: etas_types::TypeId,
    pub(crate) conversions: Vec<etas_effects::ErrorConversionFact>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ArmSite {
    effect: Effect,
    request: Option<Box<HandlerRequestLayout>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HandlerRequestLayout {
    pub parameters: Box<[TypeId]>,
    pub output: TypeId,
    pub allowed: Box<[TypeId]>,
    pub names: Box<[(String, TypeId, bool)]>,
    pub rows: Box<[String]>,
    pub ignores_abi: bool,
}

impl HandlerRequestLayout {
    pub(crate) fn generic(&self) -> bool {
        !self.names.is_empty()
    }

    fn lower(project: &CheckedProject, id: HirHandlerArmId) -> Option<Box<Self>> {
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
        let rows = signature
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
            allowed: allowed.into_boxed_slice(),
            names,
            rows,
            ignores_abi,
        }))
    }
}

impl HandlerSites {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let literals = project
            .effects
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
                            let binding = project.types.continuation_bindings.get(symbol)?;
                            if binding.arm != id
                                || binding.symbol != *symbol
                                || binding.owner_scope != arm.scope
                            {
                                return None;
                            }
                            Some(*symbol)
                        } else {
                            None
                        };
                        Some((id, continuation))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((
                    expr,
                    Literal {
                        arms,
                        handled: fact.handled.clone(),
                        produced: fact.produced.clone(),
                    },
                ))
            })
            .collect();
        let applications = project
            .effects
            .handle_applications
            .iter()
            .map(|(&expr, application)| {
                let etas_effects::HandlerValueRef::Expr { expr: handler } = application.handler;
                (
                    expr,
                    Application {
                        handler,
                        handled: application.handled.clone(),
                        produced: application.produced.clone(),
                    },
                )
            })
            .collect();
        let captures = project
            .effects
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
        Self {
            literals,
            applications,
            captures,
            actions: project
                .effects
                .handler_action_effects
                .iter()
                .map(|(&id, effect)| {
                    (
                        id,
                        ArmSite {
                            effect: effect.clone(),
                            request: HandlerRequestLayout::lower(project, id),
                        },
                    )
                })
                .collect(),
        }
    }
}

impl IntrinsicDispatchTable {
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
            .map(|site| &site.effect)
    }
    pub(crate) fn handler_request(&self, arm: HirHandlerArmId) -> Option<&HandlerRequestLayout> {
        self.program
            .handlers_by_site
            .actions
            .get(&arm)?
            .request
            .as_deref()
    }
    pub(crate) fn try_capture(&self, expr: HirExprId) -> Option<&Capture> {
        self.program.handlers_by_site.captures.get(&expr)
    }
}
