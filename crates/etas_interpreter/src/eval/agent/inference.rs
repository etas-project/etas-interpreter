use super::*;

impl EvalContext<'_> {
    pub(in crate::eval) fn eval_agent_inference(
        &mut self,
        expr: HirExprId,
        frame: &mut Frame,
        span: Span,
    ) -> ControlSignal {
        let Some(fact) = self.plan.dispatch.agent_inference(&expr) else {
            return ControlSignal::missing_checked_fact(
                "inference has no checked agent/prompt/output fact",
                span,
            );
        };
        let signal = if fact.model.is_some() || fact.timeout.is_some() {
            self.eval_sequence_expr(expr, frame)
        } else {
            self.eval_expr(fact.prompt, frame)
        };
        if let ControlSignal::Value(prompt) = signal {
            return self.perform_agent_inference(expr, prompt, span);
        }
        compose_signal_continuation(
            signal,
            Continuation::AgentInference {
                expr,
                span,
                model_policy: Box::new(self.task.model_policy.clone()),
            },
        )
    }

    pub(crate) fn perform_agent_inference(
        &mut self,
        expr: HirExprId,
        value: InterpValue,
        span: Span,
    ) -> ControlSignal {
        let Some(fact) = self.plan.dispatch.agent_inference(&expr) else {
            return ControlSignal::missing_checked_fact(
                "inference has no checked owner/output fact",
                span,
            );
        };
        let Some(HirExpr::Infer { action, .. }) = self.checked.hir.exprs.get(expr) else {
            return ControlSignal::missing_checked_fact(
                "inference fact does not reference an inference expression",
                span,
            );
        };
        let schema = match self.inference_schema_value(fact) {
            Ok(schema) => schema,
            Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
        };
        let mut context = self.new_agent_context(fact.method);
        let prompt = if fact.model.is_some() || fact.timeout.is_some() {
            let InterpValue::Tuple(operands) = value else {
                return ControlSignal::missing_checked_fact(
                    "inference is missing its evaluated operands",
                    span,
                );
            };
            let mut operands = operands.iter();
            let Some(prompt) = operands.next() else {
                return ControlSignal::missing_checked_fact("inference has no prompt", span);
            };
            if fact.model.is_some() {
                let Some(InterpValue::String(model)) = operands.next() else {
                    return ControlSignal::invalid_arguments(
                        "inference requires a string model ID",
                        span,
                    );
                };
                context.selected_model = Some(etas_host::ModelName(model.to_string()));
            }
            if fact.timeout.is_some() {
                let Some(InterpValue::Record(duration)) = operands
                    .next()
                    .map(crate::eval::std_call::nominal_representation_ref)
                else {
                    return ControlSignal::invalid_arguments(
                        "inference timeout requires a Duration",
                        span,
                    );
                };
                let Some(millis) = duration
                    .get_ref("millis")
                    .and_then(InterpValue::as_number)
                    .and_then(|number| number.as_u64())
                else {
                    return ControlSignal::invalid_arguments(
                        "inference timeout exceeds the runtime clock range",
                        span,
                    );
                };
                context.timeout_millis = Some(millis);
            }
            prompt.clone()
        } else {
            value
        };
        let mut pending = PendingPerform {
            declined_boundary: None,
            checked_action: None,
            default_boundary: None,
            forwarded_call: None,
            expr: Some(expr),
            action: action.as_ref().clone(),
            error_type: None,
            args: vec![prompt, schema],
            inference: Some(Box::new(context)),
            span,
            continuation: Continuation::BlockValue,
            residual: None,
        };
        let proof = match self.inference_action_invocation(&pending, fact) {
            Ok(proof) => proof,
            Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
        };
        pending.checked_action = Some(proof);
        ControlSignal::pending_perform(pending)
    }

    pub(super) fn host_inference_prompt(
        &self,
        fact: &etas_types::facts::inference::CheckedAgentInferenceFact,
        value: &InterpValue,
    ) -> Result<crate::value::PromptValue, String> {
        let expected = self
            .plan
            .dispatch
            .value_type_ref(fact.prompt)
            .ok_or("inference has no checked prompt operand type")?;
        if let InterpValue::Prompt(prompt) = value {
            if self.plan.dispatch.type_operands().is_prompt(*expected) {
                return Ok(prompt.clone());
            }
        }
        crate::value::source_prompt::to_host(value, *expected)
    }

    fn inference_action_invocation(
        &self,
        pending: &PendingPerform,
        fact: &etas_types::facts::inference::CheckedAgentInferenceFact,
    ) -> Result<crate::control::CheckedActionInvocation, String> {
        if !matches!(pending.action.action_symbol, ResolveResult::Resolved(symbol) if symbol == fact.action_symbol)
        {
            return Err("inference invocation disagrees with its checked schema or action".into());
        }
        let expr = pending
            .expr
            .ok_or("inference invocation has no expression origin")?;
        let prepared = self.plan.dispatch.inference_bindings(expr)?;
        let mut bindings = crate::control::GenericBindings::default();
        bindings.types.extend(prepared.types.iter().cloned());
        let proof = self.action_invocation_with_bindings(pending, &bindings)?;
        let [prompt, schema] = proof.parameters.as_slice() else {
            return Err("inference action has no checked Prompt/Schema payload contract".into());
        };
        if self.plan.dispatch.value_type_ref(fact.prompt) != Some(prompt)
            || *schema != fact.schema
            || proof.output != fact.output
        {
            return Err("inference payload/output types disagree with its checked facts".into());
        }
        Ok(proof)
    }

    pub(crate) fn default_agent_inference(
        &mut self,
        perform: &PendingPerform,
    ) -> Option<ControlSignal> {
        let expr = perform.expr?;
        if !matches!(
            self.checked.hir.exprs.get(expr),
            Some(HirExpr::Infer { .. })
        ) {
            return None;
        }
        let Some(fact) = self.plan.dispatch.agent_inference(&expr) else {
            return Some(ControlSignal::missing_checked_fact(
                "inference has no checked output",
                perform.span,
            ));
        };
        Some(
            if matches!(
                self.agent_model_decode(fact.output),
                ModelDecode::ModelResponse
            ) {
                self.start_agent_model_request(expr, perform)
            } else {
                self.start_default_agent_controller(expr, perform)
            },
        )
    }

    fn start_agent_model_request(
        &mut self,
        expr: HirExprId,
        perform: &PendingPerform,
    ) -> ControlSignal {
        let span = perform.span;
        let Some(fact) = self.plan.dispatch.agent_inference(&expr) else {
            return ControlSignal::missing_checked_fact(
                "default inference requires checked owner/output facts",
                span,
            );
        };
        let Some(HirExpr::Infer { action, .. }) = self.checked.hir.exprs.get(expr) else {
            return ControlSignal::missing_checked_fact(
                "default inference requires a matching HIR action",
                span,
            );
        };
        if action.as_ref() != &perform.action
            || !matches!(action.action_symbol, ResolveResult::Resolved(symbol) if symbol == fact.action_symbol)
        {
            return ControlSignal::missing_checked_fact(
                "inference action identity does not match its checked fact",
                span,
            );
        }
        let [prompt, schema] = perform.args.as_slice() else {
            return ControlSignal::invalid_arguments(
                "inference action requires Prompt and checked Schema arguments",
                span,
            );
        };
        if !crate::value::source_schema::matches_output(&self.plan.dispatch, schema, fact.output) {
            return ControlSignal::missing_checked_fact(
                "inference schema does not match its checked output type",
                span,
            );
        }
        let Some(method) = self.plan.dispatch.agent_method(&fact.method) else {
            return ControlSignal::missing_checked_fact(
                "inference requires a checked agent method",
                span,
            );
        };
        if method.agent != fact.agent || method.body != fact.owner {
            return ControlSignal::missing_checked_fact(
                "inference method identity is inconsistent",
                span,
            );
        }
        let item = fact.agent;
        let output_type = fact.output;
        let prompt = match self.host_inference_prompt(fact, prompt) {
            Ok(prompt) => prompt,
            Err(reason) => return ControlSignal::invalid_arguments(reason, span),
        };
        let Some(policy) = &perform.inference else {
            return ControlSignal::missing_checked_fact(
                "inference action is missing its scoped model context",
                span,
            );
        };
        let mut model_policy = policy.policy.clone();
        if let Some(model) = &self.locked_model {
            model_policy.model = model.clone();
            model_policy.model_locked = true;
        }
        let mut native_tools = Vec::new();
        let mut trace_plan = Vec::new();
        if let Err(fault) = self.apply_agent_annotations(
            item,
            fact.owner,
            &mut model_policy,
            &mut native_tools,
            &mut trace_plan,
        ) {
            return ControlSignal::Fault(Box::new(fault));
        }
        if !trace_plan.is_empty() {
            self.events
                .push(crate::orchestration::WorkflowEvent::AgentTracePlan {
                    item: item.0,
                    trace: trace_plan,
                });
        }

        let decode = self.agent_model_decode(output_type);
        if let Err(fault) =
            self.constrain_model_policy(&mut model_policy, policy.selected_model.as_ref(), span)
        {
            return ControlSignal::Fault(Box::new(fault));
        }
        let response_schema = match decode {
            ModelDecode::Typed(expected) => {
                let schema = match self.host_schema_for_type(expected, span, 0) {
                    Ok(schema) => schema,
                    Err(fault) => return ControlSignal::Fault(Box::new(fault)),
                };
                Some(schema)
            }
            ModelDecode::String | ModelDecode::ModelResponse => None,
            ModelDecode::Step { .. } => unreachable!("legacy inference does not decode a step"),
        };
        if let Err(fault) =
            self.model_provider_supports_request(&model_policy, response_schema.is_some(), span)
        {
            return ControlSignal::Fault(Box::new(fault));
        }

        let budget = match policy.model_budget(self.host_budget(), model_policy.budget.take(), span)
        {
            Ok(budget) => budget,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        let request_id = HostRequestId(self.next_host_request);
        self.next_host_request += 1;
        ControlSignal::pending_model(PendingModel {
            request: ModelRequest {
                action: etas_host::ModelAction::Infer,
                id: request_id,
                provider: model_policy.provider.clone(),
                model: model_policy.model.clone(),
                messages: prompt
                    .into_iter()
                    .map(|message| ModelMessage {
                        provider_data: Vec::new(),
                        role: match message.role {
                            crate::value::PromptRole::System => ModelRole::System,
                            crate::value::PromptRole::User | crate::value::PromptRole::Data => {
                                ModelRole::User
                            }
                            crate::value::PromptRole::Assistant => ModelRole::Assistant,
                        },
                        content: vec![ModelContent::Text(message.text.into_string())],
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                    })
                    .collect(),
                tools: model_policy.tools.clone(),
                tool_choice: model_policy.tool_choice.clone(),
                response_schema,
                policy_ref: model_policy.policy_ref.clone(),
                options: model_policy.options.clone(),
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget,
            },
            decode,
            span,
            continuation: perform.continuation.clone(),
        })
    }
}
