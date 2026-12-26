//! Dense installed shapes use their TypeId directly as an archive slot.
use super::AbiShape;
use etas_hir::PagedTable;
use etas_types::TypeId;
use std::collections::HashMap;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct ShapeArchive {
    sparse_ids: Vec<TypeId>,
    shapes: PagedTable<AbiShape>,
}

impl ShapeArchive {
    pub(super) fn covers_checked_store(&self, count: usize) -> bool {
        self.sparse_ids.is_empty() && self.shapes.get(count - 1).is_some()
    }

    pub(super) fn backing_bytes(&self) -> usize {
        self.sparse_ids.capacity() * std::mem::size_of::<TypeId>() + self.shapes.backing_bytes()
    }

    pub(super) fn encode(shapes: &HashMap<TypeId, AbiShape>) -> Result<Self, String> {
        let mut sorted: Vec<_> = shapes.iter().collect();
        sorted.sort_unstable_by_key(|(id, _)| **id);
        let dense = sorted
            .iter()
            .enumerate()
            .all(|(i, (id, _))| id.0 as usize == i);
        let sparse_ids = if dense {
            Vec::new()
        } else {
            sorted.iter().map(|(id, _)| **id).collect()
        };
        Ok(Self {
            sparse_ids,
            shapes: PagedTable::encode(sorted.into_iter().map(|(_, shape)| shape))?,
        })
    }

    pub(super) fn get(&self, ty: TypeId) -> Option<&AbiShape> {
        let slot = if self.sparse_ids.is_empty() {
            ty.0 as usize
        } else {
            self.sparse_ids.binary_search(&ty).ok()?
        };
        self.shapes.get(slot)
    }
}
