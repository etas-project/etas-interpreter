//! Call expressions address immutable, fully bound method descriptors by slot.
use super::{HirExprId, MethodCallSite, MethodTarget};
use etas_hir::ImageIdMap;
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
};

impl Hash for MethodCallSite {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(&self.target).hash(state);
        match &self.target {
            MethodTarget::Source { symbol, .. } | MethodTarget::Agent { symbol, .. } => {
                symbol.hash(state)
            }
            MethodTarget::Standard {
                qualified_path,
                overload,
                ..
            } => (qualified_path, overload).hash(state),
            MethodTarget::External { identity } => identity.hash(state),
            MethodTarget::BoundSpec { member, .. } => member.hash(state),
        }
        std::mem::discriminant(&self.receiver).hash(state);
        self.receiver.value_slot().hash(state);
        self.update_binding.hash(state);
        self.agent_turn_helper.hash(state);
        self.abi.hash(state);
        self.witness.hash(state);
    }
}

#[derive(Debug, Default, Serialize)]
pub(super) struct CallSites {
    slots: ImageIdMap<HirExprId, u32>,
    descriptors: Box<[MethodCallSite]>,
}

impl CallSites {
    pub(super) fn descriptors(&self) -> std::slice::Iter<'_, MethodCallSite> {
        self.descriptors.iter()
    }

    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = (HirExprId, &MethodCallSite)> {
        self.slots
            .iter()
            .map(|(expr, &slot)| (expr, &self.descriptors[slot as usize]))
    }
    pub(super) fn get(&self, expr: &HirExprId) -> Option<&MethodCallSite> {
        self.descriptors.get(*self.slots.get(expr)? as usize)
    }
}

#[derive(Default)]
pub(super) struct SiteBuilder {
    slots: ImageIdMap<HirExprId, u32>,
    ids: HashMap<MethodCallSite, u32>,
}

impl SiteBuilder {
    pub(super) fn insert(&mut self, expr: HirExprId, site: MethodCallSite) -> Result<(), String> {
        let next = u32::try_from(self.ids.len()).map_err(|_| "too many method call descriptors")?;
        let slot = *self.ids.entry(site).or_insert(next);
        self.slots.insert(expr, slot);
        Ok(())
    }

    pub(super) fn finish(self) -> CallSites {
        let mut ordered: Vec<_> = self.ids.into_iter().collect();
        ordered.sort_unstable_by_key(|(_, slot)| *slot);
        CallSites {
            slots: self.slots,
            descriptors: ordered.into_iter().map(|(site, _)| site).collect(),
        }
    }
}

impl<'de> Deserialize<'de> for CallSites {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        if crate::plan::pipeline::pooled_call_sites() {
            #[derive(Deserialize)]
            struct Stored {
                slots: ImageIdMap<HirExprId, u32>,
                descriptors: Box<[MethodCallSite]>,
            }
            let Stored { slots, descriptors } = Stored::deserialize(decoder)?;
            if slots
                .values()
                .any(|slot| *slot as usize >= descriptors.len())
            {
                return Err(serde::de::Error::custom(
                    "invalid method call descriptor index",
                ));
            }
            Ok(Self { slots, descriptors })
        } else {
            let mut old = ImageIdMap::<HirExprId, MethodCallSite>::deserialize(decoder)?;
            let mut builder = SiteBuilder::default();
            for (id, site) in std::mem::take(old.editable()) {
                builder.insert(id, site).map_err(serde::de::Error::custom)?;
            }
            Ok(builder.finish())
        }
    }
}
