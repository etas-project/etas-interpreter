//! Resolve the public ABI of the source methods requested by a linked program.
use etas_frontend::CheckedProgram;
use etas_hir::HirItemId;
use etas_types::{
    CallableGenericParamKind, FlowType, ItemSignature, Type, TypeId, method::MethodTarget,
};
use std::collections::{HashMap, HashSet};

pub(super) struct ForeignMethodAbi(HashMap<HirItemId, Result<TypeId, String>>);

impl ForeignMethodAbi {
    pub(super) fn lower(
        program: &CheckedProgram,
        items: &HashSet<HirItemId>,
    ) -> Result<Self, String> {
        let facts = program.compiler_effects()?;
        let summaries = program.compiler_item_summaries()?;
        let mut types = HashMap::new();
        for (id, ty) in program.type_store.iter() {
            if let Type::Function(flow) = ty {
                types.entry(flow).or_insert(id);
            }
        }
        let mut contracts = HashMap::new();
        for contract in &facts.public_contracts {
            contracts
                .entry(contract.item)
                .or_insert(&contract.public_row);
        }
        let mut methods = HashMap::new();
        for method in program.types.methods.entries() {
            let MethodTarget::Source { callable, .. } = method.target else {
                continue;
            };
            if !items.contains(&callable) {
                continue;
            }
            methods.entry(callable).or_insert_with(|| {
                let Some(ItemSignature::Flow(signature)) =
                    program.types.item_signatures.get(&callable)
                else {
                    return Err("foreign method has no checked callable signature".into());
                };
                let parameters = signature
                    .generic_params
                    .iter()
                    .filter(|p| p.kind == CallableGenericParamKind::Effect)
                    .map(|p| p.name.clone())
                    .collect::<Vec<_>>();
                let project_row = |row| {
                    etas_effects::facts::checked_type_effect_row(
                        row,
                        &program.effect_registry,
                        &parameters,
                    )
                };
                let row = if let Some(public) = contracts.get(&callable) {
                    project_row(public)?
                } else {
                    let body = summaries.get(&callable).ok_or_else(|| {
                        format!(
                            "foreign method {} has no checked body behavior",
                            method.name
                        )
                    })?;
                    match &signature.effects {
                        Some(row) => row.clone(),
                        None => project_row(&body.escaping_effects)?,
                    }
                };
                let flow = FlowType {
                    input: signature.params.clone(),
                    output: signature.output,
                    effects: Some(row),
                };
                types
                    .get(&flow)
                    .copied()
                    .ok_or_else(|| "foreign method has no materialized checked ABI".into())
            });
        }
        Ok(Self(methods))
    }

    pub(super) fn get(&self, item: HirItemId) -> Result<TypeId, String> {
        self.0
            .get(&item)
            .ok_or("foreign method has no checked source declaration")?
            .clone()
    }
}
