use etas_core::Span;
use etas_hir::{HirEffectRef, ResolveResult, ResolvedActionRef};
use etas_std::StdTaskIntrinsic;

use super::*;

impl EvalContext<'_> {
    pub(super) fn execute_task_callable(
        &mut self,
        operation: StdTaskIntrinsic,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        match operation {
            StdTaskIntrinsic::Run => self.execute_task_run(checked_call, call_args, span),
            StdTaskIntrinsic::Start => self.execute_task_start(checked_call, call_args, span),
            StdTaskIntrinsic::Await => self.execute_task_await(checked_call, call_args, span),
            StdTaskIntrinsic::Requeue => self.execute_task_requeue(checked_call, call_args, span),
            StdTaskIntrinsic::Park => self.execute_task_park(call_args, span),
            StdTaskIntrinsic::JoinTuple | StdTaskIntrinsic::JoinArray => {
                self.execute_task_join(checked_call, call_args, span)
            }
            StdTaskIntrinsic::TryJoin => self.execute_task_job_array(
                checked_call,
                call_args,
                crate::driver::scheduler::TaskGroupPolicy::TryJoin,
                "try_join",
                span,
            ),
            StdTaskIntrinsic::Collect => self.execute_task_job_array(
                checked_call,
                call_args,
                crate::driver::scheduler::TaskGroupPolicy::Collect,
                "collect",
                span,
            ),
            StdTaskIntrinsic::Race => self.execute_task_job_array(
                checked_call,
                call_args,
                crate::driver::scheduler::TaskGroupPolicy::Race,
                "race",
                span,
            ),
            StdTaskIntrinsic::MapConcurrent => self.execute_task_map(
                checked_call,
                call_args,
                crate::driver::scheduler::TaskGroupPolicy::Map,
                "map_concurrent",
                span,
            ),
            StdTaskIntrinsic::MapConcurrentCollect => self.execute_task_map(
                checked_call,
                call_args,
                crate::driver::scheduler::TaskGroupPolicy::MapCollect,
                "map_concurrent_collect",
                span,
            ),
        }
    }

    fn execute_task_join(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [jobs]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!("std.task.join expects one aggregate, got {}", args.len()),
                    span,
                );
            }
        };
        let (jobs, policy) = match jobs {
            InterpValue::Tuple(jobs) => (
                jobs.into_values(),
                crate::driver::scheduler::TaskGroupPolicy::JoinTuple,
            ),
            InterpValue::Array(jobs) => (
                jobs.into_values(),
                crate::driver::scheduler::TaskGroupPolicy::JoinArray,
            ),
            _ => {
                return ControlSignal::invalid_arguments(
                    "std.task.join requires a tuple or array of jobs",
                    span,
                );
            }
        };
        let calls = match job_calls(jobs, "join", span) {
            Ok(calls) => calls,
            Err(signal) => return *signal,
        };
        self.start_task_group(checked_call, calls, policy, span)
    }

    fn execute_task_job_array(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        policy: crate::driver::scheduler::TaskGroupPolicy,
        name: &str,
        span: Span,
    ) -> ControlSignal {
        let [jobs]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!("std.task.{name} expects one array, got {}", args.len()),
                    span,
                );
            }
        };
        let InterpValue::Array(jobs) = jobs else {
            return ControlSignal::invalid_arguments(
                format!("std.task.{name} requires an array of jobs"),
                span,
            );
        };
        if policy == crate::driver::scheduler::TaskGroupPolicy::Race && jobs.borrow().is_empty() {
            return ControlSignal::invalid_arguments(
                "std.task.race requires at least one job",
                span,
            );
        }
        let calls = match job_calls(jobs.into_values(), name, span) {
            Ok(calls) => calls,
            Err(signal) => return *signal,
        };
        self.start_task_group(checked_call, calls, policy, span)
    }

    fn execute_task_map(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        policy: crate::driver::scheduler::TaskGroupPolicy,
        name: &str,
        span: Span,
    ) -> ControlSignal {
        let [inputs, mapper]: [InterpValue; 2] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.task.{name} expects an array and mapper, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        let InterpValue::Array(inputs) = inputs else {
            return ControlSignal::invalid_arguments(
                format!("std.task.{name} requires an input array"),
                span,
            );
        };
        let InterpValue::Callable(mapper) = mapper else {
            return ControlSignal::invalid_arguments(
                format!("std.task.{name} mapper is not callable"),
                span,
            );
        };
        let calls = inputs
            .into_values()
            .into_iter()
            .map(|input| (mapper.clone(), vec![input]))
            .collect();
        self.start_task_group(checked_call, calls, policy, span)
    }

    fn start_task_group(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        calls: Vec<(crate::control::CallTarget, Vec<InterpValue>)>,
        policy: crate::driver::scheduler::TaskGroupPolicy,
        span: Span,
    ) -> ControlSignal {
        if calls.iter().any(|(target, args)| {
            crate::value::graph::has_scoped_bindings(crate::value::graph::Node::Target(target))
                || args.iter().any(|arg| {
                    crate::value::graph::has_scoped_bindings(crate::value::graph::Node::Value(arg))
                })
        }) {
            return ControlSignal::invalid_arguments(
                "task input captures a local var; capture an immutable snapshot instead",
                span,
            );
        }
        let concurrency_plan = match checked_concurrency(self.checked, checked_call) {
            Ok(plan) => plan,
            Err(message) => return ControlSignal::missing_checked_fact(message, span),
        };
        let concurrency = concurrency_plan.effective_limit;
        let parent_scope = self.task.host_task_scope();
        let scope = self
            .scheduler
            .create_scope_with_policy(parent_scope, concurrency, policy);
        if concurrency_plan.resource_guards {
            self.scheduler.guard_scope(scope);
        }
        if let Some(reason) = serialization_reason(&concurrency_plan.decision) {
            self.scheduler.serialize_scope(scope);
            self.events
                .push(crate::orchestration::WorkflowEvent::ScopeSerialized {
                    scope: scope.0,
                    reason: reason.to_owned(),
                });
        }
        let program = self.checked_execution_program();
        for (index, (target, args)) in calls.into_iter().enumerate() {
            let resources = if self.scheduler.requires_resource_guards(scope) {
                match self.task_resource_keys(&target, &args) {
                    Some(keys) => keys,
                    None => {
                        self.unresolved_resource_scope();
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            };
            let cpu_capsule = self.cpu_task_capsule(&target, &args, span);
            let mut machine = crate::eval::machine::EvalMachine::new();
            machine.resume(ControlSignal::pending_call(PendingCall {
                purity: crate::control::CallPurity::Ordinary,
                site: None,
                target,
                args,
                span,
                continuation: Continuation::BlockValue,
            }));
            let source_index = (span.range.start.0 as usize).saturating_add(index);
            let handle = match self.scheduler.spawn_in_scope(
                self.task,
                scope,
                machine,
                Some(program.clone()),
                self.handler_floor,
                source_index,
            ) {
                Ok(handle) => handle,
                Err(error) => return ControlSignal::runtime_fault(error.to_string(), span),
            };
            if let Some(capsule) = cpu_capsule
                && let Err(error) = self.scheduler.attach_cpu_capsule(handle, capsule)
            {
                return ControlSignal::runtime_fault(error.to_string(), span);
            }
            if let Err(error) = self.scheduler.attach_resources(handle, resources) {
                return ControlSignal::runtime_fault(error.to_string(), span);
            }
            self.events
                .push(crate::orchestration::WorkflowEvent::TaskStarted {
                    scope: handle.owner.0,
                    task: handle.task.0,
                    source_index,
                });
        }
        self.events
            .push(crate::orchestration::WorkflowEvent::ScopeEntered {
                scope: scope.0,
                parent: parent_scope.0,
                concurrency: u32::try_from(concurrency.get())
                    .expect("checked concurrency limit fits trace ABI"),
            });
        self.events
            .push(crate::orchestration::WorkflowEvent::ScopePolicy {
                scope: scope.0,
                policy: policy.as_str().to_owned(),
            });
        ControlSignal::pending_task(crate::control::PendingTaskControl::Run { scope, span })
    }

    fn execute_task_requeue(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let Some(expected) = checked_call.parameter_types.get(2).copied() else {
            return ControlSignal::missing_checked_fact(
                "requeue is missing its checked value type",
                span,
            );
        };
        self.transfer_requeue(call_args, expected, span)
    }

    pub(super) fn execute_runtime_transfer(
        &mut self,
        item: etas_hir::HirItemId,
        role: etas_std::StdExecutionRole,
        args: Vec<InterpValue>,
        bindings: &crate::control::GenericBindings,
        span: Span,
    ) -> ControlSignal {
        match role {
            etas_std::StdExecutionRole::Requeue => {
                let etas_types::ItemSignature::Flow(signature) =
                    &self.checked.types.item_signatures[&item]
                else {
                    unreachable!()
                };
                let expected = match self.materialized_type(signature.params[2], bindings, span) {
                    Ok(ty) => ty,
                    Err(fault) => return ControlSignal::Fault(Box::new(fault)),
                };
                self.transfer_requeue(args, expected, span)
            }
            etas_std::StdExecutionRole::Park => self.execute_task_park(args, span),
            _ => unreachable!("checked scheduler transfer role"),
        }
    }

    fn transfer_requeue(
        &mut self,
        call_args: Vec<InterpValue>,
        expected: etas_types::TypeId,
        span: Span,
    ) -> ControlSignal {
        let [scheduler, continuation, value]: [InterpValue; 3] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.task.scheduler.requeue expects three arguments, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        let Some(scheduler) =
            crate::value::task::source::scheduler(&scheduler, self.plan.dispatch.type_operands())
        else {
            return ControlSignal::invalid_arguments("requeue requires a Scheduler", span);
        };
        let Some(token) = crate::value::task::source::continuation(
            &continuation,
            self.plan.dispatch.type_operands(),
        ) else {
            return ControlSignal::invalid_arguments("requeue requires a continuation", span);
        };
        if scheduler.owner != self.task.task_scope || token.owner != scheduler.owner {
            return ControlSignal::runtime_fault(
                "requeue scheduler and continuation owners do not match",
                span,
            );
        }
        if let Err(reason) = crate::value::contract::runtime::validate_value(
            self.checked,
            self.plan,
            &value,
            expected,
            &self.storage_limits,
        ) {
            return ControlSignal::runtime_fault(
                format!("requeue value violates its checked continuation type: {reason}"),
                span,
            );
        }
        ControlSignal::pending_task(crate::control::PendingTaskControl::Requeue {
            token,
            value,
            span,
        })
    }

    fn execute_task_park(&mut self, call_args: Vec<InterpValue>, span: Span) -> ControlSignal {
        let [scheduler, task, continuation]: [InterpValue; 3] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.task.scheduler.park expects three arguments, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        let Some(scheduler) =
            crate::value::task::source::scheduler(&scheduler, self.plan.dispatch.type_operands())
        else {
            return ControlSignal::invalid_arguments("park requires a Scheduler", span);
        };
        let Some(task) =
            crate::value::task::source::task(&task, self.plan.dispatch.type_operands())
        else {
            return ControlSignal::invalid_arguments("park requires a Task", span);
        };
        let Some(token) = crate::value::task::source::continuation(
            &continuation,
            self.plan.dispatch.type_operands(),
        ) else {
            return ControlSignal::invalid_arguments("park requires a continuation", span);
        };
        if scheduler.owner != self.task.task_scope
            || task.handle.owner != scheduler.owner
            || token.owner != scheduler.owner
        {
            return ControlSignal::runtime_fault(
                "park scheduler, task, and continuation owners do not match",
                span,
            );
        }
        ControlSignal::pending_task(crate::control::PendingTaskControl::Park {
            task: task.handle,
            token,
            span,
        })
    }

    fn execute_task_run(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [body]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!(
                        "std.task.run expects one scheduler callback, got {}",
                        args.len()
                    ),
                    span,
                );
            }
        };
        let InterpValue::Callable(target) = body else {
            return ControlSignal::invalid_arguments("std.task.run callback is not callable", span);
        };
        let plan = match checked_concurrency(self.checked, checked_call) {
            Ok(plan) => plan,
            Err(message) => return ControlSignal::missing_checked_fact(message, span),
        };
        self.enter_task_scope(
            target,
            plan,
            Some(crate::control::CallSite::task_callback(checked_call)),
            None,
            span,
        )
    }

    pub(super) fn enter_task_scope(
        &mut self,
        target: crate::control::CallTarget,
        concurrency_plan: CheckedConcurrencyPlan,
        callback_site: Option<crate::control::CallSite>,
        policy: Option<crate::driver::scheduler::SourceSchedulingPolicy>,
        span: Span,
    ) -> ControlSignal {
        self.enter_owned_scope(target, concurrency_plan, callback_site, policy, None, span)
    }

    pub(super) fn enter_owned_scope(
        &mut self,
        target: crate::control::CallTarget,
        concurrency_plan: CheckedConcurrencyPlan,
        callback_site: Option<crate::control::CallSite>,
        policy: Option<crate::driver::scheduler::SourceSchedulingPolicy>,
        resource_report: Option<(
            etas_types::TypeId,
            Option<crate::driver::scheduler::ScopeCleanup>,
        )>,
        span: Span,
    ) -> ControlSignal {
        let concurrency = concurrency_plan.effective_limit;
        let parent_scope = self.task.host_task_scope();
        let scope = self.scheduler.create_scope(parent_scope, concurrency);
        if concurrency_plan.resource_guards {
            self.scheduler.guard_scope(scope);
        }
        if let Some(policy) = policy {
            self.scheduler.install_source_policy(scope, policy);
        }
        let arguments = if resource_report.is_some() {
            Vec::new()
        } else {
            match crate::value::task::source::scheduler_value(
                self.plan.dispatch.type_operands(),
                crate::value::SchedulerHandleValue::new(scope),
            ) {
                Ok(value) => vec![value],
                Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
            }
        };
        let resources = if self.scheduler.requires_resource_guards(scope) {
            match self.task_resource_keys(&target, &arguments) {
                Some(keys) => keys,
                None => {
                    self.unresolved_resource_scope();
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        if let Some(reason) = serialization_reason(&concurrency_plan.decision) {
            self.scheduler.serialize_scope(scope);
            self.events
                .push(crate::orchestration::WorkflowEvent::ScopeSerialized {
                    scope: scope.0,
                    reason: reason.to_owned(),
                });
        }
        let mut machine = crate::eval::machine::EvalMachine::new();
        machine.resume(ControlSignal::pending_call(PendingCall {
            purity: crate::control::CallPurity::Ordinary,
            site: callback_site,
            target,
            args: arguments,
            span,
            continuation: Continuation::BlockValue,
        }));
        let program = self.checked_execution_program();
        let owner = match self.scheduler.spawn_in_scope(
            self.task,
            scope,
            machine,
            Some(program),
            self.handler_floor,
            span.range.start.0 as usize,
        ) {
            Ok(owner) => owner,
            Err(error) => return ControlSignal::runtime_fault(error.to_string(), span),
        };
        if let Err(error) = self
            .scheduler
            .set_scope_owner(scope, owner, self.task.logical_identity)
        {
            return ControlSignal::runtime_fault(error.to_string(), span);
        }
        if let Some((report_type, release)) = resource_report {
            self.scheduler
                .configure_resource_scope(scope, report_type, span);
            if let Some(release) = release
                && let Err(error) = self.scheduler.configure_resource_cleanup(
                    owner,
                    release,
                    self.host_trace(),
                    span,
                )
            {
                return ControlSignal::runtime_fault(error.to_string(), span);
            }
        }
        if let Err(error) = self.scheduler.attach_resources(owner, resources) {
            return ControlSignal::runtime_fault(error.to_string(), span);
        }
        self.events
            .push(crate::orchestration::WorkflowEvent::ScopeEntered {
                scope: scope.0,
                parent: parent_scope.0,
                concurrency: u32::try_from(concurrency.get())
                    .expect("checked concurrency limit fits trace ABI"),
            });
        self.events
            .push(crate::orchestration::WorkflowEvent::ScopePolicy {
                scope: scope.0,
                policy: crate::driver::scheduler::TaskGroupPolicy::Run
                    .as_str()
                    .to_owned(),
            });
        self.events
            .push(crate::orchestration::WorkflowEvent::TaskStarted {
                scope: owner.owner.0,
                task: owner.task.0,
                source_index: span.range.start.0 as usize,
            });
        ControlSignal::pending_task(crate::control::PendingTaskControl::Run { scope, span })
    }

    fn execute_task_start(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        self.start_checked_task(
            crate::driver::scheduler::CheckedTaskStart {
                target: crate::control::CallTarget::StdIntrinsic(checked_call.clone()),
                result_type: checked_call.result_type,
            },
            crate::control::CallSite::task_callback(checked_call),
            call_args,
            span,
        )
    }

    pub(super) fn start_checked_task(
        &mut self,
        start: crate::driver::scheduler::CheckedTaskStart,
        site: crate::control::CallSite,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [job]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!("std.task.start expects one job, got {}", args.len()),
                    span,
                );
            }
        };
        let InterpValue::Callable(target) = job else {
            return ControlSignal::invalid_arguments("std.task.start job is not callable", span);
        };
        if crate::value::graph::has_scoped_bindings(crate::value::graph::Node::Target(&target)) {
            return ControlSignal::invalid_arguments(
                "task input captures a local var; capture an immutable snapshot instead",
                span,
            );
        }
        let resources = if self
            .scheduler
            .requires_resource_guards(self.task.task_scope)
        {
            match self.task_resource_keys(&target, &[]) {
                Some(keys) => keys,
                None => {
                    self.unresolved_resource_scope();
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let cpu_capsule = self.cpu_task_capsule(&target, &[], span);
        let mut machine = crate::eval::machine::EvalMachine::new();
        machine.resume(ControlSignal::pending_call(PendingCall {
            purity: crate::control::CallPurity::Ordinary,
            site: Some(site),
            target,
            args: Vec::new(),
            span,
            continuation: Continuation::BlockValue,
        }));
        let program = self.checked_execution_program();
        match self.scheduler.spawn(
            self.task,
            machine,
            Some(program),
            self.handler_floor,
            span.range.start.0 as usize,
        ) {
            Ok(handle) => {
                if let Err(error) = self.scheduler.attach_start(handle, start.clone()) {
                    return ControlSignal::runtime_fault(error.to_string(), span);
                }
                if let Err(error) = self.scheduler.attach_resources(handle, resources) {
                    return ControlSignal::runtime_fault(error.to_string(), span);
                }
                if let Some(capsule) = cpu_capsule
                    && let Err(error) = self.scheduler.attach_cpu_capsule(handle, capsule)
                {
                    return ControlSignal::runtime_fault(error.to_string(), span);
                }
                self.events
                    .push(crate::orchestration::WorkflowEvent::TaskStarted {
                        scope: handle.owner.0,
                        task: handle.task.0,
                        source_index: span.range.start.0 as usize,
                    });
                match crate::value::task::source::task_value(
                    self.plan.dispatch.type_operands(),
                    start.result_type,
                    crate::value::TaskHandleValue::new(handle),
                ) {
                    Ok(value) => ControlSignal::Value(value),
                    Err(reason) => ControlSignal::missing_checked_fact(reason, span),
                }
            }
            Err(error) => ControlSignal::runtime_fault(error.to_string(), span),
        }
    }

    fn execute_task_await(
        &mut self,
        checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
        call_args: Vec<InterpValue>,
        span: Span,
    ) -> ControlSignal {
        let [task]: [InterpValue; 1] = match call_args.try_into() {
            Ok(args) => args,
            Err(args) => {
                return ControlSignal::invalid_arguments(
                    format!("std.task.await expects one task, got {}", args.len()),
                    span,
                );
            }
        };
        if crate::value::task::source::task(&task, self.plan.dispatch.type_operands()).is_none() {
            return ControlSignal::invalid_arguments("std.task.await requires a Task", span);
        }
        let checked_action = match crate::control::CheckedActionInvocation::standard(
            self.checked_execution_program(),
            checked_call,
        ) {
            Ok(action) => action,
            Err(reason) => return ControlSignal::missing_checked_fact(reason, span),
        };
        ControlSignal::pending_perform(PendingPerform {
            declined_boundary: None,
            checked_action: Some(checked_action),
            default_boundary: None,
            forwarded_call: None,
            inference: None,
            expr: None,
            action: ResolvedActionRef {
                effect: HirEffectRef {
                    path: etas_hir::unresolved_path_from_segments(&["Async"], span),
                    args: Vec::new(),
                    span,
                },
                action: "await".to_owned(),
                action_symbol: ResolveResult::Unresolved,
                span,
            },
            error_type: None,
            args: vec![task],
            span,
            continuation: Continuation::BlockValue,
            residual: None,
        })
    }

    pub(crate) fn cpu_task_capsule(
        &mut self,
        target: &crate::control::CallTarget,
        args: &[InterpValue],
        call_span: Span,
    ) -> Option<crate::driver::cpu::CpuTaskCapsule> {
        // Frozen source callables do not carry a native revision's code owner.
        if self.cpu_executor.is_inline() || self.revision.is_some() {
            return None;
        }
        let callable = crate::driver::cpu::FrozenCpuCallable::capture(
            self.checked,
            target,
            self.cpu_min_work,
        )?;
        let started = std::time::Instant::now();
        let arguments = args
            .iter()
            .map(crate::driver::cpu::FrozenValue::freeze)
            .collect::<Option<Vec<_>>>()?;
        let input_freeze = started.elapsed();
        let started = std::time::Instant::now();
        // Keep one prepared program per checked execution scope. The strong Arc
        // also keeps this private pointer key alive for the invocation's lifetime.
        let program_key = (
            std::sync::Arc::as_ptr(self.checked) as usize,
            self.plan.entry.item,
        );
        let program = if let Some(program) = self.cpu_programs.get(&program_key) {
            program.clone()
        } else {
            let checked_program = self.checked_execution_program();
            let program = std::sync::Arc::new(crate::driver::cpu::PreparedCpuProgram::new(
                checked_program.checked,
                checked_program.plan,
            ));
            self.cpu_programs.insert(program_key, program.clone());
            program
        };
        Some(crate::driver::cpu::CpuTaskCapsule {
            job: crate::driver::cpu::CpuJobId(0),
            dispatch_sequence: 0,
            program,
            callable,
            arguments,
            budget: crate::driver::cpu::CpuBudgetLease {
                steps: self.safe_points.ledger(),
            },
            contract: crate::driver::cpu::CpuRuntimeContract {
                execution_limits: self.execution_limits,
                limit_span: self.limit_span,
                entry_item: self.entry_item,
                storage_limits: self.storage_limits.clone(),
                syntax_limits: self.syntax_limits,
                host_context: self.task.host_context().clone(),
                model_policy: self.task.model_policy.clone(),
                execution: self.task.host_execution(),
                replay_keys: self.replay_keys.clone(),
            },
            cancellation: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            call_span,
            timings: crate::api::CpuTaskTimings {
                input_freeze,
                program_prepare: started.elapsed(),
                ..Default::default()
            },
            submitted: None,
            #[cfg(test)]
            inject_panic: crate::driver::cpu::take_test_panic(),
        })
    }
}

fn job_calls(
    jobs: Vec<InterpValue>,
    name: &str,
    span: Span,
) -> Result<Vec<(crate::control::CallTarget, Vec<InterpValue>)>, Box<ControlSignal>> {
    jobs.into_iter()
        .map(|job| match job {
            InterpValue::Callable(target) => Ok((target, Vec::new())),
            _ => Err(Box::new(ControlSignal::invalid_arguments(
                format!("std.task.{name} requires callable jobs"),
                span,
            ))),
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckedConcurrencyPlan {
    pub(crate) decision: etas_frontend::SchedulingDecision,
    pub(crate) requested_limit: Option<std::num::NonZeroUsize>,
    pub(crate) effective_limit: std::num::NonZeroUsize,
    pub(crate) resource_guards: bool,
}

fn checked_concurrency(
    checked: &etas_frontend::CheckedProject,
    checked_call: &crate::intrinsic::dispatch::CheckedStdIntrinsicCall,
) -> Result<CheckedConcurrencyPlan, &'static str> {
    checked_concurrency_origin(checked, checked_call.origin)
}

pub(super) fn checked_concurrency_origin(
    checked: &etas_frontend::CheckedProject,
    origin: etas_hir::HirExprId,
) -> Result<CheckedConcurrencyPlan, &'static str> {
    let site = checked
        .concurrency
        .sites
        .get(&origin)
        .ok_or("structured task call is missing its checked scheduling decision")?;
    let requested_limit = site.concurrency_limit.map(|limit| {
        let limit = usize::try_from(limit).expect("u32 concurrency limit fits usize");
        std::num::NonZeroUsize::new(limit).expect("checked concurrency limit is non-zero")
    });
    let runtime_ceiling = std::num::NonZeroUsize::new(crate::driver::scheduler::MAX_CONCURRENCY)
        .expect("scheduler ceiling is non-zero");
    let effective_limit = match &site.decision {
        etas_frontend::SchedulingDecision::Concurrent
        | etas_frontend::SchedulingDecision::RuntimeGuard(_) => requested_limit
            .unwrap_or(runtime_ceiling)
            .min(runtime_ceiling),
        etas_frontend::SchedulingDecision::Serialize => std::num::NonZeroUsize::MIN,
        etas_frontend::SchedulingDecision::Reject => {
            return Err("rejected structured task plan cannot enter execution");
        }
    };
    Ok(CheckedConcurrencyPlan {
        resource_guards: matches!(
            site.decision,
            etas_frontend::SchedulingDecision::RuntimeGuard(_)
        ) || site.branches.iter().any(|branch| {
            branch
                .actions
                .iter()
                .chain(branch.effects.effects.iter())
                .any(|effect| match effect {
                    etas_effects::Effect::AppliedAction(action) => {
                        action.action.tag == etas_effects::MEMORY_TAG
                            && action.action.action != etas_effects::MEMORY_READ_ACTION
                    }
                    etas_effects::Effect::Action(action) => {
                        action.tag == etas_effects::MEMORY_TAG
                            && action.action != etas_effects::MEMORY_READ_ACTION
                    }
                    etas_effects::Effect::Tag(tag) | etas_effects::Effect::Applied { tag, .. } => {
                        *tag == etas_effects::MEMORY_TAG
                    }
                    _ => false,
                })
        }),
        decision: site.decision.clone(),
        requested_limit,
        effective_limit,
    })
}

fn serialization_reason(decision: &etas_frontend::SchedulingDecision) -> Option<&'static str> {
    match decision {
        etas_frontend::SchedulingDecision::Concurrent => None,
        etas_frontend::SchedulingDecision::Serialize => Some("static_conflict"),
        etas_frontend::SchedulingDecision::RuntimeGuard(_) => None,
        etas_frontend::SchedulingDecision::Reject => Some("rejected"),
    }
}
