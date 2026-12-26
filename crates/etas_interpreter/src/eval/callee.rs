use super::*;

impl<'a> EvalContext<'a> {
    pub(super) fn artifact_std_callable(
        &self,
        symbol: SymbolId,
        span: Span,
    ) -> Result<Option<CallTarget>, crate::control::ExecutionFault> {
        let Some(declaration) = self.plan.dispatch.standard_body(symbol) else {
            return Ok(None);
        };
        let missing = |reason| {
            crate::control::ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                reason,
            )
        };
        let library = self.plan.standard_library.as_ref().ok_or_else(|| {
            missing("standard library artifact is missing its checked body owner".to_owned())
        })?;
        library
            .callable(declaration, &mut self.library_targets.borrow_mut())
            .map(Some)
            .map_err(missing)
    }

    pub(super) fn eval_std_callable_value(
        &mut self,
        expr: HirExprId,
        frame: &Frame,
        span: Span,
    ) -> Result<Option<InterpValue>, crate::control::ExecutionFault> {
        let Some(HirExpr::Path(path)) = self.checked.hir.exprs.get(expr) else {
            return Ok(None);
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            return Ok(None);
        };
        if frame.contains_value(symbol)
            || !matches!(
                self.plan.dispatch.value_type_ref(expr).and_then(|ty| self
                    .plan
                    .dispatch
                    .type_operands()
                    .function(*ty)),
                Some(_)
            )
        {
            return Ok(None);
        }
        let missing = |message| {
            crate::control::ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                message,
            )
        };
        let target = if let Some(target) = self.artifact_std_callable(symbol, span)? {
            target
        } else {
            if self.std_intrinsic(symbol).is_none() {
                return Ok(None);
            }
            self.plan
                .dispatch
                .callable_checks(etas_frontend::CheckedCallableRoot::StdReference(expr))
                .map_err(missing)?;
            self.resolve_static_call_target(expr, frame, span)?
                .ok_or_else(|| {
                    missing("checked standard callable reference has no native target".to_owned())
                })?
        };
        let request_bindings = frame.bindings_at(
            &self.checked.hir,
            &self.plan.dispatch,
            etas_hir::HirOwner::Expr(expr),
        );
        // Keep the checked template ABI and its lexical substitutions together;
        // the callable may outlive the generic frame that created it.
        let target = if request_bindings.is_empty() {
            target
        } else {
            CallTarget::Specialized {
                target: target.into(),
                type_bindings: request_bindings.sorted_types(),
                type_parameter_bindings: request_bindings.sorted_parameters(),
                effect_row_bindings: request_bindings.sorted_rows(),
            }
        };
        Ok(Some(InterpValue::Callable(target)))
    }

    pub(super) fn source_agent_call_target(
        &self,
        item: HirItemId,
        span: Span,
    ) -> Result<CallTarget, crate::control::ExecutionFault> {
        if self.plan.dispatch.agent_entry(item) == Some(None) {
            return Ok(CallTarget::AgentItem(item));
        }
        match self.revision {
            None => Ok(CallTarget::AgentItem(item)),
            Some(revision) => crate::value::AgentRevisionValue::frozen_declaration(
                revision.clone(),
                self.checked,
                item,
            )
            .map(CallTarget::AgentRevision)
            .map_err(|reason| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    reason,
                )
            }),
        }
    }
    pub(super) fn source_flow_call_target(
        &self,
        item: HirItemId,
        span: Span,
    ) -> Result<CallTarget, crate::control::ExecutionFault> {
        if let Some(revision) = self.revision
            && revision.targets.frozen_methods.contains_key(&item)
        {
            return crate::value::AgentRevisionValue::frozen_method(
                revision.clone(),
                self.checked,
                item,
            )
            .map(CallTarget::AgentRevision)
            .map_err(|reason| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    reason,
                )
            });
        }
        Ok(CallTarget::FlowItem(item))
    }

    pub(super) fn source_tool_call_target(
        &self,
        item: HirItemId,
        span: Span,
    ) -> Result<CallTarget, crate::control::ExecutionFault> {
        if matches!(self.checked.hir.items.get(item), Some(HirItem::Tool(tool)) if matches!(tool.body, HirToolBody::Source(_)))
            && self.plan.dispatch.entry_abi(item).is_some()
        {
            return Ok(CallTarget::ToolItem(item));
        }
        Err(crate::control::ExecutionFault::new(
            AnalysisDiagnosticCode::MissingCheckedFact,
            span,
            "tool value has no checked source callable body",
        ))
    }
    pub(super) fn specialize_call_target_for_call(
        &self,
        call: HirExprId,
        target: CallTarget,
        frame: &Frame,
        span: Span,
    ) -> Result<CallTarget, crate::control::ExecutionFault> {
        let request_bindings = frame.bindings_at(
            &self.checked.hir,
            &self.plan.dispatch,
            etas_hir::HirOwner::Expr(call),
        );
        let target = match target {
            CallTarget::NominalConstructor(ty) => CallTarget::NominalConstructor(
                self.materialized_type(ty, &request_bindings, span)?,
            ),
            CallTarget::PureIntrinsic(call) => CallTarget::PureIntrinsic(
                call.specialize(self.plan.dispatch.type_operands(), &request_bindings)
                    .map_err(|message| {
                        crate::control::ExecutionFault::new(
                            AnalysisDiagnosticCode::MissingCheckedFact,
                            span,
                            message,
                        )
                    })?,
            ),
            CallTarget::StdIntrinsic(call) => CallTarget::StdIntrinsic(
                call.specialize_generic(self.plan.dispatch.type_operands(), &request_bindings)
                    .map_err(|message| {
                        crate::control::ExecutionFault::new(
                            AnalysisDiagnosticCode::MissingCheckedFact,
                            span,
                            message,
                        )
                    })?,
            ),
            other => other,
        };
        let bindings = self
            .plan
            .dispatch
            .checked_call_bindings(call, &request_bindings)
            .map_err(|error| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    format!("checked call bindings cannot be materialized: {error}"),
                )
            })?;
        if bindings.types.is_empty() && bindings.parameters.is_empty() && bindings.rows.is_empty() {
            return Ok(target);
        }
        Ok(CallTarget::Specialized {
            target: target.into(),
            type_bindings: bindings.types,
            type_parameter_bindings: bindings.parameters,
            effect_row_bindings: bindings.rows,
        })
    }

    pub(super) fn resolve_static_call_target_for_call(
        &self,
        call: HirExprId,
        callee: HirExprId,
        args: &[HirArg],
        frame: &Frame,
        span: Span,
    ) -> Result<Option<CallTarget>, crate::control::ExecutionFault> {
        use crate::plan::DirectCall;
        if let Some(target) = self.plan.dispatch.direct_call(call) {
            return match target {
                DirectCall::Flow(item) => self.source_flow_call_target(item, span),
                DirectCall::Agent(item) => self.source_agent_call_target(item, span),
                DirectCall::Tool(item) => self.source_tool_call_target(item, span),
                DirectCall::Library(slot) => {
                    let library = self.plan.standard_library.as_ref();
                    let callable = self.plan.dispatch.library_call(slot);
                    library
                        .zip(callable)
                        .ok_or_else(|| "missing linked standard callable".to_owned())
                        .and_then(|(library, callable)| {
                            self.library_targets.borrow_mut().project(library, callable)
                        })
                        .map_err(|reason| {
                            crate::control::ExecutionFault::new(
                                AnalysisDiagnosticCode::MissingCheckedFact,
                                span,
                                reason,
                            )
                        })
                }
            }
            .map(Some);
        }
        if let Some(checked) = self.plan.dispatch.std_type_member(call) {
            return Ok(Some(CallTarget::StdIntrinsic(checked.clone())));
        }
        let HirExpr::Path(path) = &self.checked.hir.exprs[callee] else {
            return Ok(None);
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            return Ok(None);
        };
        if frame.contains_value(symbol) {
            return Ok(None);
        }
        let Some(symbol_data) = self.checked.symbols.get(symbol) else {
            return Ok(None);
        };
        Ok(match &symbol_data.def {
            SymbolDef::Item { item } if symbol_data.kind == SymbolKind::Flow => Some(
                if matches!(self.checked.hir.items.get(*item), Some(HirItem::Agent(_))) {
                    self.source_agent_call_target(*item, span)?
                } else {
                    self.source_flow_call_target(*item, span)?
                },
            ),
            SymbolDef::Item { item } if symbol_data.kind == SymbolKind::Agent => {
                Some(self.source_agent_call_target(*item, span)?)
            }
            SymbolDef::Item { item } if symbol_data.kind == SymbolKind::Tool => {
                Some(self.source_tool_call_target(*item, span)?)
            }
            SymbolDef::ImportAlias { path, .. } => {
                if let Some(target) = self.artifact_std_callable(symbol, span)? {
                    return Ok(Some(target));
                }
                if self.plan.dispatch.enum_constructor(symbol).is_some() {
                    return Ok(Some(CallTarget::EnumVariant(symbol)));
                }
                if let Some(intrinsic) = self.std_intrinsic(symbol) {
                    return match intrinsic.dispatch {
                        etas_std::IntrinsicDispatch::PureKernel => self
                            .checked_pure_intrinsic_call(call, args, intrinsic.intrinsic, span)
                            .map(|call| Some(CallTarget::PureIntrinsic(call))),
                        _ => self
                            .checked_std_intrinsic_call(call, args, intrinsic, span)
                            .map(|call| Some(CallTarget::StdIntrinsic(call))),
                    };
                }
                match self.source_item_id_for_import_path(path) {
                    Some(item) => match self.checked.hir.items.get(item) {
                        Some(HirItem::Flow(_)) => Some(self.source_flow_call_target(item, span)?),
                        Some(HirItem::Agent(_)) => Some(self.source_agent_call_target(item, span)?),
                        Some(HirItem::Tool(_)) => Some(self.source_tool_call_target(item, span)?),
                        _ => None,
                    },
                    None => None,
                }
            }
            _ if symbol_data.kind == SymbolKind::EnumVariant => {
                Some(CallTarget::EnumVariant(symbol))
            }
            _ => None,
        })
    }

    pub(super) fn resolve_static_call_target(
        &self,
        callee: HirExprId,
        frame: &Frame,
        span: Span,
    ) -> Result<Option<CallTarget>, crate::control::ExecutionFault> {
        let HirExpr::Path(path) = &self.checked.hir.exprs[callee] else {
            return Ok(None);
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            return Ok(None);
        };
        if frame.contains_value(symbol) {
            return Ok(None);
        }
        let Some(symbol_data) = self.checked.symbols.get(symbol) else {
            return Ok(None);
        };
        Ok(match &symbol_data.def {
            SymbolDef::Item { item } if symbol_data.kind == SymbolKind::Flow => Some(
                if matches!(self.checked.hir.items.get(*item), Some(HirItem::Agent(_))) {
                    self.source_agent_call_target(*item, span)?
                } else {
                    self.source_flow_call_target(*item, span)?
                },
            ),
            SymbolDef::Item { item } if symbol_data.kind == SymbolKind::Agent => {
                Some(self.source_agent_call_target(*item, span)?)
            }
            SymbolDef::Item { item } if symbol_data.kind == SymbolKind::Tool => {
                Some(self.source_tool_call_target(*item, span)?)
            }
            SymbolDef::ImportAlias { path, .. } => {
                if let Some(target) = self.artifact_std_callable(symbol, span)? {
                    return Ok(Some(target));
                }
                if self.plan.dispatch.enum_constructor(symbol).is_some() {
                    return Ok(Some(CallTarget::EnumVariant(symbol)));
                }
                if let Some(intrinsic) = self.std_intrinsic(symbol) {
                    return match intrinsic.dispatch {
                        etas_std::IntrinsicDispatch::PureKernel => self
                            .checked_pure_intrinsic_callable(callee, intrinsic.intrinsic, span)
                            .map(|call| Some(CallTarget::PureIntrinsic(call))),
                        _ => self
                            .checked_std_intrinsic_callable(callee, intrinsic, span)
                            .map(|call| Some(CallTarget::StdIntrinsic(call))),
                    };
                }
                match self.source_item_id_for_import_path(path) {
                    Some(item) => match self.checked.hir.items.get(item) {
                        Some(HirItem::Flow(_)) => Some(self.source_flow_call_target(item, span)?),
                        Some(HirItem::Agent(_)) => Some(self.source_agent_call_target(item, span)?),
                        Some(HirItem::Tool(_)) => Some(self.source_tool_call_target(item, span)?),
                        _ => None,
                    },
                    None => None,
                }
            }
            _ if symbol_data.kind == SymbolKind::EnumVariant => {
                Some(CallTarget::EnumVariant(symbol))
            }
            _ => None,
        })
    }

    fn checked_pure_intrinsic_call(
        &self,
        call: HirExprId,
        args: &[HirArg],
        intrinsic: etas_std::StdIntrinsicId,
        span: Span,
    ) -> Result<crate::intrinsic::dispatch::CheckedPureIntrinsicCall, crate::control::ExecutionFault>
    {
        let parameter_types = args
            .iter()
            .map(|arg| match arg {
                HirArg::Positional(expr) | HirArg::Named { value: expr, .. } => self
                    .plan
                    .dispatch
                    .value_type_ref(expr)
                    .copied()
                    .ok_or_else(|| {
                        crate::control::ExecutionFault::new(
                            AnalysisDiagnosticCode::MissingCheckedFact,
                            span,
                            format!(
                                "pure intrinsic argument expression {} is missing its checked type",
                                expr.0
                            ),
                        )
                    }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result_type = self
            .plan
            .dispatch
            .value_type_ref(call)
            .copied()
            .ok_or_else(|| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    format!(
                        "pure intrinsic call expression {} is missing its checked result type",
                        call.0
                    ),
                )
            })?;
        Ok(crate::intrinsic::dispatch::CheckedPureIntrinsicCall {
            intrinsic,
            parameter_types,
            result_type,
        })
    }

    fn checked_pure_intrinsic_callable(
        &self,
        callee: HirExprId,
        intrinsic: etas_std::StdIntrinsicId,
        span: Span,
    ) -> Result<crate::intrinsic::dispatch::CheckedPureIntrinsicCall, crate::control::ExecutionFault>
    {
        let callable_type = self
            .plan
            .dispatch
            .value_type_ref(callee)
            .copied()
            .ok_or_else(|| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    format!(
                        "pure intrinsic callable expression {} is missing its checked type",
                        callee.0
                    ),
                )
            })?;
        let Some(flow) = self.plan.dispatch.type_operands().function(callable_type) else {
            return Err(crate::control::ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                format!(
                    "pure intrinsic callable expression {} does not have a checked flow type",
                    callee.0
                ),
            ));
        };
        Ok(crate::intrinsic::dispatch::CheckedPureIntrinsicCall {
            intrinsic,
            parameter_types: flow.input.clone(),
            result_type: flow.output,
        })
    }

    fn checked_std_intrinsic_call(
        &self,
        call: HirExprId,
        args: &[HirArg],
        identity: crate::intrinsic::dispatch::StdIntrinsicIdentity,
        span: Span,
    ) -> Result<crate::intrinsic::dispatch::CheckedStdIntrinsicCall, crate::control::ExecutionFault>
    {
        let parameter_types = args
            .iter()
            .map(|arg| match arg {
                HirArg::Positional(expr) | HirArg::Named { value: expr, .. } => self.plan.dispatch.value_type_ref(expr)
                    .copied()
                    .ok_or_else(|| {
                        crate::control::ExecutionFault::new(
                            AnalysisDiagnosticCode::MissingCheckedFact,
                            span,
                            format!(
                                "standard intrinsic argument expression {} is missing its checked type",
                                expr.0
                            ),
                        )
                    }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result_type = self
            .plan
            .dispatch
            .value_type_ref(call)
            .copied()
            .ok_or_else(|| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    format!(
                        "standard intrinsic call expression {} is missing its checked result type",
                        call.0
                    ),
                )
            })?;
        Ok(crate::intrinsic::dispatch::CheckedStdIntrinsicCall {
            identity,
            origin: call,
            substitutions: Vec::new(),
            parameter_types,
            result_type,
        })
    }

    fn checked_std_intrinsic_callable(
        &self,
        callee: HirExprId,
        identity: crate::intrinsic::dispatch::StdIntrinsicIdentity,
        span: Span,
    ) -> Result<crate::intrinsic::dispatch::CheckedStdIntrinsicCall, crate::control::ExecutionFault>
    {
        let callable_type = self
            .plan
            .dispatch
            .value_type_ref(callee)
            .copied()
            .ok_or_else(|| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    format!(
                        "standard intrinsic callable expression {} is missing its checked type",
                        callee.0
                    ),
                )
            })?;
        let Some(flow) = self.plan.dispatch.type_operands().function(callable_type) else {
            return Err(crate::control::ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                format!(
                    "standard intrinsic callable expression {} does not have a checked flow type",
                    callee.0
                ),
            ));
        };
        Ok(crate::intrinsic::dispatch::CheckedStdIntrinsicCall {
            identity,
            origin: callee,
            substitutions: Vec::new(),
            parameter_types: flow.input.clone(),
            result_type: flow.output,
        })
    }

    pub(super) fn source_item_id_for_import_path(&self, path: &[String]) -> Option<HirItemId> {
        self.plan
            .dispatch
            .imported_source_item(path)
            .or_else(|| self.canonical_source_item_for_import_path(path))
    }

    fn canonical_source_item_for_import_path(&self, path: &[String]) -> Option<HirItemId> {
        self.checked.hir.symbols.iter().find_map(|symbol| {
            if !matches!(
                symbol.kind,
                SymbolKind::Flow
                    | SymbolKind::Agent
                    | SymbolKind::Tool
                    | SymbolKind::TopLevelLet
                    | SymbolKind::Spec
                    | SymbolKind::Protocol
                    | SymbolKind::Effect
                    | SymbolKind::EffectAction
            ) {
                return None;
            }
            let SymbolDef::Item { item } = symbol.def else {
                return None;
            };
            let module = self.checked.hir.modules_arena.get(symbol.defining_module)?;
            let module_name = module.name.as_ref()?;
            let mut canonical_path = module_name
                .segments
                .iter()
                .map(|segment| segment.name.to_string())
                .collect::<Vec<_>>();
            canonical_path.push(
                symbol
                    .name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&symbol.name)
                    .to_owned(),
            );
            (canonical_path == path).then_some(item)
        })
    }
}
