use etas_effects::Effect;
use etas_types::TypeId;

use crate::value::CheckedExecutionProgram;

mod controller;
mod managed_agent;
pub(crate) use managed_agent::managed_agent;
mod source;
mod standard;
pub(crate) use controller::controller_step;

pub(crate) use source::{ActionSite, lower as lower_source_action, source_action};
pub(crate) use standard::standard_action;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CheckedActionAbi {
    pub effect: Effect,
    pub parameters: Vec<TypeId>,
    pub output: TypeId,
    pub returns_never: bool,
}

pub(crate) const MODEL_TEXT_ACTION: &str = "std.effects.ModelText.delta";

pub(crate) fn model_text(execution: &CheckedExecutionProgram) -> Result<CheckedActionAbi, String> {
    execution.plan.dispatch.model_text()
}

pub(super) fn lower_model_text(
    project: &etas_frontend::CheckedProject,
) -> Option<Result<CheckedActionAbi, String>> {
    use etas_types::{PrimitiveType, Type};
    let registry = &project.effect_registry;
    let (action, sig) = registry.model_text_delta(&project.std_registry, &project.type_store)?;
    let types = &project.type_store;
    let [id, text] = sig.params.as_slice() else {
        return Some(Err("ModelText.delta expects two parameters".into()));
    };
    if types.get(*id) != Some(&Type::Primitive(PrimitiveType::U64))
        || types.get(*text) != Some(&Type::Primitive(PrimitiveType::String))
        || types.get(sig.output) != Some(&Type::Primitive(PrimitiveType::Unit))
    {
        return Some(Err("invalid checked ModelText.delta ABI".into()));
    }
    Some(Ok(CheckedActionAbi {
        effect: Effect::Action(action),
        parameters: sig.params.clone(),
        output: sig.output,
        returns_never: false,
    }))
}

impl CheckedActionAbi {
    pub(crate) fn project(
        &self,
        edge: &crate::plan::code::RevisionProjection,
    ) -> Result<Self, String> {
        Self::project_parts(
            &self.effect,
            &self.parameters,
            self.output,
            self.returns_never,
            edge,
        )
    }

    pub(crate) fn project_parts(
        effect: &Effect,
        parameters: &[TypeId],
        output: TypeId,
        returns_never: bool,
        edge: &crate::plan::code::RevisionProjection,
    ) -> Result<Self, String> {
        let effect = match effect {
            Effect::Action(action) => Effect::Action(edge.action(action)?),
            Effect::AppliedAction(instance) => {
                Effect::AppliedAction(etas_effects::ActionInstanceRef {
                    action: edge.action(&instance.action)?,
                    args: instance
                        .args
                        .iter()
                        .map(|arg| match arg {
                            etas_types::EffectArgRef::Type(ty) => {
                                edge.runtime_type(*ty).map(etas_types::EffectArgRef::Type)
                            }
                            arg => Ok(arg.clone()),
                        })
                        .collect::<Result<_, String>>()?,
                })
            }
            _ => return Err("resumable action requires a closed canonical action instance".into()),
        };
        Ok(Self {
            effect,
            parameters: parameters
                .iter()
                .map(|ty| edge.runtime_type(*ty))
                .collect::<Result<_, _>>()?,
            output: edge.runtime_type(output)?,
            returns_never,
        })
    }

    pub(super) fn require_mediation(
        &self,
        execution: &CheckedExecutionProgram,
    ) -> Result<(), String> {
        let action = match &self.effect {
            Effect::Action(action) => action,
            Effect::AppliedAction(instance) => &instance.action,
            _ => return Err("action has no closed checked action identity".into()),
        };
        if !execution.plan.action_mediation.check_with_owners(
            &execution.checked,
            execution.foreign.as_deref(),
            action,
            super::ActionMediationTable::requires_action,
        ) {
            return Err("action invocation has no checked request/payload contract".into());
        }
        Ok(())
    }
}
