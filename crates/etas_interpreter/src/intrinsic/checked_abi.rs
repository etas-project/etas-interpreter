#[cfg(test)]
use std::collections::HashMap;

use crate::plan::type_operands::TypeOperands;
use etas_types::TypeId;

use super::dispatch::{
    CheckedPureIntrinsicCall, CheckedStdIntrinsicCall, IntrinsicSubstitutionStep,
};

impl CheckedPureIntrinsicCall {
    pub(crate) fn specialize(
        mut self,
        operands: &TypeOperands,
        bindings: &crate::control::GenericBindings,
    ) -> Result<Self, String> {
        if bindings.is_empty() {
            return Ok(self);
        }
        let mut substitution = operands.instantiate(bindings);
        for ty in self
            .parameter_types
            .iter_mut()
            .chain(std::iter::once(&mut self.result_type))
        {
            *ty = substitution.substitute(*ty).map_err(|error| {
                format!("checked pure intrinsic ABI is not materialized: {error}")
            })?;
        }
        Ok(self)
    }
}

impl CheckedStdIntrinsicCall {
    #[cfg(test)]
    pub(crate) fn specialize(
        &self,
        operands: &TypeOperands,
        bindings: &HashMap<String, TypeId>,
    ) -> Result<Self, String> {
        self.specialize_generic(
            operands,
            &crate::control::GenericBindings {
                types: bindings.clone(),
                parameters: Default::default(),
                rows: Default::default(),
            },
        )
    }

    pub(crate) fn specialize_generic(
        &self,
        operands: &TypeOperands,
        bindings: &crate::control::GenericBindings,
    ) -> Result<Self, String> {
        let mut substitution = operands.instantiate(bindings);
        let mut substitutions = self.substitutions.clone();
        if !bindings.is_empty() {
            substitutions.push(IntrinsicSubstitutionStep {
                types: bindings.sorted_types(),
                parameters: bindings.sorted_parameters(),
                rows: bindings.sorted_rows(),
            });
        }
        Ok(Self {
            identity: self.identity,
            origin: self.origin,
            substitutions,
            parameter_types: self
                .parameter_types
                .iter()
                .copied()
                .map(|ty| {
                    substitution.substitute(ty).map_err(|error| {
                        format!("checked intrinsic ABI is not materialized: {error}")
                    })
                })
                .collect::<Result<_, _>>()?,
            result_type: substitution
                .substitute(self.result_type)
                .map_err(|error| format!("checked intrinsic ABI is not materialized: {error}"))?,
        })
    }

    pub(crate) fn instantiate_type(
        &self,
        operands: &TypeOperands,
        ty: TypeId,
    ) -> Result<TypeId, String> {
        Self::instantiate_type_with(operands, ty, &self.substitutions)
    }

    pub(crate) fn instantiate_type_with(
        operands: &TypeOperands,
        mut ty: TypeId,
        steps: &[IntrinsicSubstitutionStep],
    ) -> Result<TypeId, String> {
        for step in steps {
            let bindings = crate::control::GenericBindings {
                types: step.types.iter().cloned().collect(),
                parameters: step.parameters.iter().copied().collect(),
                rows: step.rows.iter().cloned().collect(),
            };
            if (step.types.is_empty() && step.parameters.is_empty() && step.rows.is_empty())
                || bindings.types.len() != step.types.len()
                || bindings.parameters.len() != step.parameters.len()
                || step.parameters.iter().any(|(parameter, argument)| {
                    !operands.contains(*parameter) || !operands.contains(*argument)
                })
                || bindings.rows.len() != step.rows.len()
                || step
                    .types
                    .iter()
                    .any(|(name, ty)| name.is_empty() || !operands.contains(*ty))
                || step.rows.iter().any(|(name, _)| name.is_empty())
            {
                return Err(
                    "checked intrinsic substitution has invalid or duplicate bindings".into(),
                );
            }
            ty = operands
                .instantiate(&bindings)
                .substitute(ty)
                .map_err(|error| {
                    format!("checked intrinsic substitution is not materialized: {error}")
                })?;
        }
        Ok(ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intrinsic::dispatch::StdIntrinsicIdentity;
    use etas_types::{NamedTypeRef, PrimitiveType, Type, TypeInterner};

    fn operands(types: &TypeInterner) -> TypeOperands {
        TypeOperands::lower(types.store(), &Default::default(), false, |_| false)
    }

    #[test]
    fn pure_abi_specialization_requires_existing_checked_result_types() {
        let mut types = TypeInterner::new();
        let param = types.intern(Type::Named(NamedTypeRef {
            source_parameter: None,
            name: "K".into(),
        }));
        let generic = types.intern(Type::Option(param));
        let concrete = types.primitive(PrimitiveType::String);
        let call = CheckedPureIntrinsicCall {
            intrinsic: etas_std::StdIntrinsicId(etas_std::intrinsic::pure::OPTION_SOME),
            parameter_types: vec![param],
            result_type: generic,
        };
        let bindings = crate::control::GenericBindings::from([("K".into(), concrete)]);
        let size = types.store().iter().count();
        let error = call
            .clone()
            .specialize(&operands(&types), &bindings)
            .unwrap_err();
        assert!(error.contains("not materialized"), "{error}");
        assert_eq!(types.store().iter().count(), size);
        let result = types.intern(Type::Option(concrete));
        let specialized = call.specialize(&operands(&types), &bindings).unwrap();
        assert_eq!(specialized.parameter_types, [concrete]);
        assert_eq!(specialized.result_type, result);
    }

    #[test]
    fn checked_abi_specialization_requires_materialized_parameter_and_result_types() {
        let mut interner = TypeInterner::new();
        let parameter = interner.intern(Type::Named(NamedTypeRef {
            source_parameter: None,
            name: "K".into(),
        }));
        let generic = interner.intern(Type::List(parameter));
        let concrete = interner.primitive(PrimitiveType::String);
        let bindings = HashMap::from([("K".into(), concrete)]);
        let call = CheckedStdIntrinsicCall {
            identity: StdIntrinsicIdentity {
                intrinsic: etas_std::StdIntrinsicId(etas_std::intrinsic::runtime::MEMORY_COMMIT),
                dispatch: etas_std::IntrinsicDispatch::Runtime,
            },
            origin: etas_hir::HirExprId(7),
            substitutions: Vec::new(),
            parameter_types: vec![generic],
            result_type: generic,
        };
        let size = interner.store().iter().count();
        let error = call
            .specialize(&operands(&interner), &bindings)
            .unwrap_err();
        assert!(error.contains("not materialized"), "{error}");
        assert_eq!(interner.store().iter().count(), size);
        let specialized = interner.intern(Type::List(concrete));
        let actual = call.specialize(&operands(&interner), &bindings).unwrap();
        assert_eq!(actual.parameter_types, [specialized]);
        assert_eq!(actual.result_type, specialized);
        assert_eq!(actual.identity, call.identity);
        assert_eq!(actual.origin, call.origin);
        assert_eq!(
            actual
                .instantiate_type(&operands(&interner), generic)
                .unwrap(),
            specialized
        );
        assert_eq!(call.parameter_types, [generic]);
    }

    #[test]
    fn checked_intrinsic_substitutions_preserve_owner_and_callee_scope_order() {
        let mut interner = TypeInterner::new();
        let key = interner.intern(Type::Named(NamedTypeRef {
            source_parameter: None,
            name: "K".into(),
        }));
        let value = interner.intern(Type::Named(NamedTypeRef {
            source_parameter: None,
            name: "V".into(),
        }));
        let generic = interner.intern(Type::Tuple(vec![value, key]));
        let integer = interner.primitive(PrimitiveType::I32);
        let string = interner.primitive(PrimitiveType::String);
        let concrete = interner.intern(Type::Tuple(vec![string, integer]));
        let call = CheckedStdIntrinsicCall {
            identity: StdIntrinsicIdentity {
                intrinsic: etas_std::StdIntrinsicId(etas_std::intrinsic::runtime::MEMORY_COMMIT),
                dispatch: etas_std::IntrinsicDispatch::Runtime,
            },
            origin: etas_hir::HirExprId(7),
            substitutions: vec![],
            parameter_types: vec![generic],
            result_type: generic,
        };
        let owner = HashMap::from([("K".into(), integer), ("V".into(), string)]);
        let callee = HashMap::from([("K".into(), string), ("V".into(), integer)]);
        let specialized = call
            .specialize(&operands(&interner), &owner)
            .unwrap()
            .specialize(&operands(&interner), &callee)
            .unwrap();
        assert_eq!(specialized.parameter_types, [concrete]);
        assert_eq!(
            specialized
                .instantiate_type(&operands(&interner), generic)
                .unwrap(),
            concrete
        );
        assert_eq!(
            specialized
                .instantiate_type(&operands(&interner), value)
                .unwrap(),
            string
        );
        assert_eq!(specialized.substitutions.len(), 2);
    }

    #[test]
    fn checked_intrinsic_substitution_preserves_effect_row_binding() {
        let mut interner = TypeInterner::new();
        let unit = interner.primitive(PrimitiveType::Unit);
        let generic = interner.intern(Type::Function(etas_types::FlowType {
            input: vec![],
            output: unit,
            effects: Some(etas_types::EffectRowRef {
                effects: vec![],
                tail: Some("E".into()),
            }),
        }));
        let row = etas_types::EffectRowRef {
            effects: vec![etas_types::EffectRef {
                name: "Console.stdout_write".into(),
                args: vec![],
            }],
            tail: None,
        };
        let concrete = interner.intern(Type::Function(etas_types::FlowType {
            input: vec![],
            output: unit,
            effects: Some(row.clone()),
        }));
        let call = CheckedStdIntrinsicCall {
            identity: StdIntrinsicIdentity {
                intrinsic: etas_std::StdIntrinsicId(etas_std::intrinsic::runtime::MEMORY_COMMIT),
                dispatch: etas_std::IntrinsicDispatch::Runtime,
            },
            origin: etas_hir::HirExprId(7),
            substitutions: vec![],
            parameter_types: vec![generic],
            result_type: generic,
        };
        let bindings = crate::control::GenericBindings {
            types: HashMap::new(),
            parameters: Default::default(),
            rows: [("E".into(), row)].into_iter().collect(),
        };
        let specialized = call
            .specialize_generic(&operands(&interner), &bindings)
            .unwrap();
        assert_eq!(specialized.parameter_types, [concrete]);
        assert_eq!(specialized.result_type, concrete);
        assert_eq!(
            specialized
                .instantiate_type(&operands(&interner), generic)
                .unwrap(),
            concrete
        );
    }
}
