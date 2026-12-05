//! Spec obligations are discharged by lowering. Execution transports a finite
//! dictionary key; it neither scans implementations nor invokes the spec solver.
use super::TypeOperands;
use crate::control::GenericBindings;
use etas_frontend::CheckedProject;
use etas_types::{CallableGenericParam, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct BoundProof {
    inputs: Vec<Input>,
    admitted: BTreeSet<Box<[TypeId]>>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Input {
    Binding(Box<str>),
    Argument(TypeId),
}

impl BoundProof {
    pub(crate) fn recipe(parameters: &[CallableGenericParam]) -> Self {
        let mut inputs = Vec::new();
        for parameter in parameters {
            for bound in &parameter.bounds {
                inputs.push(Input::Binding(parameter.name.clone().into_boxed_str()));
                inputs.extend(bound.args.iter().copied().map(Input::Argument));
            }
        }
        Self {
            inputs,
            ..Default::default()
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inputs.is_empty()
    }

    fn key(
        &self,
        bindings: &GenericBindings,
        operands: &TypeOperands,
    ) -> Result<Box<[TypeId]>, String> {
        let mut instance = operands.instantiate(bindings);
        self.inputs
            .iter()
            .map(|input| match input {
                Input::Binding(name) => bindings
                    .types
                    .get(name.as_ref())
                    .copied()
                    .ok_or_else(|| format!("generic bound dictionary is missing `{name}`")),
                Input::Argument(ty) => instance.substitute(*ty),
            })
            .collect()
    }

    pub(crate) fn verify(
        &self,
        bindings: &GenericBindings,
        operands: &TypeOperands,
    ) -> Result<(), String> {
        if self.inputs.is_empty() || self.admitted.contains(&self.key(bindings, operands)?) {
            Ok(())
        } else {
            Err("generic application has no lowered spec-bound witness".into())
        }
    }

    pub(crate) fn admit(
        &mut self,
        project: &CheckedProject,
        parameters: &[CallableGenericParam],
        bindings: &GenericBindings,
        operands: &TypeOperands,
        specs: &std::cell::OnceCell<etas_types::SpecFacts>,
        span: etas_core::Span,
    ) -> Result<bool, String> {
        if self.inputs.is_empty() {
            return Ok(true);
        }
        let key = self.key(bindings, operands)?;
        if self.admitted.contains(&key) {
            return Ok(true);
        }
        let mut values = key.iter().copied();
        let mut obligations = Vec::new();
        for parameter in parameters {
            for bound in &parameter.bounds {
                let ty = values.next().expect("compiled bound subject");
                let args = values.by_ref().take(bound.args.len()).collect();
                obligations.push(etas_types::SpecObligation {
                    ty,
                    spec: bound.spec.clone(),
                    args,
                    span,
                });
            }
        }
        let report = etas_types::solver::spec_solver::solve_spec_obligations(
            &project.type_store,
            specs.get_or_init(|| etas_types::SpecFacts::from(project.types.as_ref())),
            &obligations,
            &bindings.types,
        );
        if !report.failures.is_empty() {
            return Ok(false);
        }
        self.admitted.insert(key);
        Ok(true)
    }
}
