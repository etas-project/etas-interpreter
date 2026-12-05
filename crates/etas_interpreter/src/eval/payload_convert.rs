//! Type-directed neutral representation conversion. Message metadata and
//! conversion policy remain in the source Message.cast method.
use super::*;
use etas_host::HostErrorCode;
use etas_types::{Type, TypeId};

impl EvalContext<'_> {
    pub(super) fn execute_payload_conversion(
        &self,
        item: HirItemId,
        args: &[InterpValue],
        bindings: &crate::control::GenericBindings,
        span: Span,
    ) -> ControlSignal {
        let Some(signature) = self.plan.dispatch.entry_abi(item) else {
            unreachable!("checked payload conversion signature")
        };
        let [value] = args else {
            return ControlSignal::missing_checked_fact(
                "payload conversion requires its checked source value",
                span,
            );
        };
        let input = match self.materialized_type(signature.params[0], bindings, span) {
            Ok(ty) => ty,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        let output = match self.materialized_type(signature.output, bindings, span) {
            Ok(ty) => ty,
            Err(fault) => return ControlSignal::Fault(Box::new(fault)),
        };
        let (target, source_option) = self
            .plan
            .dispatch
            .type_operands()
            .option(output)
            .expect("checked payload conversion Option ABI");
        let result = match self.neutral_payload_types([input, target], span) {
            Ok(false) => None,
            Err(signal) => return signal,
            Ok(true) => {
                let mut budget = self.storage_limits.value_budget();
                match super::host_value::interp_to_bounded_host_value(value, &mut budget) {
                    Ok(value) => self.plan.dispatch.host_codecs().decode(value, target).ok(),
                    Err(error) if error.code == HostErrorCode::SchemaMismatch => None,
                    Err(error) => return ControlSignal::runtime_fault(error.message, span),
                }
            }
        };
        if let Some(signal) = self.payload_conversion_control(span) {
            return signal;
        }
        if !source_option {
            return ControlSignal::Value(match result {
                Some(value) => InterpValue::OptionSome(value.into()),
                None => InterpValue::OptionNone,
            });
        }
        let (name, fields) = match result {
            Some(value) => ("Some", vec![value]),
            None => ("None", Vec::new()),
        };
        match self
            .plan
            .prepared_program()
            .construct_enum(output, name, fields)
        {
            Ok(value) => ControlSignal::Value(value),
            Err(reason) => ControlSignal::missing_checked_fact(reason, span),
        }
    }

    fn payload_conversion_control(&self, span: Span) -> Option<ControlSignal> {
        self.cancellation_signal(span).or_else(|| {
            self.task
                .host_context
                .budget
                .check_time()
                .err()
                .map(|error| ControlSignal::runtime_fault(error.message, span))
        })
    }

    /// Traverse checked declaration templates and their actual arguments
    /// separately. Recursive generic ADTs stay finite, without enumerating
    /// Growing<T>, Growing<List<T>>, ... or requiring unused instances.
    fn neutral_payload_types(&self, roots: [TypeId; 2], span: Span) -> Result<bool, ControlSignal> {
        use crate::plan::type_operands::ValueKind as K;
        let dispatch = &self.plan.dispatch;
        let operands = dispatch.type_operands();
        let codecs = dispatch.host_codecs();
        let mut pending = roots.into_iter().map(|ty| (ty, false)).collect::<Vec<_>>();
        let mut visited = std::collections::HashSet::new();
        while let Some((ty, template)) = pending.pop() {
            if !visited.insert((ty, template)) {
                continue;
            }
            if let Some(signal) = self.payload_conversion_control(span) {
                return Err(signal);
            }
            if visited.len() > self.storage_limits.max_nodes {
                return Err(ControlSignal::runtime_fault(
                    "payload type graph exceeds the current node budget",
                    span,
                ));
            }
            if !operands.contains(ty) {
                return Err(ControlSignal::missing_checked_fact(
                    "payload conversion type is absent",
                    span,
                ));
            }
            if template && operands.is_named(ty) {
                continue;
            }
            if !codecs.contracts.neutral_identity(ty) {
                return Ok(false);
            }
            if dispatch.known_types().json_value == Some(ty) {
                continue;
            }
            if codecs.primitive(ty).is_some() || operands.is_integer_literal(ty) {
                continue;
            }
            match operands.kind(ty) {
                Some(kind @ (K::Array | K::List | K::Slice | K::Set | K::Option | K::Refined)) => {
                    pending.push((
                        operands.single(ty, kind).expect("unary value ABI"),
                        template,
                    ));
                }
                Some(kind @ (K::Map | K::Result)) => {
                    let (a, b) = operands.pair(ty, kind).expect("binary value ABI");
                    pending.extend([(a, template), (b, template)]);
                }
                Some(K::Tuple) => pending.extend(
                    operands
                        .tuple(ty)
                        .expect("tuple ABI")
                        .iter()
                        .map(|&ty| (TypeId(ty), template)),
                ),
                Some(K::Record) => {
                    let (_, fields) = codecs.record_layout(ty.0).expect("record value ABI");
                    pending.extend(
                        codecs
                            .fields(fields)
                            .map(|(_, slot)| (TypeId(slot), template)),
                    );
                }
                Some(K::Applied) => {
                    let (constructor, args) = operands.applied(ty).expect("applied value ABI");
                    pending.extend(args.iter().map(|&ty| (TypeId(ty), template)));
                    pending.push((constructor, true));
                }
                _ if operands.is_nominal(ty) || operands.is_enum(ty) => {
                    let Some(layout) = codecs.contracts.neutral_template(ty) else {
                        return Ok(false);
                    };
                    if !template && layout.generic {
                        return Ok(false);
                    }
                    let Some(fields) = &layout.fields else {
                        return Ok(false);
                    };
                    pending.extend(fields.iter().map(|&ty| (ty, template)));
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    }
}
