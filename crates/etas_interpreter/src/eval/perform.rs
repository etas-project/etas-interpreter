use super::*;
use crate::control::ExecutionFault;

mod defaults;
mod forwarder;
mod native;

#[cfg(test)]
#[path = "perform/tests.rs"]
mod tests;

impl<'a> EvalContext<'a> {
    pub(super) fn resume_perform_args(
        &mut self,
        resume: PerformArgsResume,
        frame: &mut Frame,
    ) -> ControlSignal {
        let PerformArgsResume {
            expr,
            action,
            type_args,
            args,
            start_arg_index,
            mut evaluated_args,
            span,
        } = resume;
        evaluated_args.reserve(args.len().saturating_sub(evaluated_args.len()));
        for (index, arg) in args.iter().enumerate().skip(start_arg_index) {
            let expr_id = match arg {
                HirArg::Positional(value) | HirArg::Named { value, .. } => *value,
            };
            match self.eval_expr(expr_id, frame) {
                ControlSignal::Value(value) => evaluated_args.push(value),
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
                        Continuation::PerformArgs {
                            expr,
                            action: Box::new(action),
                            type_args,
                            args,
                            next_arg_index: index + 1,
                            evaluated_args,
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
            }
        }
        let Some(layout) = self.plan.dispatch.argument_slots(expr) else {
            return self.finish_perform_arguments(
                expr,
                action,
                type_args,
                args,
                evaluated_args,
                span,
                frame,
            );
        };
        self.prepare_default_arguments(super::arguments::DefaultArguments {
            tool: None,
            expr,
            parameter_count: layout.arity,
            slots: layout.supplied.clone(),
            values: evaluated_args,
            defaults: layout.defaults.clone(),
            next_default: 0,
            destination: super::arguments::ArgumentDestination::Perform {
                action,
                type_args,
                source_args: args,
            },
            span,
            frame: frame.clone(),
        })
    }

    pub(super) fn finish_perform_arguments(
        &mut self,
        expr: HirExprId,
        action: etas_hir::ResolvedActionRef,
        type_args: Vec<etas_hir::HirTypeId>,
        args: std::sync::Arc<[HirArg]>,
        evaluated_args: Vec<InterpValue>,
        span: Span,
        frame: &mut Frame,
    ) -> ControlSignal {
        if !self.performed_action_fact_matches(expr, &action, &args) {
            return ControlSignal::missing_checked_fact(
                "performed action requires a matching checked action fact",
                span,
            );
        }
        let error_type = match self.error_raise_type_arg(expr, &action, &type_args, frame) {
            Ok(ty) => ty,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        let mut pending = PendingPerform {
            declined_boundary: None,
            checked_action: None,
            default_boundary: None,
            forwarded_call: None,
            inference: None,
            expr: Some(expr),
            error_type,
            action,
            args: evaluated_args,
            span,
            continuation: Continuation::BlockValue,
            residual: None,
        };
        if error_type.is_none() {
            match self.action_invocation(&pending, frame) {
                Ok(proof) => {
                    pending.checked_action = Some(proof);
                    if let Err(fault) = self.validate_pty_selector(&pending) {
                        return ControlSignal::Fault(Box::new(fault));
                    }
                }
                Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
            }
        }
        ControlSignal::pending_perform(pending)
    }

    fn action_invocation(
        &self,
        pending: &PendingPerform,
        frame: &Frame,
    ) -> Result<crate::control::CheckedActionInvocation, String> {
        let owner = pending
            .expr
            .ok_or("perform has no checked expression origin")?;
        self.action_invocation_with_bindings(
            pending,
            &frame.bindings_at(
                &self.checked.hir,
                &self.plan.dispatch,
                etas_hir::HirOwner::Expr(owner),
            ),
        )
    }

    pub(in crate::eval) fn action_invocation_with_bindings(
        &self,
        pending: &PendingPerform,
        bindings: &crate::control::GenericBindings,
    ) -> Result<crate::control::CheckedActionInvocation, String> {
        let expr = pending
            .expr
            .ok_or("perform has no checked expression origin")?;
        let proof = crate::control::CheckedActionInvocation::source(
            self.checked_execution_program(),
            expr,
            bindings,
        )?;
        if proof.parameters.len() != pending.args.len() {
            return Err("perform payload arity differs from its checked signature".into());
        }
        Ok(proof)
    }

    fn error_raise_type_arg(
        &self,
        expr: HirExprId,
        action: &ResolvedActionRef,
        _type_args: &[etas_hir::HirTypeId],
        frame: &Frame,
    ) -> Result<Option<etas_types::TypeId>, ExecutionFault> {
        let site = self
            .plan
            .dispatch
            .source_action_site(expr)
            .map_err(|reason| {
                ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    action.span,
                    reason,
                )
            })?;
        let crate::plan::checked_action::ActionSite::Raise(error_type) = site else {
            return Ok(None);
        };
        let missing = |message| {
            ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                action.span,
                message,
            )
        };
        let ty = *error_type;
        let ty = self
            .plan
            .dispatch
            .type_operands()
            .instantiate(frame.generic_bindings())
            .substitute(ty)
            .map_err(|error| {
                missing(format!("Error.raise type cannot be instantiated: {error}"))
            })?;
        Ok(Some(ty))
    }

    fn performed_action_fact_matches(
        &self,
        expr: HirExprId,
        action: &ResolvedActionRef,
        args: &[HirArg],
    ) -> bool {
        let Some(HirExpr::Perform {
            action: origin,
            args: operands,
            ..
        }) = self.checked.hir.exprs.get(expr)
        else {
            return false;
        };
        origin.action == action.action
            && origin.action_symbol == action.action_symbol
            && (std::ptr::eq(operands.as_slice(), args)
                || operands.len() == args.len()
                    && operands.iter().zip(args).all(|(expected, supplied)| {
                        let id = |arg: &HirArg| match arg {
                            HirArg::Positional(value) | HirArg::Named { value, .. } => *value,
                        };
                        id(expected) == id(supplied)
                    }))
    }
}

pub(super) struct PerformArgsResume {
    pub expr: HirExprId,
    pub action: ResolvedActionRef,
    pub type_args: Vec<etas_hir::HirTypeId>,
    pub args: std::sync::Arc<[HirArg]>,
    pub start_arg_index: usize,
    pub evaluated_args: Vec<InterpValue>,
    pub span: Span,
}
