use super::*;
use crate::{
    driver::scheduler::{ReadyTaskSnapshot, SourceSchedulingPolicy},
    eval::machine::{EvalMachine, MachinePoll},
};

struct SelectedPolicy {
    program: crate::value::CheckedExecutionProgram,
    item: HirItemId,
    bindings: crate::control::GenericBindings,
    projections: Vec<crate::plan::code::RevisionProjection>,
}

impl EvalContext<'_> {
    pub(super) fn execute_resource_scope(
        &mut self,
        item: HirItemId,
        args: Vec<InterpValue>,
        bindings: &crate::control::GenericBindings,
        site: Option<crate::control::CallSite>,
        span: Span,
    ) -> ControlSignal {
        let Some(crate::control::CallSite {
            kind: crate::control::CallSiteKind::Expr { expr },
            ..
        }) = site
        else {
            return ControlSignal::missing_checked_fact(
                "resource scope has no checked invocation origin",
                span,
            );
        };
        let Some((InterpValue::Callable(body), rest)) = args.split_first() else {
            return ControlSignal::missing_checked_fact(
                "resource scope requires its checked callback",
                span,
            );
        };
        let cleanup = match rest {
            [] => None,
            [InterpValue::Callable(release)] => {
                use crate::driver::scheduler::ScopeCleanup;
                let dispatch = &self.plan.dispatch;
                let report = dispatch
                    .entry_abi(item)
                    .expect("checked scope entry")
                    .output;
                let ui = dispatch
                    .type_operands()
                    .applied(report)
                    .is_some_and(|(ctor, _)| {
                        Some(ctor) == dispatch.resolve_type(&["std", "ui", "UiScopeReport"])
                    });
                Some(if ui {
                    ScopeCleanup::Ui(release.clone())
                } else {
                    ScopeCleanup::Lease(release.clone())
                })
            }
            [InterpValue::Callable(restore), session] => {
                let prior = match self.terminal_cleanup(session) {
                    Ok(prior) => prior,
                    Err(e) => return ControlSignal::missing_checked_fact(e, span),
                };
                Some(crate::driver::scheduler::ScopeCleanup::Terminal(
                    restore.clone(),
                    prior,
                ))
            }
            _ => {
                return ControlSignal::missing_checked_fact(
                    "invalid resource cleanup callback",
                    span,
                );
            }
        };
        let Some(signature) = self.plan.dispatch.entry_abi(item) else {
            unreachable!()
        };
        let report_type = match self.materialized_type(signature.output, &bindings, span) {
            Ok(ty) => ty,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        let plan = match super::task::checked_concurrency_origin(&self.plan.dispatch, expr) {
            Ok(plan) => plan,
            Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
        };
        let policy = self
            .scheduler
            .current_source_policy(self.task.task_scope)
            .cloned();
        self.enter_owned_scope(
            body.clone(),
            plan,
            None,
            policy,
            Some((report_type, cleanup)),
            span,
        )
    }

    pub(super) fn execute_runtime_scope(
        &mut self,
        item: HirItemId,
        args: Vec<InterpValue>,
        _bindings: &crate::control::GenericBindings,
        site: Option<crate::control::CallSite>,
        span: Span,
    ) -> ControlSignal {
        let Some(crate::control::CallSite {
            kind: crate::control::CallSiteKind::Expr { expr },
            ..
        }) = site
        else {
            return ControlSignal::missing_checked_fact(
                "source scope entry has no checked call origin",
                span,
            );
        };
        let [
            InterpValue::Existential(instance),
            InterpValue::Callable(body),
            InterpValue::Bool(inherit_policy),
        ] = (match <Vec<InterpValue> as TryInto<[InterpValue; 3]>>::try_into(args) {
            Ok(args) => args,
            Err(_) => {
                return ControlSignal::missing_checked_fact(
                    "source scope entry argument ABI differs",
                    span,
                );
            }
        })
        else {
            return ControlSignal::missing_checked_fact(
                "source scope entry requires its checked policy and callback",
                span,
            );
        };
        let fallback = SourceSchedulingPolicy {
            program: self.checked_execution_program(),
            instance,
            entry: item,
            span,
        };
        let policy = if inherit_policy {
            self.scheduler
                .current_source_policy(self.task.task_scope)
                .cloned()
                .unwrap_or(fallback)
        } else {
            fallback
        };
        if let Err(reason) = policy.validate(&self.storage_limits) {
            return ControlSignal::runtime_fault(reason, span);
        }
        let plan = match super::task::checked_concurrency_origin(&self.plan.dispatch, expr) {
            Ok(plan) => plan,
            Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
        };
        self.enter_task_scope(body, plan, None, Some(policy), span)
    }
}

impl SourceSchedulingPolicy {
    fn selected(&self) -> Result<SelectedPolicy, String> {
        let checked = &self.program.checked;
        let member = self
            .program
            .plan
            .dispatch
            .policy_member(self.entry)
            .ok_or("scope entry has no lowered scheduling policy method")?;
        let (target, mut bindings) = self.program.plan.dispatch.policy_witness(
            checked,
            crate::value::ExistentialEvidence::Runtime(&self.instance),
            member,
        )?;
        match target {
            etas_types::method::MethodTarget::Source { callable, .. } => Ok(SelectedPolicy {
                program: self.program.clone(),
                item: callable,
                bindings,
                projections: Vec::new(),
            }),
            etas_types::method::MethodTarget::External { identity } => {
                let (program, item, projections) = match &self.program.foreign {
                    Some(link) => {
                        let projection = link.projection.reversed();
                        let item = projection
                            .foreign_method_item(&identity)
                            .ok_or("scheduling policy method has no linked source body")?;
                        (link.owner.clone(), item, vec![projection])
                    }
                    None => self.instance.method_owner(checked, &identity)?,
                };
                let scope = etas_code::descriptor::GenericOwner::Method(identity);
                for edge in projections
                    .iter()
                    .rev()
                    .map(crate::plan::code::RevisionProjection::reversed)
                {
                    bindings.types = bindings
                        .types
                        .into_iter()
                        .map(|(name, ty)| Ok((name, edge.runtime_type(ty)?)))
                        .collect::<Result<_, String>>()?;
                    bindings.parameters = bindings
                        .parameters
                        .into_iter()
                        .map(|(parameter, ty)| {
                            Ok((
                                edge.type_in_scope(&scope, parameter)?,
                                edge.runtime_type(ty)?,
                            ))
                        })
                        .collect::<Result<_, String>>()?;
                    bindings.rows = bindings
                        .rows
                        .iter()
                        .map(|(name, row)| Ok((name.clone(), edge.effect_row(row.clone())?)))
                        .collect::<Result<_, String>>()?;
                }
                Ok(SelectedPolicy {
                    program,
                    item,
                    bindings,
                    projections,
                })
            }
            _ => Err(
                "scheduling policy witness has no executable source body in its checked program"
                    .into(),
            ),
        }
    }

    pub(crate) fn validate(&self, limits: &etas_host::StorageLimits) -> Result<(), String> {
        let selected = self.selected()?;
        let root = etas_frontend::CheckedCallableRoot::Item(selected.item);
        let checks = selected.program.plan.dispatch.callable_checks(root)?;
        checks.require_pure()?;
        if !checks.non_suspending {
            return Err("scheduling policy select must be proven non-suspending".into());
        }
        let value = InterpValue::Existential(self.instance.clone());
        let Some(signature) = self.program.plan.dispatch.entry_abi(self.entry) else {
            unreachable!()
        };
        crate::value::contract::runtime::validate_value(
            &self.program.checked,
            &self.program.plan,
            &value,
            signature.params[0],
            limits,
        )?;
        let mut discovery = crate::value::graph::FrameDiscovery::default();
        let mut live = false;
        let mut inspect = |value: &InterpValue| {
            live |= matches!(
                value,
                InterpValue::Task(_) | InterpValue::Scheduler(_) | InterpValue::Continuation(_)
            );
            false
        };
        let mut frames = discovery.frames_filtered(
            crate::value::graph::Node::Value(&value),
            true,
            |_| false,
            &mut inspect,
        );
        let mut visited = std::collections::HashSet::new();
        while let Some(frame) = frames.pop() {
            if !visited.insert(frame.capture_identity()) {
                continue;
            }
            let locals = frame.borrow_locals()?;
            for (_, value) in locals.sorted() {
                frames.extend(discovery.frames_filtered(
                    crate::value::graph::Node::Value(value),
                    true,
                    |_| false,
                    &mut inspect,
                ));
            }
        }
        if live {
            return Err(
                "scheduling policy cannot retain live task, scheduler or continuation values"
                    .into(),
            );
        }
        Ok(())
    }

    pub(crate) fn select(
        &mut self,
        eval: &mut EvalContext<'_>,
        ready: &[ReadyTaskSnapshot],
    ) -> Result<usize, ControlSignal> {
        let selected = self
            .selected()
            .map_err(|reason| ControlSignal::missing_checked_fact(reason, self.span))?;
        let SelectedPolicy {
            program: policy_program,
            item,
            bindings,
            projections,
        } = selected;
        let checked = &policy_program.checked;
        let HirItem::Flow(flow) = &checked.hir.items[item] else {
            unreachable!()
        };
        let mut scoped = eval.scoped_context(&policy_program, 0);
        let Some(signature) = policy_program.plan.dispatch.entry_abi(item) else {
            unreachable!()
        };
        let ready_type = scoped
            .materialized_type(signature.params[1], &bindings, self.span)
            .map_err(|fault| ControlSignal::Fault(Box::new(fault)))?;
        let values = HostValue::List(
            ready
                .iter()
                .map(|entry| {
                    HostValue::Record(vec![
                        ("id".into(), HostValue::UInt(entry.handle.task.0.into())),
                        (
                            "enqueue_order".into(),
                            HostValue::UInt(entry.enqueue_order.into()),
                        ),
                    ])
                })
                .collect(),
        );
        let snapshot = scoped
            .plan
            .dispatch
            .host_codecs()
            .decode(values, ready_type)
            .map_err(|reason| ControlSignal::missing_checked_fact(reason, self.span))?;
        let mut wrappers = vec![self.instance.clone()];
        let mut receiver = self.instance.value.as_ref().clone();
        while let InterpValue::Existential(object) = receiver {
            receiver = object.value.as_ref().clone();
            wrappers.push(object);
        }
        let mut receiver_type = wrappers
            .last()
            .expect("policy receiver wrapper")
            .concrete_type;
        for edge in projections
            .iter()
            .rev()
            .map(crate::plan::code::RevisionProjection::reversed)
        {
            (receiver_type, receiver) = edge
                .value(receiver_type, receiver, &self.program)
                .map_err(|reason| ControlSignal::missing_checked_fact(reason, self.span))?;
        }
        let symbol = flow.params[0];
        let mut frame = scoped
            .callable_frame_with_generics(flow.scope, bindings.clone(), self.span)
            .map_err(|fault| ControlSignal::Fault(Box::new(fault)))?;
        frame.insert(symbol, receiver.clone());
        let (lease, _) = frame
            .acquire_receiver(symbol)
            .map_err(|reason| ControlSignal::runtime_fault(reason, self.span))?;
        scoped.task.receiver_updates.track(&lease);
        let outcome = crate::control::ReceiverOutcome::new(0);
        let signal = scoped.execute_flow_with_receiver(
            item,
            flow,
            vec![receiver, snapshot].into(),
            bindings,
            Some(outcome.clone()),
        );
        drop(scoped);
        let mut machine = EvalMachine::pure_signal(signal, self.span);
        let result = loop {
            let program = machine
                .program_scope()
                .map(|scope| scope.program)
                .unwrap_or_else(|| policy_program.clone());
            let mut scoped = eval.scoped_context(&program, 0);
            match machine.run_until_yield(&mut scoped) {
                MachinePoll::Complete(value) => break *value,
                MachinePoll::CooperativeYield | MachinePoll::ProgramChanged => continue,
                MachinePoll::Fault(fault) => return Err(ControlSignal::Fault(Box::new(fault))),
                MachinePoll::Cancelled(cause) => return Err(ControlSignal::Cancelled(cause)),
                MachinePoll::Yield(_) => {
                    return Err(ControlSignal::runtime_fault(
                        "scheduling policy attempted to suspend",
                        self.span,
                    ));
                }
            }
        };
        let InterpValue::Number(crate::value::NumericValue::USize(index)) = result else {
            return Err(ControlSignal::runtime_fault(
                "scheduling policy select did not return usize",
                self.span,
            ));
        };
        let index = usize::try_from(index).map_err(|_| {
            ControlSignal::runtime_fault("scheduling policy index exceeds platform size", self.span)
        })?;
        if index >= ready.len() {
            return Err(ControlSignal::runtime_fault(
                "scheduling policy selected an out-of-range ready index",
                self.span,
            ));
        }
        let updated = outcome
            .take()
            .map_err(|reason| ControlSignal::runtime_fault(reason, self.span))?;
        lease
            .commit(updated)
            .map_err(|reason| ControlSignal::runtime_fault(reason, self.span))?;
        let mut value = frame.get(symbol).expect("committed policy receiver");
        for edge in &projections {
            (receiver_type, value) = edge
                .value(receiver_type, value, &policy_program)
                .map_err(|reason| ControlSignal::missing_checked_fact(reason, self.span))?;
        }
        for mut wrapper in wrappers.into_iter().rev() {
            wrapper.value = crate::value::SharedValue::new(value);
            value = InterpValue::Existential(wrapper);
        }
        let InterpValue::Existential(instance) = value else {
            unreachable!()
        };
        self.instance = instance;
        Ok(index)
    }
}
