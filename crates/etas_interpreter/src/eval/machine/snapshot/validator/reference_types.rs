use etas_hir::SymbolId;
use etas_types::TypeId;

use super::{CallTargetSnapshot, SnapshotValidator, ValueSnapshot};

impl SnapshotValidator<'_> {
    pub(super) fn typed_slot_value(
        &self,
        value: &ValueSnapshot,
        ty: TypeId,
        bindings: &crate::control::GenericBindings,
    ) -> Result<(), String> {
        self.snapshot_value_in(value, super::call_target::ReferenceScope::CheckedSlot)?;
        self.reference_value(value, ty, bindings)
    }

    pub(super) fn typed_expression_value(
        &self,
        value: &ValueSnapshot,
        expr: etas_hir::HirExprId,
        bindings: &crate::control::GenericBindings,
    ) -> Result<(), String> {
        self.snapshot_value_in(value, super::call_target::ReferenceScope::CheckedSlot)?;
        self.reference_expression(value, expr, bindings)
    }

    pub(super) fn reference_expression(
        &self,
        value: &ValueSnapshot,
        expr: etas_hir::HirExprId,
        bindings: &crate::control::GenericBindings,
    ) -> Result<(), String> {
        let ty = *self
            .checked
            .types
            .expr_types
            .get(&expr)
            .ok_or("checkpoint expression has no checked value type")?;
        self.reference_value(value, ty, bindings)
    }

    pub(super) fn pending_call_target(
        &self,
        call: etas_hir::HirExprId,
        target: &CallTargetSnapshot,
        site: &etas_hir::HirExpr,
        bindings: &crate::control::GenericBindings,
        receiver: Option<&ValueSnapshot>,
    ) -> Result<(), String> {
        let method = self
            .dispatch
            .method(call)
            .map(|_| {
                self.dispatch.resolve_method(
                    self.checked,
                    call,
                    bindings,
                    receiver.and_then(|value| match value {
                        ValueSnapshot::Existential { header, value } => {
                            Some(crate::value::ExistentialEvidence::Snapshot {
                                header,
                                value,
                                revisions: self.revisions,
                            })
                        }
                        _ => None,
                    }),
                )
            })
            .transpose()?;
        let expected = if let Some(method) = &method {
            crate::control::CheckedCallBindings {
                types: method.bindings.types.clone(),
                parameters: method.bindings.parameters.clone(),
                rows: method.bindings.rows.clone(),
            }
        } else {
            self.dispatch.checked_call_bindings(call, bindings)?
        };
        if !expected.types.is_empty()
            || !expected.parameters.is_empty()
            || !expected.rows.is_empty()
        {
            let CallTargetSnapshot::Specialized {
                type_bindings,
                type_parameter_bindings,
                effect_row_bindings,
                ..
            } = target
            else {
                return Err("checkpoint call is missing its checked specialization".into());
            };
            if type_bindings != &expected.types
                || type_parameter_bindings != &expected.parameters
                || effect_row_bindings != &expected.rows
            {
                return Err(
                    "checkpoint call specialization differs from its checked generic arguments"
                        .into(),
                );
            }
        }
        if let Some(method) = method {
            self.pending_method_target(call, target, method.target, bindings)?;
        }
        if let etas_hir::HirExpr::Call { callee, .. } = site
            && !self.checked.types.agent_method_calls.contains_key(&call)
        {
            let mut specialization = bindings.clone();
            specialization.extend(expected.types);
            specialization.parameters.extend(expected.parameters);
            specialization.rows.extend(expected.rows);
            if self.pending_direct_intrinsic(call, target, site, &specialization)? {
                return Ok(());
            }
            let ty = *self
                .checked
                .types
                .expr_types
                .get(callee)
                .ok_or("checkpoint pending call has no checked callee type")?;
            return self.reference_target_type_with_bindings(target, ty, &specialization);
        }
        if !self.reference_presence.borrow_mut().contains(target) {
            return Ok(());
        }
        let mut seen = std::collections::HashSet::new();
        let mut pending = vec![target];
        while let Some(target) = pending.pop() {
            match target {
                CallTargetSnapshot::AgentRevision(reference) => {
                    let agent = self
                        .revisions
                        .ok_or("checkpoint agent reference requires freshly prepared revisions")?
                        .restore(reference, self.checked)?;
                    if let Some(symbol) = self.checked.types.agent_method_calls.get(&call) {
                        let selected = self
                            .checked
                            .types
                            .agent_methods
                            .get(symbol)
                            .ok_or("checkpoint call has no checked agent method selection")?;
                        let expected = agent
                            .select_method(self.checked, selected.agent, selected.body)?
                            .checkpoint_reference()?;
                        if &expected != reference.as_ref() {
                            return Err(
                                "checkpoint agent method differs from its checked call selection"
                                    .into(),
                            );
                        }
                    } else if let etas_hir::HirExpr::Call { callee, .. } = site {
                        let ty = self.expression_type(*callee, bindings)?;
                        self.reference_target_type(target, ty)?;
                    } else {
                        return Err(
                            "checkpoint agent target has no checked callable selection".into()
                        );
                    }
                }
                CallTargetSnapshot::Scoped { .. } => {
                    let etas_hir::HirExpr::Call { callee, .. } = site else {
                        return Err(
                            "checkpoint scoped target has no checked callable expression".into(),
                        );
                    };
                    self.reference_target_type(target, self.expression_type(*callee, bindings)?)?;
                }
                CallTargetSnapshot::Limited { target, .. }
                | CallTargetSnapshot::Specialized { target, .. } => {
                    if target
                        .shared_identity()
                        .is_none_or(|key| seen.insert((0, key as usize)))
                    {
                        pending.push(target);
                    }
                }
                CallTargetSnapshot::Composed(targets) => {
                    if targets
                        .shared_identity()
                        .is_none_or(|key| seen.insert((1, key as usize)))
                    {
                        pending.extend(targets.iter());
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn expression_type(
        &self,
        expr: etas_hir::HirExprId,
        bindings: &crate::control::GenericBindings,
    ) -> Result<TypeId, String> {
        let ty = *self
            .checked
            .types
            .expr_types
            .get(&expr)
            .ok_or("checkpoint call has no checked callee type")?;
        self.dispatch
            .type_operands()
            .instantiate(bindings)
            .substitute(ty)
            .map_err(|error| format!("checkpoint callee type is not materialized: {error}"))
    }

    pub(super) fn validate_local_references(
        &self,
        symbol: SymbolId,
        value: &ValueSnapshot,
        bindings: &crate::control::GenericBindings,
    ) -> Result<(), String> {
        let ty = self
            .dispatch
            .value_bindings()
            .value(symbol)
            .ok_or("checkpoint agent local has no checked value type")?;
        self.reference_value(value, ty, bindings)
    }

    pub(super) fn reference_value(
        &self,
        value: &ValueSnapshot,
        expected: TypeId,
        bindings: &crate::control::GenericBindings,
    ) -> Result<(), String> {
        // Task effect rows may stay abstract in Handler arms; the output
        // type still comes from the checked start invocation and its bindings.
        let source_task = match value {
            ValueSnapshot::Nominal { ty, value }
                if etas_types::source_execution::task(
                    &self.checked.type_store,
                    &self.checked.types.known_std_types,
                    *ty,
                )
                .is_some() =>
            {
                match value.as_ref() {
                    ValueSnapshot::Record(fields) => fields
                        .iter()
                        .find(|(name, _)| name == "handle")
                        .map(|(_, value)| (*ty, value)),
                    _ => None,
                }
            }
            _ => None,
        };
        let task_value = source_task
            .map(|(_, payload)| payload)
            .or_else(|| (!self.checked.hir.source_standard_types).then_some(value));
        if let Some(ValueSnapshot::TaskRuntime(
            task_value @ crate::orchestration::TaskValueSnapshot::Task { task, .. },
        )) = task_value
            && let Some(ty) = etas_types::source_execution::task(
                &self.checked.type_store,
                &self.checked.types.known_std_types,
                expected,
            )
        {
            self.tasks
                .ok_or("Task value has no scheduler snapshot")?
                .validate_value(*task_value)?;
            let output = self
                .dispatch
                .type_operands()
                .instantiate(bindings)
                .substitute(ty.output)
                .map_err(|error| format!("Task output type is not materialized: {error}"))?;
            let actual = self.task_output_type(crate::driver::scheduler::TaskId(*task))?;
            if let Some((actual_type, _)) = source_task {
                let declared = etas_types::source_execution::task(
                    &self.checked.type_store,
                    &self.checked.types.known_std_types,
                    actual_type,
                )
                .expect("selected source task envelope");
                if declared.output != actual {
                    return Err("Task record result type differs from its live task".into());
                }
                crate::value::contract::validate(
                    self,
                    [crate::value::contract::Seed {
                        value: crate::value::contract::Value::Snapshot(value),
                        ty: actual_type,
                    }],
                    bindings,
                )?;
            }
            return if actual == output {
                Ok(())
            } else {
                Err(format!(
                    "Task output `{}` differs from checked slot `{}`",
                    etas_types::ty::display_type(&self.checked.type_store, actual),
                    etas_types::ty::display_type(&self.checked.type_store, output)
                ))
            };
        }
        if matches!(value, ValueSnapshot::TaskRuntime(_))
            && matches!(
                self.checked.type_store.get(expected),
                Some(etas_types::Type::Continuation(_))
            )
        {
            return crate::value::contract::Context::native(
                self,
                crate::value::contract::Value::Snapshot(value),
                expected,
            );
        }
        crate::value::contract::validate(
            self,
            [crate::value::contract::Seed {
                value: crate::value::contract::Value::Snapshot(value),
                ty: expected,
            }],
            bindings,
        )
    }
}
