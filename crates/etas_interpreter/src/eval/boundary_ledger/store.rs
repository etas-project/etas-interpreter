use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

use crate::{
    orchestration::{
        BoundaryOccurrenceId, CompletedHostBoundary, CompletedHostBoundaryResult as ResultValue,
    },
    value::{InterpValue, NumericValue},
};
use etas_host::{HostRequestId, replay::ReplayFingerprint};
use etas_types::TypeId;

#[derive(Default)]
pub(crate) struct ReplayLedger {
    // Request IDs are normally sequential, but tasks may finish out of order
    // and restored IDs may be sparse. Allocate only the occupied page slots.
    requests: BTreeMap<u32, Vec<(u8, Receipt)>>,
    tools: BTreeMap<BoundaryOccurrenceId, Receipt>,
    kinds: std::collections::HashSet<Rc<str>>,
    record_shapes: HashMap<TypeId, Rc<ScalarRecord>>,
}

pub(super) struct Receipt {
    pub(super) kind: Rc<str>,
    pub(super) key: ReplayFingerprint,
    result: StoredResult,
}

struct ScalarRecord {
    ty: TypeId,
    field: String,
}

enum StoredResult {
    Unit,
    Number(NumericValue),
    RecordNumber(Rc<ScalarRecord>, NumericValue),
    Full(Box<ResultValue>),
}

impl Receipt {
    pub(super) fn result(&self) -> Cow<'_, ResultValue> {
        self.result.read()
    }
}

impl StoredResult {
    fn read(&self) -> Cow<'_, ResultValue> {
        let value = match self {
            Self::Unit => InterpValue::Unit,
            Self::Number(n) => InterpValue::Number(*n),
            Self::RecordNumber(shape, n) => InterpValue::Nominal {
                ty: shape.ty,
                value: InterpValue::Record(
                    vec![(shape.field.clone(), InterpValue::Number(*n))].into(),
                )
                .into(),
            },
            Self::Full(value) => return Cow::Borrowed(value),
        };
        Cow::Owned(ResultValue::Runtime(value))
    }

    fn is_host(&self) -> bool {
        matches!(self, Self::Full(v) if matches!(v.as_ref(), ResultValue::Host(_)))
    }
}

impl ReplayLedger {
    pub(super) fn get(&self, id: &BoundaryOccurrenceId) -> Option<&Receipt> {
        match id {
            BoundaryOccurrenceId::HostRequest(HostRequestId(n)) => {
                let page = self.requests.get(&(n >> 8))?;
                let i = page.binary_search_by_key(&(*n as u8), |x| x.0).ok()?;
                Some(&page[i].1)
            }
            _ => self.tools.get(id),
        }
    }

    fn pack(&mut self, value: ResultValue) -> StoredResult {
        match &value {
            ResultValue::Runtime(InterpValue::Unit) => return StoredResult::Unit,
            ResultValue::Runtime(InterpValue::Number(n)) => return StoredResult::Number(*n),
            ResultValue::Runtime(InterpValue::Nominal { ty, value }) => {
                if let InterpValue::Record(record) = value.as_ref()
                    && let [(field, InterpValue::Number(n))] = record.borrow().as_slice()
                    && record.sandbox_selector().is_none()
                    && record.member_tool_binding().is_none()
                {
                    let shape = self.record_shapes.entry(*ty).or_insert_with(|| {
                        Rc::new(ScalarRecord {
                            ty: *ty,
                            field: field.clone(),
                        })
                    });
                    if shape.field == *field {
                        return StoredResult::RecordNumber(shape.clone(), *n);
                    }
                }
            }
            _ => {}
        }
        StoredResult::Full(Box::new(value))
    }

    pub(super) fn record(
        &mut self,
        id: BoundaryOccurrenceId,
        kind: &str,
        key: ReplayFingerprint,
        value: ResultValue,
    ) -> Result<(), &'static str> {
        if let Some(old) = self.get(&id) {
            if old.kind.as_ref() != kind || old.key != key {
                return Err(
                    "replayed boundary occurrence differs from its recorded request identity",
                );
            }
            if old.result.is_host() != matches!(value, ResultValue::Host(_)) {
                return Err("replayed boundary occurrence differs from its recorded result ABI");
            }
        }
        let kind = match self.kinds.get(kind) {
            Some(kind) => kind.clone(),
            None => {
                let owned: Rc<str> = kind.into();
                self.kinds.insert(owned.clone());
                owned
            }
        };
        let receipt = Receipt {
            kind,
            key,
            result: self.pack(value),
        };
        match id {
            BoundaryOccurrenceId::HostRequest(HostRequestId(n)) => {
                let page = self.requests.entry(n >> 8).or_default();
                let slot = n as u8;
                if page.last().is_none_or(|last| last.0 < slot) {
                    page.push((slot, receipt));
                } else {
                    match page.binary_search_by_key(&slot, |x| x.0) {
                        Ok(i) => page[i].1 = receipt,
                        Err(i) => page.insert(i, (slot, receipt)),
                    }
                }
            }
            id => {
                self.tools.insert(id, receipt);
            }
        }
        Ok(())
    }

    pub(crate) fn restore(entries: &[CompletedHostBoundary]) -> Result<Self, &'static str> {
        let mut ledger = Self::default();
        for entry in entries {
            if ledger.get(&entry.occurrence).is_some() {
                return Err("checkpoint has duplicate completed boundary occurrences");
            }
            ledger.record(
                entry.occurrence.clone(),
                &entry.kind,
                entry.key,
                entry.result.clone(),
            )?;
        }
        Ok(ledger)
    }

    pub(crate) fn snapshot(&self) -> Vec<CompletedHostBoundary> {
        let requests = self.requests.iter().flat_map(|(&page, entries)| {
            entries.iter().map(move |(slot, receipt)| {
                (
                    BoundaryOccurrenceId::HostRequest(HostRequestId(
                        (page << 8) | u32::from(*slot),
                    )),
                    receipt,
                )
            })
        });
        requests
            .chain(self.tools.iter().map(|(id, r)| (id.clone(), r)))
            .map(|(occurrence, r)| CompletedHostBoundary {
                occurrence,
                kind: r.kind.to_string(),
                key: r.key,
                result: r.result.read().into_owned(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_order_requests_roundtrip_through_a_checkpoint_with_their_typed_values() {
        let ty = TypeId(17);
        let mut ledger = ReplayLedger::default();
        let mut expected = Vec::new();
        for id in [257u32, 2, 256, 1_000_001, 0] {
            let value = InterpValue::Nominal {
                ty,
                value: InterpValue::Record(
                    vec![("value".into(), InterpValue::u64(id.into()))].into(),
                )
                .into(),
            };
            let entry = CompletedHostBoundary {
                occurrence: BoundaryOccurrenceId::HostRequest(HostRequestId(id)),
                key: ReplayFingerprint::from_bytes([id as u8; 32]),
                kind: "observation".into(),
                result: ResultValue::Runtime(value),
            };
            ledger
                .record(
                    entry.occurrence.clone(),
                    &entry.kind,
                    entry.key,
                    entry.result.clone(),
                )
                .unwrap();
            expected.push(entry);
        }
        expected.sort_by_key(|entry| entry.occurrence.clone());
        let snapshot = ledger.snapshot();
        assert_eq!(snapshot, expected);
        let restored = ReplayLedger::restore(&snapshot).unwrap();
        assert_eq!(restored.snapshot(), expected);
    }
}
