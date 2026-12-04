//! Callable declaration operands required by defaults, tools and saved values.
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirItemId, ResolveResult, SymbolId};
use etas_types::{
    CallableGenericParam, CallableSignature, ItemSignature, ParameterDefaultRef,
    ParameterInterface, SymbolTypeFact, TypeId,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, ops::Range};

use super::argument_slots::ArgumentSlots;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Declarations {
    defaults: HashMap<HirExprId, CallInterface>,
    tools: HashMap<SymbolId, ToolInterface>,
    entries: Vec<(HirItemId, Range<usize>)>,
    parameters: Vec<TypeId>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CallInterface {
    pub generics: Vec<CallableGenericParam>,
    pub params: Vec<TypeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ToolInterface {
    pub params: Vec<TypeId>,
    pub output: TypeId,
}

impl Declarations {
    pub(super) fn lower<'a>(
        project: &'a CheckedProject,
        slots: &HashMap<HirExprId, ArgumentSlots>,
    ) -> Self {
        let mut references = HashMap::new();
        let mut tools = HashMap::new();
        let mut entries = Vec::new();
        let mut parameters = Vec::new();
        let mut add = |generics: &'a Vec<CallableGenericParam>,
                       params: &'a Vec<TypeId>,
                       interface: Option<&'a [ParameterInterface]>| {
            for param in interface.into_iter().flatten() {
                if let Some(ParameterDefaultRef::External { reference }) = &param.default {
                    references.entry(reference).or_insert((generics, params));
                }
            }
        };
        for (symbol, fact) in &project.types.symbol_types {
            let callable = match fact {
                SymbolTypeFact::Tool { signature } => {
                    tools.insert(*symbol, ToolInterface::from(signature));
                    Some(signature)
                }
                SymbolTypeFact::Flow { signature } => Some(signature),
                SymbolTypeFact::Agent { signature } => signature.callable(),
                SymbolTypeFact::EffectAction { signature } => {
                    add(
                        &signature.generic_params,
                        &signature.params,
                        signature.parameter_interface.as_deref(),
                    );
                    None
                }
                _ => None,
            };
            if let Some(signature) = callable {
                add(
                    &signature.generic_params,
                    &signature.params,
                    signature.parameter_interface.as_deref(),
                );
            }
        }
        for signature in project.types.std_callable_signatures.values() {
            add(
                &signature.generic_params,
                &signature.params,
                signature.parameter_interface.as_deref(),
            );
        }
        let mut items: Vec<_> = project.types.item_signatures.iter().collect();
        items.sort_unstable_by_key(|(item, _)| **item);
        for (&item, signature) in items {
            if let ItemSignature::Tool(signature) = signature
                && let Some(symbol) = project.hir.items.get(item).and_then(|item| item.symbol())
            {
                tools
                    .entry(symbol)
                    .or_insert_with(|| ToolInterface::from(signature));
            }
            let signature = match signature {
                ItemSignature::Flow(signature) | ItemSignature::Tool(signature) => Some(signature),
                ItemSignature::Agent(agent) => agent.callable(),
                ItemSignature::TopLevelLet(_) => None,
            };
            if let Some(signature) = signature {
                let start = parameters.len();
                parameters.extend_from_slice(&signature.params);
                entries.push((item, start..parameters.len()));
            }
        }
        let defaults = slots
            .iter()
            .filter_map(|(&expr, slots)| {
                let reference = slots.defaults.iter().find_map(|arg| {
                    if let ParameterDefaultRef::External { reference } = &arg.source {
                        Some(reference)
                    } else {
                        None
                    }
                })?;
                let (generics, params) =
                    if let Some(HirExpr::Perform { action, .. }) = project.hir.exprs.get(expr) {
                        if let Some(selected) = project.types.action_calls.get(&expr) {
                            (
                                &selected.signature.generic_params,
                                &selected.signature.params,
                            )
                        } else {
                            let ResolveResult::Resolved(symbol) = action.action_symbol else {
                                return None;
                            };
                            let signature = project.types.action_signatures.get(&symbol)?;
                            (&signature.generic_params, &signature.params)
                        }
                    } else {
                        *references.get(reference)?
                    };
                Some((
                    expr,
                    CallInterface {
                        generics: generics.clone(),
                        params: params.clone(),
                    },
                ))
            })
            .collect();
        Self {
            defaults,
            tools,
            entries,
            parameters,
        }
    }

    pub(super) fn default_interface(&self, expr: HirExprId) -> Option<&CallInterface> {
        self.defaults.get(&expr)
    }

    pub(super) fn tool(&self, symbol: SymbolId) -> Option<&ToolInterface> {
        self.tools.get(&symbol)
    }

    pub(super) fn entry_parameters(&self, item: HirItemId) -> Option<&[TypeId]> {
        let index = self
            .entries
            .binary_search_by_key(&item, |(item, _)| *item)
            .ok()?;
        Some(&self.parameters[self.entries[index].1.clone()])
    }
}

impl From<&CallableSignature> for ToolInterface {
    fn from(signature: &CallableSignature) -> Self {
        Self {
            params: signature.params.clone(),
            output: signature.output,
        }
    }
}
