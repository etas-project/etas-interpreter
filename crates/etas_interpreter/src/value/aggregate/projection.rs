use std::{
    rc::Rc,
    sync::{Arc, Weak},
};

use etas_types::TypeId;

use super::{ArrayBacking, ArrayValue, InterpValue, append::Segments};
use crate::plan::code::{RevisionProjection, RevisionTypeBridge};

/// One validated SDK projection, stripped of any earlier mirror. The two
/// buffers share no mutable state, and neither pins the checked program.
pub(crate) struct ArrayProjection {
    bridge: Weak<RevisionTypeBridge>,
    direction: bool,
    source_type: TypeId,
    target_type: TypeId,
    // Only reversible data from the previous revision is retained. A live
    // element has one representation, belonging to the current revision.
    source: Rc<ArrayBacking>,
    segments: Option<Rc<Segments>>,
}

impl ArrayProjection {
    fn live(&self) -> &[(usize, InterpValue)] {
        self.segments.as_ref().map_or(&[], |parts| &parts.live)
    }

    fn len(&self) -> usize {
        self.source.len() + self.live().len()
    }
}

pub(crate) struct ArrayBuild {
    mirror: ArrayProjection,
    prefix: Option<Rc<ArrayProjection>>,
    origin: std::rc::Weak<ArrayBacking>,
}

impl ArrayValue {
    pub(crate) fn project_prefix(
        &self,
        edge: &RevisionProjection,
        from: TypeId,
        to: TypeId,
    ) -> Option<(ArrayBuild, Vec<InterpValue>)> {
        edge.standard_library_owner()?;
        let (bridge, direction) = match edge {
            RevisionProjection::Candidate(bridge) => (bridge, true),
            RevisionProjection::Original(bridge) => (bridge, false),
        };
        let prefix = self
            .mirror
            .as_ref()
            .filter(|mirror| {
                mirror.direction != direction
                    && mirror.source_type == to
                    && mirror.target_type == from
                    && mirror.bridge.as_ptr() == Arc::as_ptr(bridge)
            })
            .cloned();
        let matched = prefix.as_ref().map_or(0, |base| base.len());
        if matched == 0 && self.len() == 0 {
            return None;
        }
        let mut pending = self.values.copy_suffix(matched);
        if let Some(parts) = prefix.as_ref().and_then(|p| p.segments.as_ref()) {
            // Preserve conversion order. All live slots precede the new suffix.
            let mut inputs = Vec::with_capacity(parts.live.len() + pending.len());
            inputs.extend(parts.live.iter().map(|(_, value)| value.clone()));
            inputs.append(&mut pending);
            pending = inputs;
        }
        Some((
            ArrayBuild {
                mirror: ArrayProjection {
                    bridge: Arc::downgrade(bridge),
                    direction,
                    source_type: from,
                    target_type: to,
                    source: self.values.clone(),
                    segments: None,
                },
                prefix,
                origin: self.index_origin().0,
            },
            pending,
        ))
    }

    pub(crate) fn plain_projected(&self) -> bool {
        self.mirror
            .as_ref()
            .is_some_and(|mirror| mirror.segments.is_none() && mirror.len() == self.len())
    }

    // Graph discovery must still see every executable and resource. Avoid
    // materializing the whole array after an append just to walk these roots.
    pub(in crate::value) fn projected_roots(&self) -> Option<Vec<&InterpValue>> {
        let projection = self.mirror.as_ref()?;
        let start = projection.len();
        let mut roots = Vec::with_capacity(projection.live().len() + self.len() - start);
        roots.extend(projection.live().iter().map(|(_, value)| value));
        if start < self.len() {
            if let ArrayBacking::Appended { base, tail, .. } = self.values.as_ref()
                && start >= base.len()
            {
                roots.extend(tail.iter().take(self.len() - start));
                roots[projection.live().len()..].reverse();
            } else {
                roots.extend(&self.borrow()[start..]);
            }
        }
        Some(roots)
    }
}

fn extend(prefix: Option<Rc<ArrayBacking>>, suffix: Vec<InterpValue>) -> Rc<ArrayBacking> {
    match prefix {
        None => Rc::new(ArrayBacking::Flat(suffix)),
        Some(mut prefix) => {
            if !suffix.is_empty() {
                ArrayBacking::append(&mut prefix, suffix.into_iter());
            }
            prefix
        }
    }
}

impl ArrayBuild {
    pub(crate) fn finish(mut self, converted: Vec<InterpValue>) -> ArrayValue {
        let old = self.prefix.as_deref();
        let matched = old.map_or(0, ArrayProjection::len);
        super::profile::record(
            converted.len(),
            self.mirror.source.len() - converted.len(),
            old.map_or(0, |p| p.live().len()),
        );
        let mut converted = converted.into_iter();
        let mut live = Vec::new();
        if let Some(prefix) = old {
            live.extend(
                prefix
                    .live()
                    .iter()
                    .zip(&mut converted)
                    .map(|((slot, _), value)| (*slot, value)),
            );
        }

        // The bridge finishes children before their parent. An ordinary
        // nested array's complete mirror proves its whole payload reversible.
        let suffix = converted
            .enumerate()
            .filter_map(|(offset, value)| {
                if plain_data(&value) {
                    Some(value)
                } else {
                    live.push((matched + offset, value));
                    None
                }
            })
            .collect();
        let plain = extend(old.map(|p| p.source.clone()), suffix);
        let values = if live.is_empty() {
            plain
        } else {
            // Compact the source once on promotion to a mixed array. Later
            // projections extend both plain buffers with only the new data.
            let previous = old.and_then(|p| p.segments.as_ref());
            let start = previous.map_or(0, |_| matched);
            let mut offset = start;
            let mut next = live
                .iter()
                .skip(old.map_or(0, |p| p.live().len()))
                .peekable();
            let mut appended = if plain.len() == previous.map_or(0, |p| p.plain.len()) {
                Vec::new()
            } else {
                self.mirror.source.copy_suffix(start)
            };
            appended.retain(|_| {
                let plain = next.next_if(|(slot, _)| *slot == offset).is_none();
                offset += 1;
                plain
            });
            self.mirror.source = extend(previous.map(|p| p.plain.clone()), appended);
            let parts = Rc::new(Segments { plain, live });
            self.mirror.segments = Some(parts.clone());
            Rc::new(ArrayBacking::Segmented {
                parts,
                flat: Default::default(),
            })
        };
        ArrayValue {
            values,
            projected_from: Some((self.origin, self.mirror.target_type)),
            mirror: Some(Rc::new(self.mirror)),
        }
    }
}

// Only ordinary immutable data is reversible. Callables, handles, and other
// executable values must walk the complete checked bridge on every transfer.
fn plain_data(value: &InterpValue) -> bool {
    fn check(value: &InterpValue, remaining: &mut usize) -> bool {
        use InterpValue as V;
        if *remaining == 0 {
            return false;
        }
        *remaining -= 1;
        match value {
            V::Number(_) | V::Bool(_) | V::String(_) | V::Bytes(_) | V::Unit | V::OptionNone => {
                true
            }
            V::OptionSome(v) | V::Nominal { value: v, .. } => check(v, remaining),
            V::Range(range) => check(&range.start, remaining) && check(&range.end, remaining),
            V::Array(values) => values.len() == 0 || values.plain_projected(),
            V::Tuple(fields) | V::Variant { fields, .. } => {
                fields.iter().all(|v| check(v, remaining))
            }
            V::Record(fields) => fields.borrow().iter().all(|(_, v)| check(v, remaining)),
            _ => false,
        }
    }
    // Bound traversal of recursive and heavily shared values.
    check(value, &mut 128)
}
