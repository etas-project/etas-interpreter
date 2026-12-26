//! Each binder owner occurs once, with its sorted type correspondences.
//! A present entry with no target has distinct semantics from an absent entry.
use etas_code::descriptor::GenericOwner;
use etas_hir::{HirImageMode, ImageMap};
use etas_types::TypeId;
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeMap};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

type Rows = Vec<(TypeId, Option<TypeId>)>;
type Flat = BTreeMap<(GenericOwner, TypeId), Option<TypeId>>;

pub(super) struct ScopedTypes {
    owners: ImageMap<GenericOwner, Rows>,
    len: usize,
    checked: Option<Arc<ScopedTypes>>,
}
impl From<Flat> for ScopedTypes {
    fn from(flat: Flat) -> Self {
        let len = flat.len();
        let mut owners = HashMap::<_, Rows>::new();
        for ((owner, ty), value) in flat {
            owners.entry(owner).or_default().push((ty, value));
        }
        Self {
            owners: owners.into(),
            len,
            checked: None,
        }
    }
}
impl ScopedTypes {
    // A direction starts with all checked bindings. Only foreign method groups
    // which add or change a binding need their own rows in the executable.
    pub(super) fn keep_changes(&mut self, checked: &ScopedTypes) {
        let owners = self.owners.editable();
        owners.retain(|owner, rows| checked.owners.get(owner) != Some(rows));
        owners.shrink_to_fit();
        self.len = owners.values().map(Vec::len).sum();
    }

    pub(super) fn bind_checked(&mut self, checked: &Arc<ScopedTypes>) {
        self.checked = Some(checked.clone());
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }
    pub(super) fn for_owner(&self, owner: &GenericOwner) -> &[(TypeId, Option<TypeId>)] {
        self.owners
            .get(owner)
            .or_else(|| self.checked.as_ref()?.owners.get(owner))
            .map_or(&[], Vec::as_slice)
    }
    pub(super) fn get(&self, owner: &GenericOwner, ty: TypeId) -> Option<&Option<TypeId>> {
        let rows = self.for_owner(owner);
        Some(&rows[rows.binary_search_by_key(&ty, |row| row.0).ok()?].1)
    }
    #[cfg(test)]
    pub(super) fn values(&self) -> impl Iterator<Item = &Option<TypeId>> {
        self.owners.values().flatten().map(|row| &row.1)
    }
}
impl Serialize for ScopedTypes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if HirImageMode::current() == HirImageMode::Runtime {
            return (self.len, &self.owners).serialize(s);
        }
        let mut map = s.serialize_map(Some(self.len))?;
        let mut owners: Vec<_> = self.owners.iter().collect();
        owners.sort_unstable_by_key(|(owner, _)| *owner);
        for (owner, rows) in owners {
            for (ty, target) in rows {
                map.serialize_entry(&(owner, ty), target)?;
            }
        }
        map.end()
    }
}
impl<'de> Deserialize<'de> for ScopedTypes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if HirImageMode::current() == HirImageMode::Runtime {
            let (len, owners) = Deserialize::deserialize(d)?;
            Ok(Self {
                owners,
                len,
                checked: None,
            })
        } else {
            Flat::deserialize(d).map(Into::into)
        }
    }
}
