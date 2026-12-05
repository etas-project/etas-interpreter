use std::{rc::Rc, sync::Arc};

use crate::plan::RuntimeProgram as CheckedProgram;
use etas_frontend::CheckedCallableRoot;
use etas_types::{FlowType, Type, TypeId};

use super::CheckedExecutionProgram;
use crate::{
    control::{CallTarget, CallTargetLink},
    plan::code::CallableValueProjection,
    value::InterpValue,
};
#[cfg(test)]
mod application_tests;
mod checkpoint;
mod effects;
mod revision;
mod signature;

pub(crate) use signature::validate_snapshot_signature;

#[derive(Debug)]
struct NativeCallable {
    program: CheckedExecutionProgram,
    application: Option<crate::plan::NativeApplication>,
    target: CallTargetLink,
    ty: TypeId,
    signature: FlowType,
}

/// A native function value with its original captured frame and code owner.
/// No executable state can be reconstructed from a descriptor or checkpoint ID.
#[derive(Clone, Debug)]
pub struct ScopedCallableValue {
    native: Rc<NativeCallable>,
    presentation: Rc<CallablePresentation>,
}

#[derive(Debug, Default)]
struct CallablePresentation {
    projections: Vec<Arc<CallableValueProjection>>,
    specialization: std::cell::RefCell<Option<Arc<crate::eval::machine::ProgramSpecialization>>>,
}

impl ScopedCallableValue {
    pub(crate) fn last_specialization(
        &self,
    ) -> &std::cell::RefCell<Option<Arc<crate::eval::machine::ProgramSpecialization>>> {
        &self.presentation.specialization
    }

    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.native, &other.native)
            || (Arc::ptr_eq(&self.native.program.checked, &other.native.program.checked)
                && self.native.target.same_instance(&other.native.target))
    }
    pub(crate) fn checked_flow_application(
        program: &etas_frontend::CheckedProgram,
        target: &CallTarget,
        expected: &FlowType,
    ) -> Result<etas_frontend::CheckedCallableApplication, String> {
        let mut inner = target;
        while let CallTarget::Specialized { target, .. } = inner {
            inner = target;
        }
        let CallTarget::FlowItem(item) = inner else {
            return Err(
                "reflection requires an ordinary flow, not a closure or decorated callable".into(),
            );
        };
        validate_signature(program, CheckedCallableRoot::Item(*item), target, expected)?
            .ok_or_else(|| "ordinary flow has no sealed native application".into())
    }

    pub(crate) fn has_native_type_arguments(&self) -> bool {
        self.native.application.as_ref().is_some_and(|application| {
            !application.bindings.types.is_empty() || !application.bindings.rows.is_empty()
        })
    }

    pub(crate) fn into_unique_target(self) -> Option<CallTarget> {
        Rc::try_unwrap(self.native).ok()?.target.into_unique()
    }
    pub(crate) fn action_projections(
        &self,
    ) -> Result<Vec<crate::plan::code::RevisionProjection>, String> {
        self.presentation
            .projections
            .iter()
            .map(|projection| projection.action_projection())
            .filter_map(Result::transpose)
            .collect()
    }
    #[cfg(test)]
    pub(crate) fn projection_count(&self) -> usize {
        self.presentation.projections.len()
    }
    pub(crate) fn project(
        execution: &CheckedExecutionProgram,
        target: CallTarget,
        projection: CallableValueProjection,
    ) -> Result<CallTarget, String> {
        let destination = projection.target().0.clone();
        let (source, ty) = projection.source();
        let mut value = match target {
            CallTarget::DerivedResponseDecoder(callable) => {
                if !Arc::ptr_eq(&execution.checked, source) || callable != ty {
                    return Err(
                        "derived decoder disagrees with the checked source interface".into(),
                    );
                }
                crate::value::source_schema::decoder_signature(source.dispatch(), callable)?;
                let (target, ty) = projection.target();
                crate::value::source_schema::decoder_signature(target.dispatch(), ty)?;
                return Ok(CallTarget::DerivedResponseDecoder(ty));
            }
            CallTarget::Scoped(value) => {
                if !Arc::ptr_eq(value.presented_program(), source) || value.presented_type() != ty {
                    return Err(
                        "scoped callable is not owned by the projected source interface".into(),
                    );
                }
                value
            }
            target => {
                if !Arc::ptr_eq(&execution.checked, source) {
                    return Err("unscoped callable has no native execution environment in the source program".into());
                }
                let root = callable_root(execution, &target)?;
                let application = validate_execution_signature(
                    execution,
                    root,
                    &target,
                    projection.signature(),
                    Some(&projection),
                )?;
                let plan = Arc::new(execution.plan.select_callable(source, root).map_err(
                    |diagnostics| format!("callable preparation failed: {diagnostics:?}"),
                )?);
                Self {
                    native: Rc::new(NativeCallable {
                        program: CheckedExecutionProgram {
                            plan,
                            ..execution.clone()
                        },
                        application,
                        target: target.into(),
                        ty,
                        signature: projection.signature().clone(),
                    }),
                    presentation: Rc::default(),
                }
            }
        };
        // A projection changes the signature presented to the caller. Existing
        // aliases retain their own path and its most recent checked application.
        let mut projections = value.presentation.projections.clone();
        if projections
            .last()
            .is_some_and(|previous| projection.reverses(previous))
        {
            projections.pop();
        } else {
            projections.push(Arc::new(projection));
        }
        if projections.is_empty() {
            if !Arc::ptr_eq(&value.native.program.checked, &destination) {
                return Err(
                    "cancelled callable projections do not return to the native program".into(),
                );
            }
            Ok(value.target())
        } else {
            value.presentation = Rc::new(CallablePresentation {
                projections,
                specialization: Default::default(),
            });
            Ok(CallTarget::Scoped(value))
        }
    }
    pub(crate) fn program(&self) -> &CheckedExecutionProgram {
        &self.native.program
    }
    pub(crate) fn target(&self) -> CallTarget {
        (*self.native.target).clone()
    }
    pub(crate) fn presented_program(&self) -> &CheckedProgram {
        self.presentation
            .projections
            .last()
            .map_or(&self.native.program.checked, |projection| {
                projection.target().0
            })
    }
    pub(crate) fn presented_type(&self) -> TypeId {
        self.presentation
            .projections
            .last()
            .map_or(self.native.ty, |projection| projection.target().1)
    }

    pub(crate) fn target_ref(&self) -> &CallTarget {
        &self.native.target
    }

    pub(crate) fn presented_signature(&self) -> &FlowType {
        self.presentation
            .projections
            .last()
            .map_or(&self.native.signature, |projection| {
                projection.target_signature()
            })
    }

    pub(crate) fn native_signature(&self) -> &FlowType {
        &self.native.signature
    }

    pub(crate) fn native_generic_parameters(
        &self,
    ) -> Result<&[crate::plan::GenericParameter], String> {
        let checked = &self.native.program.checked;
        if let Some(application) = &self.native.application {
            if native_application_owner(
                &checked.hir,
                callable_root(&self.native.program, &self.native.target)?,
            )? != Some(application.owner)
            {
                return Err("native application belongs to a different checked callable".into());
            }
        }
        match callable_root(&self.native.program, &self.native.target)? {
            CheckedCallableRoot::Item(item) => self
                .native
                .program
                .plan
                .dispatch
                .entry_abi(item)
                .map(|entry| entry.generic_params)
                .ok_or_else(|| "scoped callable has no lowered generic interface".into()),
            CheckedCallableRoot::Lambda(_) | CheckedCallableRoot::StdReference(_) => Ok(&[]),
            CheckedCallableRoot::ParameterDefault(_) => {
                Err("a default expression is not a first-class callable".into())
            }
        }
    }
    pub(crate) fn arguments_to_native(
        &self,
        program: &CheckedExecutionProgram,
        args: Vec<InterpValue>,
    ) -> Result<Vec<InterpValue>, String> {
        if !Arc::ptr_eq(&program.checked, self.presented_program())
            || args.len() != self.native.signature.input.len()
        {
            return Err(
                "scoped callable invocation disagrees with its checked program or argument count"
                    .into(),
            );
        }
        args.into_iter()
            .enumerate()
            .map(|(index, mut value)| {
                for projection in self.presentation.projections.iter().rev() {
                    value = projection
                        .argument_to_source(index, value, program)
                        .map_err(|error| error.to_string())?;
                }
                Ok(value)
            })
            .collect()
    }
    pub(crate) fn result_to_presented(
        &self,
        program: &CheckedExecutionProgram,
        mut value: InterpValue,
    ) -> Result<InterpValue, String> {
        if !Arc::ptr_eq(&program.checked, &self.native.program.checked) {
            return Err("scoped callable result belongs to a different native program".into());
        }
        for projection in &self.presentation.projections {
            value = projection
                .result_to_target(value, program)
                .map_err(|error| error.to_string())?;
        }
        Ok(value)
    }

    pub(crate) fn receiver_to_presented(
        &self,
        program: &CheckedExecutionProgram,
        index: usize,
        mut value: InterpValue,
    ) -> Result<InterpValue, String> {
        if !Arc::ptr_eq(&program.checked, &self.native.program.checked) {
            return Err("updated receiver belongs to a different native program".into());
        }
        for projection in &self.presentation.projections {
            value = projection
                .argument_to_target(index, value, program)
                .map_err(|error| error.to_string())?;
        }
        Ok(value)
    }

    pub(crate) fn error_to_presented(
        &self,
        program: &CheckedExecutionProgram,
        mut ty: TypeId,
        mut value: InterpValue,
    ) -> Result<(TypeId, InterpValue), String> {
        if !Arc::ptr_eq(&program.checked, &self.native.program.checked) {
            return Err("scoped callable error belongs to a different native program".into());
        }
        for projection in &self.presentation.projections {
            (ty, value) = projection
                .error_to_target(ty, value, program)
                .map_err(|error| error.to_string())?;
        }
        Ok((ty, value))
    }
}

impl PartialEq for ScopedCallableValue {
    fn eq(&self, other: &Self) -> bool {
        crate::value::comparison::scoped_equal(self, other)
    }
}
impl Eq for ScopedCallableValue {}

impl ScopedCallableValue {
    pub(crate) fn equality_header_matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.native.program.checked, &other.native.program.checked)
            && self.presentation.projections.len() == other.presentation.projections.len()
            && self
                .presentation
                .projections
                .iter()
                .zip(&other.presentation.projections)
                .all(|(left, right)| {
                    let (a, aty) = left.source();
                    let (b, bty) = right.source();
                    let (c, cty) = left.target();
                    let (d, dty) = right.target();
                    Arc::ptr_eq(a, b) && aty == bty && Arc::ptr_eq(c, d) && cty == dty
                })
    }
}

fn callable_root(
    execution: &CheckedExecutionProgram,
    target: &CallTarget,
) -> Result<CheckedCallableRoot, String> {
    let mut target = target;
    loop {
        match target {
            CallTarget::PureIntrinsic(call) => {
                return execution.plan.dispatch.intrinsic_callable_root(
                    crate::intrinsic::dispatch::StdIntrinsicIdentity {
                        intrinsic: call.intrinsic,
                        dispatch: etas_std::IntrinsicDispatch::PureKernel,
                    },
                    &call.parameter_types,
                    call.result_type,
                );
            }
            CallTarget::StdIntrinsic(call) => {
                return execution.plan.dispatch.std_callable_root(call);
            }
            CallTarget::Lambda { expr, .. } => return Ok(CheckedCallableRoot::Lambda(*expr)),
            CallTarget::FlowItem(item) | CallTarget::ToolItem(item) => {
                return Ok(CheckedCallableRoot::Item(*item));
            }
            CallTarget::Specialized { target: inner, .. }
            | CallTarget::Limited { target: inner, .. } => target = inner,
            _ => return Err("callable has no supported native source execution root".into()),
        }
    }
}

fn validate_signature(
    program: &etas_frontend::CheckedProgram,
    root: CheckedCallableRoot,
    target: &CallTarget,
    expected: &FlowType,
) -> Result<Option<etas_frontend::CheckedCallableApplication>, String> {
    let bindings = callable_bindings(target)?;
    validate_signature_bindings(program, root, expected, &bindings)?;
    ScopedCallableValue::checked_item_application(program, root, &bindings)
}

fn validate_execution_signature(
    execution: &CheckedExecutionProgram,
    root: CheckedCallableRoot,
    target: &CallTarget,
    expected: &FlowType,
    projection: Option<&CallableValueProjection>,
) -> Result<Option<crate::plan::NativeApplication>, String> {
    let bindings = callable_bindings(target)?;
    validate_execution_signature_bindings(&execution.plan.dispatch, root, expected, &bindings)?;
    execution.plan.dispatch.native_application(
        root,
        &bindings,
        projection.is_some_and(|projection| projection.is_checked_method_template(root)),
    )
}

fn callable_bindings(target: &CallTarget) -> Result<crate::control::GenericBindings, String> {
    let mut bindings = crate::control::GenericBindings::new();
    let mut target = target;
    loop {
        match target {
            CallTarget::Specialized {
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
            CallTarget::Limited { target: inner, .. } => target = inner,
            CallTarget::Lambda { captured, .. } => {
                merge_checked_bindings(
                    &mut bindings,
                    &captured
                        .type_bindings()
                        .iter()
                        .map(|(name, ty)| (name.clone(), *ty))
                        .collect::<Vec<_>>(),
                    &captured.generic_bindings().sorted_parameters(),
                    &captured
                        .generic_bindings()
                        .rows
                        .iter()
                        .map(|(name, row)| (name.clone(), row.clone()))
                        .collect::<Vec<_>>(),
                )?;
                break;
            }
            _ => break,
        }
    }
    Ok(bindings)
}

fn is_standard_template(
    program: &etas_frontend::CheckedProgram,
    root: CheckedCallableRoot,
    bindings: &crate::control::GenericBindings,
) -> bool {
    program.compile_options.standard_library_mode
        == etas_frontend::StandardLibraryMode::SourceBootstrap
        && bindings.types.is_empty()
        && bindings.rows.is_empty()
        && bindings.parameters.is_empty()
        && matches!(root, CheckedCallableRoot::Item(item)
            if matches!(program.types.item_signatures.get(&item), Some(etas_types::ItemSignature::Flow(signature))
                if !signature.generic_params.is_empty()
                    || matches!(program.items.get(item), Some(etas_hir::HirItem::Flow(flow))
                        if program.types.type_impl_methods.get(&flow.symbol)
                            .is_some_and(|method| !method.owner_params.is_empty()))))
}

impl ScopedCallableValue {
    pub(crate) fn checked_item_application(
        program: &etas_frontend::CheckedProgram,
        root: CheckedCallableRoot,
        bindings: &crate::control::GenericBindings,
    ) -> Result<Option<etas_frontend::CheckedCallableApplication>, String> {
        let Some(item) = native_application_owner(&program.hir, root)? else {
            return Ok(None);
        };
        if !matches!(
            program.items.get(item),
            Some(etas_hir::HirItem::Flow(_) | etas_hir::HirItem::Tool(_))
        ) {
            return Ok(None);
        }
        // An installed generic std declaration is a checked template. Its call-site
        // bindings are supplied when the scoped call is specialized, before entry.
        if is_standard_template(program, root, bindings) {
            return Ok(None);
        }
        let owner_bindings = match program.items.get(item) {
            Some(etas_hir::HirItem::Flow(flow)) => {
                program.types.type_impl_methods.get(&flow.symbol)
            }
            _ => None,
        }
        .into_iter()
        .flat_map(|method| &method.owner_params)
        .map(|parameter| {
            bindings
                .parameters
                .get(&parameter.subject)
                .copied()
                .map(|argument| (parameter.subject, argument))
                .ok_or_else(|| format!(
                    "native method application {item:?} is missing implementation owner parameter `{}` ({:?})",
                    parameter.name, parameter.subject,
                ))
        })
        .collect::<Result<Vec<_>, _>>()?;
        program
            .checked_callable_application_with_owner_bindings(
                item,
                &bindings
                    .iter()
                    .map(|(name, ty)| (name.clone(), *ty))
                    .collect::<Vec<_>>(),
                &bindings
                    .rows
                    .iter()
                    .map(|(name, row)| (name.clone(), row.clone()))
                    .collect::<Vec<_>>(),
                &owner_bindings,
            )
            .map(Some)
            .map_err(|error| error.to_string())
    }
}

fn native_application_owner(
    program: &etas_hir::HirRevision,
    root: CheckedCallableRoot,
) -> Result<Option<etas_hir::HirItemId>, String> {
    match root {
        CheckedCallableRoot::Item(item) => Ok(Some(item)),
        CheckedCallableRoot::Lambda(expr) => program
            .index()
            .expr_item
            .get(&expr)
            .copied()
            .map(Some)
            .ok_or_else(|| "native closure has no checked lexical body owner".into()),
        CheckedCallableRoot::StdReference(_) => Ok(None),
        CheckedCallableRoot::ParameterDefault(_) => {
            Err("a default expression has no callable application owner".into())
        }
    }
}

fn merge_checked_bindings(
    bindings: &mut crate::control::GenericBindings,
    types: &[(String, TypeId)],
    parameters: &[(TypeId, TypeId)],
    rows: &[(String, etas_types::EffectRowRef)],
) -> Result<(), String> {
    for (parameter, argument) in parameters {
        if bindings
            .parameters
            .insert(*parameter, *argument)
            .is_some_and(|previous| previous != *argument)
        {
            return Err("native callable has conflicting checked parameter arguments".into());
        }
    }
    for (name, ty) in types {
        if bindings
            .insert(name.clone(), *ty)
            .is_some_and(|previous| previous != *ty)
        {
            return Err("native callable has conflicting type arguments".into());
        }
    }
    for (name, row) in rows {
        if bindings
            .rows
            .insert(name.clone(), row.clone())
            .is_some_and(|previous| {
                previous.tail != row.tail
                    || previous
                        .effects
                        .iter()
                        .any(|effect| !row.effects.contains(effect))
                    || row
                        .effects
                        .iter()
                        .any(|effect| !previous.effects.contains(effect))
            })
        {
            return Err("native callable has conflicting effect-row arguments".into());
        }
    }
    Ok(())
}

fn validate_signature_bindings(
    program: &etas_frontend::CheckedProgram,
    root: CheckedCallableRoot,
    expected: &FlowType,
    bindings: &crate::control::GenericBindings,
) -> Result<(), String> {
    let signature_matches = |params: &[TypeId], output: TypeId| {
        let mut substitution = bindings.substitution(&program.type_store);
        params.len() == expected.input.len()
            && params
                .iter()
                .zip(&expected.input)
                .all(|(actual, expected)| {
                    substitution
                        .substitute(*actual)
                        .is_ok_and(|actual| actual == *expected)
                })
            && substitution
                .substitute(output)
                .is_ok_and(|output| output == expected.output)
    };
    let matches = match root {
        CheckedCallableRoot::ParameterDefault(_) => false,
        CheckedCallableRoot::Lambda(expr) | CheckedCallableRoot::StdReference(expr) => program.types.expr_types.get(&expr).and_then(|ty| program.type_store.get(*ty))
            .is_some_and(|ty| matches!(ty, Type::Function(actual) if signature_matches(&actual.input, actual.output))),
        CheckedCallableRoot::Item(item) => match program.types.item_signatures.get(&item) {
            Some(etas_types::ItemSignature::Flow(actual) | etas_types::ItemSignature::Tool(actual)) => signature_matches(&actual.params, actual.output),
            Some(etas_types::ItemSignature::Agent(agent)) => agent.callable().is_some_and(|actual| signature_matches(&actual.params, actual.output)),
            _ => false,
        },
    };
    if matches {
        Ok(())
    } else {
        Err("native callable signature disagrees with the checked value interface".into())
    }
}

fn validate_execution_signature_bindings(
    dispatch: &crate::plan::IntrinsicDispatchTable,
    root: CheckedCallableRoot,
    expected: &FlowType,
    bindings: &crate::control::GenericBindings,
) -> Result<(), String> {
    let expression;
    let (params, output) = match root {
        CheckedCallableRoot::Item(item) => {
            let entry = dispatch
                .entry_abi(item)
                .ok_or("callable has no lowered entry ABI")?;
            (entry.params, entry.output)
        }
        CheckedCallableRoot::Lambda(expr) | CheckedCallableRoot::StdReference(expr) => {
            expression = dispatch
                .callable_type(expr)
                .and_then(|ty| dispatch.type_operands().function(ty))
                .ok_or("callable expression has no lowered function ABI")?;
            (expression.input.as_slice(), expression.output)
        }
        CheckedCallableRoot::ParameterDefault(_) => {
            return Err("a default expression is not a first-class callable".into());
        }
    };
    let mut substitution = dispatch.type_operands().instantiate(bindings);
    if params.len() != expected.input.len() {
        return Err("native callable signature disagrees with the checked value interface".into());
    }
    for (&actual, &expected) in params.iter().zip(&expected.input) {
        if substitution.substitute(actual)? != expected {
            return Err(
                "native callable signature disagrees with the checked value interface".into(),
            );
        }
    }
    if substitution.substitute(output)? != expected.output {
        return Err("native callable signature disagrees with the checked value interface".into());
    }
    Ok(())
}
