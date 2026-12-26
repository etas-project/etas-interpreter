use super::*;

pub(super) struct CallOrigins {
    pub(super) calls: HashMap<HirExprId, CheckedStdIntrinsicCall>,
    pub(super) primitive_pure_operands: bool,
}

fn primitive(project: &CheckedProject, ty: etas_types::TypeId) -> bool {
    matches!(
        project.type_store.get(ty),
        Some(etas_types::Type::Primitive(_))
    )
}

fn primitive_signature(
    project: &CheckedProject,
    input: &[etas_types::TypeId],
    output: etas_types::TypeId,
) -> bool {
    primitive(project, output) && input.iter().all(|ty| primitive(project, *ty))
}

/// Generic kernels may specialize at a later invocation. Only omit composite
/// shapes when the imported contracts and all checked operand types are closed primitives.
pub(super) fn primitive_contracts(
    project: &CheckedProject,
    imported: &HashMap<StdIntrinsicId, IntrinsicDispatch>,
    references: &HashMap<IntrinsicCallableAbi, HirExprId>,
) -> bool {
    let contracts_are_primitive = imported
        .iter()
        .filter(|(_, kind)| **kind == IntrinsicDispatch::PureKernel)
        .all(|(id, _)| {
            let Some(symbol) = project
                .std_registry
                .intrinsic(*id)
                .and_then(|d| project.std_registry.lookup_qualified(&d.qualified_path))
            else {
                return false;
            };
            matches!(symbol.decl, etas_std::StdDecl::Flow(_))
                && project
                    .std_registry
                    .flow_declarations(symbol.id)
                    .all(|flow| {
                        flow.type_params.is_empty()
                            && matches!(flow.output, etas_std::StdType::Primitive(_))
                            && flow
                                .params
                                .iter()
                                .all(|ty| matches!(ty, etas_std::StdType::Primitive(_)))
                    })
        });
    contracts_are_primitive
        && references.keys().all(|abi| {
            imported.get(&StdIntrinsicId(abi.intrinsic)) != Some(&IntrinsicDispatch::PureKernel)
                || primitive_signature(project, &abi.input, abi.output)
        })
}

pub(super) fn lower(
    project: &CheckedProject,
    symbols: &HashMap<SymbolId, StdIntrinsicIdentity>,
    methods: &HashMap<HirExprId, CheckedStdIntrinsicCall>,
) -> Result<CallOrigins, String> {
    let mut origins = HashMap::new();
    let mut primitive_pure_operands = methods.values().all(|call| {
        call.identity.dispatch != IntrinsicDispatch::PureKernel
            || primitive_signature(project, &call.parameter_types, call.result_type)
    });
    for (expr, node) in project.hir.exprs.iter() {
        let path = match node {
            HirExpr::Call { callee, .. } => match project.hir.exprs.get(*callee) {
                Some(HirExpr::Path(path)) => path,
                _ => continue,
            },
            HirExpr::Path(path) => path,
            _ => continue,
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            continue;
        };
        let Some(identity) = symbols.get(&symbol) else {
            continue;
        };
        // A direct kernel call needs its checked result type. A first-class
        // reference needs its checked function type. Sites without either
        // cannot construct a call target or consult the value adapter.
        let Some(ty) = project.types.expr_types.get(&expr) else {
            continue;
        };
        if identity.dispatch == IntrinsicDispatch::PureKernel {
            primitive_pure_operands &= match node {
                HirExpr::Call { args, .. } => {
                    primitive(project, *ty)
                        && args.iter().all(|arg| {
                            let (etas_hir::HirArg::Positional(id)
                            | etas_hir::HirArg::Named { value: id, .. }) = arg;
                            project
                                .types
                                .expr_types
                                .get(id)
                                .is_some_and(|ty| primitive(project, *ty))
                        })
                }
                HirExpr::Path(_) => {
                    matches!(project.type_store.get(*ty), Some(etas_types::Type::Function(sig)) if primitive_signature(project, &sig.input, sig.output))
                }
                _ => unreachable!("only direct calls and references have a symbol here"),
            };
            continue;
        }
        let (parameter_types, result_type) = match node {
            HirExpr::Call { args, .. } => {
                let parameters = args
                    .iter()
                    .map(|arg| match arg {
                        etas_hir::HirArg::Positional(expr)
                        | etas_hir::HirArg::Named { value: expr, .. } => {
                            project.types.expr_types.get(expr).copied().ok_or_else(|| {
                                "standard intrinsic origin is missing a checked argument type"
                                    .to_owned()
                            })
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                (parameters, *ty)
            }
            HirExpr::Path(_) => {
                let Some(etas_types::Type::Function(signature)) = project.type_store.get(*ty)
                else {
                    return Err(
                        "standard intrinsic reference origin is missing its checked function type"
                            .into(),
                    );
                };
                (signature.input.clone(), signature.output)
            }
            _ => return Err("standard intrinsic origin is not a callable expression".into()),
        };
        origins.insert(
            expr,
            CheckedStdIntrinsicCall {
                identity: *identity,
                origin: expr,
                substitutions: Vec::new(),
                parameter_types,
                result_type,
            },
        );
    }
    origins.extend(methods.iter().map(|(expr, call)| (*expr, call.clone())));
    Ok(CallOrigins {
        calls: origins,
        primitive_pure_operands,
    })
}

impl IntrinsicDispatchTable {
    pub(crate) fn task_callback_origin(
        &self,
        expr: HirExprId,
    ) -> Result<&CheckedStdIntrinsicCall, String> {
        let call = self
            .program
            .std_call_origins
            .get(&expr)
            .ok_or("task callback has no checked primitive origin")?;
        if !matches!(
            self.resolve_std_callable(call.identity)?,
            crate::intrinsic::dispatch::StdCallable::Task(
                etas_std::StdTaskIntrinsic::Run | etas_std::StdTaskIntrinsic::Start
            )
        ) {
            return Err("task callback origin is not a checked task entry primitive".into());
        }
        Ok(call)
    }

    pub(crate) fn validate_std_call_origin(
        &self,
        origin: HirExprId,
        identity: StdIntrinsicIdentity,
    ) -> Result<(), String> {
        self.resolve_std_callable(identity)?;
        match self.program.std_call_origins.get(&origin) {
            Some(expected) if expected.identity == identity => Ok(()),
            Some(_) => Err("standard intrinsic origin resolves to a different descriptor".into()),
            None => Err("standard intrinsic origin has no checked descriptor binding".into()),
        }
    }

    pub(crate) fn validate_std_call_template(
        &self,
        origin: HirExprId,
        identity: StdIntrinsicIdentity,
        substitutions: &[crate::intrinsic::dispatch::IntrinsicSubstitutionStep],
        parameters: &[etas_types::TypeId],
        result: etas_types::TypeId,
    ) -> Result<(), String> {
        self.validate_std_call_origin(origin, identity)?;
        let call = self
            .program
            .std_call_origins
            .get(&origin)
            .ok_or("standard intrinsic origin has no checked descriptor binding")?;
        validate_template(
            call,
            substitutions,
            parameters,
            result,
            self.type_operands(),
        )
    }

    /// Recheck a saved callback ABI against the linked primitive descriptor. This does not select
    /// an executable entry or grant permission to dispatch the primitive.
    pub(crate) fn recheck_task_callback(
        &self,
        saved: &CheckedStdIntrinsicCall,
    ) -> Result<etas_types::TypeId, String> {
        let expected = self
            .program
            .std_call_origins
            .get(&saved.origin)
            .ok_or("task callback has no checked primitive origin")?;
        if expected.identity != saved.identity {
            return Err("task callback origin resolves to a different descriptor".into());
        }
        if !matches!(
            self.program
                .handlers
                .executable(saved.identity.intrinsic, saved.identity.dispatch)?,
            crate::intrinsic::dispatch::StdCallable::Task(
                etas_std::StdTaskIntrinsic::Run | etas_std::StdTaskIntrinsic::Start
            )
        ) {
            return Err("task callback origin is not a checked task entry primitive".into());
        }
        validate_template(
            expected,
            &saved.substitutions,
            &saved.parameter_types,
            saved.result_type,
            self.type_operands(),
        )?;
        saved
            .parameter_types
            .first()
            .copied()
            .ok_or_else(|| "task entry has no checked callback parameter".into())
    }
}

fn validate_template(
    call: &CheckedStdIntrinsicCall,
    substitutions: &[crate::intrinsic::dispatch::IntrinsicSubstitutionStep],
    parameters: &[etas_types::TypeId],
    result: etas_types::TypeId,
    operands: &crate::plan::type_operands::TypeOperands,
) -> Result<(), String> {
    let input = call
        .parameter_types
        .iter()
        .map(|ty| CheckedStdIntrinsicCall::instantiate_type_with(operands, *ty, substitutions))
        .collect::<Result<Vec<_>, _>>()?;
    let output =
        CheckedStdIntrinsicCall::instantiate_type_with(operands, call.result_type, substitutions)?;
    if input.len() != parameters.len()
        || input
            .iter()
            .zip(parameters)
            .any(|(left, right)| !operands.same_intrinsic_abi(*left, *right))
        || !operands.same_intrinsic_abi(output, result)
    {
        return Err("standard intrinsic ABI differs from its checked origin".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_call_origins_require_the_current_resolved_descriptor() {
        let project = crate::testing::project::checked_project(
            "module app.main; import std.io.{println, eprintln}; flow main() -> unit { println(\"out\"); eprintln(\"err\"); return; }",
        );
        let table = IntrinsicDispatchTable::for_project(&project).unwrap();
        let entries = table.program.std_call_origins.iter().collect::<Vec<_>>();
        let (origin, call) = entries[0];
        let identity = call.identity;
        table.validate_std_call_origin(*origin, identity).unwrap();
        let (_, other) = entries
            .iter()
            .find(|(_, other)| other.identity != identity)
            .unwrap();
        let error = table
            .validate_std_call_origin(*origin, other.identity)
            .unwrap_err();
        assert!(error.contains("different descriptor"), "{error}");
        let error = table
            .validate_std_call_origin(HirExprId(u32::MAX), identity)
            .unwrap_err();
        assert!(error.contains("no checked descriptor binding"), "{error}");
    }

    #[test]
    fn snapshot_validation_rejects_an_intrinsic_with_a_forged_origin() {
        use crate::{
            eval::machine::snapshot::SnapshotValidator,
            orchestration::{
                CallTargetSnapshot, ContinuationSnapshot, MachineFrameSnapshot, MachineSnapshot,
            },
        };
        let project = crate::testing::project::checked_project(
            "module app.main; import std.io.println; flow main() -> unit { println(\"out\"); return; }",
        );
        let plan = crate::Interpreter
            .plan(&project, crate::api::PlanOptions)
            .plan
            .unwrap();
        let limits = etas_host::StorageLimits::default();
        let lowered_fixture_116 = crate::testing::lowered(&project);
        let validator = SnapshotValidator::new(
            &lowered_fixture_116.runtime,
            &plan.slots,
            &plan.dispatch,
            &plan.closures,
            &limits,
        );
        let (origin, args) = project
            .hir
            .exprs
            .iter()
            .find_map(|(expr, node)| match node {
                HirExpr::Call { args, .. } => Some((expr, args)),
                _ => None,
            })
            .unwrap();
        let identity = plan.dispatch.program.std_call_origins[&origin].identity;
        let parameters = args
            .iter()
            .map(|arg| match arg {
                etas_hir::HirArg::Positional(expr)
                | etas_hir::HirArg::Named { value: expr, .. } => project.types.expr_types[expr],
            })
            .collect::<Vec<_>>();
        let result = project.types.expr_types[&origin];
        let span = project.hir.blocks.iter().next().unwrap().1.span;
        for (origin, parameters, result, valid) in [
            (origin, parameters.clone(), result, true),
            (HirExprId(u32::MAX), parameters.clone(), result, false),
            (origin, vec![result], result, false),
            (origin, parameters.clone(), parameters[0], false),
        ] {
            let target = CallTargetSnapshot::StdIntrinsic {
                origin,
                substitutions: Vec::new(),
                intrinsic: identity.intrinsic,
                dispatch: identity.dispatch,
                parameter_types: parameters,
                result_type: result,
            };
            let machine = MachineSnapshot {
                auxiliary: Vec::new(),
                input: None,
                program_owners: Default::default(),
                suspended_programs: Vec::new(),
                frames: vec![MachineFrameSnapshot::Continuation {
                    continuation: ContinuationSnapshot::ComposedCall {
                        site: None,
                        remaining: vec![target],
                        span,
                    },
                }],
                residual: Default::default(),
            };
            let actual = validator.validate_machine(&machine);
            assert_eq!(actual.is_ok(), valid, "{actual:?}");
        }
    }
}
