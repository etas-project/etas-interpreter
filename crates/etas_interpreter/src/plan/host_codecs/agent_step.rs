//! Select the Agent.step result and the Etas storage adapter for its provider data
//! while the compiler still owns the type interner and method proofs.
use super::{Codec, HostCodecs};
use etas_frontend::CheckedProject;
use etas_types::{
    Type, TypeId,
    method::MethodTarget,
    storage_layout::{StorageCollection, StorageKind},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct StepAbi {
    pub(crate) arguments: BTreeMap<TypeId, [TypeId; 2]>,
    pub(crate) restore: BTreeMap<TypeId, (MethodTarget, Vec<(TypeId, TypeId)>)>,
}

impl StepAbi {
    pub(super) fn lower(project: &CheckedProject, layouts: &HostCodecs) -> Self {
        let mut abi = Self::default();
        let Some(step) = crate::eval::resolve_std_type(project, &["std", "agent", "StepResult"])
        else {
            return abi;
        };
        let mut maps = BTreeSet::new();
        for (ty, data) in project.type_store.iter() {
            if let Type::Applied { constructor, args } = data
                && constructor.0 == step.0
                && let [context, output] = args.as_slice()
            {
                abi.arguments.insert(ty, [*context, *output]);
                if let Some(map) = layouts
                    .field_type(ty, "turn")
                    .and_then(|turn| layouts.field_type(turn, "provider_data"))
                    && !matches!(layouts.code.get(map.0 as usize), Some(Codec::Map(..)))
                {
                    maps.insert(map);
                }
            }
        }
        if maps.is_empty() {
            return abi;
        }
        let mut interner = etas_types::TypeInterner::from_store((*project.type_store).clone());
        for map in maps {
            if let Ok(nodes) = etas_types::storage_layout::materialize_storage_shapes(
                &mut interner,
                &project.types,
                map,
                etas_code::descriptor::DescriptorLimits::default().max_nodes,
            ) && let Some(StorageKind::Collection {
                kind: StorageCollection::Map,
                restore,
                fallible_restore: false,
                ..
            }) = nodes.first().map(|n| &n.kind)
            {
                abi.restore.insert(
                    map,
                    (restore.target.clone(), restore.owner_bindings.clone()),
                );
            }
        }
        abi
    }
}
