//! Linked type IDs stay dense. Each page owns its offsets and a single operand
//! array, so reading one type never requires opening the adjacent page.
use super::{Node, TypeId};
use etas_hir::PagedTable;
use serde::{Deserialize, Serialize};

mod nodes;
use nodes::Nodes;

const TYPES_PER_PAGE: usize = 256;

#[derive(Default, Debug, Serialize, Deserialize)]
pub(super) struct OperandPage {
    pub(super) nodes: Nodes,
    pub edges: Vec<u32>,
}

#[derive(Debug)]
pub(super) enum OperandPages {
    Compiled(Vec<OperandPage>),
    Installed(PagedTable<OperandPage, 1>),
}

impl Default for OperandPages {
    fn default() -> Self {
        Self::Compiled(Vec::new())
    }
}

impl Serialize for OperandPages {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Compiled(pages) => PagedTable::<_, 1>::encode(pages.iter())
                .map_err(serde::ser::Error::custom)?
                .serialize(serializer),
            Self::Installed(pages) => pages.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for OperandPages {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        PagedTable::deserialize(decoder).map(Self::Installed)
    }
}

impl OperandPages {
    pub(super) fn build_slot(&mut self, id: TypeId) -> &mut OperandPage {
        let Self::Compiled(pages) = self else {
            unreachable!("only the compiler appends type operands")
        };
        if (id.0 as usize).is_multiple_of(TYPES_PER_PAGE) {
            pages.push(OperandPage::default());
        }
        pages.last_mut().expect("dense type slots start at zero")
    }

    pub(super) fn finish(&mut self) {
        if let Self::Compiled(pages) = self {
            for page in pages {
                page.nodes.finish();
            }
        }
    }

    pub(super) fn get(&self, id: TypeId) -> Option<(u32, &[u32])> {
        let id = id.0 as usize;
        let block = id / TYPES_PER_PAGE;
        let slot = id % TYPES_PER_PAGE;
        let page = match self {
            Self::Compiled(pages) => pages.get(block)?,
            Self::Installed(pages) => pages.get(block)?,
        };
        let node = page.nodes.get(slot)?;
        let end = page
            .nodes
            .get(slot + 1)
            .map_or(page.edges.len(), |n| n.start as usize);
        Some((node.family, page.edges.get(node.start as usize..end)?))
    }
}
