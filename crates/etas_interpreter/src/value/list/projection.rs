//! Reversible portions of persistent lists crossing a checked SDK edge.
//! Cons adds an unchecked prefix. Advancing into the checked tail moves its
//! counterpart as well. Aliased snapshots keep their own view of both tails.
use super::{InterpValue, Link, ListValue};
use crate::plan::code::{RevisionProjection, RevisionTypeBridge};
use crate::value::aggregate::{plain_data, profile};
use etas_types::{PrimitiveType, TypeId};
use std::{
    rc::Rc,
    sync::{Arc, Weak},
};

#[derive(Clone, Default)]
pub(super) enum Projection {
    #[default]
    Unchecked,
    Plain,
    Primitive(PrimitiveType, usize),
    Mapped(Rc<Mirror>),
}

#[derive(Clone)]
pub(super) struct Mirror {
    bridge: Weak<RevisionTypeBridge>,
    direction: bool,
    from: TypeId,
    to: TypeId,
    // A bare chain never retains an earlier projection or the SDK itself.
    source: Link,
    len: usize,
}

impl Projection {
    pub(super) fn plain(plain: bool) -> Self {
        if plain { Self::Plain } else { Self::Unchecked }
    }

    pub(super) fn covers(&self, len: usize) -> bool {
        match self {
            Self::Unchecked => len == 0,
            Self::Plain => true,
            Self::Primitive(_, n) => *n == len,
            Self::Mapped(m) => m.len == len,
        }
    }

    pub(super) fn prepend(&mut self) {
        if matches!(self, Self::Plain) {
            *self = Self::Unchecked;
        }
    }

    pub(super) fn shorten(&mut self, len: usize) {
        match self {
            Self::Primitive(_, n) => *n = (*n).min(len),
            Self::Mapped(m) if len < m.len => {
                let m = Rc::make_mut(m);
                m.source = m.source.0.as_ref().unwrap().next.clone();
                m.len = len;
            }
            _ => {}
        }
    }
}

pub(crate) struct ListBuild {
    mirror: Mirror,
    tail: Link,
    reused: usize,
}

impl ListValue {
    // Identical primitive representations have no program-local identities.
    // Validate only new cells and carry the very same chain across the edge.
    pub(crate) fn project_primitive<E>(
        &mut self,
        ty: PrimitiveType,
        check: impl Fn(&InterpValue) -> Result<(), E>,
    ) -> Result<(), E> {
        let reused = match self.projection {
            Projection::Primitive(kind, n) if kind == ty => n,
            _ => 0,
        };
        let pending = self.len - reused;
        for value in self.iter().take(pending) {
            check(value)?;
        }
        self.projection = Projection::Primitive(ty, self.len);
        self.may_contain_frames = false;
        profile::list_projection(pending, reused);
        Ok(())
    }

    pub(crate) fn project_tail(
        &self,
        edge: &RevisionProjection,
        from: TypeId,
        to: TypeId,
    ) -> (ListBuild, Vec<InterpValue>) {
        let (bridge, direction) = match edge {
            RevisionProjection::Candidate(b) => (b, true),
            RevisionProjection::Original(b) => (b, false),
        };
        let (tail, reused) = match &self.projection {
            Projection::Mapped(m)
                if m.direction != direction
                    && (m.from, m.to) == (to, from)
                    && m.bridge.as_ptr() == Arc::as_ptr(bridge) =>
            {
                (m.source.clone(), m.len)
            }
            _ => (Link::default(), 0),
        };
        let pending = self.iter().take(self.len - reused).cloned().collect();
        let mirror = Mirror {
            bridge: Arc::downgrade(bridge),
            direction,
            from,
            to,
            source: self.head.clone(),
            len: self.len,
        };
        (
            ListBuild {
                mirror,
                tail,
                reused,
            },
            pending,
        )
    }
}

impl ListBuild {
    pub(crate) fn finish(self, converted: Vec<InterpValue>) -> ListValue {
        let mut list = ListValue {
            head: self.tail,
            len: self.reused,
            ..ListValue::default()
        };
        let plain = converted.iter().all(plain_data);
        profile::list_projection(converted.len(), self.reused);
        for value in converted.into_iter().rev() {
            list.push_front(value);
        }
        // Never keep an executable, host handle or unvalidated source alive
        // in a hidden mirror. Such values traverse the bridge on every pass.
        if plain && !list.is_empty() {
            list.projection = Projection::Mapped(Rc::new(self.mirror));
        }
        list
    }
}
