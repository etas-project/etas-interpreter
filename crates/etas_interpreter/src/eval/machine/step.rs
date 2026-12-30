use etas_core::AnalysisDiagnosticCode;

use crate::{
    control::{
        Continuation, ContinuationInput, ControlSignal, ExecutionFault, residual::ResidualExitKind,
    },
    eval::EvalContext,
    eval::machine::{
        budget::check_call_budget,
        frame::{BlockFrame, CallFrame, EvalFrame, ExprFrame},
        state::{EvalMachine, MachineInput, MachinePoll, PendingBoundary},
    },
};

#[cfg(test)]
mod tests;

macro_rules! local_continuation {
    ($frame:expr, $span:expr) => {
        match $frame.into_continuation() {
            Ok(continuation) => continuation,
            Err(reason) => return machine_fault(reason, $span),
        }
    };
}

impl EvalMachine {
    fn poll_native_input(
        &mut self,
        ctx: &mut EvalContext<'_>,
        mut pending: Box<crate::control::PendingNative>,
        step_span: etas_core::Span,
    ) -> Option<ControlSignal> {
        // A loop over a bound iterator can enter native work without a call
        // frame. Install its caller once, even if polling yields repeatedly.
        if let Some(continuation) = pending.continuation.take() {
            self.push_continuation_frames(continuation.into_value());
        }
        match pending.work.poll(ctx.plan.dispatch.pure_abi()) {
            Ok(crate::intrinsic::pure::NativeWorkPoll::Ready(value)) => {
                Some(ControlSignal::Value(value))
            }
            Ok(crate::intrinsic::pure::NativeWorkPoll::IterationReady(value)) => {
                let Some((state, source, mut frame)) = pending.work.into_iteration() else {
                    return Some(ControlSignal::missing_checked_fact(
                        "native iteration completed without loop state",
                        step_span,
                    ));
                };
                Some(ctx.resume_native_for_loop(state, source, value, &mut frame))
            }
            Ok(crate::intrinsic::pure::NativeWorkPoll::Pending) => {
                self.input = Some(MachineInput::Signal(ControlSignal::Native(pending)));
                None
            }
            Err(error) => Some(match pending.work.call() {
                Some(call) => ctx.complete_pure_intrinsic(call, Err(error), step_span),
                None => ControlSignal::missing_checked_fact(
                    format!("native text iteration failed: {error:?}"),
                    step_span,
                ),
            }),
        }
    }

    pub(crate) fn has_native_input(&self) -> bool {
        matches!(
            self.input,
            Some(MachineInput::Signal(ControlSignal::Native(_)))
        )
    }

    /// Complete the admitted pure kernel without polling language continuations.
    pub(crate) async fn drain_native_input(
        &mut self,
        ctx: &mut EvalContext<'_>,
    ) -> Option<etas_host::execution::CancellationCause> {
        let span = crate::diagnostics::item_span(ctx.checked, ctx.entry_item);
        while self.has_native_input() {
            if let Some(signal) = ctx.cancellation_signal(span) {
                match signal {
                    ControlSignal::Cancelled(cause) => return Some(cause),
                    signal => {
                        self.resume(signal);
                        return None;
                    }
                }
            }
            if let Err(fault) = ctx.consume_execution_step() {
                self.resume(ControlSignal::Fault(Box::new(fault)));
                return None;
            }
            let Some(MachineInput::Signal(ControlSignal::Native(pending))) = self.input.take()
            else {
                unreachable!("native input is owned by this machine")
            };
            if let Some(signal) = self.poll_native_input(ctx, pending, span) {
                self.resume(signal);
            } else {
                tokio::task::yield_now().await;
            }
        }
        None
    }
    pub(crate) fn run_until_yield(&mut self, ctx: &mut EvalContext<'_>) -> MachinePoll {
        loop {
            match self.abandon_cancelled_agent_handler(ctx) {
                Ok(true) => return MachinePoll::ProgramChanged,
                Ok(false) => {}
                Err(fault) => return MachinePoll::Fault(fault),
            }
            let poll = self.run_until_boundary(ctx);
            if matches!(poll, MachinePoll::Cancelled(_)) {
                match self.abandon_cancelled_agent_handler(ctx) {
                    Ok(true) => return MachinePoll::ProgramChanged,
                    Ok(false) => {}
                    Err(fault) => return MachinePoll::Fault(fault),
                }
            }
            match &poll {
                MachinePoll::Fault(_) | MachinePoll::Cancelled(_) => {
                    ctx.task.receiver_updates.abort_all()
                }
                MachinePoll::CooperativeYield if ctx.task.receiver_updates.is_held() => continue,
                MachinePoll::Yield(boundary) if ctx.task.receiver_updates.is_held() => {
                    ctx.task.receiver_updates.abort_all();
                    if !matches!(boundary, PendingBoundary::Perform(pending) if pending.error_type.is_some())
                    {
                        return machine_fault(
                            "updating method attempted to suspend",
                            ctx.limit_span,
                        );
                    }
                }
                _ => {}
            }
            return poll;
        }
    }

    fn run_until_boundary(&mut self, ctx: &mut EvalContext<'_>) -> MachinePoll {
        for guard in self
            .pending_record_constructions
            .drain(..)
            .filter_map(|weak| weak.upgrade())
        {
            ctx.task.register_record_construction(&guard);
        }
        let step_span = crate::diagnostics::item_span(ctx.checked, ctx.entry_item);
        if let Some(scope) = &self.program_scope
            && (!std::sync::Arc::ptr_eq(ctx.checked, scope.program())
                || ctx.handler_floor != scope.handler_floor)
        {
            return machine_fault(
                "evaluation machine revision disagrees with the active checked program scope",
                step_span,
            );
        }
        // A previously produced fault remains primary if stop races its delivery.
        if let Some(MachineInput::Signal(ControlSignal::Fault(_))) = &self.input {
            if let Some(MachineInput::Signal(ControlSignal::Fault(fault))) = self.input.take() {
                return MachinePoll::Fault(*fault);
            }
        }
        if let Some(poll) = scheduling_poll(ctx.scheduling_decision(step_span)) {
            if !matches!(poll, MachinePoll::CooperativeYield)
                || !matches!(self.input.as_ref(), Some(MachineInput::Signal(signal)) if !durable_yield_input(signal))
            {
                return poll;
            }
        }
        let mirror = ctx.task.residual.mirror.clone();
        self.join_residual_mirror(&mirror);
        for guard in self
            .pending_record_constructions
            .drain(..)
            .filter_map(|weak| weak.upgrade())
        {
            ctx.task.register_record_construction(&guard);
        }
        let Some(input) = self.input.take() else {
            return machine_fault(
                "evaluation machine was polled without a start or resume input".to_owned(),
                crate::diagnostics::item_span(ctx.checked, ctx.entry_item),
            );
        };
        let mut signal = match input {
            MachineInput::EnterProgram { call, args, span } => {
                self.start_program_body(ctx, call, args, span)
            }
            MachineInput::Signal(signal) => signal,
            MachineInput::ModelText { id, text, wait } => {
                match self.deliver_model_text(ctx, id, text, wait) {
                    Ok(signal) => signal,
                    Err(poll) => return poll,
                }
            }
            MachineInput::ModelResult(result) => match self.resume_model_host_result(ctx, result) {
                Ok(signal) => signal,
                Err(poll) => return poll,
            },
            MachineInput::ToolResult(result) => match self.resume_native_tool_result(ctx, result) {
                Ok(signal) => signal,
                Err(poll) => return poll,
            },
            MachineInput::SourceToolApproved => match self.resume_native_tool_approved(ctx) {
                Ok(signal) => signal,
                Err(poll) => return poll,
            },
        };
        loop {
            if let ControlSignal::Fault(fault) = signal {
                return MachinePoll::Fault(*fault);
            }
            if let Some(poll) = scheduling_poll(ctx.scheduling_decision(step_span)) {
                if !matches!(poll, MachinePoll::CooperativeYield) || durable_yield_input(&signal) {
                    self.input = Some(MachineInput::Signal(signal));
                    return poll;
                }
            }
            if let Some(span) = signal.requested_operation_span(step_span)
                // Typed errors may be caught by a local `?` or handler. The
                // PureBoundary frame rejects them if they escape that scope.
                && !matches!(&signal, ControlSignal::Perform(pending) if pending.error_type.is_some())
                && self
                    .stack
                    .iter()
                    .any(|frame| matches!(frame, EvalFrame::PureBoundary(_)))
            {
                return MachinePoll::Fault(ExecutionFault::new(
                    AnalysisDiagnosticCode::InvalidArguments,
                    span,
                    "pure comparison cannot request effects or Host operations",
                ));
            }
            if let Err(fault) = ctx.consume_execution_step() {
                return MachinePoll::Fault(fault);
            }
            if let Some(EvalFrame::Handler(handler)) = self.stack.last()
                && matches!(*handler.inner, Continuation::BlockValue)
                && (matches!(
                    signal,
                    ControlSignal::Value(_)
                        | ControlSignal::Return(_)
                        | ControlSignal::Finish(_)
                        | ControlSignal::Break
                        | ControlSignal::Continue
                ) || matches!(&signal, ControlSignal::Perform(pending) if pending.error_type.is_some()))
            {
                use crate::driver::scheduler::HandlerExit;
                let abort = matches!(signal, ControlSignal::Finish(_) | ControlSignal::Perform(_));
                match ctx
                    .scheduler
                    .handler_exit(ctx.task.task_scope, handler.scope_id, abort)
                {
                    Ok(HandlerExit::Ready) => {}
                    Ok(HandlerExit::Wait(task)) => {
                        self.input = Some(MachineInput::Signal(signal));
                        return MachinePoll::Yield(PendingBoundary::Task(Box::new(
                            crate::control::PendingTaskControl::JoinHandlerChild {
                                task,
                                span: step_span,
                            },
                        )));
                    }
                    Ok(HandlerExit::Raise(child)) => {
                        match ctx.scheduler.handler_error(child, ctx.checked) {
                            Ok(error) => signal = ControlSignal::pending_perform(error),
                            Err(reason) => return machine_fault(reason, step_span),
                        }
                    }
                    Err(error) => return machine_fault(error.to_string(), step_span),
                }
            }
            signal = match signal {
                ControlSignal::Apply(pending) => {
                    let pending = *pending;
                    let Some(first) = self.push_outer_continuation_frames(pending.continuation)
                    else {
                        return machine_fault(
                            "evaluation machine received an empty continuation sequence".to_owned(),
                            crate::diagnostics::item_span(ctx.checked, ctx.entry_item),
                        );
                    };
                    match pending.input {
                        ContinuationInput::Value(value) => {
                            if let Continuation::ModelTextNext(next) = first {
                                return self.wait_for_model_text(ctx, next, value);
                            }
                            if let Continuation::TaskResume(continuation) = first {
                                return self.resume_task_handler(ctx, continuation, value);
                            }
                            if let Continuation::ProgramResume(continuation) = first {
                                return self.resume_program_continuation(ctx, continuation, value);
                            }
                            if let Continuation::ToolInvocationStart(invocation) = first {
                                match self.begin_tool_invocation(ctx, invocation) {
                                    Ok(signal) => signal,
                                    Err(poll) => return poll,
                                }
                            } else {
                                if let Continuation::ProgramResume(continuation) = first {
                                    return self.resume_program_continuation(
                                        ctx,
                                        continuation,
                                        value,
                                    );
                                }
                                ctx.apply_continuation_frame(first, value)
                            }
                        }
                        ContinuationInput::Return(value) => {
                            ctx.propagate_return_frame(value, first)
                        }
                        ContinuationInput::Resume(value) => {
                            ctx.propagate_resume_frame(value, first)
                        }
                        ContinuationInput::Finish(value) => {
                            ctx.propagate_finish_frame(value, first)
                        }
                        ContinuationInput::Break => {
                            ctx.propagate_loop_control_frame(ControlSignal::Break, first)
                        }
                        ContinuationInput::Continue => {
                            ctx.propagate_loop_control_frame(ControlSignal::Continue, first)
                        }
                        ContinuationInput::RetryFailure { span, cause } => {
                            match self.propagate_retry_failure(ctx, first, span, cause) {
                                Ok(signal) => signal,
                                Err(poll) => return poll,
                            }
                        }
                    }
                }
                ControlSignal::Checkpoint(pending) => {
                    let pending = *pending;
                    self.push_continuation_frames(pending.continuation);
                    self.resume(ControlSignal::Value(crate::value::InterpValue::Unit));
                    return MachinePoll::Yield(PendingBoundary::Checkpoint {
                        label: pending.label,
                        span: step_span,
                    });
                }
                ControlSignal::Block(pending) => {
                    let mut pending = *pending;
                    self.push_continuation_frames(pending.continuation);
                    if let Some(context) = pending.agent_context.take() {
                        let previous = ctx.enter_agent_context(context);
                        self.push_continuation_frames(Continuation::AgentExecutionState(Box::new(
                            previous,
                        )));
                    }
                    if let Some(activation) = pending.residual.take() {
                        match ctx.activate_residual_scope(*activation, step_span) {
                            Ok(scope) => {
                                let invocation = crate::eval::residual::invocation_counter(
                                    scope.borrow().invocation().as_bytes(),
                                );
                                if let Err(reason) = invocation.and_then(|invocation| {
                                    pending.frame.bind_residual_invocation(invocation)
                                }) {
                                    return machine_fault(reason, step_span);
                                }
                                self.push_frame(EvalFrame::ResidualScope(scope));
                            }
                            Err(fault) => return MachinePoll::Fault(fault),
                        }
                    }
                    // ContinueBlock reenters the same activation after a statement.
                    // Its original scope boundary retains the entry bindings;
                    // introducing another boundary would treat live locals as outer.
                    let active_scope = self
                        .stack
                        .iter()
                        .rev()
                        .take_while(|entry| {
                            // A different call activation cannot own this block's frame.
                            !matches!(entry, EvalFrame::Call(_) | EvalFrame::ProgramReturn(_))
                        })
                        .any(|entry| {
                            let continuation = match entry {
                                EvalFrame::Block(frame) => &frame.continuation,
                                EvalFrame::Continuation(frame) => &frame.continuation,
                                _ => return false,
                            };
                            matches!(continuation,
                            Continuation::ScopeExit { block, frame, guard, .. }
                                if *block == pending.block
                                    && frame.capture_identity() == pending.frame.capture_identity()
                                    && guard.as_ref().is_none_or(|guard| !guard.is_closed()))
                        });
                    if !active_scope {
                        let keep = pending.frame.scope_symbols();
                        let guard =
                            ctx.plan
                                .closures
                                .owns_mutable_captures(pending.block)
                                .then(|| {
                                    crate::control::ScopeExitGuard::new(
                                        pending.frame.clone(),
                                        keep.clone(),
                                    )
                                });
                        self.push_frame(EvalFrame::Block(BlockFrame {
                            continuation: Continuation::ScopeExit {
                                block: pending.block,
                                keep,
                                guard,
                                frame: pending.frame.clone(),
                            },
                        }));
                    }
                    ctx.execute_block_frame(
                        pending.block,
                        pending.next_stmt_index,
                        &mut pending.frame,
                    )
                }
                ControlSignal::Expr(pending) => {
                    let mut pending = *pending;
                    self.push_continuation_frames(pending.continuation);
                    if ctx
                        .plan
                        .dispatch
                        .method_layouts()
                        .pack(pending.expr)
                        .is_some()
                    {
                        self.push_frame(EvalFrame::Expr(ExprFrame {
                            continuation: Continuation::PackExistential {
                                expr: pending.expr,
                                frame: pending.frame.clone(),
                            },
                        }));
                    } else if ctx.execution_limits.max_steps.is_some() {
                        // Preserve the machine-transition count for metered runs.
                        self.push_frame(EvalFrame::Expr(ExprFrame {
                            continuation: Continuation::BlockValue,
                        }));
                    }
                    ctx.eval_expr_frame(pending.expr, &mut pending.frame)
                }
                ControlSignal::ProgramExpr(pending) => {
                    let pending = *pending;
                    let site = pending.call.site.clone();
                    self.push_continuation_frames(pending.continuation);
                    if pending.call.is_pure_default() {
                        self.push_frame(EvalFrame::PureBoundary(pending.span));
                    }
                    return self
                        .enter_program(
                            ctx,
                            super::scoped_call::ProgramCall::expression(pending.call),
                            pending.args,
                            pending.span,
                            Continuation::BlockValue,
                            Some(site),
                        )
                        .unwrap_or_else(MachinePoll::Fault);
                }
                ControlSignal::Call(pending) => {
                    if let Err(fault) = check_call_budget(ctx, self, pending.span) {
                        return MachinePoll::Fault(fault);
                    }
                    let pending = *pending;
                    match ctx.prepare_call_target(pending.target, pending.continuation) {
                        Ok((target, mut continuation)) => {
                            if pending.purity == crate::control::CallPurity::Pure {
                                self.push_continuation_frames(continuation);
                                self.push_frame(EvalFrame::PureBoundary(pending.span));
                                continuation = Continuation::BlockValue;
                            }
                            if super::scoped_call::ProgramCall::crosses_program(&target) {
                                let call = match super::scoped_call::ProgramCall::select(
                                    target,
                                    ctx.checked,
                                    &ctx.plan.dispatch,
                                ) {
                                    Ok(call) => call,
                                    Err(reason) => return machine_fault(reason, pending.span),
                                };
                                return self
                                    .enter_program(
                                        ctx,
                                        call,
                                        pending.args,
                                        pending.span,
                                        continuation,
                                        pending.site,
                                    )
                                    .unwrap_or_else(MachinePoll::Fault);
                            }
                            self.push_continuation_frames(continuation);
                            self.push_frame(EvalFrame::Call(CallFrame {
                                caller: pending
                                    .site
                                    .as_ref()
                                    .map(crate::control::CallOrigin::from_site),
                                continuation: Continuation::BlockValue,
                                span: pending.span,
                            }));
                            ctx.execute_call_target_frame(
                                target,
                                pending.args,
                                pending.span,
                                pending.site,
                            )
                        }
                        Err(signal) => *signal,
                    }
                }
                ControlSignal::Native(pending) => {
                    match self.poll_native_input(ctx, pending, step_span) {
                        Some(signal) => signal,
                        None => return MachinePoll::CooperativeYield,
                    }
                }
                ControlSignal::Value(value) => {
                    let Some(frame) = self.pop_frame() else {
                        return MachinePoll::Complete(Box::new(value));
                    };
                    match frame {
                        EvalFrame::PureBoundary(_) => ControlSignal::Value(value),
                        EvalFrame::ResidualScope(scope) => {
                            match ctx.exit_residual_scope(
                                &scope,
                                ResidualExitKind::Return,
                                step_span,
                            ) {
                                Ok(()) => ControlSignal::Value(value),
                                Err(fault) => return MachinePoll::Fault(fault),
                            }
                        }
                        EvalFrame::ProgramReturn(frame) => {
                            return self.return_program(ctx, *frame, value);
                        }
                        EvalFrame::Block(frame) => {
                            self.continue_value(ctx, frame.continuation, value)
                        }
                        EvalFrame::Call(frame) => {
                            self.continue_value(ctx, frame.continuation, value)
                        }
                        EvalFrame::Continuation(frame) => {
                            self.continue_value(ctx, frame.continuation, value)
                        }
                        EvalFrame::Expr(frame) => {
                            self.continue_value(ctx, frame.continuation, value)
                        }
                        frame @ (EvalFrame::Handler(_) | EvalFrame::Retry(_)) => {
                            self.continue_value(ctx, local_continuation!(frame, step_span), value)
                        }
                        EvalFrame::ModelRequest(frame) => {
                            return machine_fault("model request received an evaluator value without a model/tool response".to_owned(), frame.pending.span);
                        }
                    }
                }
                ControlSignal::Return(value) => {
                    let Some(frame) = self.pop_frame() else {
                        return MachinePoll::Complete(Box::new(value));
                    };
                    match frame {
                        EvalFrame::PureBoundary(_) => ControlSignal::Return(value),
                        EvalFrame::ResidualScope(scope) => {
                            match ctx.exit_residual_scope(
                                &scope,
                                ResidualExitKind::Return,
                                step_span,
                            ) {
                                Ok(()) => ControlSignal::Return(value),
                                Err(fault) => return MachinePoll::Fault(fault),
                            }
                        }
                        EvalFrame::ProgramReturn(frame) => {
                            if frame.call.is_handler_expression() {
                                return self.unwind_program_control(
                                    ctx,
                                    *frame,
                                    ContinuationInput::Return(value),
                                );
                            }
                            return self.return_program(ctx, *frame, value);
                        }
                        EvalFrame::Block(frame) => ctx.continue_chain_signal(
                            ControlSignal::Return(value),
                            frame.continuation,
                        ),
                        EvalFrame::Call(frame) => ctx.apply_continuation(frame.continuation, value),
                        EvalFrame::Continuation(frame) => ctx.continue_chain_signal(
                            ControlSignal::Return(value),
                            frame.continuation,
                        ),
                        EvalFrame::Expr(_) => ControlSignal::Return(value),
                        frame @ (EvalFrame::Handler(_) | EvalFrame::Retry(_)) => ctx
                            .continue_chain_signal(
                                ControlSignal::Return(value),
                                local_continuation!(frame, step_span),
                            ),
                        EvalFrame::ModelRequest(frame) => {
                            return machine_fault(
                                "model request received a source return without a response"
                                    .to_owned(),
                                frame.pending.span,
                            );
                        }
                    }
                }
                ControlSignal::Perform(mut pending) => {
                    // Observed at first sight, before any frame is popped, so
                    // every enclosing residual scope previews the attempt.
                    if let Err(fault) = ctx.observe_residual_attempt(&mut pending) {
                        return MachinePoll::Fault(fault);
                    }
                    // Default handling suspends the current stack; it does not exit
                    // unrelated lexical scopes. Typed errors still visit try frames.
                    if pending.error_type.is_none() {
                        match self.has_action_handler_in(
                            ctx,
                            &pending,
                            ctx.handler_floor..ctx.task.handler_stack.len(),
                            None,
                        ) {
                            Ok(false) => {
                                match self.has_outer_action_handler(ctx, &pending) {
                                    Ok(true) => return self.suspend_program_action(ctx, *pending),
                                    Ok(false) => {}
                                    Err(fault) => return MachinePoll::Fault(fault),
                                }
                                if self.program_scope.is_some()
                                    && (ctx.agent_action_uses_caller_context(&pending)
                                        || ctx.compiler_action_uses_caller_context(&pending))
                                {
                                    return self.suspend_program_action(ctx, *pending);
                                }
                                if pending.default_boundary.is_some()
                                    && ctx.task.inherited_handlers == 0
                                {
                                    signal = ctx.execute_checked_default_action(*pending);
                                    continue;
                                }
                                return MachinePoll::Yield(PendingBoundary::Perform(pending));
                            }
                            Ok(true) => {}
                            Err(fault) => return MachinePoll::Fault(fault),
                        }
                    }
                    let Some(frame) = self.pop_frame() else {
                        return MachinePoll::Yield(PendingBoundary::Perform(pending));
                    };
                    let continuation = match frame {
                        EvalFrame::PureBoundary(span) => {
                            return machine_fault(
                                "effect request crossed a pure comparison boundary",
                                span,
                            );
                        }
                        // A typed error unwinds the scope; an action request
                        // handled outside it captures the scope instead.
                        EvalFrame::ResidualScope(scope) if pending.error_type.is_some() => {
                            if let Err(fault) = ctx.exit_residual_scope(
                                &scope,
                                ResidualExitKind::ErrorPropagation,
                                pending.span,
                            ) {
                                return MachinePoll::Fault(fault);
                            }
                            Continuation::BlockValue
                        }
                        EvalFrame::ResidualScope(scope) => Continuation::ResidualScope(scope),
                        EvalFrame::ProgramReturn(frame) => {
                            return self.unwind_program_error(ctx, *frame, *pending);
                        }
                        EvalFrame::Block(frame) => frame.continuation,
                        EvalFrame::Call(frame) => Continuation::CallBoundary {
                            caller: frame.caller,
                            span: frame.span,
                            outer: frame.continuation.into(),
                        },
                        EvalFrame::Continuation(frame) => frame.continuation,
                        EvalFrame::Expr(frame) => frame.continuation,
                        frame @ (EvalFrame::Handler(_) | EvalFrame::Retry(_)) => {
                            local_continuation!(frame, step_span)
                        }
                        EvalFrame::ModelRequest(frame) => {
                            return machine_fault(
                                "perform crossed an incomplete model request".to_owned(),
                                frame.pending.span,
                            );
                        }
                    };
                    pending.continuation =
                        crate::eval::compose_continuation(pending.continuation, continuation);
                    ctx.propagate_perform_signal(*pending)
                }
                ControlSignal::Memory(pending) => {
                    return MachinePoll::Yield(PendingBoundary::Memory(pending));
                }
                ControlSignal::Session(pending) => {
                    return MachinePoll::Yield(PendingBoundary::Session(pending));
                }
                ControlSignal::Console(pending) => {
                    return MachinePoll::Yield(PendingBoundary::Console(pending));
                }
                ControlSignal::Command(pending) => {
                    return MachinePoll::Yield(PendingBoundary::Command(pending));
                }
                ControlSignal::Model(pending) => match self.begin_model(ctx, *pending) {
                    Ok(signal) => signal,
                    Err(poll) => return poll,
                },
                ControlSignal::Host(pending) => {
                    return MachinePoll::Yield(PendingBoundary::Host(pending));
                }
                ControlSignal::Task(mut pending) => {
                    if let crate::control::PendingTaskControl::ManagedAgent(managed) =
                        pending.as_mut()
                        && let Err(fault) = ctx.observe_managed_agent(managed)
                    {
                        return MachinePoll::Fault(fault);
                    }
                    return MachinePoll::Yield(PendingBoundary::Task(pending));
                }
                ControlSignal::Fault(fault) => return MachinePoll::Fault(*fault),
                ControlSignal::Cancelled(cause) => return MachinePoll::Cancelled(cause),
                ControlSignal::Resume(value) => {
                    let Some(frame) = self.pop_frame() else {
                        return MachinePoll::Complete(Box::new(value));
                    };
                    match frame {
                        EvalFrame::PureBoundary(_) => ControlSignal::Resume(value),
                        EvalFrame::ResidualScope(scope) => {
                            match ctx.exit_residual_scope(
                                &scope,
                                ResidualExitKind::NonLocalReturn,
                                step_span,
                            ) {
                                Ok(()) => ControlSignal::Resume(value),
                                Err(fault) => return MachinePoll::Fault(fault),
                            }
                        }
                        EvalFrame::ProgramReturn(frame) => {
                            if frame.call.is_handler_expression() {
                                return self.unwind_program_control(
                                    ctx,
                                    *frame,
                                    ContinuationInput::Resume(value),
                                );
                            }
                            return machine_fault(
                                "resume escaped a revision call boundary",
                                frame.span,
                            );
                        }
                        EvalFrame::Block(frame) => ctx.continue_chain_signal(
                            ControlSignal::Resume(value),
                            frame.continuation,
                        ),
                        EvalFrame::Call(frame) => ctx.apply_continuation(frame.continuation, value),
                        EvalFrame::Continuation(frame) => ctx.continue_chain_signal(
                            ControlSignal::Resume(value),
                            frame.continuation,
                        ),
                        EvalFrame::Expr(_) => ControlSignal::Resume(value),
                        frame @ (EvalFrame::Handler(_) | EvalFrame::Retry(_)) => ctx
                            .continue_chain_signal(
                                ControlSignal::Resume(value),
                                local_continuation!(frame, step_span),
                            ),
                        EvalFrame::ModelRequest(frame) => {
                            return machine_fault(
                                "resume escaped into an incomplete model request".to_owned(),
                                frame.pending.span,
                            );
                        }
                    }
                }
                ControlSignal::Finish(value) => {
                    if let Some(EvalFrame::Handler(handler)) = self.stack.last() {
                        match ctx.scheduler.drain_before_finish(handler.scope_id, &value) {
                            Ok(Some(scope)) => {
                                return MachinePoll::Yield(PendingBoundary::Task(Box::new(
                                    crate::control::PendingTaskControl::Run {
                                        scope,
                                        span: step_span,
                                    },
                                )));
                            }
                            Ok(None) => {}
                            Err(error) => return machine_fault(error.to_string(), step_span),
                        }
                    }
                    let Some(frame) = self.pop_frame() else {
                        return MachinePoll::Complete(Box::new(value));
                    };
                    match frame {
                        EvalFrame::PureBoundary(_) => ControlSignal::Finish(value),
                        EvalFrame::ResidualScope(scope) => {
                            match ctx.exit_residual_scope(
                                &scope,
                                ResidualExitKind::HandlerFinish,
                                step_span,
                            ) {
                                Ok(()) => ControlSignal::Finish(value),
                                Err(fault) => return MachinePoll::Fault(fault),
                            }
                        }
                        EvalFrame::ProgramReturn(frame) => {
                            if frame.call.is_handler_expression() {
                                return self.unwind_program_control(
                                    ctx,
                                    *frame,
                                    ContinuationInput::Finish(value),
                                );
                            }
                            return machine_fault(
                                "finish escaped a revision call boundary",
                                frame.span,
                            );
                        }
                        EvalFrame::Block(frame) => ctx.continue_chain_signal(
                            ControlSignal::Finish(value),
                            frame.continuation,
                        ),
                        EvalFrame::Call(frame) => ctx.apply_continuation(frame.continuation, value),
                        EvalFrame::Continuation(frame) => ctx.continue_chain_signal(
                            ControlSignal::Finish(value),
                            frame.continuation,
                        ),
                        EvalFrame::Expr(_) => ControlSignal::Finish(value),
                        frame @ (EvalFrame::Handler(_) | EvalFrame::Retry(_)) => ctx
                            .continue_chain_signal(
                                ControlSignal::Finish(value),
                                local_continuation!(frame, step_span),
                            ),
                        EvalFrame::ModelRequest(frame) => {
                            return machine_fault(
                                "finish escaped into an incomplete model request".to_owned(),
                                frame.pending.span,
                            );
                        }
                    }
                }
                signal @ (ControlSignal::Break | ControlSignal::Continue) => {
                    let Some(frame) = self.pop_frame() else {
                        return machine_fault(
                            "loop control escaped its execution frame".to_owned(),
                            crate::diagnostics::item_span(ctx.checked, ctx.entry_item),
                        );
                    };
                    match frame {
                        EvalFrame::PureBoundary(_) => signal,
                        EvalFrame::ResidualScope(scope) => {
                            match ctx.exit_residual_scope(
                                &scope,
                                ResidualExitKind::NonLocalReturn,
                                step_span,
                            ) {
                                Ok(()) => signal,
                                Err(fault) => return MachinePoll::Fault(fault),
                            }
                        }
                        EvalFrame::ProgramReturn(frame) => {
                            if frame.call.is_handler_expression() {
                                let input = match signal {
                                    ControlSignal::Break => ContinuationInput::Break,
                                    ControlSignal::Continue => ContinuationInput::Continue,
                                    _ => unreachable!(),
                                };
                                return self.unwind_program_control(ctx, *frame, input);
                            }
                            return machine_fault(
                                "loop control escaped a revision call boundary",
                                frame.span,
                            );
                        }
                        EvalFrame::Block(frame) => {
                            ctx.continue_chain_signal(signal, frame.continuation)
                        }
                        EvalFrame::Expr(frame) => {
                            ctx.propagate_loop_control_to_continuation(signal, frame.continuation)
                        }
                        EvalFrame::Continuation(frame) => {
                            ctx.propagate_loop_control_to_continuation(signal, frame.continuation)
                        }
                        frame @ (EvalFrame::Handler(_) | EvalFrame::Retry(_)) => ctx
                            .propagate_loop_control_to_continuation(
                                signal,
                                local_continuation!(frame, step_span),
                            ),
                        EvalFrame::Call(frame) => {
                            return machine_fault(
                                "loop control escaped its execution frame".to_owned(),
                                frame.span,
                            );
                        }
                        EvalFrame::ModelRequest(frame) => {
                            return machine_fault(
                                "loop control escaped into an incomplete model request".to_owned(),
                                frame.pending.span,
                            );
                        }
                    }
                }
            };
        }
    }

    // Apply a popped leaf in this machine turn. Resume and tool entries change
    // the machine or program, so they still go through the Apply dispatch.
    fn continue_value(
        &self,
        ctx: &mut EvalContext<'_>,
        continuation: Continuation,
        value: crate::value::InterpValue,
    ) -> ControlSignal {
        if ctx.can_inline_step()
            && !matches!(
                continuation,
                Continuation::Chain { .. }
                    | Continuation::ModelTextNext(_)
                    | Continuation::TaskResume(_)
                    | Continuation::ProgramResume(_)
                    | Continuation::ToolInvocationStart(_)
            )
        {
            return ctx.apply_continuation_frame(continuation, value);
        }
        ctx.apply_continuation(continuation, value)
    }

    pub(super) fn push_continuation_frames(&mut self, continuation: Continuation) {
        if matches!(continuation, Continuation::BlockValue) {
            return;
        }
        if !matches!(continuation, Continuation::Chain { .. }) {
            self.push_frame(EvalFrame::from_continuation(continuation));
            return;
        }
        visit_continuation_stack_order(continuation, |continuation| {
            if !matches!(continuation, Continuation::BlockValue) {
                self.push_frame(EvalFrame::from_continuation(continuation));
            }
        });
    }

    fn push_outer_continuation_frames(
        &mut self,
        continuation: Continuation,
    ) -> Option<Continuation> {
        if !matches!(continuation, Continuation::Chain { .. }) {
            return Some(continuation);
        }
        let mut first = None;
        visit_continuation_stack_order(continuation, |continuation| {
            if let Some(outer) = first.replace(continuation) {
                self.push_frame(EvalFrame::from_continuation(outer));
            }
        });
        first
    }
}

// Transient native/effect dispatch reaches a durable input or a Host boundary
// before yielding. A checkpoint never has to persist an unissued Host request.
fn durable_yield_input(signal: &ControlSignal) -> bool {
    !matches!(
        signal,
        ControlSignal::Native(_)
            | ControlSignal::Perform(_)
            | ControlSignal::Memory(_)
            | ControlSignal::Session(_)
            | ControlSignal::Console(_)
            | ControlSignal::Command(_)
            | ControlSignal::Model(_)
            | ControlSignal::Host(_)
            | ControlSignal::Cancelled(_)
    )
}

fn machine_fault(message: impl Into<String>, span: etas_core::Span) -> MachinePoll {
    MachinePoll::Fault(ExecutionFault::new(
        AnalysisDiagnosticCode::UnhandledRuntimeError,
        span,
        message,
    ))
}

// Visit outer leaves first so they can go directly onto the machine stack.
// A leaf needs no scratch allocation; only unvisited branch links are retained.
fn visit_continuation_stack_order(
    mut continuation: Continuation,
    mut visit: impl FnMut(Continuation),
) {
    let mut pending = Vec::new();
    loop {
        match continuation {
            Continuation::Chain { inner, outer } => {
                pending.push(inner);
                continuation = outer.into_value();
                continue;
            }
            leaf => visit(leaf),
        }
        let Some(next) = pending.pop() else { break };
        continuation = next.into_value();
    }
}

fn scheduling_poll(decision: crate::eval::safe_point::SafePointDecision) -> Option<MachinePoll> {
    use crate::eval::safe_point::SafePointDecision;
    match decision {
        SafePointDecision::Continue => None,
        SafePointDecision::Yield => Some(MachinePoll::CooperativeYield),
        SafePointDecision::Cancelled(cause) => Some(MachinePoll::Cancelled(cause)),
        SafePointDecision::Fault(fault) => Some(MachinePoll::Fault(fault)),
    }
}
