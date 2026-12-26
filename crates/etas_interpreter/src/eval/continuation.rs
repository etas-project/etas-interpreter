use super::*;

impl<'a> EvalContext<'a> {
    pub(super) fn resume_perform(
        &mut self,
        perform: PendingPerform,
        value: InterpValue,
    ) -> ControlSignal {
        self.apply_continuation(perform.continuation, value)
    }

    pub(crate) fn propagate_perform_signal(
        &mut self,
        mut perform: PendingPerform,
    ) -> ControlSignal {
        let continuation = std::mem::replace(&mut perform.continuation, Continuation::BlockValue);
        self.apply_perform_to_continuation(perform, continuation)
    }

    fn apply_perform_to_continuation(
        &mut self,
        mut perform: PendingPerform,
        continuation: Continuation,
    ) -> ControlSignal {
        perform.continuation = Continuation::BlockValue;
        let mut signal = ControlSignal::pending_perform(perform);
        let mut work = vec![continuation];

        while let Some(continuation) = work.pop() {
            match continuation {
                Continuation::Chain { inner, outer } => {
                    work.push(outer.into_value());
                    work.push(inner.into_value());
                }
                Continuation::HandleBoundary {
                    scope_id,
                    inner,
                    handlers,
                    span,
                    frame,
                } if !matches!(*inner, Continuation::BlockValue) => {
                    work.push(Continuation::HandleBoundary {
                        scope_id,
                        inner: Continuation::BlockValue.into(),
                        handlers,
                        span,
                        frame,
                    });
                    work.push(inner.into_value());
                }
                Continuation::RestoreModelPolicy { previous, inner }
                    if !matches!(*inner, Continuation::BlockValue)
                        && matches!(&signal, ControlSignal::Perform(pending) if pending.error_type.is_some()) =>
                {
                    work.push(Continuation::RestoreModelPolicy {
                        previous,
                        inner: Continuation::BlockValue.into(),
                    });
                    work.push(inner.into_value());
                }
                continuation => {
                    signal = match signal {
                        ControlSignal::Perform(mut pending) => match continuation {
                            Continuation::CompleteRecordConstruction(guard)
                                if pending.error_type.is_some() =>
                            {
                                match guard.abort() {
                                    Ok(()) => ControlSignal::Perform(pending),
                                    Err(error) => ControlSignal::runtime_fault(
                                        error.to_string(),
                                        pending.span,
                                    ),
                                }
                            }
                            Continuation::PublishAgentConstruction {
                                initialization,
                                span,
                            } if pending.error_type.is_some() => match initialization.abort() {
                                Ok(()) => ControlSignal::Perform(pending),
                                Err(error) => ControlSignal::runtime_fault(error.to_string(), span),
                            },
                            Continuation::CommitReceiver { lease, span, .. } => {
                                lease.abort();
                                if pending.error_type.is_some() {
                                    ControlSignal::Perform(pending)
                                } else {
                                    ControlSignal::invalid_arguments(
                                        "updating method attempted to suspend",
                                        span,
                                    )
                                }
                            }
                            Continuation::FinishReceiver { .. } if pending.error_type.is_some() => {
                                ControlSignal::Perform(pending)
                            }
                            Continuation::AgentExecutionState(previous) => {
                                let active = self.agent_execution_state();
                                self.restore_agent_context((*previous).clone());
                                pending.continuation = Continuation::AgentExecutionScope {
                                    state: Box::new(active),
                                    inner: pending.continuation.into(),
                                };
                                ControlSignal::Perform(pending)
                            }
                            Continuation::RestoreModelPolicy { previous, .. }
                                if pending.error_type.is_some() =>
                            {
                                self.task.model_policy = *previous;
                                ControlSignal::Perform(pending)
                            }
                            Continuation::ScopeExit {
                                block,
                                keep,
                                guard,
                                mut frame,
                            } if pending.error_type.is_some() => self.finish_scope_signal(
                                block,
                                &mut frame,
                                keep,
                                guard,
                                ControlSignal::Perform(pending),
                            ),
                            Continuation::TryExpr {
                                expr,
                                result_type,
                                span,
                            } => {
                                if self.can_capture_error_raise(expr, result_type, &pending) {
                                    self.capture_error_raise(expr, result_type, &pending, span)
                                } else {
                                    pending.continuation = compose_continuation(
                                        pending.continuation,
                                        Continuation::TryExpr {
                                            expr,
                                            result_type,
                                            span,
                                        },
                                    );
                                    ControlSignal::Perform(pending)
                                }
                            }
                            Continuation::HandleBoundary {
                                scope_id,
                                inner: _,
                                handlers,
                                span,
                                mut frame,
                            } => self.continue_handle_signal(
                                ControlSignal::Perform(pending),
                                scope_id,
                                handlers,
                                span,
                                &mut frame,
                            ),
                            Continuation::ResidualScope(scope) if pending.error_type.is_some() => {
                                match self.residual_exit_signal(
                                    &scope,
                                    crate::control::residual::ResidualExitKind::ErrorPropagation,
                                    ControlSignal::Value(InterpValue::Unit),
                                ) {
                                    ControlSignal::Fault(fault) => ControlSignal::Fault(fault),
                                    _ => ControlSignal::Perform(pending),
                                }
                            }
                            continuation => {
                                pending.continuation =
                                    compose_continuation(pending.continuation, continuation);
                                ControlSignal::Perform(pending)
                            }
                        },
                        signal => self.continue_chain_signal(signal, continuation),
                    };
                }
            }
        }

        signal
    }

    pub(crate) fn continue_chain_signal(
        &mut self,
        signal: ControlSignal,
        outer: Continuation,
    ) -> ControlSignal {
        match signal {
            ControlSignal::Apply(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Apply(pending)
            }
            ControlSignal::Value(value) => self.apply_continuation(outer, value),
            ControlSignal::Return(value) => self.propagate_return_to_continuation(value, outer),
            ControlSignal::Checkpoint(pending) => ControlSignal::Checkpoint(pending),
            ControlSignal::Block(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Block(pending)
            }
            ControlSignal::Memory(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Memory(pending)
            }
            ControlSignal::Session(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Session(pending)
            }
            ControlSignal::Perform(pending) => {
                let mut pending = *pending;
                pending.continuation = compose_continuation(pending.continuation, outer);
                self.propagate_perform_signal(pending)
            }
            ControlSignal::Console(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Console(pending)
            }
            ControlSignal::Command(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Command(pending)
            }
            ControlSignal::Model(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Model(pending)
            }
            ControlSignal::Host(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Host(pending)
            }
            ControlSignal::Task(pending) => {
                compose_signal_continuation(ControlSignal::Task(pending), outer)
            }
            ControlSignal::Call(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Call(pending)
            }
            signal @ ControlSignal::Native(_) => compose_signal_continuation(signal, outer),
            ControlSignal::Expr(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::Expr(pending)
            }
            ControlSignal::ProgramExpr(mut pending) => {
                pending.continuation = compose_continuation(pending.continuation, outer);
                ControlSignal::ProgramExpr(pending)
            }
            ControlSignal::Resume(value) => self.propagate_resume_to_continuation(value, outer),
            ControlSignal::Finish(value) => self.propagate_finish_to_continuation(value, outer),
            ControlSignal::Fault(fault) => ControlSignal::Fault(fault),
            ControlSignal::Cancelled(cause) => ControlSignal::Cancelled(cause),
            signal @ (ControlSignal::Break | ControlSignal::Continue) => {
                if let Continuation::RetryAttempt { retry, .. } = &outer {
                    self.finish_retry_attempt_success(retry);
                    signal
                } else {
                    self.propagate_loop_control_to_continuation(signal, outer)
                }
            }
        }
    }

    fn propagate_return_to_continuation(
        &mut self,
        value: InterpValue,
        continuation: Continuation,
    ) -> ControlSignal {
        self.apply_continuation_input(continuation, ContinuationInput::Return(value))
    }

    pub(crate) fn propagate_return_frame(
        &mut self,
        value: InterpValue,
        continuation: Continuation,
    ) -> ControlSignal {
        match continuation {
            Continuation::ScopeExit {
                block,
                keep,
                guard,
                mut frame,
            } => self.finish_scope_signal(
                block,
                &mut frame,
                keep,
                guard,
                ControlSignal::Return(value),
            ),
            Continuation::DefaultArguments(state) => self.resume_default_argument(*state, value),
            Continuation::FinishReceiver {
                outcome,
                frame,
                symbol,
                span,
            } => match frame.get(symbol) {
                Some(receiver) => {
                    outcome.store(receiver);
                    ControlSignal::Return(value)
                }
                None => {
                    ControlSignal::missing_checked_fact("final updating receiver is missing", span)
                }
            },
            Continuation::CommitReceiver { lease, .. } => {
                lease.abort();
                ControlSignal::Return(value)
            }
            Continuation::AgentExecutionScope { state, inner } => {
                let continuation = self.agent_scope_continuation(*state, inner.into_value());
                self.propagate_return_to_continuation(value, continuation)
            }
            Continuation::AgentExecutionState(previous) => {
                self.restore_agent_context(*previous);
                ControlSignal::Return(value)
            }
            Continuation::Chain { .. } => {
                unreachable!("EvalMachine must flatten continuation chains")
            }
            Continuation::CallBoundary { outer, .. } => {
                self.apply_continuation(outer.into_value(), value)
            }
            Continuation::HandleBoundary { scope_id, span, .. } => {
                match self.close_handler_scope(scope_id, span) {
                    Ok(()) => ControlSignal::Return(value),
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                }
            }
            Continuation::RetryAttempt { retry, .. } => {
                self.finish_retry_attempt_success(&retry);
                ControlSignal::Return(value)
            }
            Continuation::ResidualScope(scope) => self.residual_exit_signal(
                &scope,
                crate::control::residual::ResidualExitKind::Return,
                ControlSignal::Return(value),
            ),
            Continuation::RestoreModelPolicy { previous, inner } => {
                self.task.model_policy = *previous;
                self.propagate_return_to_continuation(value, inner.into_value())
            }
            Continuation::ScopedModelPolicy { policy, inner } => {
                let previous = std::mem::replace(&mut self.task.model_policy, *policy);
                self.propagate_return_to_continuation(
                    value,
                    compose_continuation(
                        inner.into_value(),
                        Continuation::RestoreModelPolicy {
                            previous: Box::new(previous),
                            inner: Continuation::BlockValue.into(),
                        },
                    ),
                )
            }
            _ => ControlSignal::Return(value),
        }
    }

    fn propagate_resume_to_continuation(
        &mut self,
        value: InterpValue,
        continuation: Continuation,
    ) -> ControlSignal {
        self.apply_continuation_input(continuation, ContinuationInput::Resume(value))
    }

    pub(crate) fn propagate_resume_frame(
        &mut self,
        value: InterpValue,
        continuation: Continuation,
    ) -> ControlSignal {
        match continuation {
            Continuation::ScopeExit {
                block,
                keep,
                guard,
                mut frame,
            } => self.finish_scope_signal(
                block,
                &mut frame,
                keep,
                guard,
                ControlSignal::Resume(value),
            ),
            Continuation::AgentExecutionScope { state, inner } => {
                let continuation = self.agent_scope_continuation(*state, inner.into_value());
                self.propagate_resume_to_continuation(value, continuation)
            }
            Continuation::AgentExecutionState(previous) => {
                self.restore_agent_context(*previous);
                ControlSignal::Resume(value)
            }
            Continuation::Chain { .. } => {
                unreachable!("EvalMachine must flatten continuation chains")
            }
            Continuation::HandlerDispatch { outer, deferred } => self.resume_handler_continuation(
                outer.into_value(),
                deferred,
                value,
                crate::diagnostics::item_span(self.checked, self.entry_item),
            ),
            Continuation::HandleBoundary {
                scope_id,
                inner,
                handlers,
                span,
                mut frame,
            } => {
                if matches!(*inner, Continuation::BlockValue) {
                    self.continue_handle_signal(
                        ControlSignal::Resume(value),
                        scope_id,
                        handlers,
                        span,
                        &mut frame,
                    )
                } else {
                    let boundary = Continuation::HandleBoundary {
                        scope_id,
                        inner: Continuation::BlockValue.into(),
                        handlers,
                        span,
                        frame,
                    };
                    self.propagate_resume_to_continuation(
                        value,
                        compose_continuation(inner.into_value(), boundary),
                    )
                }
            }
            Continuation::RestoreModelPolicy { previous, inner } => {
                self.task.model_policy = *previous;
                self.propagate_resume_to_continuation(value, inner.into_value())
            }
            Continuation::ResidualScope(scope) => self.residual_exit_signal(
                &scope,
                crate::control::residual::ResidualExitKind::NonLocalReturn,
                ControlSignal::Resume(value),
            ),
            _ => ControlSignal::Resume(value),
        }
    }

    fn propagate_finish_to_continuation(
        &mut self,
        value: InterpValue,
        continuation: Continuation,
    ) -> ControlSignal {
        self.apply_continuation_input(continuation, ContinuationInput::Finish(value))
    }

    pub(crate) fn propagate_finish_frame(
        &mut self,
        value: InterpValue,
        continuation: Continuation,
    ) -> ControlSignal {
        match continuation {
            Continuation::ScopeExit {
                block,
                keep,
                guard,
                mut frame,
            } => self.finish_scope_signal(
                block,
                &mut frame,
                keep,
                guard,
                ControlSignal::Finish(value),
            ),
            Continuation::CommitReceiver { lease, .. } => {
                lease.abort();
                ControlSignal::Finish(value)
            }
            Continuation::AgentExecutionScope { state, inner } => {
                let continuation = self.agent_scope_continuation(*state, inner.into_value());
                self.propagate_finish_to_continuation(value, continuation)
            }
            Continuation::AgentExecutionState(previous) => {
                self.restore_agent_context(*previous);
                ControlSignal::Finish(value)
            }
            Continuation::Chain { .. } => {
                unreachable!("EvalMachine must flatten continuation chains")
            }
            Continuation::HandlerDispatch { deferred, .. } => {
                if let Some(token) = deferred
                    && let Err(error) = self
                        .scheduler
                        .dispose_continuation(token, self.current_task)
                {
                    ControlSignal::runtime_fault(
                        error.to_string(),
                        crate::diagnostics::item_span(self.checked, self.entry_item),
                    )
                } else {
                    ControlSignal::Finish(value)
                }
            }
            Continuation::HandleBoundary { scope_id, span, .. } => {
                match self.close_handler_scope(scope_id, span) {
                    Ok(()) => ControlSignal::Value(value),
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                }
            }
            Continuation::RetryAttempt { retry, .. } => {
                self.finish_retry_attempt_success(&retry);
                ControlSignal::Finish(value)
            }
            Continuation::RestoreModelPolicy { previous, inner } => {
                self.task.model_policy = *previous;
                self.propagate_finish_to_continuation(value, inner.into_value())
            }
            Continuation::ResidualScope(scope) => self.residual_exit_signal(
                &scope,
                crate::control::residual::ResidualExitKind::HandlerFinish,
                ControlSignal::Finish(value),
            ),
            _ => ControlSignal::Finish(value),
        }
    }

    pub(crate) fn propagate_loop_control_to_continuation(
        &mut self,
        signal: ControlSignal,
        continuation: Continuation,
    ) -> ControlSignal {
        debug_assert!(matches!(
            signal,
            ControlSignal::Break | ControlSignal::Continue
        ));
        let input = match signal {
            ControlSignal::Break => ContinuationInput::Break,
            ControlSignal::Continue => ContinuationInput::Continue,
            _ => unreachable!("loop-control propagation requires break or continue"),
        };
        self.apply_continuation_input(continuation, input)
    }

    pub(crate) fn propagate_loop_control_frame(
        &mut self,
        signal: ControlSignal,
        continuation: Continuation,
    ) -> ControlSignal {
        match continuation {
            Continuation::ScopeExit {
                block,
                keep,
                guard,
                mut frame,
            } => self.finish_scope_signal(block, &mut frame, keep, guard, signal),
            Continuation::Chain { .. } => {
                unreachable!("EvalMachine must flatten continuation chains")
            }
            continuation @ (Continuation::ForLoop { .. }
            | Continuation::SourceForLoop { .. }
            | Continuation::WhileLoop { .. }) => match signal {
                ControlSignal::Continue => self.apply_continuation(continuation, InterpValue::Unit),
                ControlSignal::Break => ControlSignal::Value(InterpValue::Unit),
                _ => unreachable!("loop-control propagation requires break or continue"),
            },
            Continuation::HandleBoundary { scope_id, span, .. } => {
                match self.close_handler_scope(scope_id, span) {
                    Ok(()) => signal,
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                }
            }
            Continuation::RetryAttempt { retry, .. } => {
                self.finish_retry_attempt_success(&retry);
                signal
            }
            Continuation::ResidualScope(scope) => self.residual_exit_signal(
                &scope,
                crate::control::residual::ResidualExitKind::NonLocalReturn,
                signal,
            ),
            Continuation::RestoreModelPolicy { previous, inner } => {
                self.task.model_policy = *previous;
                self.propagate_loop_control_to_continuation(signal, inner.into_value())
            }
            _ => signal,
        }
    }

    pub(super) fn apply_continuation(
        &mut self,
        continuation: Continuation,
        value: InterpValue,
    ) -> ControlSignal {
        if self.execution_limits.max_steps.is_none()
            && matches!(continuation, Continuation::BlockValue)
        {
            return ControlSignal::Value(value);
        }
        self.apply_continuation_input(continuation, ContinuationInput::Value(value))
    }

    fn apply_continuation_input(
        &mut self,
        continuation: Continuation,
        input: ContinuationInput,
    ) -> ControlSignal {
        ControlSignal::pending_continuation(PendingContinuation {
            continuation,
            input,
        })
    }

    pub(crate) fn apply_continuation_frame(
        &mut self,
        continuation: Continuation,
        value: InterpValue,
    ) -> ControlSignal {
        match continuation {
            Continuation::DefaultArguments(state) => self.resume_default_argument(*state, value),
            Continuation::FinishReceiver {
                outcome,
                frame,
                symbol,
                span,
            } => match frame.get(symbol) {
                Some(receiver) => {
                    outcome.store(receiver);
                    ControlSignal::Value(value)
                }
                None => {
                    ControlSignal::missing_checked_fact("final updating receiver is missing", span)
                }
            },
            Continuation::CommitReceiver {
                lease,
                outcome,
                span,
            } => match outcome.take().and_then(|receiver| lease.commit(receiver)) {
                Ok(()) => ControlSignal::Value(value),
                Err(reason) => ControlSignal::missing_checked_fact(reason, span),
            },
            Continuation::AgentExecutionScope { state, inner } => {
                let continuation = self.agent_scope_continuation(*state, inner.into_value());
                self.apply_continuation(continuation, value)
            }
            Continuation::PackExistential { expr, frame } => self.pack_existential(
                expr,
                value,
                &frame.bindings_at(
                    &self.checked.hir,
                    &self.plan.dispatch,
                    etas_hir::HirOwner::Expr(expr),
                ),
            ),
            Continuation::PriorityQueueUpdate(state) => {
                self.continue_priority_update(*state, value)
            }
            Continuation::OrderedSearch(state) => self.continue_ordered_search(*state, value),
            Continuation::ValueEquality(state) => self.continue_value_equality(*state, value),
            Continuation::StorageTransfer(state) => self.continue_storage_transfer(*state, value),
            Continuation::ModelStepProviderData(state) => {
                self.complete_model_step_provider_data(*state, value)
            }
            Continuation::StreamReadReduction(state) => self.continue_stream_read(*state, value),
            Continuation::FileReadReduction(state) => self.continue_file_read(*state, value),
            Continuation::DirectoryListReduction(state) => {
                self.continue_directory_list(*state, value)
            }
            Continuation::ContinueBlock {
                block,
                next_stmt_index,
                mut frame,
            } => self.execute_block_from(block, next_stmt_index, &mut frame),
            Continuation::Bind {
                block,
                next_stmt_index,
                pat,
                span,
                mut frame,
            } => match self.bind_pattern(pat, value, &mut frame, span) {
                Ok(()) => self.execute_block_from(block, next_stmt_index, &mut frame),
                Err(fault) => ControlSignal::Fault(Box::new(fault)),
            },
            Continuation::Assign {
                block,
                next_stmt_index,
                target,
                span,
                mut frame,
            } => self
                .assign_target_in_block(block, next_stmt_index, target, value, &mut frame, span)
                .unwrap_or_else(|| self.execute_block_from(block, next_stmt_index, &mut frame)),
            Continuation::AssignTargetIndex {
                block,
                next_stmt_index,
                root_symbol,
                segments,
                components,
                next_component_index,
                new_value,
                span,
                mut frame,
            } => match self.finish_assign_target_index(
                crate::eval::assign_place::FinishAssignTargetIndex {
                    root_symbol,
                    segments,
                    components,
                    next_component_index,
                    index_value: value,
                    new_value: *new_value,
                    block,
                    next_stmt_index,
                    span,
                },
                &mut frame,
            ) {
                Ok(()) => self.execute_block_from(block, next_stmt_index, &mut frame),
                Err(signal) => *signal,
            },
            Continuation::FieldReceiver {
                expr,
                field,
                span,
                frame,
            } => self.complete_field_receiver(expr, value, &field, span, &frame),
            Continuation::Unary { op, span } => match self.eval_unary_value(op, value, span) {
                Ok(value) => ControlSignal::Value(value),
                Err(fault) => ControlSignal::Fault(Box::new(fault)),
            },
            Continuation::BinaryLeft {
                op,
                rhs,
                span,
                mut frame,
            } => self.resume_binary_left(op, value, rhs, span, &mut frame),
            Continuation::BinaryRight { op, left, span } => {
                if matches!(
                    op,
                    etas_hir::HirBinaryOp::AndAnd | etas_hir::HirBinaryOp::OrOr
                ) {
                    match self.finish_binary_right(op, *left, value, span) {
                        Ok(value) => ControlSignal::Value(value),
                        Err(fault) => ControlSignal::Fault(Box::new(fault)),
                    }
                } else {
                    self.eval_binary_with_equality(op, *left, value, span)
                }
            }
            Continuation::AggregateElement {
                expr,
                next_index,
                mut values,
                mut frame,
            } => {
                values.push(value);
                self.resume_expr_sequence(expr, next_index, values, &mut frame)
            }
            Continuation::ListConsHead {
                tail,
                span,
                mut frame,
            } => self.resume_list_cons_head(value, tail, span, &mut frame),
            Continuation::ListConsTail { head, span } => self.finish_list_cons(*head, value, span),
            Continuation::RangeStart {
                end,
                bounds,
                mut frame,
            } => self.resume_range_start(value, end, bounds, &mut frame),
            Continuation::RangeEnd { start, bounds } => self.finish_range(*start, value, bounds),
            Continuation::RecordField {
                expr,
                nominal_type: _,
                variant_symbol: _,
                next_index,
                mut values,
                mut frame,
            } => {
                let Some(HirExpr::Record(record)) = self.checked.hir.exprs.get(expr) else {
                    return ControlSignal::missing_checked_fact(
                        "record continuation is missing its checked construction expression",
                        item_span(self.checked, self.entry_item),
                    );
                };
                if next_index == 0 && record.base.is_some() {
                    return match self.plan.records.retained_update_fields(expr, &value) {
                        Ok(values) => self.resume_record_fields(expr, 0, values, &mut frame),
                        Err(reason) => ControlSignal::missing_checked_fact(reason, record.span),
                    };
                }
                let Some(etas_hir::HirFieldInit::Named { name, .. }) = next_index
                    .checked_sub(1)
                    .and_then(|index| record.fields.get(index))
                else {
                    return ControlSignal::missing_checked_fact(
                        "record field continuation does not point at a named field",
                        item_span(self.checked, self.entry_item),
                    );
                };
                values.push((name.to_string(), value));
                self.resume_record_fields(expr, next_index, values, &mut frame)
            }
            Continuation::MapKey {
                expr,
                index,
                values,
                mut frame,
            } => self.resume_map_key_value(expr, index, values, value, &mut frame),
            Continuation::MapValue {
                expr,
                index,
                key,
                values,
                mut frame,
            } => self.resume_map_value(expr, index, values, *key, value, &mut frame),
            Continuation::IndexBase {
                expr,
                index,
                span,
                mut frame,
            } => self.resume_index_base(expr, value, index, span, &mut frame),
            Continuation::IndexValue {
                expr, base, span, ..
            } => self.eval_index_value(expr, *base, value, span),
            Continuation::SliceBase { eval, mut frame } => {
                self.resume_slice_base(eval, value, &mut frame)
            }
            Continuation::SliceStart {
                eval,
                base,
                mut frame,
            } => self.resume_slice_start(eval, *base, value, &mut frame),
            Continuation::SliceEnd {
                eval,
                base,
                start,
                frame,
            } => self.eval_checked_slice_value(eval, *base, *start, value, &frame),
            Continuation::MethodReceiver {
                expr,
                method,
                type_args,
                args,
                span,
                mut frame,
            } => self.eval_method_on_receiver(
                crate::eval::method::MethodDispatch {
                    expr,
                    method: &method,
                    type_args: &type_args,
                    args: &args,
                    span,
                },
                value,
                &mut frame,
            ),
            Continuation::PromptValueMethodArg {
                messages,
                method,
                role,
                allow_plain_system_content,
                span,
            } => self.finish_prompt_value_method_arg(
                messages,
                &method,
                role,
                allow_plain_system_content,
                value,
                span,
            ),
            Continuation::CalleeEval {
                call,
                args,
                span,
                mut frame,
            } => match value {
                InterpValue::Callable(target) => {
                    let target =
                        match self.specialize_call_target_for_call(call, target, &frame, span) {
                            Ok(target) => target,
                            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
                        };
                    self.resume_call_args(
                        CallArgsState {
                            call,
                            target: Some(target),
                            args,
                            start_arg_index: 0,
                            evaluated_args: Vec::new(),
                            span,
                        },
                        &mut frame,
                    )
                }
                other => {
                    let message = format!("callee is not a callable runtime value: {:?}", other);
                    ControlSignal::invalid_arguments(message, span)
                }
            },
            Continuation::PipelineStageTarget {
                expr,
                next_stage_index,
                mut targets,
                span,
                mut frame,
            } => match value {
                InterpValue::Callable(target) => {
                    targets.push(target);
                    self.resume_pipeline_stage_compose(
                        expr,
                        next_stage_index,
                        targets,
                        span,
                        &mut frame,
                    )
                }
                other => {
                    let message = format!(
                        "pipeline stage is not a callable runtime value: {:?}",
                        other
                    );
                    ControlSignal::invalid_arguments(message, span)
                }
            },
            Continuation::CallArgs {
                call,
                target,
                args,
                next_arg_index,
                mut evaluated_args,
                span,
                mut frame,
            } => {
                evaluated_args.push(value);
                self.resume_call_args(
                    CallArgsState {
                        call,
                        target,
                        args,
                        start_arg_index: next_arg_index,
                        evaluated_args,
                        span,
                    },
                    &mut frame,
                )
            }
            Continuation::VariantArgs {
                variant_symbol,
                args,
                next_arg_index,
                mut evaluated_args,
                span,
                mut frame,
            } => {
                evaluated_args.push(value);
                self.resume_variant_args(
                    variant_symbol,
                    args,
                    next_arg_index,
                    evaluated_args,
                    span,
                    &mut frame,
                )
            }
            Continuation::PerformArgs {
                expr,
                action,
                type_args,
                args,
                next_arg_index,
                mut evaluated_args,
                span,
                mut frame,
            } => {
                evaluated_args.push(value);
                self.resume_perform_args(
                    PerformArgsResume {
                        expr,
                        action: *action,
                        type_args,
                        args,
                        start_arg_index: next_arg_index,
                        evaluated_args,
                        span,
                    },
                    &mut frame,
                )
            }
            Continuation::IfExpr {
                then_block,
                else_branch,
                span,
                mut frame,
            } => self.resume_if_expr(value, then_block, else_branch, span, &mut frame),
            Continuation::IfStmt {
                block,
                next_stmt_index,
                then_block,
                else_branch,
                span,
                mut frame,
            } => self.resume_if_stmt(
                IfStmtResume {
                    cond_value: value,
                    block,
                    next_stmt_index,
                    then_block,
                    else_branch,
                    span,
                },
                &mut frame,
            ),
            Continuation::MatchExpr {
                arms,
                span,
                mut frame,
            } => self.resume_match_expr(value, &arms, span, &mut frame),
            Continuation::MatchStmt {
                block,
                next_stmt_index,
                arms,
                span,
                mut frame,
            } => self.resume_match_stmt(value, block, next_stmt_index, &arms, span, &mut frame),
            Continuation::HandleHandler {
                handle_expr,
                body,
                handler,
                span,
                mut frame,
            } => self.resume_handle_handler(handle_expr, body, handler, span, value, &mut frame),
            Continuation::PipelineInput {
                expr,
                span,
                mut frame,
            } => self.resume_pipeline_input(expr, value, span, &mut frame),
            Continuation::PipelineTarget {
                expr,
                input,
                span,
                frame,
            } => match value {
                InterpValue::Callable(CallTarget::Composed(targets)) => self
                    .execute_call_target_at(
                        CallTarget::Composed(targets),
                        vec![*input],
                        span,
                        Some(crate::control::CallSite {
                            receiver_update: None,
                            kind: crate::control::CallSiteKind::Pipeline { expr },
                            frame,
                            composition: None,
                            task_callback: None,
                        }),
                    ),
                other => {
                    let message = format!(
                        "pipeline stages did not evaluate to a composed callable: {other:?}"
                    );
                    ControlSignal::invalid_arguments(message, span)
                }
            },
            Continuation::ComposedCall {
                remaining,
                next_index,
                span,
                site,
            } => self.resume_composed_call(value, remaining, next_index, span, site),
            Continuation::RestoreModelPolicy { previous, inner } => {
                self.task.model_policy = *previous;
                self.apply_continuation(inner.into_value(), value)
            }
            Continuation::AgentExecutionState(previous) => {
                self.restore_agent_context(*previous);
                ControlSignal::Value(value)
            }
            Continuation::AgentControllerStep(state) => {
                self.resume_agent_controller_step(state, value)
            }
            Continuation::AgentControllerTool(state) => {
                self.resume_agent_controller_tool(state, value)
            }
            Continuation::CallBoundary { outer, .. } => {
                self.apply_continuation(outer.into_value(), value)
            }
            Continuation::ForLoop {
                max_iterations,
                pat,
                source,
                next_index,
                body,
                loop_scope,
                span,
                mut frame,
            } => self.resume_for_loop(
                crate::eval::loop_control::ForLoopResume {
                    max_iterations,
                    pat,
                    source: source.map(|source| *source),
                    next_index,
                    body,
                    loop_scope,
                    span,
                },
                value,
                &mut frame,
            ),
            Continuation::SourceForLoop {
                max_iterations,
                iter,
                pat,
                source,
                awaiting_step,
                next_index,
                body,
                loop_scope,
                span,
                mut frame,
            } => self.resume_source_for_loop(
                super::source_iteration::SourceForLoopResume {
                    max_iterations,
                    iter,
                    pat,
                    source: source.map(|value| *value),
                    awaiting_step,
                    next_index,
                    body,
                    loop_scope,
                    span,
                },
                value,
                &mut frame,
            ),
            Continuation::WhileLoop {
                iteration_budget,
                cond,
                body,
                resume_after_body,
                span,
                mut frame,
            } => self.resume_while_loop(
                crate::eval::loop_control::WhileLoopResume {
                    iteration_budget,
                    value,
                    cond,
                    body,
                    resume_after_body,
                    span,
                },
                &mut frame,
            ),
            Continuation::RetryAttempt {
                max_attempts: _,
                retry,
                body: _,
                next_attempt: _,
                block,
                next_stmt_index,
                mut frame,
            } => {
                if self
                    .task
                    .retry_stack
                    .last()
                    .is_some_and(|current| current.id == retry.id)
                {
                    self.task.retry_stack.pop();
                }
                self.events
                    .push(WorkflowEvent::RetryAttemptSucceeded(retry.id));
                let _ = value;
                self.execute_block_from(block, next_stmt_index, &mut frame)
            }
            Continuation::TryExpr {
                expr,
                result_type,
                span,
            } => self.resume_try_expr(expr, result_type, value, span),
            Continuation::MemoryClearDeleteAll {
                region_stable_id,
                path,
                span,
            } => match value {
                InterpValue::List(keys) => self.resume_memory_clear_delete_keys(
                    region_stable_id,
                    path,
                    keys.snapshot(),
                    0,
                    span,
                ),
                other => {
                    let message = format!(
                        "memory clear expected key-list result from scan, got {:?}",
                        other
                    );
                    ControlSignal::runtime_fault(message, span)
                }
            },
            Continuation::ValidateCompileResult { definition, span } => {
                match self.validate_compile_handler_result(&definition, &value, span) {
                    Ok(()) => ControlSignal::Value(value),
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                }
            }
            Continuation::ValidateFileOpenResult {
                result_type,
                mode,
                span,
            } => match self.source_file_stream(&value, result_type, span) {
                Ok(file) if file.mode() == mode => ControlSignal::Value(value),
                Ok(_) => ControlSignal::invalid_arguments(
                    "Fs.open handler resumed with a different file mode",
                    span,
                ),
                Err(fault) => ControlSignal::Fault(Box::new(fault)),
            },
            Continuation::MemoryClearDeleteNext {
                region_stable_id,
                path,
                remaining_keys,
                next_index,
                span,
            } => self.resume_memory_clear_delete_keys(
                region_stable_id,
                path,
                remaining_keys,
                next_index,
                span,
            ),
            Continuation::HandlerDispatch { outer, deferred } => {
                if deferred.is_some() {
                    if let Some(token) = deferred {
                        let _ = self
                            .scheduler
                            .dispose_continuation(token, self.current_task);
                    }
                    ControlSignal::runtime_fault(
                        "handler arm completed without resume, finish, or continuation transfer",
                        crate::diagnostics::item_span(self.checked, self.entry_item),
                    )
                } else {
                    self.apply_continuation(outer.into_value(), value)
                }
            }
            Continuation::ReenterHandler { boundary } => self.reenter_handler(boundary, value),
            Continuation::HandleBoundary {
                scope_id,
                inner,
                handlers,
                span,
                mut frame,
            } => {
                if matches!(*inner, Continuation::BlockValue) {
                    self.continue_handle_signal(
                        ControlSignal::Value(value),
                        scope_id,
                        handlers,
                        span,
                        &mut frame,
                    )
                } else {
                    let boundary = Continuation::HandleBoundary {
                        scope_id,
                        inner: Continuation::BlockValue.into(),
                        handlers,
                        span,
                        frame,
                    };
                    self.apply_continuation(
                        compose_continuation(inner.into_value(), boundary),
                        value,
                    )
                }
            }
            Continuation::AgentInference {
                expr,
                span,
                model_policy,
            } => self.with_scoped_model_policy(*model_policy, |this| {
                this.perform_agent_inference(expr, value, span)
            }),
            Continuation::ScopedModelPolicy { policy, inner } => {
                let previous = std::mem::replace(&mut self.task.model_policy, *policy);
                self.apply_continuation(
                    compose_continuation(
                        inner.into_value(),
                        Continuation::RestoreModelPolicy {
                            previous: Box::new(previous),
                            inner: Continuation::BlockValue.into(),
                        },
                    ),
                    value,
                )
            }
            Continuation::Chain { .. } => {
                unreachable!("EvalMachine must flatten continuation chains")
            }
            Continuation::ToolInvocationResult(invocation) => {
                self.complete_tool_invocation(*invocation, value)
            }
            Continuation::ToolInvocationStart(_)
            | Continuation::ModelTextNext(_)
            | Continuation::ProgramResume(_)
            | Continuation::TaskResume(_) => ControlSignal::missing_checked_fact(
                "program continuation must be resumed by its owning evaluation machine",
                crate::diagnostics::item_span(self.checked, self.entry_item),
            ),
            Continuation::ResidualScope(scope) => {
                let span = crate::diagnostics::item_span(self.checked, self.entry_item);
                match self.exit_residual_scope(
                    &scope,
                    crate::control::residual::ResidualExitKind::Return,
                    span,
                ) {
                    Ok(()) => ControlSignal::Value(value),
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                }
            }
            Continuation::ResidualOutcome(tag) => {
                let span = crate::diagnostics::item_span(self.checked, self.entry_item);
                match self.complete_residual_attempt(&tag, &value, span) {
                    Ok(()) => ControlSignal::Value(value),
                    Err(fault) => ControlSignal::Fault(Box::new(fault)),
                }
            }
            Continuation::Return => ControlSignal::Return(value),
            Continuation::Resume => ControlSignal::Resume(value),
            Continuation::Finish => ControlSignal::Finish(value),
            Continuation::ScopeExit {
                block,
                keep,
                guard,
                mut frame,
            } => self.finish_scope_signal(
                block,
                &mut frame,
                keep,
                guard,
                ControlSignal::Value(value),
            ),
            Continuation::PublishAgentConstruction {
                initialization,
                span,
            } => {
                match self
                    .scheduler
                    .publish_agent_construction(&initialization, value)
                {
                    Ok(reference) => {
                        for event in self.scheduler.take_agent_events() {
                            self.events.push(event);
                        }
                        self.start_autonomous_main(reference, span)
                    }
                    Err(error) => ControlSignal::runtime_fault(error.to_string(), span),
                }
            }
            Continuation::CompleteRecordConstruction(guard) => {
                guard.publish();
                ControlSignal::Value(value)
            }
            Continuation::RestoreHandlerArms { scope_id, handlers } => {
                match self.task.restore_handler_arms(scope_id, handlers) {
                    Ok(()) => ControlSignal::Value(value),
                    Err(reason) => ControlSignal::runtime_fault(
                        reason,
                        item_span(self.checked, self.entry_item),
                    ),
                }
            }
            Continuation::BlockValue => ControlSignal::Value(value),
        }
    }

    pub(super) fn finish_retry_attempt_success(
        &mut self,
        retry: &crate::orchestration::RetryAttemptRecord,
    ) {
        if self
            .task
            .retry_stack
            .last()
            .is_some_and(|current| current.id == retry.id)
        {
            self.task.retry_stack.pop();
        }
        self.events
            .push(WorkflowEvent::RetryAttemptSucceeded(retry.id));
    }

    fn with_scoped_model_policy(
        &mut self,
        policy: crate::eval::limit::ScopedPolicy,
        f: impl FnOnce(&mut Self) -> ControlSignal,
    ) -> ControlSignal {
        let previous = std::mem::replace(&mut self.task.model_policy, policy.clone());
        let signal = f(self);
        self.task.model_policy = previous;
        self.scope_model_policy_signal(signal, policy)
    }

    pub(super) fn scope_model_policy_signal(
        &mut self,
        signal: ControlSignal,
        policy: crate::eval::limit::ScopedPolicy,
    ) -> ControlSignal {
        match signal {
            ControlSignal::Apply(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Apply(pending)
            }
            ControlSignal::Expr(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Expr(pending)
            }
            ControlSignal::ProgramExpr(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::ProgramExpr(pending)
            }
            ControlSignal::Call(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Call(pending)
            }
            ControlSignal::Memory(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Memory(pending)
            }
            ControlSignal::Session(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Session(pending)
            }
            ControlSignal::Perform(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Perform(pending)
            }
            ControlSignal::Console(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Console(pending)
            }
            ControlSignal::Command(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Command(pending)
            }
            ControlSignal::Model(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Model(pending)
            }
            ControlSignal::Host(mut pending) => {
                pending.continuation =
                    scoped_model_policy_continuation(policy, pending.continuation);
                ControlSignal::Host(pending)
            }
            other => other,
        }
    }
}

fn scoped_model_policy_continuation(
    policy: crate::eval::limit::ScopedPolicy,
    inner: Continuation,
) -> Continuation {
    Continuation::ScopedModelPolicy {
        policy: Box::new(policy),
        inner: inner.into(),
    }
}
