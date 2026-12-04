//! Callable declaration operands required by defaults, tools and saved values.
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirItemId, ResolveResult, SymbolId};
use etas_types::{
    CallableGenericParam, CallableGenericParamKind, CallableSignature, ItemSignature,
    ParameterDefaultRef, ParameterInterface, SymbolTypeFact, TypeId,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, ops::Range};

use super::argument_slots::ArgumentSlots;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Declarations {
    defaults: HashMap<HirExprId, CallInterface>,
    tools: HashMap<SymbolId, ToolInterface>,
    entries: Vec<(HirItemId, EntryLayout)>,
    parameters: Vec<TypeId>,
    generics: Vec<GenericParameter>,
}

#[derive(Debug, Serialize, Deserialize)]
struct EntryLayout {
    params: Range<u32>,
    output: TypeId,
    generics: Range<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GenericParameter {
    pub name: String,
    pub kind: CallableGenericParamKind,
    pub subject: TypeId,
}

impl From<&CallableGenericParam> for GenericParameter {
    fn from(parameter: &CallableGenericParam) -> Self {
        Self {
            name: parameter.name.clone(),
            kind: parameter.kind,
            subject: parameter.subject,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct EntryAbi<'a> {
    pub params: &'a [TypeId],
    pub output: TypeId,
    pub generic_params: &'a [GenericParameter],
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
        let mut generics = Vec::new();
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
                let start = parameters.len() as u32;
                parameters.extend_from_slice(&signature.params);
                let generic_start = generics.len() as u32;
                generics.extend(signature.generic_params.iter().map(GenericParameter::from));
                entries.push((
                    item,
                    EntryLayout {
                        params: start..parameters.len() as u32,
                        output: signature.output,
                        generics: generic_start..generics.len() as u32,
                    },
                ));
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
            generics,
        }
    }

    pub(super) fn default_interface(&self, expr: HirExprId) -> Option<&CallInterface> {
        self.defaults.get(&expr)
    }

    pub(super) fn tool(&self, symbol: SymbolId) -> Option<&ToolInterface> {
        self.tools.get(&symbol)
    }

    pub(super) fn entry_parameters(&self, item: HirItemId) -> Option<&[TypeId]> {
        self.entry(item).map(|entry| entry.params)
    }

    pub(super) fn entry(&self, item: HirItemId) -> Option<EntryAbi<'_>> {
        let index = self
            .entries
            .binary_search_by_key(&item, |(item, _)| *item)
            .ok()?;
        let layout = &self.entries[index].1;
        Some(EntryAbi {
            params: &self.parameters[layout.params.start as usize..layout.params.end as usize],
            output: layout.output,
            generic_params: &self.generics
                [layout.generics.start as usize..layout.generics.end as usize],
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn saved_entry_abi_survives_releasing_compiler_owners() {
        let checked = crate::testing::project::checked_project(
            "module app.main;
             flow apply<T, effect E>(value: T, callback: (T) -> T ![E]) -> T ![E] {
                 return callback(value);
             }
             flow main() -> i32 { return apply(43, (value: i32) => value); }",
        );
        let item = checked
            .hir
            .items
            .iter()
            .find_map(|(item, value)| {
                matches!(value, etas_hir::HirItem::Flow(flow)
                if checked.symbols.get(flow.symbol).is_some_and(|symbol| symbol.name == "apply"))
                .then_some(item)
            })
            .unwrap();
        let ItemSignature::Flow(signature) = &checked.types.item_signatures[&item] else {
            unreachable!();
        };
        let parameters = signature.params.clone();
        let output = signature.output;
        let owner = Arc::downgrade(&checked);
        let types = Arc::downgrade(&checked.types);
        let store = Arc::downgrade(&checked.type_store);
        let effects = Arc::downgrade(&checked.effects);
        let bytes =
            crate::plan::pipeline::encode(&Declarations::lower(&checked, &HashMap::new())).unwrap();
        drop(checked);
        assert!(owner.upgrade().is_none());
        assert!(types.upgrade().is_none());
        assert!(store.upgrade().is_none());
        assert!(effects.upgrade().is_none());
        let restored: Declarations = crate::plan::pipeline::decode(&bytes).unwrap();
        let entry = restored.entry(item).unwrap();
        assert_eq!(entry.params, parameters);
        assert_eq!(entry.output, output);
        assert_eq!(
            entry
                .generic_params
                .iter()
                .map(|parameter| { (parameter.name.as_str(), parameter.kind) })
                .collect::<Vec<_>>(),
            [
                ("T", CallableGenericParamKind::Type),
                ("E", CallableGenericParamKind::Effect),
            ]
        );
    }
}
