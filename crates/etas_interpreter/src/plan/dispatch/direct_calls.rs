use super::*;
use etas_hir::HirItem;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct DirectCalls {
    sites: HashMap<HirExprId, DirectCall>,
    library: Vec<etas_code::CallableId>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum DirectCall {
    Flow(HirItemId),
    Agent(HirItemId),
    Tool(HirItemId),
    Library(u32),
}

impl DirectCalls {
    pub(super) fn lower(project: &CheckedProject) -> Result<Self, String> {
        let hir = &project.hir;
        let mut calls = Self::default();
        let mut library = HashMap::new();
        for (expr, node) in hir.exprs.iter() {
            let HirExpr::Call { callee, .. } = node else {
                continue;
            };
            if let Some(selected) = project.types.library_flow_calls.get(&expr) {
                let slot = *library.entry(&selected.callable).or_insert_with(|| {
                    let slot = calls.library.len() as u32;
                    calls.library.push(selected.callable.clone());
                    slot
                });
                calls.sites.insert(expr, DirectCall::Library(slot));
                continue;
            }
            let Some(HirExpr::Path(path)) = hir.exprs.get(*callee) else {
                continue;
            };
            let ResolveResult::Resolved(symbol) = path.resolution else {
                continue;
            };
            let selection = project.types.source_flow_calls.get(&expr);
            if selection.is_none() && !project.types.expr_types.contains_key(&expr) {
                continue;
            }
            if hir.flow_overload_group(symbol).is_some() && selection.is_none() {
                return Err("source overload call is missing its checked selection".into());
            }
            // Standard type members, constructors and intrinsics have separate
            // execution ABIs. Only direct source declarations are handled here.
            let selected = selection.copied().unwrap_or(symbol);
            let Some(SymbolDef::Item { item }) = hir.symbols.get(selected).map(|s| &s.def) else {
                continue;
            };
            let target = match hir.items.get(*item) {
                Some(HirItem::Flow(_)) => DirectCall::Flow(*item),
                Some(HirItem::Agent(_)) => DirectCall::Agent(*item),
                Some(HirItem::Tool(_)) => DirectCall::Tool(*item),
                _ => continue,
            };
            calls.sites.insert(expr, target);
        }
        Ok(calls)
    }
}

impl IntrinsicDispatchTable {
    pub(crate) fn direct_call(&self, site: HirExprId) -> Option<DirectCall> {
        self.program.direct_calls.sites.get(&site).copied()
    }

    pub(crate) fn library_call(&self, slot: u32) -> Option<&etas_code::CallableId> {
        self.program.direct_calls.library.get(slot as usize)
    }
}
