//! Callable declaration operands required by defaults, tools and saved values.
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirItemId, ResolveResult, SymbolId};
use etas_types::{
    CallableGenericParam, CallableGenericParamKind, CallableSignature, EffectRowRef, FlowType,
    ItemSignature, ParameterDefaultRef, ParameterInterface, SymbolTypeFact, TypeId,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use super::argument_slots::ArgumentSlots;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Declarations {
    defaults: HashMap<HirExprId, CallInterface>,
    tools: HashMap<SymbolId, ToolInterface>,
    entries: Vec<(HirItemId, EntryLayout)>,
    agents: HashMap<HirItemId, TypeId>,
    parameters: Vec<TypeId>,
    generics: Vec<GenericParameter>,
    effect_rows: Vec<EffectRowRef>,
    owners: HashMap<HirItemId, Box<[TypeId]>>,
    lambda_owners: HashMap<HirExprId, HirItemId>,
    callable_types: Vec<(HirExprId, TypeId)>,
}

#[derive(Debug, Serialize, Deserialize)]
struct EntryLayout {
    params: Range<u32>,
    output: TypeId,
    effects: Option<u32>,
    generics: Range<u32>,
    native: bool,
    standard_template: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, etas_core::RetainedSize)]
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
    pub effects: Option<&'a EffectRowRef>,
    pub generic_params: &'a [GenericParameter],
    pub owner_params: &'a [TypeId],
    pub native: bool,
    pub standard_template: bool,
}

impl EntryAbi<'_> {
    pub(crate) fn signature(self) -> FlowType {
        FlowType {
            input: self.params.to_vec(),
            output: self.output,
            effects: self.effects.cloned(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CallInterface {
    pub generics: Vec<GenericParameter>,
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
        standard_references: &HashSet<HirExprId>,
    ) -> Self {
        let mut references = HashMap::new();
        let mut tools = HashMap::new();
        let mut entries = Vec::new();
        let mut agents = HashMap::new();
        let mut parameters = Vec::new();
        let mut generics = Vec::new();
        let mut effect_rows = Vec::new();
        let mut row_ids = HashMap::new();
        let mut owners = HashMap::new();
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
                    tools.insert(*symbol, ToolInterface::from(signature.as_ref()));
                    Some(signature.as_ref())
                }
                SymbolTypeFact::Flow { signature } => Some(signature.as_ref()),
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
            if let ItemSignature::Agent(agent) = signature {
                agents.insert(item, agent.component);
            }
            let native = matches!(signature, ItemSignature::Flow(_) | ItemSignature::Tool(_));
            let owner_params = match project.hir.items.get(item) {
                Some(etas_hir::HirItem::Flow(flow)) => project
                    .types
                    .type_impl_methods
                    .get(&flow.symbol)
                    .map_or(&[][..], |method| method.owner_params.as_slice()),
                _ => &[],
            };
            if !owner_params.is_empty() {
                owners.insert(
                    item,
                    owner_params.iter().map(|p| p.subject).collect::<Box<[_]>>(),
                );
            }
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
                        effects: signature.effects.as_ref().map(|row| {
                            *row_ids.entry(row).or_insert_with(|| {
                                effect_rows.push(row.clone());
                                (effect_rows.len() - 1) as u32
                            })
                        }),
                        generics: generic_start..generics.len() as u32,
                        native,
                        standard_template: project.compile_options.standard_library_mode
                            == etas_frontend::StandardLibraryMode::SourceBootstrap
                            && matches!(
                                project.hir.items.get(item),
                                Some(etas_hir::HirItem::Flow(_))
                            )
                            && (!signature.generic_params.is_empty() || !owner_params.is_empty()),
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
                    } else if let Some(selected) = project.types.library_flow_calls.get(&expr) {
                        // A library overload has its own declaration defaults
                        // and generic binders. The registry's per-symbol entry
                        // cannot describe all overloads of the same name.
                        (
                            &selected.signature.generic_params,
                            &selected.signature.params,
                        )
                    } else {
                        *references.get(reference)?
                    };
                Some((
                    expr,
                    CallInterface {
                        generics: generics.iter().map(GenericParameter::from).collect(),
                        params: params.clone(),
                    },
                ))
            })
            .collect();
        let mut callable_types: Vec<_> = project
            .types
            .expr_types
            .iter()
            .filter_map(|(&expr, &ty)| {
                (standard_references.contains(&expr)
                    || matches!(project.hir.exprs.get(expr), Some(HirExpr::Lambda { .. }))
                    || matches!(
                        project.type_store.get(ty),
                        Some(etas_types::Type::Function(_))
                    ))
                .then_some((expr, ty))
            })
            .collect();
        callable_types.sort_unstable_by_key(|(expr, _)| *expr);
        Self {
            defaults,
            tools,
            entries,
            agents,
            parameters,
            generics,
            effect_rows,
            owners,
            lambda_owners: project
                .hir
                .exprs
                .iter()
                .filter_map(|(expr, node)| {
                    if !matches!(node, HirExpr::Lambda { .. }) {
                        return None;
                    }
                    project
                        .hir
                        .view()
                        .index()
                        .expr_item
                        .get(&expr)
                        .copied()
                        .map(|item| (expr, item))
                })
                .collect(),
            callable_types,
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
            effects: layout.effects.map(|id| &self.effect_rows[id as usize]),
            generic_params: &self.generics
                [layout.generics.start as usize..layout.generics.end as usize],
            owner_params: self.owners.get(&item).map_or(&[], Box::as_ref),
            native: layout.native,
            standard_template: layout.standard_template,
        })
    }

    pub(super) fn application_owner(
        &self,
        root: etas_frontend::CheckedCallableRoot,
    ) -> Result<Option<HirItemId>, String> {
        use etas_frontend::CheckedCallableRoot as R;
        let owner = match root {
            R::Item(item) => item,
            R::Lambda(expr) => *self
                .lambda_owners
                .get(&expr)
                .ok_or("native closure has no lowered body owner")?,
            R::StdReference(_) => return Ok(None),
            R::ParameterDefault(_) => {
                return Err("a default expression has no callable application owner".into());
            }
        };
        Ok(self.entry(owner).map(|_| owner))
    }

    pub(super) fn agent_component(&self, item: HirItemId) -> Option<TypeId> {
        self.agents.get(&item).copied()
    }

    pub(super) fn callable_type(&self, expr: HirExprId) -> Option<TypeId> {
        let i = self
            .callable_types
            .binary_search_by_key(&expr, |(id, _)| *id)
            .ok()?;
        Some(self.callable_types[i].1)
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
        let bytes = crate::plan::pipeline::encode(&Declarations::lower(
            &checked,
            &HashMap::new(),
            &HashSet::new(),
        ))
        .unwrap();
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
