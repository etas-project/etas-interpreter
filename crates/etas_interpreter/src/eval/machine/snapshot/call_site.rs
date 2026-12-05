use super::{CaptureContext, RestoreContext};
use crate::{
    control::{CallSite, CallSiteKind},
    orchestration::CallSiteSnapshot,
};

impl CallSiteSnapshot {
    pub(in crate::eval::machine) fn capture(
        site: &CallSite,
        context: &mut CaptureContext,
    ) -> Result<Self, String> {
        if site.receiver_update.is_some() {
            return Err("cannot checkpoint an updating invocation".into());
        }
        Ok(Self {
            kind: site.kind,
            task_callback: site
                .task_callback
                .as_ref()
                .map(|call| context.call_target(call).map(Box::new))
                .transpose()?,
            frame: context.frame(&site.frame)?,
            composition: site
                .composition
                .as_ref()
                .map(|composition| {
                    Ok::<_, String>(crate::orchestration::ComposedInvocationSnapshot {
                        root: context.call_target(&composition.root)?.into(),
                        path: composition.path.indices(),
                    })
                })
                .transpose()?,
        })
    }

    pub(in crate::eval::machine) fn restore(
        self,
        context: &mut RestoreContext,
    ) -> Result<CallSite, String> {
        Ok(CallSite {
            receiver_update: None,
            kind: self.kind,
            task_callback: self
                .task_callback
                .map(|call| context.restore_call_target(*call).map(Box::new))
                .transpose()?,
            frame: context.frame(self.frame)?,
            composition: self
                .composition
                .map(|composition| {
                    Ok::<_, String>(crate::control::ComposedInvocation {
                        root: super::call_target::restore_call_target(
                            composition.root.into_value(),
                            context,
                        )?
                        .into(),
                        path: crate::control::InvocationPath::from_indices(&composition.path),
                    })
                })
                .transpose()?,
        })
    }

    pub(in crate::eval::machine) fn bindings(
        &self,
        checked: &crate::plan::RuntimeProgram,
        dispatch: &crate::plan::IntrinsicDispatchTable,
    ) -> crate::control::GenericBindings {
        if let CallSiteKind::SourceTaskCallback { item } = self.kind {
            return self
                .frame
                .bindings_at(&checked.hir, dispatch, etas_hir::HirOwner::Item(item));
        }
        let (CallSiteKind::Expr { expr }
        | CallSiteKind::TaskCallback { expr }
        | CallSiteKind::Pipeline { expr }
        | CallSiteKind::PipelineStage { expr, .. }) = self.kind
        else {
            unreachable!()
        };
        self.frame
            .bindings_at(&checked.hir, dispatch, etas_hir::HirOwner::Expr(expr))
    }

    pub(in crate::eval::machine) fn receiver(
        &self,
        dispatch: &crate::plan::IntrinsicDispatchTable,
        parent: &crate::plan::RuntimeProgram,
        span: etas_core::Span,
    ) -> Result<(etas_hir::HirExprId, Option<etas_hir::HirExprId>), String> {
        use etas_hir::HirExpr;
        if matches!(self.kind, CallSiteKind::SourceTaskCallback { .. }) {
            return Err(
                "source task callback uses its primitive item, not an expression receiver".into(),
            );
        }
        if let CallSiteKind::TaskCallback { expr } = self.kind {
            self.task_callback_type(dispatch, parent)?;
            return Ok((expr, None));
        }
        if self.task_callback.is_some() {
            return Err("ordinary call carries a task callback origin".into());
        }
        match self.kind {
            CallSiteKind::TaskCallback { .. } | CallSiteKind::SourceTaskCallback { .. } => {
                unreachable!()
            }
            CallSiteKind::Pipeline { .. } => {
                Err("program boundary has an unselected pipeline invocation".into())
            }
            CallSiteKind::Expr { expr } => match parent.hir.exprs.get(expr) {
                Some(HirExpr::Call {
                    callee,
                    span: expected,
                    ..
                }) if *expected == span => Ok((*callee, Some(expr))),
                Some(
                    HirExpr::MethodCall {
                        receiver,
                        span: expected,
                        ..
                    }
                    | HirExpr::SpecMethodCall {
                        receiver,
                        span: expected,
                        ..
                    },
                ) if *expected == span => Ok((*receiver, Some(expr))),
                _ => Err(format!(
                    "program boundary references a missing or changed checked call site: \
                         expression {expr:?}, saved span {span:?}, checked expression {:?}",
                    parent.hir.exprs.get(expr)
                )),
            },
            CallSiteKind::PipelineStage { expr, index } => {
                let Some(HirExpr::Pipeline { .. }) = parent.hir.exprs.get(expr) else {
                    return Err("program boundary pipeline invocation has no checked owner".into());
                };
                let stages = crate::eval::pipeline::checked_pipeline_stages(parent, expr, span)?;
                let stage = stages
                    .get(index)
                    .ok_or("program boundary pipeline stage is out of bounds")?;
                Ok((stage.expr, None))
            }
        }
    }
    pub(in crate::eval::machine) fn task_callback_type(
        &self,
        table: &crate::plan::IntrinsicDispatchTable,
        parent: &crate::plan::RuntimeProgram,
    ) -> Result<etas_types::TypeId, String> {
        if let CallSiteKind::SourceTaskCallback { item } = self.kind {
            if self.composition.is_some() {
                return Err("source task callback cannot be a pipeline stage".into());
            }
            let target = self
                .task_callback
                .as_deref()
                .ok_or("source task callback has no checked entry")?;
            let (actual, callback, _) =
                crate::eval::task_start::source_start_types(parent, table, target)?;
            return if actual == item {
                Ok(callback)
            } else {
                Err("source task callback differs from its entry item".into())
            };
        }
        let CallSiteKind::TaskCallback { expr } = self.kind else {
            return Err("call site is not a task callback".into());
        };
        if self.composition.is_some() {
            return Err("task callback cannot be a pipeline stage".into());
        }
        let Some(crate::orchestration::CallTargetSnapshot::StdIntrinsic {
            origin,
            substitutions,
            intrinsic,
            dispatch,
            parameter_types,
            result_type,
        }) = self.task_callback.as_deref()
        else {
            return Err("task callback has no checked primitive origin".into());
        };
        if *origin != expr {
            return Err("task callback differs from its primitive origin".into());
        }
        table.recheck_task_callback(&crate::intrinsic::dispatch::CheckedStdIntrinsicCall {
            origin: *origin,
            substitutions: substitutions.clone(),
            identity: crate::intrinsic::dispatch::StdIntrinsicIdentity {
                intrinsic: *intrinsic,
                dispatch: *dispatch,
            },
            parameter_types: parameter_types.clone(),
            result_type: *result_type,
        })
    }
}

impl crate::orchestration::ComposedInvocationSnapshot {
    pub(crate) fn stages_and_index(
        &self,
    ) -> Result<(&[crate::orchestration::CallTargetSnapshot], usize), String> {
        use crate::orchestration::CallTargetSnapshot as Target;
        let (last, parents) = self
            .path
            .split_last()
            .ok_or("checkpoint composition has no stage path")?;
        let mut target = &*self.root;
        for (index, final_step) in parents
            .iter()
            .map(|index| (*index, false))
            .chain(std::iter::once((*last, true)))
        {
            while let Target::Limited { target: inner, .. }
            | Target::Specialized { target: inner, .. } = target
            {
                target = inner;
            }
            let Target::Composed(stages) = target else {
                return Err("checkpoint invocation path does not select a composition".into());
            };
            if final_step {
                if index > stages.len() {
                    return Err("checkpoint composition stage is out of bounds".into());
                }
                return Ok((stages, index));
            }
            target = stages
                .get(index)
                .ok_or("checkpoint composition stage is out of bounds")?;
        }
        Err("checkpoint composition has no stage path".into())
    }

    pub(crate) fn selected(&self) -> Result<&crate::orchestration::CallTargetSnapshot, String> {
        use crate::orchestration::CallTargetSnapshot as Target;
        let (stages, index) = self.stages_and_index()?;
        let mut target = stages
            .get(index)
            .ok_or("checkpoint composition stage is out of bounds")?;
        while let Target::Limited { target: inner, .. }
        | Target::Specialized { target: inner, .. } = target
        {
            target = inner;
        }
        Ok(target)
    }
}
