use std::{cell::OnceCell, rc::Rc};

use super::InterpValue;
use crate::value::ListValue;

/// A projection keeps only the ordinary elements in the persistent buffer.
/// Indexed live values are in logical order and have already crossed the
/// checked bridge for the current revision.
pub(crate) struct Segments {
    pub(super) plain: Rc<ArrayBacking>,
    pub(super) live: Vec<(usize, InterpValue)>,
}

impl Segments {
    fn flatten(&self) -> Vec<InterpValue> {
        let plain = self.plain.borrow();
        let mut values = Vec::with_capacity(plain.len() + self.live.len());
        let mut start = 0;
        for (prior, (slot, value)) in self.live.iter().enumerate() {
            let end = slot - prior;
            values.extend_from_slice(&plain[start..end]);
            values.push(value.clone());
            start = end;
        }
        values.extend_from_slice(&plain[start..]);
        values
    }
}

/// Unique arrays grow in their Vec. When an assignment or continuation still
/// holds the prior value, append to a persistent reversed tail instead. The
/// base is flat or a single segmented projection. Its plain buffer contains
/// no projections, so appends and projections cannot build recursive chains.
pub(crate) enum ArrayBacking {
    Flat(Vec<InterpValue>),
    Segmented {
        parts: Rc<Segments>,
        flat: OnceCell<Vec<InterpValue>>,
    },
    Appended {
        base: Rc<Self>,
        tail: ListValue,
        flat: OnceCell<Vec<InterpValue>>,
    },
}

impl ArrayBacking {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Flat(values) => values.len(),
            Self::Segmented { parts, .. } => parts.plain.len() + parts.live.len(),
            Self::Appended { base, tail, .. } => base.len() + tail.len(),
        }
    }

    pub(super) fn borrow(&self) -> &Vec<InterpValue> {
        match self {
            Self::Flat(values) => values,
            Self::Segmented { parts, flat } => flat.get_or_init(|| parts.flatten()),
            Self::Appended { base, tail, flat } => flat.get_or_init(|| {
                let mut out = Vec::with_capacity(self.len());
                out.extend(base.borrow().iter().cloned());
                out.extend(tail.iter().cloned());
                out[base.len()..].reverse();
                out
            }),
        }
    }

    pub(super) fn into_values(self) -> Vec<InterpValue> {
        match self {
            Self::Flat(values) => values,
            Self::Segmented { parts, flat } => flat.into_inner().unwrap_or_else(|| parts.flatten()),
            Self::Appended { base, tail, flat } => flat.into_inner().unwrap_or_else(|| {
                let mut out = match Rc::try_unwrap(base) {
                    Ok(base) => base.into_values(),
                    Err(shared) => shared.borrow().clone(),
                };
                let start = out.len();
                out.reserve(tail.len());
                let mut tail = tail;
                while let Some(value) = tail.pop_front() {
                    out.push(value);
                }
                out[start..].reverse();
                out
            }),
        }
    }

    // Dropping a shared tail must never flatten its live prefix.
    pub(super) fn into_unique_values(self) -> Option<Vec<InterpValue>> {
        match self {
            Self::Flat(values) => Some(values),
            Self::Appended { flat, .. } | Self::Segmented { flat, .. } => flat.into_inner(),
        }
    }

    pub(super) fn copy_suffix(&self, start: usize) -> Vec<InterpValue> {
        if start == self.len() {
            return Vec::new();
        }
        if let Self::Appended { base, tail, .. } = self
            && start >= base.len()
        {
            let mut values: Vec<_> = tail.iter().take(self.len() - start).cloned().collect();
            values.reverse();
            return values;
        }
        self.borrow()[start..].to_vec()
    }

    pub(super) fn writable(storage: &mut Rc<Self>) -> &mut Vec<InterpValue> {
        let slot = Rc::make_mut(storage);
        if !matches!(slot, Self::Flat(_)) {
            let owned = std::mem::replace(slot, Self::Flat(Vec::new()));
            *slot = Self::Flat(owned.into_values());
        }
        let Self::Flat(values) = slot else {
            unreachable!("a shared buffer clones into a flat Vec")
        };
        values
    }

    pub(super) fn append(
        storage: &mut Rc<Self>,
        values: impl ExactSizeIterator<Item = InterpValue>,
    ) {
        let additional = values.len();
        if Rc::strong_count(storage) == 1 && !matches!(**storage, Self::Segmented { .. }) {
            if let Some(Self::Appended { tail, flat, .. }) = Rc::get_mut(storage)
                && flat.get().is_none()
            {
                for value in values {
                    tail.push_front(value);
                }
            } else {
                Self::writable(storage).extend(values);
            }
        } else if additional >= storage.len() {
            // A bulk append pays for a single contiguous destination.
            let mut out = Vec::with_capacity(storage.len() + additional);
            out.extend(storage.borrow().iter().cloned());
            out.extend(values);
            *storage = Rc::new(Self::Flat(out));
        } else {
            let (base, mut tail) = match storage.as_ref() {
                Self::Flat(_) | Self::Segmented { .. } => (storage.clone(), ListValue::default()),
                Self::Appended { base, tail, .. } => (base.clone(), tail.clone()),
            };
            for value in values {
                tail.push_front(value);
            }
            *storage = Rc::new(Self::Appended {
                base,
                tail,
                flat: OnceCell::new(),
            });
        }
    }
}

impl Clone for ArrayBacking {
    fn clone(&self) -> Self {
        Self::Flat(self.borrow().clone())
    }
}
