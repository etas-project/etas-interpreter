use super::*;
use crate::value::iteration::IterationSource;
use std::collections::HashSet;

#[derive(Clone)]
pub(crate) struct ForLoopResume {
    pub max_iterations: Option<usize>,
    pub pat: etas_hir::HirPatId,
    pub source: Option<IterationSource>,
    pub next_index: usize,
    pub body: HirBlockId,
    pub loop_scope: HashSet<SymbolId>,
    pub span: Span,
}

pub(super) struct WhileLoopResume {
    pub iteration_budget: Option<super::limit::IterationBudget>,
    pub value: InterpValue,
    pub cond: HirExprId,
    pub body: HirBlockId,
    pub resume_after_body: bool,
    pub span: Span,
}

impl<'a> EvalContext<'a> {
    pub(super) fn execute_loop(
        &mut self,
        stmt: etas_hir::HirStmtId,
        frame: &mut Frame,
    ) -> ControlSignal {
        match self.checked.hir.stmts[stmt] {
            etas_hir::HirStmt::For {
                pat,
                iter,
                body,
                span,
            } => self.execute_for_loop(pat, iter, body, span, None, frame),
            etas_hir::HirStmt::While { cond, body, span } => {
                self.continue_while_loop(cond, body, span, None, frame)
            }
            _ => unreachable!("checked loop statement"),
        }
    }

    pub(super) fn execute_for_loop(
        &mut self,
        pat: etas_hir::HirPatId,
        iter: HirExprId,
        body: HirBlockId,
        span: Span,
        max_iterations: Option<usize>,
        frame: &mut Frame,
    ) -> ControlSignal {
        let loop_scope = frame.snapshot_symbols();
        if self.plan.dispatch.accesses().iterator(iter).is_some() {
            let state = super::source_iteration::SourceForLoopResume {
                max_iterations,
                iter,
                pat,
                source: None,
                awaiting_step: false,
                next_index: 0,
                body,
                loop_scope,
                span,
            };
            return match self.eval_expr(iter, frame) {
                ControlSignal::Value(value) => self.resume_source_for_loop(state, value, frame),
                signal => compose_signal_continuation(signal, state.continuation(frame.clone())),
            };
        }
        if self.checked.hir.source_standard_types {
            return ControlSignal::missing_checked_fact(
                "source for-loop has no prepared source iterator",
                span,
            );
        }
        let iterable = match self.eval_expr(iter, frame) {
            ControlSignal::Value(value) => value,
            signal @ (ControlSignal::Apply(_)
            | ControlSignal::Checkpoint(_)
            | ControlSignal::Block(_)
            | ControlSignal::Expr(_)
            | ControlSignal::ProgramExpr(_)
            | ControlSignal::Call(_)
            | ControlSignal::Native(_)
            | ControlSignal::Perform(_)
            | ControlSignal::Memory(_)
            | ControlSignal::Session(_)
            | ControlSignal::Console(_)
            | ControlSignal::Command(_)
            | ControlSignal::Model(_)
            | ControlSignal::Host(_)
            | ControlSignal::Task(_)) => {
                return compose_signal_continuation(
                    signal,
                    Continuation::ForLoop {
                        max_iterations,
                        pat,
                        source: None,
                        next_index: 0,
                        body,
                        loop_scope,
                        span,
                        frame: frame.clone(),
                    },
                );
            }
            ControlSignal::Return(value) => return ControlSignal::Return(value),
            ControlSignal::Resume(value) => return ControlSignal::Resume(value),
            ControlSignal::Finish(value) => return ControlSignal::Finish(value),
            ControlSignal::Break => return ControlSignal::Break,
            ControlSignal::Fault(fault) => return ControlSignal::Fault(fault),
            ControlSignal::Cancelled(cause) => return ControlSignal::Cancelled(cause),
            ControlSignal::Continue => return ControlSignal::Continue,
        };
        self.resume_for_loop(
            ForLoopResume {
                max_iterations,
                pat,
                source: None,
                next_index: 0,
                body,
                loop_scope,
                span,
            },
            iterable,
            frame,
        )
    }

    pub(super) fn resume_for_loop(
        &mut self,
        mut state: ForLoopResume,
        iterable_or_body_value: InterpValue,
        frame: &mut Frame,
    ) -> ControlSignal {
        let source = match state.source.take() {
            Some(source) => source,
            None => match IterationSource::new(iterable_or_body_value) {
                Ok(source) => source,
                Err(message) => return ControlSignal::invalid_arguments(message, state.span),
            },
        };
        self.continue_for_loop(state, source, frame)
    }

    fn continue_for_loop(
        &mut self,
        state: ForLoopResume,
        source: IterationSource,
        frame: &mut Frame,
    ) -> ControlSignal {
        if source.is_text_sequence() {
            if state
                .max_iterations
                .is_some_and(|limit| state.next_index >= limit)
            {
                frame.cleanup_to(&state.loop_scope);
                return ControlSignal::Value(InterpValue::Unit);
            }
            return ControlSignal::pending_native(
                crate::intrinsic::pure::PendingNativeWork::start_iteration(
                    state,
                    source,
                    frame.clone(),
                ),
            );
        }
        let ForLoopResume {
            max_iterations,
            pat,
            source: _,
            next_index,
            body,
            loop_scope,
            span,
        } = state;
        let mut index = next_index;
        loop {
            if max_iterations.is_some_and(|limit| index >= limit) {
                break;
            }
            let value = match source.get(index) {
                Ok(Some(value)) => value,
                Ok(None) => break,
                Err(message) => {
                    frame.cleanup_to(&loop_scope);
                    return ControlSignal::missing_checked_fact(message, span);
                }
            };
            index += 1;
            if let Err(fault) = self.bind_pattern(pat, value, frame, span) {
                frame.cleanup_to(&loop_scope);
                return ControlSignal::Fault(Box::new(fault));
            }
            match self.execute_block(body, frame) {
                ControlSignal::Cancelled(cause) => return ControlSignal::Cancelled(cause),
                ControlSignal::Value(_) => {}
                ControlSignal::Break => {
                    frame.cleanup_to(&loop_scope);
                    return ControlSignal::Value(InterpValue::Unit);
                }
                ControlSignal::Continue => continue,
                ControlSignal::Return(value) => {
                    frame.cleanup_to(&loop_scope);
                    return ControlSignal::Return(value);
                }
                ControlSignal::Resume(value) => {
                    frame.cleanup_to(&loop_scope);
                    return ControlSignal::Resume(value);
                }
                ControlSignal::Finish(value) => {
                    frame.cleanup_to(&loop_scope);
                    return ControlSignal::Finish(value);
                }
                ControlSignal::Fault(fault) => {
                    frame.cleanup_to(&loop_scope);
                    return ControlSignal::Fault(fault);
                }
                signal @ (ControlSignal::Apply(_)
                | ControlSignal::Memory(_)
                | ControlSignal::Session(_)
                | ControlSignal::Checkpoint(_)
                | ControlSignal::Block(_)
                | ControlSignal::Expr(_)
                | ControlSignal::ProgramExpr(_)
                | ControlSignal::Call(_)
                | ControlSignal::Native(_)
                | ControlSignal::Perform(_)
                | ControlSignal::Console(_)
                | ControlSignal::Command(_)
                | ControlSignal::Model(_)
                | ControlSignal::Host(_)
                | ControlSignal::Task(_)) => {
                    return self.wrap_loop_body_signal(
                        signal,
                        Continuation::ForLoop {
                            max_iterations,
                            pat,
                            source: Some(Box::new(source)),
                            next_index: index,
                            body,
                            loop_scope,
                            span,
                            frame: frame.clone(),
                        },
                    );
                }
            }
        }
        frame.cleanup_to(&loop_scope);
        ControlSignal::Value(InterpValue::Unit)
    }

    pub(crate) fn resume_native_for_loop(
        &mut self,
        mut state: ForLoopResume,
        source: IterationSource,
        value: Option<InterpValue>,
        frame: &mut Frame,
    ) -> ControlSignal {
        let Some(value) = value else {
            frame.cleanup_to(&state.loop_scope);
            return ControlSignal::Value(InterpValue::Unit);
        };
        state.next_index += 1;
        if let Err(fault) = self.bind_pattern(state.pat, value, frame, state.span) {
            frame.cleanup_to(&state.loop_scope);
            return ControlSignal::Fault(Box::new(fault));
        }
        match self.execute_block(state.body, frame) {
            ControlSignal::Value(_) | ControlSignal::Continue => {
                self.continue_for_loop(state, source, frame)
            }
            ControlSignal::Break => {
                frame.cleanup_to(&state.loop_scope);
                ControlSignal::Value(InterpValue::Unit)
            }
            ControlSignal::Return(value) => {
                frame.cleanup_to(&state.loop_scope);
                ControlSignal::Return(value)
            }
            ControlSignal::Resume(value) => {
                frame.cleanup_to(&state.loop_scope);
                ControlSignal::Resume(value)
            }
            ControlSignal::Finish(value) => {
                frame.cleanup_to(&state.loop_scope);
                ControlSignal::Finish(value)
            }
            ControlSignal::Fault(fault) => {
                frame.cleanup_to(&state.loop_scope);
                ControlSignal::Fault(fault)
            }
            ControlSignal::Cancelled(cause) => ControlSignal::Cancelled(cause),
            signal @ (ControlSignal::Apply(_)
            | ControlSignal::Memory(_)
            | ControlSignal::Session(_)
            | ControlSignal::Checkpoint(_)
            | ControlSignal::Block(_)
            | ControlSignal::Expr(_)
            | ControlSignal::ProgramExpr(_)
            | ControlSignal::Call(_)
            | ControlSignal::Native(_)
            | ControlSignal::Perform(_)
            | ControlSignal::Console(_)
            | ControlSignal::Command(_)
            | ControlSignal::Model(_)
            | ControlSignal::Host(_)
            | ControlSignal::Task(_)) => self.wrap_loop_body_signal(
                signal,
                Continuation::ForLoop {
                    max_iterations: state.max_iterations,
                    pat: state.pat,
                    source: Some(Box::new(source)),
                    next_index: state.next_index,
                    body: state.body,
                    loop_scope: state.loop_scope,
                    span: state.span,
                    frame: frame.clone(),
                },
            ),
        }
    }

    fn wrap_loop_body_signal(
        &mut self,
        signal: ControlSignal,
        continuation: Continuation,
    ) -> ControlSignal {
        compose_signal_continuation(signal, continuation)
    }

    pub(super) fn continue_while_loop(
        &mut self,
        cond: HirExprId,
        body: HirBlockId,
        span: Span,
        mut iteration_budget: Option<super::limit::IterationBudget>,
        frame: &mut Frame,
    ) -> ControlSignal {
        if iteration_budget.is_none()
            && self.can_inline_step()
            && let Some(crate::plan::ExpressionRoute::ScalarLoop(plan)) =
                self.plan.prepared_program().expression_routes.get(&cond)
            && plan.body == body
            && !self.task.residual.mirror.borrow().has_scopes()
            && let Some(result) = plan.evaluate(frame, self.runtime.safe_points.remaining_quantum())
        {
            if let Err(fault) = self.runtime.safe_points.consume_work(
                self.runtime.execution_limits,
                || self.task.host_budget(),
                span,
                result.work,
            ) {
                return ControlSignal::Fault(Box::new(fault));
            }
            let finished = result.finished;
            plan.commit(result, frame);
            if finished {
                return ControlSignal::Value(InterpValue::Unit);
            }
            // The next condition returns to the machine at the exhausted quantum.
        }
        loop {
            let condition = match self.eval_expr(cond, frame) {
                ControlSignal::Value(value) => value,
                signal @ (ControlSignal::Apply(_)
                | ControlSignal::Checkpoint(_)
                | ControlSignal::Block(_)
                | ControlSignal::Expr(_)
                | ControlSignal::ProgramExpr(_)
                | ControlSignal::Call(_)
                | ControlSignal::Native(_)
                | ControlSignal::Perform(_)
                | ControlSignal::Memory(_)
                | ControlSignal::Session(_)
                | ControlSignal::Console(_)
                | ControlSignal::Command(_)
                | ControlSignal::Model(_)
                | ControlSignal::Host(_)
                | ControlSignal::Task(_)) => {
                    return compose_signal_continuation(
                        signal,
                        Continuation::WhileLoop {
                            iteration_budget,
                            cond,
                            body,
                            resume_after_body: false,
                            span,
                            frame: frame.clone(),
                        },
                    );
                }
                ControlSignal::Return(value) => return ControlSignal::Return(value),
                ControlSignal::Resume(value) => return ControlSignal::Resume(value),
                ControlSignal::Finish(value) => return ControlSignal::Finish(value),
                ControlSignal::Fault(fault) => return ControlSignal::Fault(fault),
                ControlSignal::Cancelled(cause) => return ControlSignal::Cancelled(cause),
                ControlSignal::Break => return ControlSignal::Break,
                ControlSignal::Continue => return ControlSignal::Continue,
            };
            let condition = match self.expect_bool(condition, span) {
                Ok(condition) => condition,
                Err(fault) => return ControlSignal::Fault(Box::new(fault)),
            };
            if !condition {
                return ControlSignal::Value(InterpValue::Unit);
            }
            if let Some(signal) = self.consume_loop_iteration(&mut iteration_budget, span) {
                return signal;
            }
            match self.execute_block(body, frame) {
                ControlSignal::Value(_) => {}
                ControlSignal::Break => return ControlSignal::Value(InterpValue::Unit),
                ControlSignal::Continue => continue,
                ControlSignal::Return(value) => return ControlSignal::Return(value),
                ControlSignal::Resume(value) => return ControlSignal::Resume(value),
                ControlSignal::Finish(value) => return ControlSignal::Finish(value),
                ControlSignal::Fault(fault) => return ControlSignal::Fault(fault),
                ControlSignal::Cancelled(cause) => return ControlSignal::Cancelled(cause),
                signal @ (ControlSignal::Apply(_)
                | ControlSignal::Memory(_)
                | ControlSignal::Session(_)
                | ControlSignal::Checkpoint(_)
                | ControlSignal::Block(_)
                | ControlSignal::Expr(_)
                | ControlSignal::ProgramExpr(_)
                | ControlSignal::Call(_)
                | ControlSignal::Native(_)
                | ControlSignal::Perform(_)
                | ControlSignal::Console(_)
                | ControlSignal::Command(_)
                | ControlSignal::Model(_)
                | ControlSignal::Host(_)
                | ControlSignal::Task(_)) => {
                    return self.wrap_loop_body_signal(
                        signal,
                        Continuation::WhileLoop {
                            iteration_budget,
                            cond,
                            body,
                            resume_after_body: true,
                            span,
                            frame: frame.clone(),
                        },
                    );
                }
            }
        }
    }

    pub(super) fn resume_while_loop(
        &mut self,
        mut state: WhileLoopResume,
        frame: &mut Frame,
    ) -> ControlSignal {
        if state.resume_after_body {
            return self.continue_while_loop(
                state.cond,
                state.body,
                state.span,
                state.iteration_budget,
                frame,
            );
        }
        let condition = match self.expect_bool(state.value, state.span) {
            Ok(condition) => condition,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        if !condition {
            return ControlSignal::Value(InterpValue::Unit);
        }
        if let Some(signal) = self.consume_loop_iteration(&mut state.iteration_budget, state.span) {
            return signal;
        }
        match self.execute_block(state.body, frame) {
            ControlSignal::Value(_) | ControlSignal::Continue => self.continue_while_loop(
                state.cond,
                state.body,
                state.span,
                state.iteration_budget,
                frame,
            ),
            ControlSignal::Break => ControlSignal::Value(InterpValue::Unit),
            ControlSignal::Return(value) => ControlSignal::Return(value),
            ControlSignal::Resume(value) => ControlSignal::Resume(value),
            ControlSignal::Finish(value) => ControlSignal::Finish(value),
            ControlSignal::Fault(fault) => ControlSignal::Fault(fault),
            ControlSignal::Cancelled(cause) => ControlSignal::Cancelled(cause),
            signal @ (ControlSignal::Apply(_)
            | ControlSignal::Memory(_)
            | ControlSignal::Session(_)
            | ControlSignal::Checkpoint(_)
            | ControlSignal::Block(_)
            | ControlSignal::Expr(_)
            | ControlSignal::ProgramExpr(_)
            | ControlSignal::Call(_)
            | ControlSignal::Native(_)
            | ControlSignal::Perform(_)
            | ControlSignal::Console(_)
            | ControlSignal::Command(_)
            | ControlSignal::Model(_)
            | ControlSignal::Host(_)
            | ControlSignal::Task(_)) => self.wrap_loop_body_signal(
                signal,
                Continuation::WhileLoop {
                    iteration_budget: state.iteration_budget,
                    cond: state.cond,
                    body: state.body,
                    resume_after_body: true,
                    span: state.span,
                    frame: frame.clone(),
                },
            ),
        }
    }
}
