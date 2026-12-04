//! Operands for reading a checked value binding and for selecting an Agent receiver.
//! Symbol IDs index the same arena as the HIR. No declaration signature is retained.
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, ResolveResult, SymbolId};
use etas_types::{SymbolTypeFact as S, Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Binding {
    Parameter(TypeId),
    Local(TypeId),
    Constant(TypeId),
    Global { ty: TypeId, handler: bool },
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct BindingLayouts {
    values: Box<[Option<Binding>]>,
    agent_receivers: HashMap<HirExprId, SymbolId>,
    nominal_calls: HashMap<HirExprId, (SymbolId, TypeId)>,
}

impl BindingLayouts {
    pub(super) fn lower(project: &CheckedProject) -> Result<Self, String> {
        let values = project
            .symbols
            .iter()
            .map(|symbol| {
                Some(match project.types.symbol_types.get(&symbol.id)? {
                    S::Param { ty } => Binding::Parameter(*ty),
                    S::Local { ty, .. } | S::Field { ty } => Binding::Local(*ty),
                    S::Value { ty } => Binding::Constant(*ty),
                    S::TopLevelLet { ty, classification } => Binding::Global {
                        ty: *ty,
                        handler: matches!(
                            classification,
                            etas_hir::TopLevelLetClassification::Handler
                        ) || matches!(project.type_store.get(*ty), Some(Type::Handler(_))),
                    },
                    _ => return None,
                })
            })
            .collect();
        let mut agent_receivers = HashMap::new();
        for (&call, symbol) in &project.types.agent_method_calls {
            let Some(HirExpr::Call { callee, .. }) = project.hir.exprs.get(call) else {
                continue;
            };
            let Some(HirExpr::Path(path)) = project.hir.exprs.get(*callee) else {
                continue;
            };
            let ResolveResult::PartiallyResolved(partial) = &path.resolution else {
                continue;
            };
            let receiver = partial
                .resolved_prefix
                .ok_or("agent member path has no resolved receiver")?;
            let selected = project
                .types
                .agent_methods
                .get(symbol)
                .ok_or("agent member path has no checked method signature")?;
            let ty = match project
                .types
                .symbol_types
                .get(&receiver)
                .ok_or("agent member path has no checked receiver type")?
            {
                S::Agent { signature } => Some(signature.component),
                S::Param { ty }
                | S::Local { ty, .. }
                | S::Value { ty }
                | S::TopLevelLet { ty, .. }
                    if *ty == selected.component =>
                {
                    Some(*ty)
                }
                S::Param { ty }
                | S::Local { ty, .. }
                | S::Value { ty }
                | S::TopLevelLet { ty, .. }
                    if matches!(
                        project.type_store.get(*ty),
                        Some(Type::Nominal(_) | Type::Applied { .. })
                    ) =>
                {
                    project
                        .types
                        .agent_signature(*ty)
                        .map(|signature| signature.component)
                }
                _ => None,
            };
            // A projected record field can itself hold an Agent. Only bind the root
            // directly if the checked call selected a method on that root.
            if let Some(ty) = ty {
                if ty != selected.component {
                    return Err(
                        "agent member path disagrees with its checked receiver identity".into(),
                    );
                }
                agent_receivers.insert(call, receiver);
            }
        }
        let mut nominal_calls = HashMap::new();
        for (&site, &declared) in &project.types.expr_types {
            let Some(HirExpr::Call { callee, .. }) = project.hir.exprs.get(site) else {
                continue;
            };
            let Some(HirExpr::Path(path)) = project.hir.exprs.get(*callee) else {
                continue;
            };
            let ResolveResult::Resolved(symbol) = path.resolution else {
                continue;
            };
            let (owner, alias) = match project.types.symbol_types.get(&symbol) {
                Some(S::NominalType { constructor, .. }) => (*constructor, false),
                Some(S::TypeAlias { target, .. }) => match project.type_store.get(*target) {
                    Some(Type::Applied { constructor, .. }) => (*constructor, true),
                    Some(Type::Nominal(_)) => (etas_types::TypeConstructorId(target.0), true),
                    _ => continue,
                },
                _ => continue,
            };
            let result = project
                .types
                .existential_packs
                .get(&site)
                .map_or(declared, |p| p.source_type);
            let matches_owner = match project.type_store.get(result) {
                Some(Type::Nominal(_)) => result.0 == owner.0,
                Some(Type::Applied { constructor, .. }) => *constructor == owner,
                _ => false,
            };
            if !matches_owner || (alias && project.types.expr_types.get(callee) != Some(&result)) {
                return Err(
                    "nominal constructor result type does not match its checked constructor symbol"
                        .into(),
                );
            }
            nominal_calls.insert(site, (symbol, result));
        }
        Ok(Self {
            values,
            agent_receivers,
            nominal_calls,
        })
    }
    fn get(&self, symbol: SymbolId) -> Option<Binding> {
        self.values.get(symbol.0 as usize).copied().flatten()
    }
    pub(crate) fn value(&self, symbol: SymbolId) -> Option<TypeId> {
        Some(match self.get(symbol)? {
            Binding::Parameter(ty)
            | Binding::Local(ty)
            | Binding::Constant(ty)
            | Binding::Global { ty, .. } => ty,
        })
    }
    pub(crate) fn parameter(&self, symbol: SymbolId) -> Option<TypeId> {
        match self.get(symbol)? {
            Binding::Parameter(ty) => Some(ty),
            _ => None,
        }
    }
    pub(crate) fn constant(&self, symbol: SymbolId) -> Option<TypeId> {
        match self.get(symbol)? {
            Binding::Constant(ty) => Some(ty),
            _ => None,
        }
    }
    pub(crate) fn global(&self, symbol: SymbolId) -> Option<TypeId> {
        match self.get(symbol)? {
            Binding::Global { ty, .. } => Some(ty),
            _ => None,
        }
    }
    pub(crate) fn handler(&self, symbol: SymbolId) -> bool {
        matches!(
            self.get(symbol),
            Some(Binding::Global { handler: true, .. })
        )
    }
    pub(crate) fn nominal_constructor(&self, site: HirExprId) -> Option<(SymbolId, TypeId)> {
        self.nominal_calls.get(&site).copied()
    }
    pub(crate) fn agent_receiver(&self, site: HirExprId) -> Option<SymbolId> {
        self.agent_receivers.get(&site).copied()
    }
}
