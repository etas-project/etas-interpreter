//! The implementation ABI is shared across receiver instantiations. A witness slot
//! identifies an implementation plus its contiguous slice of owner substitutions.
use super::*;
use serde::{Deserialize, Deserializer, Serialize};
use std::{collections::BTreeMap, hash::Hash};

type ReceiverSlots = BTreeMap<RequirementKey, BTreeMap<Box<[TypeId]>, Vec<(TypeId, u32)>>>;

#[derive(Debug, Default, Serialize)]
pub(super) struct WitnessSlots(ReceiverSlots);

impl WitnessSlots {
    // The compiler supplies keys in ascending receiver order.
    pub(super) fn insert(&mut self, key: WitnessKey, slot: u32) {
        self.0
            .entry(key.member)
            .or_default()
            .entry(key.args)
            .or_default()
            .push((key.receiver, slot));
    }
    pub(super) fn get(
        &self,
        member: &RequirementKey,
        args: &[TypeId],
        receiver: TypeId,
    ) -> Option<u32> {
        let rows = self.0.get(member)?.get(args)?;
        let i = rows.binary_search_by_key(&receiver, |row| row.0).ok()?;
        Some(rows[i].1)
    }
}

impl<'de> Deserialize<'de> for WitnessSlots {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if !crate::plan::pipeline::legacy_witness_layouts() {
            return ReceiverSlots::deserialize(d).map(Self);
        }
        let mut old = etas_hir::ImageMap::<WitnessKey, u32>::deserialize(d)?;
        let mut result = Self::default();
        for (key, slot) in std::mem::take(old.editable()) {
            result.insert(key, slot);
        }
        for by_args in result.0.values_mut() {
            for rows in by_args.values_mut() {
                rows.sort_unstable_by_key(|row| row.0);
            }
        }
        Ok(result)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Implementation {
    target: MethodTarget,
    parameters: Vec<(String, String)>,
    parameter_types: Vec<(TypeId, TypeId)>,
}
impl Hash for Implementation {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        TargetKey::from(&self.target).hash(state);
        self.parameters.hash(state);
        self.parameter_types.hash(state);
    }
}
#[derive(Debug, Serialize, Deserialize)]
struct Instance {
    implementation: u32,
    first_binding: u32,
    end_binding: u32,
}

#[derive(Default, Debug, Serialize, Deserialize)]
struct Rows {
    implementations: Box<[Implementation]>,
    instances: Box<[Instance]>,
    bindings: Box<[(TypeId, TypeId)]>,
}
#[derive(Default, Debug, Serialize)]
pub(super) struct WitnessRows(Rows);
impl WitnessRows {
    pub(super) fn build(rows: Vec<PreparedWitness>) -> Result<Self, String> {
        let mut implementations = HashMap::new();
        let mut instances = Vec::with_capacity(rows.len());
        let mut bindings = Vec::new();
        for PreparedWitness {
            target,
            parameters,
            parameter_types,
            owner_bindings,
        } in rows
        {
            let next = u32::try_from(implementations.len())
                .map_err(|_| "too many method implementations")?;
            let implementation = *implementations
                .entry(Implementation {
                    target,
                    parameters,
                    parameter_types,
                })
                .or_insert(next);
            let first_binding = bindings.len() as u32;
            bindings.extend(owner_bindings);
            let end_binding =
                u32::try_from(bindings.len()).map_err(|_| "too many method owner substitutions")?;
            instances.push(Instance {
                implementation,
                first_binding,
                end_binding,
            });
        }
        let mut ordered: Vec<_> = implementations.into_iter().collect();
        ordered.sort_unstable_by_key(|(_, slot)| *slot);
        Ok(Self(Rows {
            implementations: ordered
                .into_iter()
                .map(|(implementation, _)| implementation)
                .collect(),
            instances: instances.into_boxed_slice(),
            bindings: bindings.into_boxed_slice(),
        }))
    }
    pub(super) fn get(&self, i: usize) -> Option<WitnessSelection<'_>> {
        let row = self.0.instances.get(i)?;
        let implementation = self.0.implementations.get(row.implementation as usize)?;
        Some(WitnessSelection {
            target: &implementation.target,
            parameters: &implementation.parameters,
            parameter_types: &implementation.parameter_types,
            owner_bindings: self
                .0
                .bindings
                .get(row.first_binding as usize..row.end_binding as usize)?,
        })
    }
}
impl<'de> Deserialize<'de> for WitnessRows {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if !crate::plan::pipeline::legacy_witness_layouts() {
            return Rows::deserialize(d).map(Self);
        }
        let mut old = etas_hir::ImageRows::<PreparedWitness>::deserialize(d)?;
        Self::build(std::mem::take(old.editable())).map_err(serde::de::Error::custom)
    }
}
