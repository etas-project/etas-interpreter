use std::{
    rc::Rc,
    sync::{Arc, Weak},
};

use etas_types::TypeId;

use super::{ArrayBacking, ArrayValue, InterpValue};
use crate::plan::code::{RevisionProjection, RevisionTypeBridge};

/// One validated SDK projection, stripped of any earlier mirror. The two
/// buffers share no mutable state, and neither pins the checked program.
pub(crate) struct ArrayProjection {
    bridge: Weak<RevisionTypeBridge>,
    direction: bool,
    source_type: TypeId,
    target_type: TypeId,
    source: Rc<ArrayBacking>,
}

pub(crate) struct ArrayBuild {
    mirror: ArrayProjection,
    prefix: Option<Rc<ArrayBacking>>,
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
            .map(|mirror| mirror.source.clone());
        let matched = prefix.as_ref().map_or(0, |base| base.len());
        if matched == 0 && self.len() == 0 {
            return None;
        }
        let suffix = self.values.copy_suffix(matched);
        Some((
            ArrayBuild {
                mirror: ArrayProjection {
                    bridge: Arc::downgrade(bridge),
                    direction,
                    source_type: from,
                    target_type: to,
                    source: self.values.clone(),
                },
                prefix,
                origin: self.index_origin().0,
            },
            suffix,
        ))
    }

    pub(crate) fn plain_projected(&self) -> bool {
        self.mirror
            .as_ref()
            .is_some_and(|mirror| mirror.source.len() == self.len())
    }
}

impl ArrayBuild {
    pub(crate) fn finish(self, suffix: Vec<InterpValue>) -> ArrayValue {
        // The checked bridge finishes children before their parent. A child
        // array's complete mirror certifies all its elements, so a parent can
        // reuse that proof without walking the nested payload a second time.
        let reversible = suffix.iter().all(plain_data);
        let values = match self.prefix {
            None => Rc::new(ArrayBacking::Flat(suffix)),
            Some(mut prefix) => {
                if !suffix.is_empty() {
                    ArrayBacking::append(&mut prefix, suffix.into_iter());
                }
                prefix
            }
        };
        ArrayValue {
            values,
            projected_from: Some((self.origin, self.mirror.target_type)),
            mirror: reversible.then(|| Rc::new(self.mirror)),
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
