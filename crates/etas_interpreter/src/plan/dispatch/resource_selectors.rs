//! Declaration paths and resource identities consumed by Handler dispatch.
use etas_effects::ActionRef;
use etas_frontend::CheckedProject;
use etas_types::{EffectArgRef, Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Default, Serialize, Deserialize)]
struct Node {
    children: BTreeMap<String, u32>,
    region: Option<u32>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct ResourceSelectors {
    nodes: Vec<Node>,
    regions: Vec<Box<str>>,
    memory_places: HashMap<TypeId, Box<[String]>>,
    pty_actions: HashSet<ActionRef>,
}

impl ResourceSelectors {
    pub(super) fn memory_place_type(&self, ty: TypeId) -> bool {
        self.memory_places.contains_key(&ty)
    }
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let mut result = Self {
            nodes: vec![Node::default()],
            ..Self::default()
        };
        for (root, fact) in &project.types.resource_handles {
            let Some(path) = project.hir.declaration_path(*root) else {
                continue;
            };
            let etas_types::ResourceHandleFact::MemoryRegion { stable_id, .. } = fact;
            let rank = result.regions.len() as u32;
            result.regions.push(stable_id.clone().into_boxed_str());
            let mut node = 0;
            for segment in path {
                node = match result.nodes[node].children.get(&segment) {
                    Some(&child) => child as usize,
                    None => {
                        let child = result.nodes.len();
                        result.nodes.push(Node::default());
                        result.nodes[node].children.insert(segment, child as u32);
                        child
                    }
                };
            }
            result.nodes[node].region.get_or_insert(rank);
        }
        result.memory_places = project
            .type_store
            .iter()
            .filter_map(|(ty, value)| {
                let Type::MemoryPlace(place) = value else {
                    return None;
                };
                Some((ty, place.segments.clone().into_boxed_slice()))
            })
            .collect();
        result.pty_actions = project
            .effect_registry
            .action_identities()
            .filter_map(|(action, _)| {
                (action.tag == etas_effects::COMMAND_TAG
                    && project
                        .effect_registry
                        .action_signature(&action)
                        .is_some_and(|signature| {
                            matches!(
                                signature.name.as_str(),
                                "start_pty"
                                    | "reconnect_pty"
                                    | "read_pty"
                                    | "write_pty"
                                    | "resize_pty"
                                    | "stop_pty"
                            )
                        }))
                .then_some(action)
            })
            .collect();
        result
    }

    pub(super) fn pty_action(&self, action: &ActionRef) -> bool {
        self.pty_actions.contains(action)
    }

    pub(super) fn memory_matches(
        &self,
        selector: &[EffectArgRef],
        region: &str,
        store_path: &[String],
    ) -> Option<bool> {
        let path = match selector {
            [EffectArgRef::Path(path)] => path.as_slice(),
            [EffectArgRef::Type(ty)] => self.memory_places.get(ty)?.as_ref(),
            _ => return None,
        };
        let mut node = self.nodes.first()?;
        let mut selected = node.region.map(|rank| (rank, 0));
        for (i, segment) in path.iter().enumerate() {
            let Some(&child) = node.children.get(segment) else {
                break;
            };
            node = &self.nodes[child as usize];
            if let Some(rank) = node.region {
                // Preserve declaration precedence for overlapping roots.
                if selected.is_none_or(|(previous, _)| rank < previous) {
                    selected = Some((rank, i + 1));
                }
            }
        }
        let (rank, prefix) = selected?;
        Some(
            self.regions[rank as usize].as_ref() == region
                && store_path.starts_with(&path[prefix..]),
        )
    }
}
