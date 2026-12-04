use super::*;
use crate::orchestration::{
    CallableProjectionOrigin, CallableProjectionSnapshot, CheckpointCodeRevision,
    ScopedCallableMetadata,
};

impl ScopedCallableValue {
    /// Selects an identity from checked declarations before preparing its exact
    /// executable plan. This lookup alone never authorizes a checkpoint call.
    pub(crate) fn snapshot_root(
        dispatch: &crate::plan::IntrinsicDispatchTable,
        mut target: &crate::orchestration::CallTargetSnapshot,
    ) -> Result<CheckedCallableRoot, String> {
        use crate::orchestration::CallTargetSnapshot as T;
        loop {
            match target {
                T::Specialized { target: inner, .. } | T::Limited { target: inner, .. } => {
                    target = inner
                }
                T::Lambda { expr, .. } => return Ok(CheckedCallableRoot::Lambda(*expr)),
                T::FlowItem(item) | T::ToolItem(item) => {
                    return Ok(CheckedCallableRoot::Item(*item));
                }
                T::PureIntrinsic {
                    intrinsic,
                    parameter_types,
                    result_type,
                } => {
                    return dispatch.intrinsic_reference_root(
                        *intrinsic,
                        parameter_types,
                        *result_type,
                    );
                }
                T::StdIntrinsic { origin, .. } => {
                    return Ok(CheckedCallableRoot::StdReference(*origin));
                }
                _ => return Err("checkpoint callable has no checked native root".into()),
            }
        }
    }

    pub(crate) fn checked_snapshot_root(
        native: &CheckedExecutionProgram,
        ty: TypeId,
        mut target: &crate::orchestration::CallTargetSnapshot,
    ) -> Result<CheckedCallableRoot, String> {
        use crate::orchestration::CallTargetSnapshot as T;
        let mut bindings = crate::control::GenericBindings::new();
        let root = Self::snapshot_root(&native.plan.dispatch, target)?;
        loop {
            match target {
                T::Specialized {
                    target: inner,
                    type_bindings,
                    type_parameter_bindings,
                    effect_row_bindings,
                } => {
                    merge_checked_bindings(
                        &mut bindings,
                        type_bindings,
                        type_parameter_bindings,
                        effect_row_bindings,
                    )?;
                    target = inner;
                }
                T::Limited { target: inner, .. } => target = inner,
                T::Lambda { captured, .. } => {
                    merge_checked_bindings(
                        &mut bindings,
                        &captured.type_bindings,
                        &captured.type_parameter_bindings,
                        &captured.effect_row_bindings,
                    )?;
                    break;
                }
                T::PureIntrinsic {
                    intrinsic,
                    parameter_types,
                    result_type,
                } => {
                    native.plan.dispatch.intrinsic_callable_root(
                        crate::intrinsic::dispatch::StdIntrinsicIdentity {
                            intrinsic: *intrinsic,
                            dispatch: etas_std::IntrinsicDispatch::PureKernel,
                        },
                        parameter_types,
                        *result_type,
                    )?;
                    break;
                }
                T::StdIntrinsic {
                    origin,
                    substitutions,
                    intrinsic,
                    dispatch,
                    parameter_types,
                    result_type,
                } => {
                    native.plan.dispatch.std_callable_root(
                        &crate::intrinsic::dispatch::CheckedStdIntrinsicCall {
                            origin: *origin,
                            substitutions: substitutions.clone(),
                            identity: crate::intrinsic::dispatch::StdIntrinsicIdentity {
                                intrinsic: *intrinsic,
                                dispatch: *dispatch,
                            },
                            parameter_types: parameter_types.clone(),
                            result_type: *result_type,
                        },
                    )?;
                    break;
                }
                T::FlowItem(_) | T::ToolItem(_) => break,
                _ => return Err("checkpoint callable has no checked native root".into()),
            }
        }
        let Some(signature) = native.plan.dispatch.type_operands().function(ty) else {
            return Err("checkpoint native callable type is not a function".into());
        };
        validate_snapshot_signature(
            &native.checked,
            &native.plan.dispatch,
            root,
            &signature,
            &bindings,
            || native.plan.checked_spec_facts(),
        )?;
        Ok(root)
    }
    pub(crate) fn checkpoint_metadata(
        &self,
        context: &mut crate::eval::machine::snapshot::CaptureContext,
    ) -> Result<ScopedCallableMetadata, String> {
        for projection in &self.presentation.projections {
            if let Some(owner) = projection.revision_owner() {
                context.bind_revision(owner);
            }
        }
        context.bind_program(&self.native.program);
        let native_program = context.program_reference(&self.native.program.checked)?;
        let mut projections = Vec::with_capacity(self.presentation.projections.len());
        for projection in &self.presentation.projections {
            let edge = projection
                .action_projection()?
                .ok_or("checkpoint callable projection has no revision edge")?;
            let (origin, to_candidate) = if let Some(library) = edge.standard_library_owner() {
                let to_candidate = Arc::ptr_eq(edge.target(), &library.program);
                let owner = if to_candidate {
                    edge.source()
                } else {
                    edge.target()
                };
                (
                    CallableProjectionOrigin::StandardLibrary {
                        owner: Box::new(context.program_reference(owner)?),
                    },
                    to_candidate,
                )
            } else {
                let owner = projection
                    .revision_owner()
                    .ok_or("checkpoint callable projection has no pinned native revision owner")?;
                let to_candidate = Arc::ptr_eq(edge.target(), owner.program());
                let external = owner
                    .saved_external_type_bridge()
                    .is_some_and(|bridge| edge.uses_bridge(bridge));
                if !external && !edge.uses_bridge(owner.type_bridge()) {
                    return Err(
                        "checkpoint callable projection has an unowned checked type bridge".into(),
                    );
                }
                context.bind_revision(owner);
                (
                    CallableProjectionOrigin::Revision {
                        revision: Box::new(CheckpointCodeRevision::for_revision(owner)),
                        external,
                    },
                    to_candidate,
                )
            };
            projections.push(CallableProjectionSnapshot {
                origin,
                to_candidate,
                from: projection.source().1,
                to: projection.target().1,
            });
        }
        Ok(ScopedCallableMetadata {
            native_program,
            native_type: self.native.ty,
            projections,
        })
    }

    pub(crate) fn restore_checkpoint(
        mut program: CheckedExecutionProgram,
        ty: TypeId,
        target: CallTarget,
        projections: Vec<Arc<CallableValueProjection>>,
    ) -> Result<Self, String> {
        let Some(signature) = program.plan.dispatch.type_operands().function(ty) else {
            return Err("checkpoint native callable has no checked function signature".into());
        };
        let root = callable_root(&program, &target)?;
        let application = validate_execution_signature(
            &program,
            root,
            &target,
            &signature,
            projections.first().map(Arc::as_ref),
        )?;
        let plan = program
            .plan
            .select_callable(&program.checked, root)
            .map_err(|errors| format!("checkpoint callable plan is not executable: {errors:?}"))?;
        program.plan = Arc::new(plan);
        Ok(Self {
            native: Rc::new(NativeCallable {
                program,
                application,
                target: target.into(),
                ty,
                signature,
            }),
            presentation: Rc::new(CallablePresentation {
                projections,
                specialization: Default::default(),
            }),
        })
    }
}
