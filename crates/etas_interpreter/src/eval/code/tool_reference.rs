use super::project::Projector;
use etas_core::Span;
use etas_hir::{HirArg, HirExpr, HirExprId, ResolveResult};

use crate::{control::ControlSignal, eval::EvalContext, value::InterpValue};

impl EvalContext<'_> {
    pub(in crate::eval) fn eval_tool_reference(
        &self,
        expression: HirExprId,
        span: Span,
    ) -> ControlSignal {
        let result = self.project_tool_reference(expression);
        match result {
            Ok(value) => ControlSignal::Value(value),
            Err(error) => ControlSignal::missing_checked_fact(error, span),
        }
    }

    fn project_tool_reference(&self, expression: HirExprId) -> Result<InterpValue, String> {
        if !self.plan.dispatch.is_tool_reference(expression) {
            return Err("tool reference has no lowered declaration operation".into());
        }
        let output = self
            .plan
            .dispatch
            .value_type(expression)
            .ok_or("tool reference has no lowered result ABI")?;
        let Some(HirExpr::Call { args, .. } | HirExpr::MethodCall { args, .. }) =
            self.checked.hir.exprs.get(expression)
        else {
            return Err("tool reference has no checked call expression".into());
        };
        let [HirArg::Positional(value) | HirArg::Named { value, .. }] = args.as_slice() else {
            return Err("tool reference has no single declaration operand".into());
        };
        let Some(HirExpr::Path(path)) = self.checked.hir.exprs.get(*value) else {
            return Err("tool reference operand is not a declaration path".into());
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            return Err("tool reference declaration is unresolved".into());
        };
        let (identity, revision) = self.canonical_tool_identity(symbol)?;
        let projector = Projector::new(&self.plan.dispatch);
        projector.record(
            output,
            vec![
                ("id", InterpValue::String(identity.into())),
                ("revision", InterpValue::String(revision.into())),
            ],
        )
    }

    pub(in crate::eval) fn canonical_tool_identity(
        &self,
        symbol: etas_hir::SymbolId,
    ) -> Result<(String, String), String> {
        if let Some(identity) = self
            .code_definitions
            .as_ref()
            .filter(|definitions| definitions.is_for_runtime(self.checked))
            .and_then(|definitions| definitions.tool_identities.get(&symbol))
        {
            return identity.clone();
        }
        self.plan.dispatch.tool_identity(symbol).cloned()
    }
}
