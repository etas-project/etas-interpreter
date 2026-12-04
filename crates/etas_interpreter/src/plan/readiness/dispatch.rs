use etas_frontend::CheckedProject;
use etas_hir::{ExprView, HirExpr, ResolveResult, SymbolDef};

pub(in crate::plan) fn late_bound(
    project: &CheckedProject,
    expr: ExprView<'_, '_>,
) -> Result<bool, &'static str> {
    // A checked source default is dispatched only after scoped Handlers.
    // Check its concrete service at that escaped boundary; the parent
    // taxonomy (for example Time) does not identify a host adapter.
    if project.hir.source_standard_types
        && let HirExpr::Perform { action, .. } = expr.data()
        && let ResolveResult::Resolved(symbol) = action.action_symbol
        && project
            .types
            .action_signatures
            .get(&symbol)
            .is_some_and(|signature| signature.default_handler_effects.is_some())
    {
        return Ok(true);
    }
    if project.types.agent_method_calls.contains_key(&expr.id()) {
        return Ok(true);
    }
    let HirExpr::Call { callee, .. } = expr.data() else {
        return Ok(false);
    };
    if project.types.std_intrinsic_calls.contains_key(&expr.id()) {
        return Ok(false);
    }
    // An Agent value pins a revision. A flow value can likewise carry a
    // native program and install its own handlers before invoking callbacks.
    if project
        .types
        .expr_types
        .get(callee)
        .is_some_and(|ty| project.types.agent_components.contains_key(ty))
    {
        return Ok(true);
    }
    let Some(HirExpr::Path(path)) = project.hir.exprs.get(*callee) else {
        return Ok(true);
    };
    let symbol = match &path.resolution {
        ResolveResult::Resolved(symbol) => *symbol,
        // Qualified constructors/members keep a checked namespace prefix.
        // This classifies dispatch ownership; it does not resolve the member.
        ResolveResult::PartiallyResolved(partial) => match partial.resolved_prefix {
            Some(symbol) => symbol,
            None => {
                return Err("readiness call has no resolved namespace owner");
            }
        },
        _ => {
            return Err("readiness call has no resolved callee identity");
        }
    };
    let Some(symbol) = project.symbols.get(symbol) else {
        return Err("readiness call references a missing callee symbol");
    };
    if symbol.kind == etas_hir::SymbolKind::Agent {
        return Ok(true);
    }
    Ok(!matches!(
        symbol.def,
        SymbolDef::Item { .. }
            | SymbolDef::ImportAlias { .. }
            | SymbolDef::EnumVariant { .. }
            | SymbolDef::ExternalEnumVariant { .. }
    ))
}
