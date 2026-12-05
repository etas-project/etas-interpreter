use crate::control::{CallTarget, GenericBindings};

/// A callable recipe; every Rc-backed runtime target is built on its worker.
#[derive(Clone, Debug)]
pub(crate) enum FrozenCpuCallable {
    Closure {
        expr: etas_hir::HirExprId,
        captures: Vec<(etas_hir::SymbolId, super::FrozenValue)>,
        bindings: GenericBindings,
    },
    BoundMethod {
        target: Box<Self>,
        receiver: super::FrozenValue,
        slot: u32,
    },
    FlowItem(etas_hir::HirItemId),
    ExternalFlow {
        callable: etas_code::CallableId,
        item: etas_hir::HirItemId,
    },
    Specialized {
        target: Box<Self>,
        types: Vec<(String, etas_types::TypeId)>,
        parameters: Vec<(etas_types::TypeId, etas_types::TypeId)>,
        rows: Vec<(String, etas_types::EffectRowRef)>,
    },
}

impl FrozenCpuCallable {
    pub(crate) fn capture(
        dispatch: &crate::plan::IntrinsicDispatchTable,
        target: &CallTarget,
        minimum_work: u64,
    ) -> Option<Self> {
        Self::capture_with(dispatch, target, minimum_work, &GenericBindings::new())
    }

    fn capture_with(
        dispatch: &crate::plan::IntrinsicDispatchTable,
        target: &CallTarget,
        minimum_work: u64,
        bindings: &GenericBindings,
    ) -> Option<Self> {
        Some(match target {
            CallTarget::Lambda { expr, captured } => {
                let fact = dispatch.cpu_closure(*expr)?;
                let bindings = captured.generic_bindings();
                let contract = materialized_contract(dispatch, fact, minimum_work, bindings)?;
                Self::Closure {
                    expr: *expr,
                    captures: contract
                        .captures
                        .iter()
                        .map(|capture| {
                            Some((
                                capture.symbol,
                                super::FrozenValue::freeze(&captured.get(capture.symbol)?)?,
                            ))
                        })
                        .collect::<Option<_>>()?,
                    bindings: bindings.clone(),
                }
            }
            CallTarget::BoundMethod {
                target,
                receiver,
                slot,
            } => Self::BoundMethod {
                target: Box::new(Self::capture_with(
                    dispatch,
                    target,
                    minimum_work,
                    bindings,
                )?),
                receiver: super::FrozenValue::freeze(receiver)?,
                slot: *slot,
            },
            CallTarget::FlowItem(item) => {
                let fact = dispatch.cpu_callable(*item)?;
                materialized_contract(dispatch, fact, minimum_work, bindings)?;
                match fact.origin.as_ref()? {
                    etas_frontend::CpuCallableOrigin::Program => Self::FlowItem(*item),
                    etas_frontend::CpuCallableOrigin::Package(callable) => Self::ExternalFlow {
                        callable: callable.clone(),
                        item: *item,
                    },
                }
            }
            CallTarget::Specialized {
                target,
                type_bindings,
                type_parameter_bindings,
                effect_row_bindings,
            } => {
                let mut specialized = bindings.clone();
                specialized.types.extend(type_bindings.iter().cloned());
                specialized
                    .parameters
                    .extend(type_parameter_bindings.iter().copied());
                specialized.rows.extend(effect_row_bindings.iter().cloned());
                Self::Specialized {
                    target: Box::new(Self::capture_with(
                        dispatch,
                        target,
                        minimum_work,
                        &specialized,
                    )?),
                    types: type_bindings.clone(),
                    parameters: type_parameter_bindings.clone(),
                    rows: effect_row_bindings.clone(),
                }
            }
            _ => return None,
        })
    }

    pub(crate) fn thaw(&self, program: &super::PreparedCpuProgram) -> CallTarget {
        match self {
            Self::Closure {
                expr,
                captures,
                bindings,
            } => {
                let layout = program
                    .plan
                    .closures
                    .get(*expr)
                    .expect("dispatch closure layout");
                let mut captured = crate::control::Frame::with_generic_bindings(
                    layout.slots.clone(),
                    bindings.clone(),
                );
                for (symbol, value) in captures {
                    captured.insert(*symbol, value.clone().thaw());
                }
                CallTarget::Lambda {
                    expr: *expr,
                    captured,
                }
            }
            Self::BoundMethod {
                target,
                receiver,
                slot,
            } => CallTarget::BoundMethod {
                target: target.thaw(program).into(),
                receiver: crate::value::SharedValue::new(receiver.clone().thaw()),
                slot: *slot,
            },
            Self::FlowItem(item) => CallTarget::FlowItem(*item),
            Self::ExternalFlow { callable, item } => {
                assert!(
                    matches!(&program.plan.dispatch.cpu_callable(*item).expect("prepared CPU entry").origin,
                    Some(etas_frontend::CpuCallableOrigin::Package(owner)) if owner == callable),
                    "frozen package callable belongs to its prepared program"
                );
                CallTarget::FlowItem(*item)
            }
            Self::Specialized {
                target,
                types,
                parameters,
                rows,
            } => CallTarget::Specialized {
                target: target.thaw(program).into(),
                type_bindings: types.clone(),
                type_parameter_bindings: parameters.clone(),
                effect_row_bindings: rows.clone(),
            },
        }
    }
}

fn materialized_contract<'a>(
    dispatch: &crate::plan::IntrinsicDispatchTable,
    fact: &'a crate::plan::CpuEntry,
    minimum_work: u64,
    bindings: &GenericBindings,
) -> Option<&'a etas_frontend::CpuFreezeContract> {
    let contract = fact.freeze_contract.as_ref()?;
    if !fact.eligible
        || (minimum_work != 0 && !fact.estimated_work.is_some_and(|work| work >= minimum_work))
    {
        return None;
    }
    let operands = dispatch.type_operands();
    let mut instance = operands.instantiate(bindings);
    contract
        .parameters
        .iter()
        .chain([&contract.output])
        .chain(contract.captures.iter().map(|capture| &capture.ty))
        .all(|&ty| {
            instance
                .substitute(ty)
                .is_ok_and(|ty| operands.freezable(ty))
        })
        .then_some(contract)
}
