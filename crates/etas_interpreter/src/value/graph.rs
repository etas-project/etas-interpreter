use super::{InterpValue as Value, ListIter, MessageValue, identity::ValueIdentity};
use crate::control::{CallTarget, Frame};
use std::{
    collections::{HashSet, vec_deque},
    slice,
};

#[derive(Clone, Copy)]
pub(crate) enum Node<'a> {
    Value(&'a Value),
    Target(&'a CallTarget),
}

pub(crate) fn visit_host_handles(args: &[Value], mut visit: impl FnMut(&super::HostHandleValue)) {
    let mut discovery = FrameDiscovery::default();
    let mut seen = HashSet::new();
    let mut visit_value = |value: &Value| {
        discovery.frames_filtered(
            Node::Value(value),
            true,
            |_| false,
            |value| {
                if let Value::HostHandle(handle) = value {
                    visit(handle);
                }
                false
            },
        )
    };
    let mut frames: Vec<_> = args.iter().flat_map(&mut visit_value).collect();
    while let Some(frame) = frames.pop() {
        if seen.insert(frame.capture_identity()) {
            frame
                .try_visit_locals(|value| {
                    frames.extend(visit_value(value));
                    Ok::<_, std::convert::Infallible>(())
                })
                .unwrap_or_else(|never| match never {});
        }
    }
}

pub(super) fn plain_capture_value(value: &Value) -> bool {
    match value {
        Value::Number(_)
        | Value::String(_)
        | Value::Bytes(_)
        | Value::Bool(_)
        | Value::Unit
        | Value::OptionNone => true,
        Value::List(list) => !list.may_contain_frames(),
        _ => false,
    }
}

pub(crate) fn has_scoped_bindings(root: Node<'_>) -> bool {
    match root {
        Node::Value(value) if plain_capture_value(value) => false,
        Node::Target(CallTarget::Lambda { captured, .. })
        | Node::Value(Value::Callable(CallTarget::Lambda { captured, .. }))
        | Node::Value(Value::Handler {
            captured: Some(captured),
            ..
        }) => captured.may_retain_scoped_bindings(),
        _ => retains_bindings(root, |_| true),
    }
}

pub(crate) fn retains_bindings(root: Node<'_>, mut retained: impl FnMut(u64) -> bool) -> bool {
    let mut discovery = FrameDiscovery::default();
    let frames = discovery.frames(root, true, |_| false);
    visit_scoped_frames(frames, &mut discovery, |frame| {
        frame
            .shared_bindings()
            .iter()
            .any(|binding| retained(binding.id))
    })
}

pub(crate) fn has_expired_captures(frame: &Frame) -> bool {
    if !frame.may_retain_scoped_bindings() {
        return false;
    }
    if frame.has_expired_bindings() {
        return true;
    }
    let mut discovery = FrameDiscovery::default();
    let mut frames = Vec::new();
    frame
        .try_visit_scoped_locals(|value| {
            frames.extend(discovery.frames(Node::Value(value), true, |_| false));
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
    visit_scoped_frames(frames, &mut discovery, Frame::has_expired_bindings)
}

fn visit_scoped_frames(
    mut frames: Vec<Frame>,
    discovery: &mut FrameDiscovery,
    mut visit: impl FnMut(&Frame) -> bool,
) -> bool {
    let mut seen = HashSet::new();
    while let Some(frame) = frames.pop() {
        if !frame.may_retain_scoped_bindings() || !seen.insert(frame.capture_identity()) {
            continue;
        }
        if visit(&frame) {
            return true;
        }
        frame
            .try_visit_scoped_locals(|value| {
                frames.extend(discovery.frames(Node::Value(value), true, |_| false));
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap_or_else(|never| match never {});
    }
    false
}

// Restoration allocates cells before values. Propagate the derived cache over
// the completed graph so immutable backedges see every retained mutable cell.
pub(crate) fn refresh_scoped_captures(frames: Vec<Frame>) {
    let mut pending = frames;
    let mut seen = HashSet::new();
    let mut parents = std::collections::HashMap::new();
    let mut scoped = Vec::new();
    while let Some(frame) = pending.pop() {
        let key = frame.capture_identity();
        if !seen.insert(key) {
            continue;
        }
        if frame.may_retain_scoped_bindings() {
            scoped.push(key);
        }
        let _: Result<Vec<_>, std::convert::Infallible> =
            frame.try_map_locals(|symbol, _, value| {
                let children =
                    FrameDiscovery::default().frames(Node::Value(value), true, |_| false);
                for child in children {
                    parents
                        .entry(child.capture_identity())
                        .or_insert_with(Vec::new)
                        .push((frame.clone(), symbol));
                    pending.push(child);
                }
                Ok(())
            });
    }
    while let Some(child) = scoped.pop() {
        for (frame, symbol) in parents.remove(&child).unwrap_or_default() {
            if frame.mark_scoped_value(symbol) {
                scoped.push(frame.capture_identity());
            }
        }
    }
}

enum Children<'a> {
    Nodes(std::array::IntoIter<Node<'a>, 2>),
    One(Option<Node<'a>>),
    Two(std::array::IntoIter<&'a Value, 2>),
    Values(slice::Iter<'a, Value>),
    Projected(std::vec::IntoIter<&'a Value>),
    Fields(slice::Iter<'a, (String, Value)>),
    Deque(vec_deque::Iter<'a, Value>),
    List(ListIter<'a>),
    Pairs {
        values: slice::Iter<'a, (Value, Value)>,
        next: Option<&'a Value>,
    },
    Ordered {
        values: crate::value::ordered::Iter<'a>,
        next: Option<&'a Value>,
        comparator: Option<&'a CallTarget>,
    },
    Priority {
        values: crate::value::priority_queue::PriorityQueueIter<'a>,
        next: Option<&'a Value>,
        comparator: Option<&'a CallTarget>,
    },
    Messages(slice::Iter<'a, MessageValue>, Option<&'a Value>),
    Targets(slice::Iter<'a, CallTarget>),
}

impl<'a> Iterator for Children<'a> {
    type Item = Node<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        Some(match self {
            Self::Nodes(nodes) => return nodes.next(),
            Self::One(value) => return value.take(),
            Self::Two(values) => Node::Value(values.next()?),
            Self::Values(values) => Node::Value(values.next()?),
            Self::Projected(values) => Node::Value(values.next()?),
            Self::Fields(values) => Node::Value(&values.next()?.1),
            Self::Deque(values) => Node::Value(values.next()?),
            Self::List(values) => Node::Value(values.next()?),
            Self::Pairs { values, next } => {
                if let Some(value) = next.take() {
                    return Some(Node::Value(value));
                }
                let (key, value) = values.next()?;
                *next = Some(value);
                Node::Value(key)
            }
            Self::Ordered {
                values,
                next,
                comparator,
            } => {
                if let Some(target) = comparator.take() {
                    return Some(Node::Target(target));
                }
                if let Some(value) = next.take() {
                    return Some(Node::Value(value));
                }
                let (key, value) = values.next()?;
                *next = Some(value);
                Node::Value(key)
            }
            Self::Priority {
                values,
                next,
                comparator,
            } => {
                if let Some(target) = comparator.take() {
                    return Some(Node::Target(target));
                }
                if let Some(value) = next.take() {
                    return Some(Node::Value(value));
                }
                let (key, value) = values.next()?;
                *next = Some(value);
                Node::Value(key)
            }
            Self::Messages(values, protocol) => Node::Value(
                protocol
                    .take()
                    .or_else(|| values.next().map(|value| value.payload.as_ref()))?,
            ),
            Self::Targets(values) => Node::Target(values.next()?),
        })
    }
}

#[derive(Default)]
pub(crate) struct FrameDiscovery {
    values: HashSet<ValueIdentity>,
    nodes: HashSet<*const CallTarget>,
    tables: HashSet<*const Vec<CallTarget>>,
}

impl FrameDiscovery {
    pub(crate) fn frames(
        &mut self,
        root: Node<'_>,
        follow_scoped: bool,
        skip: impl FnMut(&ValueIdentity) -> bool,
    ) -> Vec<Frame> {
        self.discover(
            root,
            follow_scoped,
            skip,
            |_| false,
            |_, frame| frame.clone(),
        )
    }

    pub(crate) fn frames_filtered(
        &mut self,
        root: Node<'_>,
        follow_scoped: bool,
        skip: impl FnMut(&ValueIdentity) -> bool,
        skip_value: impl FnMut(&Value) -> bool,
    ) -> Vec<Frame> {
        self.discover(root, follow_scoped, skip, skip_value, |_, frame| {
            frame.clone()
        })
    }

    pub(crate) fn captures(&mut self, root: Node<'_>) -> Vec<(etas_hir::HirExprId, Frame)> {
        self.discover(
            root,
            false,
            |_| false,
            |_| false,
            |expr, frame| (expr, frame.clone()),
        )
    }

    fn discover<T>(
        &mut self,
        root: Node<'_>,
        follow_scoped: bool,
        mut skip: impl FnMut(&ValueIdentity) -> bool,
        mut skip_value: impl FnMut(&Value) -> bool,
        mut capture: impl FnMut(etas_hir::HirExprId, &Frame) -> T,
    ) -> Vec<T> {
        let mut output = Vec::new();
        let mut next = Some(root);
        let mut parents = Vec::new();
        loop {
            if let Some(node) = next.take() {
                let mut children = match node {
                    Node::Value(Value::ScopedHandler(handler)) => {
                        Children::One(follow_scoped.then_some(Node::Value(&handler.value)))
                    }
                    Node::Value(Value::Handler {
                        fact_expr,
                        captured: Some(frame),
                        ..
                    }) => {
                        output.push(capture(*fact_expr, frame));
                        Children::One(None)
                    }
                    Node::Target(CallTarget::Lambda { expr, captured }) => {
                        output.push(capture(*expr, captured));
                        Children::One(None)
                    }
                    Node::Target(CallTarget::Scoped(call)) => {
                        Children::One(follow_scoped.then_some(Node::Target(call.target_ref())))
                    }
                    Node::Target(CallTarget::BoundMethod {
                        target, receiver, ..
                    }) => {
                        Children::Nodes([Node::Target(target), Node::Value(receiver)].into_iter())
                    }
                    Node::Target(
                        CallTarget::Limited { target, .. } | CallTarget::Specialized { target, .. },
                    ) => Children::One(
                        target
                            .shared_identity()
                            .is_none_or(|key| self.nodes.insert(key))
                            .then_some(Node::Target(target)),
                    ),
                    Node::Target(CallTarget::Composed(targets)) => {
                        if targets
                            .shared_identity()
                            .is_some_and(|key| !self.tables.insert(key))
                        {
                            continue;
                        }
                        Children::Targets(targets.iter())
                    }
                    Node::Target(_) => Children::One(None),
                    Node::Value(value) => {
                        if skip_value(value)
                            || matches!(value, Value::Array(values) if values.plain_projected())
                        {
                            continue;
                        }
                        if let Some(key) = ValueIdentity::of(value)
                            && (skip(&key) || !self.values.insert(key))
                        {
                            continue;
                        }
                        value_children(value)
                    }
                };
                if let Some(child) = children.next() {
                    parents.push(children);
                    next = Some(child);
                    continue;
                }
            }
            loop {
                let Some(parent) = parents.last_mut() else {
                    return output;
                };
                if let Some(child) = parent.next() {
                    next = Some(child);
                    break;
                }
                parents.pop();
            }
        }
    }
}

fn value_children(value: &Value) -> Children<'_> {
    match value {
        Value::Existential(value) => Children::One(Some(Node::Value(&value.value))),
        Value::Callable(target) => Children::One(Some(Node::Target(target))),
        Value::Nominal { value, .. } | Value::Trust { value, .. } | Value::OptionSome(value) => {
            Children::One(Some(Node::Value(value)))
        }
        Value::Tuple(values) | Value::Variant { fields: values, .. } => {
            Children::Values(values.iter())
        }
        Value::Array(values) | Value::Stack(values) => match values.projected_roots() {
            Some(roots) => Children::Projected(roots.into_iter()),
            None => Children::Values(values.borrow().iter()),
        },
        Value::Slice(values) => Children::Values(values.borrow().iter()),
        Value::List(values) => Children::List(values.iter()),
        Value::Set(values) => Children::Values(values.borrow().iter()),
        Value::OrderedSet(values) => Children::Ordered {
            values: values.iter(),
            next: None,
            comparator: values.comparator(),
        },
        Value::OrderedMap(values) => Children::Ordered {
            values: values.iter(),
            next: None,
            comparator: values.comparator(),
        },
        Value::Map(values) => Children::Pairs {
            values: values.borrow().iter(),
            next: None,
        },
        Value::PriorityQueue(values) => Children::Priority {
            values: values.iter(),
            next: None,
            comparator: values.comparator(),
        },
        Value::Deque(values) | Value::Queue(values) => Children::Deque(values.borrow().iter()),
        Value::Record(values) => Children::Fields(values.borrow().iter()),
        Value::Range(value) => {
            Children::Two([value.start.as_ref(), value.end.as_ref()].into_iter())
        }
        Value::Message(value) => Children::One(Some(Node::Value(&value.payload))),
        Value::Conversation(value) => {
            Children::Messages(value.messages.iter(), value.protocol.as_deref())
        }
        Value::MemorySelection { predicate, .. } => {
            Children::One(predicate.as_deref().map(Node::Value))
        }
        _ => Children::One(None),
    }
}
