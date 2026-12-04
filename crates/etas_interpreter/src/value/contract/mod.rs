mod callable;
mod native;
pub(crate) mod runtime;
#[cfg(test)]
mod tests;
mod view;

use crate::plan::{
    IntrinsicDispatchTable,
    host_codecs::{Codec, NativeCollection, Sequence},
};
use etas_frontend::CheckedProject;
use etas_types::{PrimitiveType as P, TypeId};
pub(crate) use native::{money_payload, selection_query};
use std::collections::{HashMap, HashSet};
use view::{Identity, MapKind, Node, SequenceKind};
pub(crate) use view::{Target, Value};

pub(crate) trait Context {
    fn dispatch(&self) -> &IntrinsicDispatchTable;
    fn methods(&self) -> &crate::plan::MethodDispatchPlan;
    fn checked(&self) -> &CheckedProject;
    fn limits(&self) -> &etas_host::StorageLimits;
    fn callable(&self, value: Target<'_>, expected: TypeId) -> Result<(), String>;
    fn comparator(&self, value: Target<'_>, key: TypeId) -> Result<(), String>;
    fn native(&self, value: Value<'_>, expected: TypeId) -> Result<(), String>;
    fn existential_header(
        &self,
        header: &crate::value::ExistentialHeader,
    ) -> Result<crate::control::GenericBindings, String> {
        header.validate(self.dispatch().type_operands(), self.methods())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Seed<'a> {
    pub value: Value<'a>,
    pub ty: TypeId,
}
impl<'a> Seed<'a> {
    fn new(value: Value<'a>, ty: TypeId) -> Self {
        Self { value, ty }
    }
}
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key<'a>(Identity<'a>, TypeId, bool);
enum Task<'a> {
    Visit(Seed<'a>, bool),
    Complete(Key<'a>),
    Children(Box<dyn Iterator<Item = Seed<'a>> + 'a>),
}

pub(crate) fn validate<'a>(
    context: &'a impl Context,
    values: impl IntoIterator<Item = Seed<'a>>,
    bindings: &crate::control::GenericBindings,
) -> Result<(), String> {
    let dispatch = context.dispatch();
    let codecs = dispatch.host_codecs();
    let operands = dispatch.type_operands();
    let contracts = &codecs.contracts;
    let mut substitution = operands.instantiate(bindings);
    let mut records = HashMap::<TypeId, HashMap<&str, TypeId>>::new();
    let mut completed = HashSet::new();
    let mut active = HashSet::new();
    let mut pending = values
        .into_iter()
        .map(|seed| Task::Visit(seed, false))
        .collect::<Vec<_>>();
    while let Some(task) = pending.pop() {
        let (value, expected, enum_payload) = match task {
            Task::Complete(key) => {
                active.remove(&key);
                completed.insert(key);
                continue;
            }
            Task::Children(mut values) => {
                if let Some(seed) = values.next() {
                    pending.push(Task::Children(values));
                    pending.push(Task::Visit(seed, false));
                }
                continue;
            }
            Task::Visit(seed, flag) => {
                let expected = substitution
                    .substitute(seed.ty)
                    .and_then(|ty| {
                        if operands.closed_value(ty) {
                            Ok(ty)
                        } else {
                            Err(format!("unresolved generic value type at {ty:?}"))
                        }
                    })
                    .map_err(|error| {
                        format!(
                            "input type `{}` is not materialized: {error}",
                            etas_types::ty::display_type(&context.checked().type_store, seed.ty)
                        )
                    })?;
                (seed.value, expected, flag)
            }
        };
        let mut expected = expected;
        let mut refinements = HashSet::new();
        while let Some(Codec::Refined(base)) = codecs.code.get(expected.0 as usize) {
            if !refinements.insert(expected) {
                return Err("cyclic checked refinement type".into());
            }
            expected = TypeId(*base);
        }
        let layout = codecs
            .code
            .get(expected.0 as usize)
            .ok_or("input type has no checked runtime layout")?;
        if let Some(comparator) = value.comparator()? {
            let key = match contracts.collection(expected) {
                Some(NativeCollection::Entries { key, .. })
                | Some(NativeCollection::Sequence {
                    role: etas_std::RuntimeTypeRole::OrderedSet,
                    element: key,
                }) => key,
                _ => return Err("comparator has no checked collection identity".into()),
            };
            context.comparator(comparator, key)?;
        }
        if let Some(identity) = value.identity() {
            let key = Key(identity, expected, enum_payload);
            if completed.contains(&key) {
                continue;
            }
            if !active.insert(key.clone()) {
                return Err("cyclic runtime value representation".into());
            }
            pending.push(Task::Complete(key));
        }
        match (layout, value.node()) {
            (Codec::Primitive(P::Unit), Node::Unit)
            | (Codec::Primitive(P::Bool), Node::Bool)
            | (Codec::Primitive(P::String), Node::String(_))
            | (Codec::Primitive(P::Bytes), Node::Bytes) => {}
            (Codec::Primitive(P::Char), Node::String(text))
                if text.chunks().flat_map(str::chars).take(2).count() == 1 => {}
            (Codec::Primitive(primitive), Node::Number(number))
                if *primitive == number.primitive() => {}
            (_, Node::Nominal(actual, inner))
                if actual == expected && contracts.money == Some(expected) =>
            {
                money_payload(inner)?;
            }
            (_, Node::Nominal(actual, inner)) if actual == expected => {
                if matches!(layout, Codec::Enum(..)) {
                    pending.push(Task::Visit(Seed::new(inner, expected), true));
                } else {
                    let representation = match layout {
                        Codec::Nominal(_, slot) => *slot,
                        Codec::SourceMap(index) => codecs.source_map(*index).representation,
                        _ => return Err("nominal input has no checked representation".into()),
                    };
                    if representation >= codecs.type_count {
                        return Err(
                            "nominal input has no materialized checked representation".into()
                        );
                    }
                    pending.push(Task::Visit(Seed::new(inner, TypeId(representation)), false));
                }
            }
            (_, Node::Trust(etas_types::TrustWrapper::Trusted, literal))
                if contracts.trusted_evidence == Some(expected)
                    && matches!(literal.node(), Node::String(_)) => {}
            (Codec::Trust(wrapper, inner), Node::Trust(actual, value)) if wrapper == &actual => {
                pending.push(Task::Visit(Seed::new(value, TypeId(*inner)), false))
            }
            (Codec::Option(_), Node::None) => {}
            (Codec::Option(inner), Node::Some(value)) => {
                pending.push(Task::Visit(Seed::new(value, TypeId(*inner)), false))
            }
            (
                Codec::Sequence(Sequence::Array, inner),
                Node::Sequence(SequenceKind::Array, _, values),
            )
            | (
                Codec::Sequence(Sequence::List, inner),
                Node::Sequence(SequenceKind::List, _, values),
            )
            | (
                Codec::Sequence(Sequence::Slice, inner),
                Node::Sequence(SequenceKind::Slice, _, values),
            )
            | (
                Codec::Sequence(Sequence::Set, inner),
                Node::Sequence(SequenceKind::Set, _, values),
            ) => {
                let inner = TypeId(*inner);
                pending.push(Task::Children(Box::new(
                    values.map(move |value| Seed::new(value, inner)),
                )));
            }
            (Codec::Tuple(types), Node::Sequence(SequenceKind::Tuple, len, values))
                if types.len() == len =>
            {
                pending.push(Task::Children(Box::new(
                    values
                        .zip(codecs.elements(types))
                        .map(|(value, &slot)| Seed::new(value, TypeId(slot))),
                )));
            }
            (Codec::Record(record), Node::Record(len, fields)) if record.len() == len => {
                let types = records.entry(expected).or_insert_with(|| {
                    codecs
                        .fields(record)
                        .map(|(name, slot)| (name, TypeId(slot)))
                        .collect()
                });
                if types.len() != len {
                    return Err("checked record has duplicate field names".into());
                }
                let mut names = HashSet::new();
                let mut children = Vec::with_capacity(len);
                for (name, value) in fields {
                    if !names.insert(name) {
                        return Err("input record has duplicate fields".into());
                    }
                    let ty = *types.get(name).ok_or("input record has an unknown field")?;
                    children.push(Seed::new(value, ty));
                }
                pending.push(Task::Children(Box::new(children.into_iter())));
            }
            (Codec::Map(key, value), Node::Map(MapKind::Map, entries)) => {
                let (key, value) = (TypeId(*key), TypeId(*value));
                pending.push(Task::Children(Box::new(
                    entries.flat_map(move |(a, b)| [Seed::new(a, key), Seed::new(b, value)]),
                )));
            }
            (Codec::Range(index), Node::Range(a, b)) => {
                pending.push(Task::Visit(Seed::new(a, TypeId(*index)), false));
                pending.push(Task::Visit(Seed::new(b, TypeId(*index)), false));
            }
            (Codec::Result(ok, err), Node::Variant(name, 1, mut fields))
                if name == "Ok" || name == "Err" =>
            {
                let value = fields.next().ok_or("result input has no payload")?;
                pending.push(Task::Visit(
                    Seed::new(value, TypeId(if name == "Ok" { *ok } else { *err })),
                    false,
                ));
            }
            (Codec::Enum(_, variants), Node::Variant(name, len, fields)) if enum_payload => {
                let types = codecs.variant(variants, name).ok_or_else(|| {
                    format!("input variant has no checked constructor layout: {name}")
                })?;
                if len != types.len() {
                    return Err(
                        "input variant payload arity differs from its checked constructor".into(),
                    );
                }
                pending.push(Task::Children(Box::new(
                    fields
                        .zip(types)
                        .map(|(value, &slot)| Seed::new(value, TypeId(slot))),
                )));
            }
            (_, Node::Variant("IndexError", 1, mut fields))
                if contracts.legacy_index_error == Some(expected) =>
            {
                if !matches!(fields.next().unwrap().node(), Node::String(_)) {
                    return Err("IndexError requires its runtime message payload".into());
                }
            }
            (_, Node::Sequence(SequenceKind::Native(role), _, values)) => {
                let Some(NativeCollection::Sequence {
                    role: actual,
                    element,
                }) = contracts.collection(expected)
                else {
                    return Err("native sequence has no checked element layout".into());
                };
                if role != actual {
                    return Err("native sequence has a different checked role".into());
                }
                pending.push(Task::Children(Box::new(
                    values.map(move |value| Seed::new(value, element)),
                )));
            }
            (_, Node::Map(MapKind::Native(role), values)) => {
                let Some(NativeCollection::Entries {
                    role: actual,
                    key,
                    value,
                }) = contracts.collection(expected)
                else {
                    return Err("native map has no checked entry layout".into());
                };
                if role != actual {
                    return Err("native map has a different checked role".into());
                }
                pending.push(Task::Children(Box::new(
                    values.flat_map(move |(a, b)| [Seed::new(a, key), Seed::new(b, value)]),
                )));
            }
            // Legacy Console errors carry an opaque host variant.
            (_, Node::Variant(..)) if contracts.console_error == Some(expected) => {
                console_error_payload(value)?;
            }
            (_, Node::Native) => native::validate(context, value, expected, &mut pending)?,
            _ => {
                return Err(format!(
                    "runtime input does not match checked type {}",
                    etas_types::ty::display_type(&context.checked().type_store, expected)
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn console_error_payload(value: Value<'_>) -> Result<(), String> {
    if let Node::Variant(name, len, mut fields) = value.node() {
        match (name, len) {
            ("PermissionDenied", 0) => return Ok(()),
            ("Host", 1) if matches!(fields.next().unwrap().node(), Node::String(_)) => {
                return Ok(());
            }
            _ => {}
        }
    }
    Err("console error has a different runtime constructor".into())
}
