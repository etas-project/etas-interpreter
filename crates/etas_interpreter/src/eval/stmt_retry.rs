use super::*;

struct RetryResumeState {
    max_attempts: Option<usize>,
    retry: RetryAttemptRecord,
    body: HirBlockId,
    next_attempt: usize,
    block: HirBlockId,
    next_stmt_index: usize,
    frame: Frame,
}

impl<'a> EvalContext<'a> {
    pub(super) fn execute_retry_stmt(
        &mut self,
        block: HirBlockId,
        stmt_index: usize,
        body: HirBlockId,
        _span: Span,
        max_attempts: Option<usize>,
        frame: &mut Frame,
    ) -> Option<ControlSignal> {
        self.execute_retry_attempt(block, stmt_index, body, 0, max_attempts, frame)
    }

    pub(crate) fn retry_boundary_failure_signal(
        &mut self,
        continuation: Continuation,
        span: Span,
        cause: &crate::control::RetryCause,
    ) -> Option<ControlSignal> {
        self.retry_failure_from_continuation(continuation, span, cause)
    }

    fn retry_failure_from_continuation(
        &mut self,
        continuation: Continuation,
        span: Span,
        cause: &crate::control::RetryCause,
    ) -> Option<ControlSignal> {
        let mut work = vec![continuation];
        while let Some(continuation) = work.pop() {
            match continuation {
                Continuation::RetryAttempt {
                    max_attempts,
                    retry,
                    body,
                    next_attempt,
                    block,
                    next_stmt_index,
                    frame,
                } => {
                    return Some(self.retry_attempt_failed(
                        RetryResumeState {
                            max_attempts,
                            retry,
                            body,
                            next_attempt,
                            block,
                            next_stmt_index,
                            frame,
                        },
                        span,
                        cause,
                    ));
                }
                Continuation::Chain { inner, outer } => {
                    work.push(outer.into_value());
                    work.push(inner.into_value());
                }
                _ => {}
            }
        }
        None
    }

    fn retry_attempt_failed(
        &mut self,
        mut state: RetryResumeState,
        span: Span,
        cause: &crate::control::RetryCause,
    ) -> ControlSignal {
        if self
            .task
            .retry_stack
            .last()
            .is_some_and(|current| current.id == state.retry.id)
        {
            self.task.retry_stack.pop();
        }
        self.events
            .push(WorkflowEvent::RetryAttemptFailed(state.retry.id));

        if let Some(limit) = state.max_attempts
            && state.next_attempt >= limit
        {
            self.events.push(WorkflowEvent::RetryExhausted);
            let model_failure = match cause {
                crate::control::RetryCause::Model(failure) => Some(*failure),
                _ => None,
            };
            return self.raise_budget_error(
                "attempts",
                limit,
                state.next_attempt,
                span,
                model_failure,
            );
        }
        if let crate::control::RetryCause::Model(failure) = cause
            && !failure.retryable
        {
            return ControlSignal::runtime_fault(failure.summary(), span);
        }
        match self.execute_retry_attempt(
            state.block,
            state.next_stmt_index - 1,
            state.body,
            state.next_attempt,
            state.max_attempts,
            &mut state.frame,
        ) {
            Some(signal) => signal,
            None => self.execute_block_from(state.block, state.next_stmt_index, &mut state.frame),
        }
    }

    fn execute_retry_attempt(
        &mut self,
        block: HirBlockId,
        stmt_index: usize,
        body: HirBlockId,
        attempt: usize,
        max_attempts: Option<usize>,
        frame: &mut Frame,
    ) -> Option<ControlSignal> {
        if max_attempts.is_some_and(|limit| attempt >= limit) {
            let span = self.checked.hir.blocks[body].span;
            return Some(self.raise_limit_exhausted(
                "attempts",
                max_attempts.unwrap(),
                attempt,
                span,
            ));
        }
        let retry = RetryAttemptRecord {
            id: RetryAttemptId(self.next_retry),
            ordinal: attempt as u32,
        };
        self.next_retry += 1;
        self.task.retry_stack.push(retry.clone());
        self.events
            .push(WorkflowEvent::RetryAttemptStarted(retry.id));
        let signal = self.execute_block(body, frame);
        match signal {
            ControlSignal::Cancelled(cause) => Some(ControlSignal::Cancelled(cause)),
            signal @ (ControlSignal::Apply(_)
            | ControlSignal::Block(_)
            | ControlSignal::Expr(_)
            | ControlSignal::ProgramExpr(_)
            | ControlSignal::Call(_)
            | ControlSignal::Native(_)
            | ControlSignal::Memory(_)
            | ControlSignal::Session(_)
            | ControlSignal::Perform(_)
            | ControlSignal::Console(_)
            | ControlSignal::Command(_)
            | ControlSignal::Model(_)
            | ControlSignal::Host(_)
            | ControlSignal::Task(_)) => Some(self.pending_retry_signal(
                signal,
                RetryResumeState {
                    max_attempts,
                    retry,
                    body,
                    next_attempt: attempt + 1,
                    block,
                    next_stmt_index: stmt_index + 1,
                    frame: frame.clone(),
                },
            )),
            ControlSignal::Checkpoint(pending) => Some(ControlSignal::Checkpoint(pending)),
            ControlSignal::Return(value) => {
                self.finish_retry_attempt_success(&retry);
                Some(ControlSignal::Return(value))
            }
            ControlSignal::Resume(value) => {
                self.finish_retry_attempt_success(&retry);
                Some(ControlSignal::Resume(value))
            }
            ControlSignal::Finish(value) => {
                self.finish_retry_attempt_success(&retry);
                Some(ControlSignal::Finish(value))
            }
            ControlSignal::Fault(fault) => {
                if self
                    .task
                    .retry_stack
                    .last()
                    .is_some_and(|current| current.id == retry.id)
                {
                    self.task.retry_stack.pop();
                }
                self.events
                    .push(WorkflowEvent::RetryAttemptFailed(retry.id));
                Some(ControlSignal::Fault(fault))
            }
            ControlSignal::Break => {
                self.finish_retry_attempt_success(&retry);
                Some(ControlSignal::Break)
            }
            ControlSignal::Continue => {
                self.finish_retry_attempt_success(&retry);
                Some(ControlSignal::Continue)
            }
            ControlSignal::Value(_) => {
                self.finish_retry_attempt_success(&retry);
                None
            }
        }
    }

    fn pending_retry_signal(
        &mut self,
        signal: ControlSignal,
        state: RetryResumeState,
    ) -> ControlSignal {
        let continuation = Continuation::RetryAttempt {
            max_attempts: state.max_attempts,
            retry: state.retry,
            body: state.body,
            next_attempt: state.next_attempt,
            block: state.block,
            next_stmt_index: state.next_stmt_index,
            frame: state.frame,
        };
        compose_signal_continuation(signal, continuation)
    }
}
