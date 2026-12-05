//! Agent entries, inference operands and Host operation ABIs frozen by lowering.
use super::IntrinsicDispatchTable;
use crate::{control::CheckedCallBindings, plan::checked_action::CheckedActionAbi};
use etas_frontend::CheckedProject;
use etas_hir::{HirExprId, HirItemId, SymbolId};
use etas_types::{Type, TypeId, facts::signatures::AgentMethodSignature};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct AgentTables {
    methods: HashMap<SymbolId, AgentMethodSignature>,
    body_methods: HashMap<HirItemId, SymbolId>,
    entries: HashMap<HirItemId, Option<SymbolId>>,
    calls: HashMap<HirExprId, SymbolId>,
    inferences: HashMap<HirExprId, etas_types::CheckedAgentInferenceFact>,
    inference_bindings: HashMap<HirExprId, Result<CheckedCallBindings, String>>,
    controllers: HashMap<HirExprId, Result<ControllerAbi, String>>,
    active: Vec<TypeId>,
    labels: HashMap<TypeId, Box<str>>,
    contexts: HashMap<TypeId, Vec<SymbolId>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct OperationAbi {
    pub params: Vec<TypeId>,
    pub output: TypeId,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ControllerAbi {
    pub context: TypeId,
    pub step: OperationAbi,
    pub invoke: OperationAbi,
    pub step_action: CheckedActionAbi,
}

impl AgentTables {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let mut result = Self {
            methods: project.types.agent_methods.clone(),
            body_methods: project
                .types
                .agent_methods
                .values()
                .map(|method| (method.body, method.symbol))
                .collect(),
            entries: project
                .types
                .item_signatures
                .iter()
                .filter_map(|(&item, signature)| {
                    let etas_types::ItemSignature::Agent(agent) = signature else {
                        return None;
                    };
                    Some((
                        item,
                        agent.default_entry.as_ref().and_then(|entry| entry.method),
                    ))
                })
                .collect(),
            calls: project.types.agent_method_calls.clone(),
            inferences: project.types.agent_inferences.clone(),
            ..Default::default()
        };
        for (ty, data) in project.type_store.iter() {
            if project.types.is_active_agent(&project.type_store, ty) {
                result.active.push(ty);
                result.labels.insert(
                    ty,
                    etas_types::ty::display_type(&project.type_store, ty).into(),
                );
            }
            if let Type::AgentContext(etas_types::AgentContextRef::Source(method)) = data {
                result.contexts.entry(ty).or_default().push(*method);
            }
        }
        for (&symbol, method) in &result.methods {
            let methods = result.contexts.entry(method.context_type).or_default();
            if !methods.contains(&symbol) {
                methods.push(symbol);
            }
        }
        for (&expr, fact) in &result.inferences {
            let bindings = (|| {
                let signature = project
                    .types
                    .action_signatures
                    .get(&fact.action_symbol)
                    .ok_or("inference has no checked action signature")?;
                let [context, output] = signature.generic_params.as_slice() else {
                    return Err("inference action has no checked context/output parameters".into());
                };
                if context.kind != etas_types::CallableGenericParamKind::Type
                    || output.kind != etas_types::CallableGenericParamKind::Type
                    || signature.output != output.subject
                {
                    return Err("inference output is not its checked action type parameter".into());
                }
                let method = result
                    .methods
                    .get(&fact.method)
                    .ok_or("inference context has no checked method")?;
                Ok(CheckedCallBindings {
                    types: vec![
                        (context.name.clone(), method.context_type),
                        (output.name.clone(), fact.output),
                    ],
                    ..Default::default()
                })
            })();
            result.inference_bindings.insert(expr, bindings);
        }
        for (&expr, controller) in &project.types.agent_controllers {
            let abi = lower_controller(project, expr, controller);
            result.controllers.insert(expr, abi);
        }
        result
    }
}

fn lower_controller(
    project: &CheckedProject,
    expr: HirExprId,
    contract: &etas_types::facts::inference::CheckedAgentControllerFact,
) -> Result<ControllerAbi, String> {
    let inference = project
        .types
        .agent_inferences
        .get(&expr)
        .ok_or("controller origin is not a checked inference")?;
    if project.type_store.get(contract.context)
        != Some(&Type::AgentContext(inference.method.into()))
    {
        return Err("controller context differs from its checked inference".into());
    }
    for (path, operation) in [
        (["std", "agent", "step"], &contract.step),
        (["std", "tool", "invoke"], &contract.invoke),
    ] {
        let declaration = project
            .std_registry
            .lookup_qualified(&path)
            .ok_or("agent operation declaration is missing")?;
        if operation.target != declaration.id {
            return Err("agent operation differs from its canonical declaration".into());
        }
    }
    let signature = project
        .effect_registry
        .compiler_action(
            &project.std_registry,
            etas_std::CompilerActionRole::AgentStep,
        )
        .ok_or("controller step action is missing")?;
    let action = etas_effects::ActionRef {
        tag: signature.owner,
        action: signature.id,
    };
    let args = vec![
        etas_types::EffectArgRef::Type(contract.context),
        etas_types::EffectArgRef::Type(inference.output),
    ];
    let requests_step = contract
        .step
        .signature
        .requested_actions
        .as_ref()
        .is_some_and(|row| {
            row.effects.iter().any(|request| {
                request.args == args
                    && project
                        .effect_registry
                        .standard_action_by_name(&request.name)
                        .as_ref()
                        == Some(&action)
            })
        });
    if !requests_step || contract.step.signature.params.len() != 2 {
        return Err("controller step differs from its checked action contract".into());
    }
    let operation = |signature: &etas_types::CallableSignature| OperationAbi {
        params: signature.params.clone(),
        output: signature.output,
    };
    Ok(ControllerAbi {
        context: contract.context,
        step: operation(&contract.step.signature),
        invoke: operation(&contract.invoke.signature),
        step_action: CheckedActionAbi {
            effect: etas_effects::Effect::AppliedAction(etas_effects::ActionInstanceRef {
                action,
                args,
            }),
            parameters: contract.step.signature.params.clone(),
            output: contract.step.signature.output,
            returns_never: signature.returns_never,
        },
    })
}

impl IntrinsicDispatchTable {
    pub(crate) fn agent_entry(&self, item: HirItemId) -> Option<Option<SymbolId>> {
        self.program.agents.entries.get(&item).copied()
    }
    pub(crate) fn agent_body_method(&self, item: HirItemId) -> Option<SymbolId> {
        self.program.agents.body_methods.get(&item).copied()
    }
    pub(crate) fn agent_method(
        &self,
        symbol: impl std::borrow::Borrow<SymbolId>,
    ) -> Option<&AgentMethodSignature> {
        self.program.agents.methods.get(symbol.borrow())
    }
    pub(crate) fn agent_method_call(
        &self,
        expr: impl std::borrow::Borrow<HirExprId>,
    ) -> Option<&SymbolId> {
        self.program.agents.calls.get(expr.borrow())
    }
    pub(crate) fn agent_inference(
        &self,
        expr: impl std::borrow::Borrow<HirExprId>,
    ) -> Option<&etas_types::CheckedAgentInferenceFact> {
        self.program.agents.inferences.get(expr.borrow())
    }
    pub(crate) fn inference_bindings(
        &self,
        expr: HirExprId,
    ) -> Result<&CheckedCallBindings, String> {
        self.program
            .agents
            .inference_bindings
            .get(&expr)
            .ok_or_else(|| "inference has no prepared bindings".to_owned())?
            .as_ref()
            .map_err(Clone::clone)
    }
    pub(crate) fn agent_controller(&self, expr: HirExprId) -> Result<&ControllerAbi, String> {
        self.program
            .agents
            .controllers
            .get(&expr)
            .ok_or_else(|| "controller origin has no checked operation contracts".to_owned())?
            .as_ref()
            .map_err(Clone::clone)
    }
    pub(crate) fn is_active_agent(&self, ty: TypeId) -> bool {
        self.program.agents.active.binary_search(&ty).is_ok()
    }
    pub(crate) fn agent_label(&self, ty: TypeId) -> Option<&str> {
        self.program.agents.labels.get(&ty).map(AsRef::as_ref)
    }
    pub(crate) fn agent_context_matches(&self, ty: TypeId, method: SymbolId) -> bool {
        self.program
            .agents
            .contexts
            .get(&ty)
            .is_some_and(|methods| methods.contains(&method))
    }
}
