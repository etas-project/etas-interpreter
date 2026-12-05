use super::*;
use crate::control::ExecutionFault;
use crate::plan::enum_values::{Reference, Representation};

impl<'a> EvalContext<'a> {
    pub(super) fn named_variant_symbol(
        &self,
        path: Option<&etas_hir::ResolvedPath>,
    ) -> Option<SymbolId> {
        let ResolveResult::Resolved(symbol) = path?.resolution else {
            return None;
        };
        self.plan.dispatch.enum_constructor(symbol).map(|_| symbol)
    }

    pub(super) fn eval_named_variant(
        &self,
        expr: HirExprId,
        symbol: SymbolId,
        values: Vec<(String, InterpValue)>,
        bindings: &crate::control::GenericBindings,
        span: Span,
    ) -> Result<InterpValue, ExecutionFault> {
        let missing = || {
            ExecutionFault::new(
                AnalysisDiagnosticCode::MissingCheckedFact,
                span,
                "named enum constructor has no checked field layout",
            )
        };
        let layout = self.plan.named_variants.get(expr).ok_or_else(missing)?;
        let fields = layout.reorder(symbol, values).map_err(|message| {
            ExecutionFault::new(AnalysisDiagnosticCode::MissingCheckedFact, span, message)
        })?;
        let result = self.materialized_expression_type(expr, bindings, span)?;
        self.construct_enum_value(symbol, result, fields, span)
    }

    pub(super) fn eval_variant_constructor(
        &self,
        symbol: SymbolId,
        fields: Vec<InterpValue>,
        bindings: &crate::control::GenericBindings,
        span: Span,
    ) -> Result<InterpValue, ExecutionFault> {
        let output = self.plan.dispatch.enums().output(symbol).ok_or_else(|| {
            self.enum_fact_fault(span, "enum constructor has no checked callable signature")
        })?;
        let result = self.materialized_type(output, bindings, span)?;
        self.construct_enum_value(symbol, result, fields, span)
    }

    fn construct_enum_value(
        &self,
        symbol: SymbolId,
        result: etas_types::TypeId,
        fields: Vec<InterpValue>,
        span: Span,
    ) -> Result<InterpValue, ExecutionFault> {
        let enums = self.plan.dispatch.enums();
        let tag = enums.constructor(symbol).ok_or_else(|| {
            self.enum_fact_fault(span, "enum variant constructor has no checked layout")
        })?;
        let instance = self.enum_instance(symbol, result, span)?;
        let name = &tag.name;
        let arity = tag.arity;
        if fields.len() != arity {
            return Err(ExecutionFault::new(
                AnalysisDiagnosticCode::InvalidArguments,
                span,
                format!(
                    "enum constructor `{name}` expects {arity} arguments, got {}",
                    fields.len()
                ),
            ));
        }
        if matches!(instance.representation, Representation::Option) {
            return Ok(match name.as_str() {
                "Some" => InterpValue::OptionSome(
                    fields
                        .into_iter()
                        .next()
                        .expect("checked Some payload")
                        .into(),
                ),
                "None" => InterpValue::OptionNone,
                _ => unreachable!("checked Option role variants"),
            });
        }
        if matches!(instance.representation, Representation::Result) {
            return Ok(InterpValue::Variant {
                name: name.as_str().into(),
                fields: fields.into(),
            });
        }
        if matches!(instance.representation, Representation::Json) {
            return crate::value::json::construct(name, fields, &self.plan.dispatch)
                .map(InterpValue::Json)
                .map_err(|message| self.enum_fact_fault(span, message));
        }
        Ok(InterpValue::Nominal {
            ty: result,
            value: InterpValue::Variant {
                name: name.as_str().into(),
                fields: fields.into(),
            }
            .into(),
        })
    }

    fn enum_instance(
        &self,
        symbol: SymbolId,
        ty: etas_types::TypeId,
        span: Span,
    ) -> Result<&crate::plan::enum_values::Instance, ExecutionFault> {
        let enums = self.plan.dispatch.enums();
        let declared = enums
            .output(symbol)
            .and_then(|ty| enums.instance(ty))
            .ok_or_else(|| self.enum_fact_fault(span, "enum constructor has no checked owner"))?;
        enums
            .instance(ty)
            .filter(|result| result.owner == declared.owner)
            .ok_or_else(|| {
                self.enum_fact_fault(
                    span,
                    "enum constructor result differs from its checked owner identity",
                )
            })
    }

    fn enum_fact_fault(&self, span: Span, message: impl Into<String>) -> ExecutionFault {
        ExecutionFault::new(AnalysisDiagnosticCode::MissingCheckedFact, span, message)
    }

    pub(super) fn eval_enum_reference(
        &self,
        expr: HirExprId,
        symbol: SymbolId,
        frame: &Frame,
        span: Span,
    ) -> Result<Option<InterpValue>, ExecutionFault> {
        let enums = self.plan.dispatch.enums();
        if enums.constructor(symbol).is_none() || frame.contains_value(symbol) {
            return Ok(None);
        }
        let reference = enums
            .reference(expr)
            .ok_or_else(|| self.enum_fact_fault(span, "enum reference has no checked type"))?;
        let bindings = frame.bindings_at(
            &self.checked.hir,
            &self.plan.dispatch,
            etas_hir::HirOwner::Expr(expr),
        );
        let output = match reference {
            Reference::Callable(output) => self.materialized_type(output, &bindings, span)?,
            Reference::Value(ty) => {
                return self
                    .construct_enum_value(
                        symbol,
                        self.materialized_type(ty, &bindings, span)?,
                        Vec::new(),
                        span,
                    )
                    .map(Some);
            }
        };
        let instance = self.enum_instance(symbol, output, span)?;
        let (params, args) = enums.bindings(instance).ok_or_else(|| {
            self.enum_fact_fault(
                span,
                "enum callable reference has no checked generic layout",
            )
        })?;
        if args.len() != params.len() {
            return Err(self.enum_fact_fault(
                span,
                "enum callable reference has an inconsistent generic arity",
            ));
        }
        let target = CallTarget::EnumVariant(symbol);
        let target = if args.is_empty() {
            target
        } else {
            CallTarget::Specialized {
                target: target.into(),
                type_parameter_bindings: Vec::new(),
                type_bindings: params.iter().cloned().zip(args.iter().copied()).collect(),
                effect_row_bindings: Vec::new(),
            }
        };
        Ok(Some(InterpValue::Callable(target)))
    }

    pub(super) fn resume_variant_args(
        &mut self,
        variant_symbol: SymbolId,
        args: Vec<HirArg>,
        start_arg_index: usize,
        mut evaluated_args: Vec<InterpValue>,
        span: Span,
        frame: &mut Frame,
    ) -> ControlSignal {
        for (index, arg) in args.iter().enumerate().skip(start_arg_index) {
            let expr = match arg {
                HirArg::Positional(value) | HirArg::Named { value, .. } => *value,
            };
            match self.eval_expr(expr, frame) {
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
                        Continuation::VariantArgs {
                            variant_symbol,
                            args: args.clone(),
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
        match self.eval_variant_constructor(
            variant_symbol,
            evaluated_args,
            frame.generic_bindings(),
            span,
        ) {
            Ok(value) => ControlSignal::Value(value),
            Err(fault) => ControlSignal::Fault(Box::new(fault)),
        }
    }
}
