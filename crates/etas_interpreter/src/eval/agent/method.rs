use super::*;

impl EvalContext<'_> {
    pub(in crate::eval) fn checked_agent_method_target(
        &self,
        call: HirExprId,
        receiver: InterpValue,
        span: Span,
    ) -> Result<CallTarget, ExecutionFault> {
        let missing = |message| {
            ExecutionFault::new(AnalysisDiagnosticCode::MissingCheckedFact, span, message)
        };
        let symbol = self
            .checked
            .types
            .agent_method_calls
            .get(&call)
            .ok_or_else(|| missing("agent method call is missing its checked selection"))?;
        let selected = self
            .checked
            .types
            .agent_methods
            .get(symbol)
            .ok_or_else(|| missing("agent method call has no checked method signature"))?;
        if let InterpValue::Callable(CallTarget::AgentRevision(revision)) = receiver {
            return revision
                .select_method(self.checked, selected.agent, selected.body)
                .map(CallTarget::AgentRevision)
                .map_err(|reason| {
                    ExecutionFault::new(AnalysisDiagnosticCode::MissingCheckedFact, span, reason)
                });
        }
        let InterpValue::Callable(CallTarget::AgentItem(agent)) = receiver else {
            return Err(missing(
                "agent method receiver is not a checked agent value",
            ));
        };
        if agent != selected.agent {
            return Err(missing(
                "agent method selection disagrees with its receiver identity",
            ));
        }
        match self.checked.hir.items.get(selected.body) {
            Some(HirItem::Agent(_)) if selected.body == agent => Ok(CallTarget::AgentItem(agent)),
            Some(HirItem::Flow(_)) => self.source_flow_call_target(selected.body, span),
            _ => Err(missing(
                "agent method body is not a canonical callable item",
            )),
        }
    }
}
