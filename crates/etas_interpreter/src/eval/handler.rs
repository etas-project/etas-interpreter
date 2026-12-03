use super::*;
use crate::control::ExecutionFault;
use etas_hir::HirHandlerArmId;

impl<'a> EvalContext<'a> {
    pub(crate) fn observes_model_text(&self) -> bool {
        let Some(action) = self
            .checked
            .effect_registry
            .action_by_name(crate::plan::checked_action::MODEL_TEXT_ACTION)
        else {
            return false;
        };
        let delta = etas_effects::Effect::Action(action);
        self.task.residual.mirror.borrow().has_scopes()
            || self
                .task
                .handler_stack
                .iter()
                .enumerate()
                .any(|(depth, scope)| {
                    scope.handlers.iter().any(|arm| {
                        // An outer program checks its own arms when the action crosses back.
                        if depth < self.handler_floor {
                            arm.action == "delta"
                        } else {
                            self.checked.effects.handler_action_effects.get(&arm.arm)
                                == Some(&delta)
                        }
                    })
                })
    }

    pub(super) fn eval_handler_value_expr(
        &mut self,
        expr: HirExprId,
        handlers: &[etas_hir::HirHandlerArmId],
        span: Span,
        frame: Option<&Frame>,
    ) -> ControlSignal {
        let Some(fact) = self.checked.effects.handler_values.get(&expr) else {
            return ControlSignal::missing_checked_fact(
                "handler literal requires a checked HandlerValueFact",
                span,
            );
        };
        let arm_facts = fact.arms.clone();
        let handlers = match self.active_handler_arms(handlers, &arm_facts, span) {
            Ok(handlers) => handlers,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        let Some(layout) = self.plan.closures.get(expr) else {
            return ControlSignal::missing_checked_fact("handler has no capture layout", span);
        };
        let captured = match frame {
            Some(frame) => match frame.capture_environment(
                layout.slots.clone(),
                &layout.captures,
                &layout.mutable_captures,
            ) {
                Ok(frame) => Some(frame),
                Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
            },
            None if layout.captures.is_empty() => None,
            None => {
                return ControlSignal::missing_checked_fact(
                    "handler captures have no lexical frame",
                    span,
                );
            }
        };
        ControlSignal::Value(InterpValue::Handler {
            fact_expr: expr,
            handlers,
            captured,
        })
    }

    pub(super) fn eval_handle_expr(
        &mut self,
        handle_expr: HirExprId,
        body: HirExprId,
        handler: HirExprId,
        span: Span,
        frame: &mut Frame,
    ) -> ControlSignal {
        if let Some(path) = self.external_handler_value_path(handler) {
            let message = format!(
                "external handler value `{}` has a checked metadata contract but no runtime handler body in metadata-only package mode",
                path.join(".")
            );
            return ControlSignal::fault(
                AnalysisDiagnosticCode::UnsupportedPhase2RuntimeFeature,
                span,
                message,
            );
        }
        match self.eval_expr(handler, frame) {
            ControlSignal::Value(value) => {
                self.resume_handle_handler(handle_expr, body, handler, span, value, frame)
            }
            signal if is_pending_host_boundary_signal(&signal) => compose_signal_continuation(
                signal,
                Continuation::HandleHandler {
                    handle_expr,
                    body,
                    handler,
                    span,
                    frame: frame.clone(),
                },
            ),
            other => other,
        }
    }

    pub(super) fn resume_handle_handler(
        &mut self,
        handle_expr: HirExprId,
        body: HirExprId,
        handler: HirExprId,
        span: Span,
        value: InterpValue,
        frame: &mut Frame,
    ) -> ControlSignal {
        let Some(application) = self.checked.effects.handle_applications.get(&handle_expr) else {
            return ControlSignal::missing_checked_fact(
                "handle execution requires a checked HandleApplicationFact",
                span,
            );
        };
        match value {
            InterpValue::ScopedHandler(handler_value) => {
                let call = match crate::eval::machine::expression_call::HandlerApplication::new(
                    self.checked_execution_program(),
                    crate::control::CallSite {
                        kind: crate::control::CallSiteKind::Expr { expr: handle_expr },
                        frame: frame.clone(),
                        receiver_update: None,
                        composition: None,
                        task_callback: None,
                    },
                    *handler_value,
                ) {
                    Ok(call) => call,
                    Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
                };
                ControlSignal::ProgramExpr(Box::new(crate::control::PendingProgramExpr {
                    call,
                    args: Vec::new(),
                    span,
                    continuation: Continuation::BlockValue,
                }))
            }
            InterpValue::Handler {
                fact_expr,
                handlers: handler_records,
                captured,
            } => {
                if captured
                    .as_ref()
                    .is_some_and(crate::value::graph::has_expired_captures)
                {
                    return ControlSignal::invalid_arguments(
                        "Handler retaining a local var cannot run after its owning scope ends",
                        span,
                    );
                }
                if !matches!(
                    application.handler,
                    etas_effects::HandlerValueRef::Expr { expr: handler_expr }
                        if handler_expr == handler
                ) || !self.handler_value_fact_matches_application(fact_expr, application)
                {
                    return ControlSignal::missing_checked_fact(
                        "handler value does not match the checked HandleApplicationFact",
                        span,
                    );
                }
                self.eval_handle_with_records(body, handler_records, span, frame, captured)
            }
            other => ControlSignal::invalid_arguments(
                format!("handle expects a handler value, got {other:?}"),
                span,
            ),
        }
    }

    fn external_handler_value_path(&self, expr: HirExprId) -> Option<Vec<String>> {
        let HirExpr::Path(path) = &self.checked.hir.exprs[expr] else {
            return None;
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            return None;
        };
        let symbol_data = self.checked.symbols.get(symbol)?;
        let SymbolDef::ImportAlias { path, .. } = &symbol_data.def else {
            return None;
        };
        if self.source_item_for_import_path(path).is_some() {
            return None;
        }
        let Some(etas_types::SymbolTypeFact::TopLevelLet { ty, classification }) =
            self.checked.types.symbol_types.get(&symbol)
        else {
            return None;
        };
        if !matches!(classification, TopLevelLetClassification::Handler)
            && !matches!(
                self.checked.type_store.get(*ty),
                Some(etas_types::Type::Handler(_))
            )
        {
            return None;
        }
        Some(path.clone())
    }

    fn active_handler_arms(
        &mut self,
        handlers: &[etas_hir::HirHandlerArmId],
        facts: &[etas_effects::HandlerArmFact],
        span: Span,
    ) -> Result<Vec<ActiveHandlerArmRecord>, ExecutionFault> {
        if handlers.len() != facts.len() {
            return Err(missing_handler_value_fault(span));
        }
        let mut records = Vec::with_capacity(handlers.len());
        for (handler_id, fact) in handlers.iter().zip(facts) {
            let Some(handler) = self.checked.hir.handler_arms.get(*handler_id) else {
                return Err(missing_handler_value_fault(span));
            };
            if !handler_arm_fact_matches_hir(handler, fact) {
                return Err(missing_handler_value_fault(span));
            }
            let Some(body) = self.handler_arm_body(*handler_id) else {
                return Err(missing_handler_value_fault(span));
            };
            if !self.checked.types.handler_actions.contains_key(handler_id) {
                return Err(missing_handler_value_fault(span));
            }
            let continuation = match handler.continuation {
                None => None,
                Some(pattern) => {
                    let HirPat::Binding { symbol, .. } = self.checked.hir.pats[pattern] else {
                        return Err(missing_handler_value_fault(span));
                    };
                    let Some(binding) = self.checked.types.continuation_bindings.get(&symbol)
                    else {
                        return Err(missing_handler_value_fault(span));
                    };
                    if binding.arm != *handler_id
                        || binding.symbol != symbol
                        || binding.owner_scope != handler.scope
                    {
                        return Err(missing_handler_value_fault(span));
                    }
                    Some(symbol)
                }
            };
            records.push(active_handler_arm(*handler_id, handler, body, continuation));
        }
        Ok(records)
    }

    fn handler_value_fact_matches_application(
        &self,
        fact_expr: HirExprId,
        application: &etas_effects::HandleApplicationFact,
    ) -> bool {
        let Some(fact) = self.checked.effects.handler_values.get(&fact_expr) else {
            return false;
        };
        let coverage = etas_effects::EffectCoverage {
            registry: &self.checked.effect_registry,
            types: &self.checked.type_store,
        };
        handler_rows_compatible(&coverage, &application.handled, &fact.handled)
            && coverage.row_covers(&application.produced, &fact.produced)
    }

    fn eval_handle_with_records(
        &mut self,
        body: HirExprId,
        handler_records: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: &mut Frame,
        captured: Option<Frame>,
    ) -> ControlSignal {
        let scope_id = self.open_handler_scope(&handler_records, span);
        let signal = self.eval_expr(body, frame);
        self.drive_handler_signal(signal, scope_id, handler_records, span, frame, captured)
    }

    pub(in crate::eval) fn eval_handle_with_signal(
        &mut self,
        signal: ControlSignal,
        handler_records: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: &mut Frame,
    ) -> ControlSignal {
        let scope_id = self.open_handler_scope(&handler_records, span);
        self.drive_handler_signal(signal, scope_id, handler_records, span, frame, None)
    }

    fn open_handler_scope(
        &mut self,
        handler_records: &[ActiveHandlerArmRecord],
        span: Span,
    ) -> HandlerScopeId {
        let scope_id = HandlerScopeId(self.next_handler_scope);
        self.next_handler_scope += 1;
        self.task.handler_stack.push(ActiveHandlerRecord {
            id: scope_id,
            handled_actions: handler_records
                .iter()
                .map(|handler| format!("{}.{}", handler.effect_segments.join("."), handler.action))
                .collect(),
            handlers: handler_records.to_vec(),
            span,
        });
        scope_id
    }

    fn drive_handler_signal(
        &mut self,
        mut signal: ControlSignal,
        scope_id: HandlerScopeId,
        handler_records: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: &mut Frame,
        captured: Option<Frame>,
    ) -> ControlSignal {
        let mut captured = captured;
        let frame = captured.as_mut().unwrap_or(frame);
        loop {
            match signal {
                ControlSignal::Apply(pending) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Apply(pending),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Perform(mut perform) => {
                    if let Err(fault) = self.observe_residual_attempt(&mut perform) {
                        return ControlSignal::Fault(Box::new(fault));
                    }
                    signal = match self.dispatch_handler(*perform.clone(), scope_id, frame) {
                        Some(signal) => signal,
                        None => {
                            return self
                                .suspend_handler_for_perform(*perform, scope_id, span, frame);
                        }
                    };
                }
                ControlSignal::Block(block) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Block(block),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Expr(expr) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Expr(expr),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::ProgramExpr(expr) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::ProgramExpr(expr),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Call(call) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Call(call),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Memory(memory) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Memory(memory),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Session(session) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Session(session),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Console(console) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Console(console),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Command(command) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Command(command),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Model(model) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Model(model),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Host(host) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Host(host),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                ControlSignal::Task(task) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Task(task),
                        scope_id,
                        handler_records,
                        span,
                        frame,
                    );
                }
                other => {
                    if let Err(fault) = self.close_handler_scope(scope_id, span) {
                        return ControlSignal::Fault(Box::new(fault));
                    }
                    return other;
                }
            }
        }
    }

    pub(super) fn drive_restored_handlers(
        &mut self,
        mut signal: ControlSignal,
        frame: &mut Frame,
    ) -> ControlSignal {
        loop {
            if self.task.handler_stack.len() <= self.handler_floor {
                return signal;
            }
            let Some(record) = self.task.handler_stack.last().cloned() else {
                return signal;
            };
            match signal {
                ControlSignal::Perform(mut perform) => {
                    if let Err(fault) = self.observe_residual_attempt(&mut perform) {
                        return ControlSignal::Fault(Box::new(fault));
                    }
                    signal = match self.dispatch_handler(*perform.clone(), record.id, frame) {
                        Some(signal) => signal,
                        None => return ControlSignal::Perform(perform),
                    };
                }
                _ => return signal,
            }
        }
    }

    fn dispatch_handler(
        &mut self,
        perform: PendingPerform,
        scope_id: HandlerScopeId,
        frame: &Frame,
    ) -> Option<ControlSignal> {
        let memory_target = self.source_handler_target(&perform);
        let scope = self
            .task
            .handler_stack
            .last()
            .expect("active handler scope");
        debug_assert_eq!(scope.id, scope_id);
        let mut matched = None;
        for handler in &scope.handlers {
            match self.handler_matches_perform(
                &perform,
                handler,
                Some(frame),
                memory_target.as_ref(),
            ) {
                Ok(true) => {
                    matched = Some(handler.clone());
                    break;
                }
                Ok(false) => {}
                Err(fault) => return Some(ControlSignal::Fault(Box::new(fault))),
            }
        }
        let handler = matched?;
        // The arm is the action's dispatch: its committed residual permit is
        // revalidated and consumed before the arm body runs.
        if let Err(fault) = self.consume_residual_permit(&perform) {
            return Some(ControlSignal::Fault(Box::new(fault)));
        }
        let Some(layout) = self.plan.frames.get(handler.scope) else {
            return Some(ControlSignal::missing_checked_fact(
                "handler arm is missing its checked frame layout",
                handler.span,
            ));
        };
        let mut handler_frame = frame.for_handler(layout.clone());
        let generic_request = self
            .checked
            .types
            .handler_actions
            .get(&handler.arm)
            .and_then(|fact| {
                self.checked
                    .types
                    .action_signatures
                    .get(&fact.action_symbol)
            })
            .is_some_and(|signature| !signature.generic_params.is_empty());
        if generic_request && let Some(request) = &perform.checked_action {
            match crate::control::handler_activation::HandlerActivation::checked(
                self.checked,
                handler.arm,
                request.clone(),
                frame.generic_bindings(),
                memory_target,
            ) {
                Ok(activation) => handler_frame.bind_handler_activation(activation),
                Err(reason) => {
                    return Some(ControlSignal::missing_checked_fact(reason, handler.span));
                }
            }
        }
        if let Err(fault) = self.bind_handler_patterns(
            &handler.patterns,
            &perform.args,
            &mut handler_frame,
            handler.span,
        ) {
            return Some(ControlSignal::Fault(Box::new(fault)));
        }
        let guard = match self
            .source_filesystem_result_guard(&perform)
            .and_then(|guard| {
                if guard.is_some() {
                    Ok(guard)
                } else {
                    self.compile_handler_result_guard(&perform)
                }
            }) {
            Ok(guard) => guard,
            Err(fault) => return Some(ControlSignal::Fault(Box::new(fault))),
        };
        let agent_context = perform.inference.clone();
        let outer_continuation = match guard {
            Some(guard) => compose_continuation(guard, perform.continuation),
            None => perform.continuation,
        };
        // The arm runs under its enclosing handlers. Resume reinstalls this
        // handler before any captured code runs, including a parked continuation.
        let scope = self.task.handler_stack.last_mut().expect("matched handler");
        scope.handled_actions.clear();
        let outer_continuation = compose_continuation(
            Continuation::RestoreHandlerArms {
                scope_id,
                handlers: std::mem::take(&mut scope.handlers),
            },
            outer_continuation,
        );
        let (outer_continuation, deferred) = match handler.continuation {
            None => (outer_continuation, None),
            Some(symbol) => {
                let Some(fact) = self.checked.types.continuation_bindings.get(&symbol) else {
                    return Some(ControlSignal::missing_checked_fact(
                        "continuation binder is missing its checked ownership fact",
                        handler.span,
                    ));
                };
                let Some(etas_types::SymbolTypeFact::Local { ty, .. }) =
                    self.checked.types.symbol_types.get(&symbol)
                else {
                    return Some(ControlSignal::missing_checked_fact(
                        "continuation binder has no checked value type",
                        handler.span,
                    ));
                };
                let continuation_type = if self.checked.hir.source_standard_types {
                    match self.materialized_type(
                        *ty,
                        &handler_frame
                            .bindings_at(self.checked, etas_hir::HirOwner::HandlerArm(handler.arm)),
                        handler.span,
                    ) {
                        Ok(ty) => ty,
                        Err(fault) => return Some(ControlSignal::Fault(Box::new(fault))),
                    }
                } else {
                    *ty
                };
                let program = self.checked_execution_program();
                let token = self.scheduler.allocate_continuation(
                    self.task.task_scope,
                    self.current_task,
                    outer_continuation,
                    perform
                        .checked_action
                        .as_ref()
                        .map_or(fact.action_output, |action| action.output),
                    Some(program),
                    Some(symbol),
                );
                let value = match crate::value::task::source::continuation_value(
                    self.checked,
                    continuation_type,
                    token,
                ) {
                    Ok(value) => value,
                    Err(reason) => {
                        return Some(ControlSignal::missing_checked_fact(reason, handler.span));
                    }
                };
                handler_frame.insert(symbol, value);
                (Continuation::BlockValue, Some(token))
            }
        };
        let mut signal = self.execute_block(handler.body, &mut handler_frame);
        if let ControlSignal::Block(pending) = &mut signal {
            pending.agent_context = agent_context;
        }
        Some(match signal {
            ControlSignal::Apply(mut pending) => {
                pending.continuation = compose_continuation(
                    pending.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Apply(pending)
            }
            ControlSignal::Checkpoint(pending) => ControlSignal::Checkpoint(pending),
            ControlSignal::Resume(value) => {
                self.resume_handler_continuation(outer_continuation, deferred, value, handler.span)
            }
            ControlSignal::Finish(value) => {
                if let Some(token) = deferred
                    && let Err(error) = self
                        .scheduler
                        .dispose_continuation(token, self.current_task)
                {
                    ControlSignal::runtime_fault(error.to_string(), handler.span)
                } else {
                    ControlSignal::Value(value)
                }
            }
            ControlSignal::Value(_) => ControlSignal::runtime_fault(
                "handler arm completed without resume, finish, or never control flow",
                handler.span,
            ),
            ControlSignal::Return(value) => ControlSignal::Return(value),
            ControlSignal::Break => ControlSignal::Break,
            ControlSignal::Fault(fault) => ControlSignal::Fault(fault),
            ControlSignal::Cancelled(cause) => ControlSignal::Cancelled(cause),
            ControlSignal::Continue => ControlSignal::Continue,
            ControlSignal::Block(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Block(nested)
            }
            ControlSignal::Expr(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Expr(nested)
            }
            ControlSignal::ProgramExpr(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::ProgramExpr(nested)
            }
            ControlSignal::Call(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Call(nested)
            }
            ControlSignal::Native(pending) => ControlSignal::Native(pending),
            ControlSignal::Memory(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Memory(nested)
            }
            ControlSignal::Session(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Session(nested)
            }
            ControlSignal::Perform(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Perform(nested)
            }
            ControlSignal::Console(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Console(nested)
            }
            ControlSignal::Command(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Command(nested)
            }
            ControlSignal::Model(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Model(nested)
            }
            ControlSignal::Host(mut nested) => {
                nested.continuation = compose_continuation(
                    nested.continuation,
                    Continuation::HandlerDispatch {
                        outer: outer_continuation.into(),
                        deferred,
                    },
                );
                ControlSignal::Host(nested)
            }
            ControlSignal::Task(pending) => compose_signal_continuation(
                ControlSignal::Task(pending),
                Continuation::HandlerDispatch {
                    outer: outer_continuation.into(),
                    deferred,
                },
            ),
        })
    }

    pub(super) fn resume_handler_continuation(
        &mut self,
        outer: Continuation,
        deferred: Option<crate::value::ContinuationTokenValue>,
        value: InterpValue,
        span: Span,
    ) -> ControlSignal {
        let continuation = match deferred {
            None => outer,
            Some(token) => match self.scheduler.consume_continuation(
                token,
                self.current_task,
                crate::driver::scheduler::ContinuationTransfer::Resume,
            ) {
                Ok(consumed) => {
                    if let Err(reason) = crate::value::contract::runtime::validate_value(
                        self.checked,
                        self.plan,
                        &value,
                        consumed.output,
                        &self.storage_limits,
                    ) {
                        return ControlSignal::runtime_fault(
                            format!(
                                "continuation resume value violates its checked type: {reason}"
                            ),
                            span,
                        );
                    }
                    consumed.continuation
                }
                Err(error) => return ControlSignal::runtime_fault(error.to_string(), span),
            },
        };
        self.apply_continuation(continuation, value)
    }

    pub(super) fn continue_handle_signal(
        &mut self,
        mut signal: ControlSignal,
        scope_id: HandlerScopeId,
        handlers: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: &mut Frame,
    ) -> ControlSignal {
        loop {
            match signal {
                ControlSignal::Apply(pending) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Apply(pending),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Perform(mut perform) => {
                    if let Err(fault) = self.observe_residual_attempt(&mut perform) {
                        return ControlSignal::Fault(Box::new(fault));
                    }
                    signal = match self.dispatch_handler(*perform.clone(), scope_id, frame) {
                        Some(signal) => signal,
                        None => {
                            return self
                                .suspend_handler_for_perform(*perform, scope_id, span, frame);
                        }
                    };
                }
                ControlSignal::Block(block) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Block(block),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Expr(expr) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Expr(expr),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::ProgramExpr(expr) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::ProgramExpr(expr),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Call(call) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Call(call),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Memory(memory) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Memory(memory),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Session(session) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Session(session),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Console(console) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Console(console),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Command(command) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Command(command),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Model(model) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Model(model),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Host(host) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Host(host),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                ControlSignal::Task(task) => {
                    return self.wrap_handler_boundary_signal(
                        ControlSignal::Task(task),
                        scope_id,
                        handlers,
                        span,
                        frame,
                    );
                }
                other => {
                    if let Err(fault) = self.close_handler_scope(scope_id, span) {
                        return ControlSignal::Fault(Box::new(fault));
                    }
                    return other;
                }
            }
        }
    }

    fn suspend_handler_for_perform(
        &mut self,
        mut perform: PendingPerform,
        scope_id: HandlerScopeId,
        span: Span,
        frame: &Frame,
    ) -> ControlSignal {
        if perform.continuation.handler_scope_occurrences(scope_id) != 0 {
            return ControlSignal::runtime_fault(
                "forwarded handler scope already has a boundary owner",
                span,
            );
        }
        let handlers = self
            .task
            .handler_stack
            .last()
            .expect("forwarded scope")
            .handlers
            .clone();
        if let Err(fault) = self.pop_handler_scope(scope_id, span) {
            return ControlSignal::Fault(Box::new(fault));
        }
        perform.continuation = Continuation::ReenterHandler {
            boundary: Continuation::HandleBoundary {
                scope_id,
                inner: perform.continuation.into(),
                handlers,
                span,
                frame: frame.clone(),
            }
            .into(),
        };
        ControlSignal::pending_perform(perform)
    }

    pub(super) fn reenter_handler(
        &mut self,
        boundary: crate::control::ContinuationLink,
        value: InterpValue,
    ) -> ControlSignal {
        if let Err(fault) = self.enter_saved_handler(&boundary) {
            return ControlSignal::Fault(Box::new(fault));
        }
        self.apply_continuation(boundary.into_value(), value)
    }

    pub(super) fn enter_saved_handler(
        &mut self,
        boundary: &Continuation,
    ) -> Result<(), ExecutionFault> {
        let Continuation::HandleBoundary {
            scope_id,
            handlers,
            span,
            ..
        } = boundary
        else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                item_span(self.checked, self.entry_item),
                "handler reentry requires a saved handler boundary",
            ));
        };
        if self
            .task
            .handler_stack
            .last()
            .is_some_and(|active| active.id >= *scope_id)
        {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::UnhandledRuntimeError,
                *span,
                "handler reentry scope order is invalid",
            ));
        }
        self.task.handler_stack.push(ActiveHandlerRecord {
            id: *scope_id,
            handled_actions: handlers
                .iter()
                .map(|handler| format!("{}.{}", handler.effect_segments.join("."), handler.action))
                .collect(),
            handlers: handlers.clone(),
            span: *span,
        });
        Ok(())
    }

    fn wrap_handler_boundary_signal(
        &self,
        mut signal: ControlSignal,
        scope_id: HandlerScopeId,
        handlers: Vec<ActiveHandlerArmRecord>,
        span: Span,
        frame: &Frame,
    ) -> ControlSignal {
        let continuation = match &mut signal {
            ControlSignal::Apply(pending) => &mut pending.continuation,
            ControlSignal::Block(pending) => &mut pending.continuation,
            ControlSignal::Expr(pending) => &mut pending.continuation,
            ControlSignal::ProgramExpr(pending) => &mut pending.continuation,
            ControlSignal::Call(pending) => &mut pending.continuation,
            ControlSignal::Memory(pending) => &mut pending.continuation,
            ControlSignal::Session(pending) => &mut pending.continuation,
            ControlSignal::Console(pending) => &mut pending.continuation,
            ControlSignal::Command(pending) => &mut pending.continuation,
            ControlSignal::Model(pending) => &mut pending.continuation,
            ControlSignal::Host(pending) => &mut pending.continuation,
            ControlSignal::Perform(pending) => &mut pending.continuation,
            ControlSignal::Task(pending) => match pending.continuation_mut() {
                Some(continuation) => continuation,
                None => return signal,
            },
            _ => return signal,
        };
        match continuation.handler_scope_occurrences(scope_id) {
            0 => {
                let inner = std::mem::replace(continuation, Continuation::BlockValue);
                *continuation = Continuation::HandleBoundary {
                    scope_id,
                    inner: inner.into(),
                    handlers,
                    span,
                    frame: frame.clone(),
                };
                signal
            }
            1 => signal,
            count => ControlSignal::runtime_fault(
                format!(
                    "handler scope {} has {count} continuation boundary owners",
                    scope_id.0
                ),
                span,
            ),
        }
    }

    pub(crate) fn close_handler_scope(
        &mut self,
        scope_id: HandlerScopeId,
        span: Span,
    ) -> Result<(), ExecutionFault> {
        self.pop_handler_scope(scope_id, span)?;
        self.task.close_agent_handler_context(scope_id);
        self.scheduler.close_handler(scope_id).map_err(|error| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::UnhandledRuntimeError,
                span,
                error.to_string(),
            )
        })?;
        Ok(())
    }

    fn pop_handler_scope(
        &mut self,
        scope_id: HandlerScopeId,
        span: Span,
    ) -> Result<(), ExecutionFault> {
        if self.handler_floor != 0 && self.task.handler_stack.len() <= self.handler_floor {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                "handler scope does not belong to the active checked program",
            ));
        }
        let Some(active) = self.task.handler_stack.last() else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::UnhandledRuntimeError,
                span,
                format!(
                    "handler scope stack is empty while closing scope {}",
                    scope_id.0
                ),
            ));
        };
        if active.id != scope_id {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::UnhandledRuntimeError,
                span,
                format!(
                    "handler scope stack mismatch: attempted to close scope {}, but active scope is {}",
                    scope_id.0, active.id.0
                ),
            ));
        }
        self.task.handler_stack.pop();
        Ok(())
    }

    pub(in crate::eval) fn checked_handler_action(
        &self,
        handler: &ActiveHandlerArmRecord,
    ) -> Result<&etas_effects::Effect, ExecutionFault> {
        self.checked
            .effects
            .handler_action_effects
            .get(&handler.arm)
            .ok_or_else(|| {
                ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    handler.span,
                    "handler has no checked canonical action identity",
                )
            })
    }

    pub(in crate::eval) fn handler_matches_perform(
        &self,
        perform: &PendingPerform,
        handler: &ActiveHandlerArmRecord,
        frame: Option<&Frame>,
        memory_target: Option<&crate::control::handler_activation::SourceActionTarget>,
    ) -> Result<bool, ExecutionFault> {
        if self
            .checked
            .hir
            .handler_arms
            .get(handler.arm)
            .is_some_and(|arm| arm.provider)
            && let [pattern] = handler.patterns.as_slice()
            && let Some(etas_hir::HirPat::Literal(HirLiteral::String { value, .. })) =
                self.checked.hir.pats.get(*pattern)
            && !matches!(perform.args.as_slice(), [InterpValue::String(name)] if value == name)
        {
            return Ok(false);
        }
        if is_error_raise_perform(perform) || is_error_raise_handler(handler) {
            return self.error_raise_matches_record(perform, handler, frame);
        }
        if let Some(actual) = self.checked_perform_action(perform)? {
            let effect = self.checked_handler_action(handler)?;
            let mut effect = effect.clone();
            if let Some(frame) = frame
                && let etas_effects::Effect::AppliedAction(instance) = &mut effect
            {
                for arg in &mut instance.args {
                    if let etas_types::EffectArgRef::Type(ty) = arg {
                        *ty = etas_types::substitute_named_params_in_store(
                            &self.checked.type_store,
                            *ty,
                            frame.type_bindings(),
                        )
                        .map_err(|error| {
                            ExecutionFault::new(
                                AnalysisDiagnosticCode::MissingCheckedFact,
                                handler.span,
                                format!("handler selector cannot be instantiated: {error}"),
                            )
                        })?;
                    }
                }
            }
            let coverage = etas_effects::EffectCoverage {
                registry: &self.checked.effect_registry,
                types: &self.checked.type_store,
            };
            if coverage.covers(&effect, &actual) {
                return Ok(true);
            }
            let local_target = memory_target
                .is_none()
                .then(|| self.source_handler_target(perform))
                .flatten();
            return Ok(memory_target
                .or(local_target.as_ref())
                .is_some_and(|target| target.matches_action(self.checked, &effect, &actual)));
        }
        if !action_matches_record(&perform.action, handler) {
            return Ok(false);
        }
        let Some(pattern) = self.checked.types.handler_actions.get(&handler.arm) else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                handler.span,
                "active handler is missing checked action selector facts",
            ));
        };
        if pattern.selectors.is_empty() {
            return Ok(true);
        }
        let Some(expr) = perform.expr else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                perform.span,
                "parameterized action is missing its checked perform expression",
            ));
        };
        let Some(performed) = self.checked.effects.performed_actions.get(&expr) else {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                perform.span,
                "parameterized action is missing its checked selector instance",
            ));
        };
        let coverage = etas_effects::EffectCoverage {
            registry: &self.checked.effect_registry,
            types: &self.checked.type_store,
        };
        Ok(performed
            .summary
            .requested_actions
            .effects
            .iter()
            .any(|effect| {
                let etas_effects::Effect::AppliedAction(instance) = effect else {
                    return false;
                };
                let expected =
                    etas_effects::Effect::AppliedAction(etas_effects::ActionInstanceRef {
                        action: instance.action.clone(),
                        args: pattern.selectors.clone(),
                    });
                coverage.covers(&expected, effect)
            }))
    }

    fn error_raise_matches_record(
        &self,
        perform: &PendingPerform,
        handler: &ActiveHandlerArmRecord,
        frame: Option<&Frame>,
    ) -> Result<bool, ExecutionFault> {
        if perform.error_type.is_none() {
            return Ok(false);
        }
        if perform.action.action != "raise"
            || perform
                .action
                .effect
                .path
                .segments
                .last()
                .is_none_or(|segment| segment.name != "Error")
        {
            return Ok(false);
        }
        if handler.action != "raise"
            || handler
                .effect_segments
                .last()
                .is_none_or(|segment| segment != "Error")
        {
            return Ok(false);
        }
        let missing = |reason| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                handler.span,
                reason,
            )
        };
        let fact = self
            .checked
            .types
            .handler_actions
            .get(&handler.arm)
            .ok_or_else(|| missing("Error handler has no checked action fact".to_owned()))?;
        let [etas_types::EffectArgRef::Type(handler_error)] = fact.selectors.as_slice() else {
            return Err(missing(
                "Error handler has no single checked type selector".to_owned(),
            ));
        };
        let Some(perform_error) = perform.error_type else {
            return Ok(false);
        };
        let frame = frame.ok_or_else(|| {
            missing("Error handler matching requires its lexical type environment".to_owned())
        })?;
        let handler_error = etas_types::substitute_named_params_in_store(
            &self.checked.type_store,
            *handler_error,
            frame.type_bindings(),
        )
        .map_err(|error| {
            missing(format!(
                "Error handler type cannot be instantiated: {error}"
            ))
        })?;
        Ok(type_ids_match(
            &self.checked.type_store,
            perform_error,
            handler_error,
        ))
    }
}

fn handler_rows_compatible(
    coverage: &etas_effects::EffectCoverage<'_>,
    application: &etas_effects::EffectRow,
    value: &etas_effects::EffectRow,
) -> bool {
    if application.effects.is_empty() {
        return value.effects.is_empty();
    }
    !value.effects.is_empty()
        && (coverage.row_covers(application, value) || coverage.row_covers(value, application))
}

fn active_handler_arm(
    arm: HirHandlerArmId,
    handler: &HirHandlerArm,
    body: HirBlockId,
    continuation: Option<SymbolId>,
) -> ActiveHandlerArmRecord {
    ActiveHandlerArmRecord {
        arm,
        effect_segments: handler
            .action
            .effect
            .path
            .segments
            .iter()
            .map(|segment| segment.name.clone())
            .collect(),
        action: handler.action.action.clone(),
        action_symbol: resolved_symbol(&handler.action.action_symbol),
        patterns: handler.patterns.clone(),
        continuation,
        body,
        scope: handler.scope,
        span: handler.span,
    }
}

fn handler_arm_fact_matches_hir(
    handler: &HirHandlerArm,
    fact: &etas_effects::HandlerArmFact,
) -> bool {
    fact.action.action == handler.action.action
        && fact.action.action_symbol == resolved_symbol(&handler.action.action_symbol)
        && fact.action.effect_segments
            == handler
                .action
                .effect
                .path
                .segments
                .iter()
                .map(|segment| segment.name.clone())
                .collect::<Vec<_>>()
}

fn is_error_raise_perform(perform: &PendingPerform) -> bool {
    perform.action.action == "raise"
        && perform
            .action
            .effect
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.name == "Error")
}

fn is_error_raise_handler(handler: &ActiveHandlerArmRecord) -> bool {
    handler.action == "raise"
        && handler
            .effect_segments
            .last()
            .is_some_and(|segment| segment == "Error")
}

fn action_matches_record(left: &ResolvedActionRef, right: &ActiveHandlerArmRecord) -> bool {
    action_symbols_match(&left.action_symbol, right.action_symbol)
}

fn action_symbols_match(left: &ResolveResult, right: Option<SymbolId>) -> bool {
    resolved_symbol(left)
        .is_some_and(|left_symbol| right.is_some_and(|right_symbol| left_symbol == right_symbol))
}

fn type_ids_match(
    store: &etas_types::TypeStore,
    left: etas_types::TypeId,
    right: etas_types::TypeId,
) -> bool {
    if left == right {
        return true;
    }
    match (store.get(left), store.get(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn resolved_symbol(result: &ResolveResult) -> Option<SymbolId> {
    match result {
        ResolveResult::Resolved(symbol) => Some(*symbol),
        _ => None,
    }
}

fn missing_handler_value_fault(span: Span) -> ExecutionFault {
    ExecutionFault::new(
        AnalysisDiagnosticCode::MissingCheckedFact,
        span,
        "handler value execution requires a checked HandlerValueFact",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handler_action_matching_fails_closed_without_resolved_symbol() {
        assert!(
            !action_symbols_match(&ResolveResult::Unresolved, None),
            "handler dispatch must not fall back to matching effect/action text"
        );
    }
}
