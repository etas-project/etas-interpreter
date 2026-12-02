//! Batch a pure additive consumer when its actual next closure belongs to a
//! lowered byte cursor. All reads remain speculative until the loop commits.
use super::*;
use etas_frontend::kernels::{Output, byte_cursor::Term};

impl EvalContext<'_> {
    pub(super) fn reduce_byte_cursor(
        &mut self,
        state: &super::source_iteration::SourceForLoopResume,
        target: &CallTarget,
        frame: &mut Frame,
    ) -> Option<ControlSignal> {
        if state.max_iterations.is_some()
            || !self.can_inline_step()
            || self.scheduler.has_unsettled_tasks()
            || self.task.residual.mirror.borrow().has_scopes()
        {
            return None;
        }
        let owner = self.checked.hir.index().expr_item.get(&state.iter)?;
        let Output::Reductions(sites) = &self.checked.kernels.get(owner)?.output else {
            return None;
        };
        let reduction = sites.iter().find(|r| r.iter == state.iter)?;
        let (program, target, plan) = match target {
            CallTarget::Scoped(scoped) => (
                &scoped.program().checked,
                scoped.target_ref(),
                scoped.program().plan.as_ref(),
            ),
            target => (self.checked, target, self.plan),
        };
        let CallTarget::Lambda { expr, captured } = target else {
            return None;
        };
        let item = program.hir.index().expr_item.get(expr)?;
        let Output::ByteCursor(cursor) = &program.kernels.get(item)?.output else {
            return None;
        };
        if cursor.next != *expr
            || plan.residual.scope(*item).is_some()
            || plan.residual.scope(cursor.reader).is_some()
        {
            return None;
        }
        let Output::BytePiece(reader) = &program.kernels.get(&cursor.reader)?.output else {
            return None;
        };
        let InterpValue::Bytes(bytes) = captured.get(cursor.bytes)? else {
            return None;
        };
        let mut at = captured.get(cursor.offset)?.as_number()?.as_usize()?;
        // Longer and concurrent traversals retain ordinary scheduler yield points.
        if bytes.len().checked_sub(at)? > 65536 {
            return None;
        }
        let InterpValue::Number(NumericValue::USize(mut sum)) = frame.get(reduction.accumulator)?
        else {
            return None;
        };
        let mut work = 0;
        while at < bytes.len() {
            let (scalar, stride) = crate::plan::read_byte_piece(reader, &bytes, at)?;
            at = at.checked_add(stride)?;
            let term = match reduction.term {
                Term::Constant(n) => n,
                Term::Utf8Length => scalar.len_utf8() as u64,
            };
            sum = sum.checked_add(term)?;
            work += stride as u64 + 4;
            if work >= 4096 {
                if let Some(signal) = self.cancellation_signal(state.span) {
                    return Some(signal);
                }
                if let Err(fault) = self.runtime.safe_points.consume_work(
                    self.runtime.execution_limits,
                    || self.task.host_budget(),
                    state.span,
                    work,
                ) {
                    return Some(ControlSignal::Fault(Box::new(fault)));
                }
                work = 0;
            }
        }
        if at != bytes.len() {
            return None;
        }
        if let Err(fault) = self.runtime.safe_points.consume_work(
            self.runtime.execution_limits,
            || self.task.host_budget(),
            state.span,
            work + 1,
        ) {
            return Some(ControlSignal::Fault(Box::new(fault)));
        }
        if !frame.set(
            reduction.accumulator,
            InterpValue::Number(NumericValue::USize(sum)),
        ) {
            return None;
        }
        frame.cleanup_to(&state.loop_scope);
        Some(ControlSignal::Value(InterpValue::Unit))
    }
}
