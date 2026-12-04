//! Checked storage codecs and the operands of storage runtime roles.
use etas_frontend::CheckedProject;
use etas_hir::{HirFlowBody, HirItem, HirItemId};
use etas_std::StdExecutionRole;
use etas_types::{
    ItemSignature, TypeId,
    storage_layout::{StorageKind, StorageLayout, StorageNodeId},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct StorageLayouts {
    entries: BTreeMap<HirItemId, StorageEntry>,
    layouts: BTreeMap<TypeId, Result<Arc<RuntimeStorageLayout>, String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct StorageEntry {
    pub(crate) subject: TypeId,
    pub(crate) result: TypeId,
    pub(crate) restore_input: Option<TypeId>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RuntimeStorageLayout {
    pub(crate) root: StorageNodeId,
    pub(crate) nodes: Vec<RuntimeStorageNode>,
    pub(crate) schema: Box<str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RuntimeStorageNode {
    pub(crate) ty: TypeId,
    pub(crate) identity: Option<Box<str>>,
    pub(crate) kind: StorageKind,
}

impl StorageLayouts {
    pub(super) fn lower(project: &CheckedProject) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        use StdExecutionRole as R;
        for (item, declaration) in project.items.iter() {
            let HirItem::Flow(flow) = declaration else {
                continue;
            };
            let HirFlowBody::Runtime {
                role: role @ (R::CaptureStorage | R::RestoreStorage | R::StorageSchema),
                ..
            } = flow.body
            else {
                continue;
            };
            let Some(ItemSignature::Flow(signature)) = project.types.item_signatures.get(&item)
            else {
                return Err("storage execution role has no checked signature".into());
            };
            entries.insert(
                item,
                StorageEntry {
                    subject: signature.generic_params[0].subject,
                    result: signature.output,
                    restore_input: (role == R::RestoreStorage).then(|| signature.params[0]),
                },
            );
        }
        let layouts = project
            .lower_storage_layouts(Default::default())
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|(ty, layout)| (ty, layout.map(|layout| Arc::new(layout.into()))))
            .collect();
        Ok(Self { entries, layouts })
    }

    pub(crate) fn entry(&self, item: HirItemId) -> &StorageEntry {
        &self.entries[&item]
    }

    pub(crate) fn layout(&self, ty: TypeId) -> Result<Arc<RuntimeStorageLayout>, &str> {
        self.layouts
            .get(&ty)
            .ok_or("storage type has no lowered codec")?
            .as_ref()
            .cloned()
            .map_err(String::as_str)
    }
}

impl From<StorageLayout> for RuntimeStorageLayout {
    fn from(layout: StorageLayout) -> Self {
        Self {
            root: layout.root,
            nodes: layout
                .nodes
                .into_iter()
                .map(|node| RuntimeStorageNode {
                    ty: node.ty,
                    identity: node
                        .identity
                        .map(|identity| identity.fingerprint().to_string().into_boxed_str()),
                    kind: node.kind,
                })
                .collect(),
            schema: layout.schema.to_string().into_boxed_str(),
        }
    }
}
