use super::*;
use crate::control::{AgentExecutionState, AgentRequestContext};

impl AgentRequestContext {
    pub(super) fn model_budget(
        &self,
        parent: etas_host::ExecutionBudget,
        mut limits: Option<etas_host::Budget>,
        span: Span,
    ) -> Result<etas_host::ExecutionBudget, ExecutionFault> {
        if let Some(millis) = self.timeout_millis {
            let limits = limits.get_or_insert_with(Default::default);
            limits.time = Some(etas_host::TimeBudget {
                max_millis: limits
                    .time
                    .map_or(millis, |time| time.max_millis.min(millis)),
            });
        }
        let Some(limits) = limits else {
            return Ok(parent);
        };
        parent.with_limits(limits).map_err(|error| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                format!("incompatible model budget limits: {error}"),
            )
        })
    }
}

impl EvalContext<'_> {
    pub(in crate::eval) fn agent_context_matches(
        &self,
        ty: etas_types::TypeId,
        method: SymbolId,
    ) -> bool {
        self.plan.dispatch.agent_context_matches(ty, method)
    }

    pub(in crate::eval) fn new_agent_context(&mut self, method: SymbolId) -> AgentRequestContext {
        AgentRequestContext {
            program: self.checked_execution_program(),
            method,
            request: self.next_host_request_id(),
            selected_model: None,
            timeout_millis: None,
            policy: self.task.model_policy.clone(),
        }
    }

    pub(in crate::eval) fn enter_agent_context(
        &mut self,
        context: Box<AgentRequestContext>,
    ) -> AgentExecutionState {
        let policy = std::mem::replace(&mut self.task.model_policy, context.policy.clone());
        let request = self.task.agent_context.replace(context);
        AgentExecutionState { request, policy }
    }

    pub(in crate::eval) fn agent_execution_state(&self) -> AgentExecutionState {
        AgentExecutionState {
            request: self.task.agent_context.clone(),
            policy: self.task.model_policy.clone(),
        }
    }

    pub(in crate::eval) fn restore_agent_context(&mut self, previous: AgentExecutionState) {
        self.task.agent_context = previous.request;
        self.task.model_policy = previous.policy;
    }

    pub(in crate::eval) fn agent_scope_continuation(
        &mut self,
        state: AgentExecutionState,
        inner: Continuation,
    ) -> Continuation {
        let previous = self.agent_execution_state();
        self.restore_agent_context(state);
        compose_continuation(inner, Continuation::AgentExecutionState(Box::new(previous)))
    }
}
