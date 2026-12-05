//! Invocation routing for runtime-provided default handlers.
//! Permissions, requests and budgets are checked at the Host boundary.
use etas_effects::{ActionRef, CONSOLE_TAG, ERROR_TAG, Effect, EffectFacts};
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, ResolveResult};
use etas_std::CompilerActionRole;
use etas_types::{EffectArgRef, PrimitiveType, Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct HostActions {
    defaults: HashMap<ActionRef, Option<(Box<str>, Box<str>)>>,
    compiler: HashMap<CompilerActionRole, ActionRef>,
    model_text: Option<ActionRef>,
    console_sites: HashSet<HirExprId>,
    default_rows: HashMap<HirExprId, etas_types::EffectRowRef>,
    console_strings: Vec<TypeId>,
    console_units: Vec<TypeId>,
}

impl HostActions {
    pub(super) fn lower(project: &CheckedProject, effects: &EffectFacts) -> Self {
        let registry = &project.effect_registry;
        let mut defaults = HashMap::new();
        for signature in registry.action_signatures() {
            let action = ActionRef {
                tag: signature.owner,
                action: signature.id,
            };
            // A carried or local declaration can share a numeric ID. Resolve
            // the same canonical (tag, action) pair as the source request.
            let Some(signature) = registry
                .action_signature(&action)
                .filter(|s| s.has_default_handler)
            else {
                continue;
            };
            let source = registry.tag_name(action.tag).and_then(|tag| {
                let owner = tag.rsplit('.').next()?;
                let name = signature.name.as_str();
                let canonical = registry.standard_action(action.action).is_some()
                    || registry
                        .action_by_name(&format!("std.effects.{owner}.{name}"))
                        .as_ref()
                        == Some(&action);
                (project.hir.source_standard_types && canonical)
                    .then(|| (owner.into(), name.into()))
            });
            defaults.insert(action, source);
        }
        let compiler = [
            CompilerActionRole::AgentInference,
            CompilerActionRole::AgentStep,
            CompilerActionRole::TaskAwait,
            CompilerActionRole::TaskYield,
        ]
        .into_iter()
        .filter_map(|role| {
            let signature = registry.compiler_action(&project.std_registry, role)?;
            (project.hir.source_standard_types && signature.has_default_handler).then_some((
                role,
                ActionRef {
                    tag: signature.owner,
                    action: signature.id,
                },
            ))
        })
        .collect();
        let io_error = crate::eval::resolve_std_type(project, &["std", "io", "IOError"]);
        let console_sites = effects.performed_actions.iter().filter_map(|(&expr, fact)| {
            let Effect::Action(action) = &fact.invocation else { return None };
            if action.tag != CONSOLE_TAG { return None }
            let HirExpr::Perform { action, .. } = project.hir.exprs.get(expr)? else { return None };
            let ResolveResult::Resolved(symbol) = action.action_symbol else { return None };
            let row = project.types.action_signatures.get(&symbol)?.default_handler_effects.as_ref()?;
            let [effect] = row.effects.as_slice() else { return None };
            (row.tail.is_none() && registry.tag_by_name(&effect.name) == Some(ERROR_TAG)
                && matches!(effect.args.as_slice(), [EffectArgRef::Type(ty)] if Some(*ty) == io_error)).then_some(expr)
        }).collect();
        let mut console_strings = Vec::new();
        let mut console_units = Vec::new();
        for (ty, value) in project.type_store.iter() {
            match value {
                Type::Primitive(PrimitiveType::String) => console_strings.push(ty),
                Type::Primitive(PrimitiveType::Unit) => console_units.push(ty),
                _ => {}
            }
        }
        let default_rows = project
            .hir
            .exprs
            .iter()
            .filter_map(|(expr, node)| {
                let HirExpr::Perform { action, .. } = node else {
                    return None;
                };
                let ResolveResult::Resolved(symbol) = action.action_symbol else {
                    return None;
                };
                Some((
                    expr,
                    project
                        .types
                        .action_signatures
                        .get(&symbol)?
                        .default_handler_effects
                        .clone()?,
                ))
            })
            .collect();
        Self {
            default_rows,
            defaults,
            compiler,
            model_text: registry.action_by_name(super::super::checked_action::MODEL_TEXT_ACTION),
            console_sites,
            console_strings,
            console_units,
        }
    }

    pub(crate) fn source(&self, action: &ActionRef) -> Option<(&str, &str)> {
        let (owner, name) = self.defaults.get(action)?.as_ref()?;
        Some((owner, name))
    }

    pub(crate) fn has_default(&self, action: &ActionRef) -> bool {
        self.defaults.contains_key(action)
    }

    pub(crate) fn compiler(&self, role: CompilerActionRole) -> Option<&ActionRef> {
        self.compiler.get(&role)
    }

    pub(crate) fn model_text(&self) -> Option<&ActionRef> {
        self.model_text.as_ref()
    }

    pub(crate) fn default_row(&self, site: HirExprId) -> Option<&etas_types::EffectRowRef> {
        self.default_rows.get(&site)
    }

    pub(crate) fn console_site(&self, expr: HirExprId) -> bool {
        self.console_sites.contains(&expr)
    }

    pub(crate) fn console_abi(&self, write: bool, parameters: &[TypeId], output: TypeId) -> bool {
        if write {
            matches!(parameters, [parameter] if self.console_strings.contains(parameter))
                && self.console_units.contains(&output)
        } else {
            parameters.is_empty() && self.console_strings.contains(&output)
        }
    }
}
