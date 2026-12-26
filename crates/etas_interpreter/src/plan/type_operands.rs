//! Runtime dictionaries for already checked generic applications. A family
//! groups instances of one constructor (including its static labels and arity).
//! Execution only needs an operand vector and the resulting local type ID.
use crate::control::GenericBindings;
use etas_types::{EffectArgRef, EffectRowRef, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

mod bindings;
mod bounds;
pub(crate) use bounds::BoundProof;
mod lower;
mod pages;
pub(crate) use bindings::RequestBindings;

const ATOM: u32 = u32::MAX;
const PARAMETER: u32 = ATOM - 1;
const EMPTY_FIXED: u16 = 1;
const CLOSED: u16 = 2;
const BINDER: u16 = 4;
const NAMED: u16 = 8;
const ATOMIC: u16 = 16;
const SCHEDULER: u16 = 32;
const CLOSED_VALUE: u16 = 64;
const EXISTENTIAL: u16 = 128;
const NOMINAL: u16 = 256;
const ENUM: u16 = 512;
const PROMPT: u16 = 1024;
const VARIABLE: u16 = 2048;
const INTEGER_LITERAL: u16 = 4096;

/// Value ABI constructors. Static labels live once per constructor family;
/// a value's concrete operands remain in the existing packed operand pages.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ValueKind {
    Other,
    Array,
    List,
    Set,
    Slice,
    Record,
    Map,
    Store,
    Range,
    Schema,
    Message,
    MemorySelection,
    MemoryRegion,
    ResourceMemoryRegion,
    ResourceExternal,
    ResourceOther,
    Function,
    Handler,
    Task,
    Continuation,
    Tuple,
    Option,
    Result,
    Applied,
    Trust(etas_types::TrustWrapper),
    Refined,
}
// The row count and executable view belong to the whole constructor family.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Shape {
    Other,
    Function,
    Handler,
    Continuation,
    SourceContinuation,
    Tuple,
    Option,
    SourceOption,
    Result,
    SourceResult,
    Task,
    SourceTask,
}

#[derive(Debug, Serialize, Deserialize)]
struct Family {
    rows: u8,
    shape: Shape,
    kind: ValueKind,
    constructor: Option<TypeId>,
    label: Option<Box<str>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Node {
    family: u32,
    start: u32,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub(crate) struct TypeOperands {
    pub(crate) source_values: bool,
    pub(crate) execution: etas_types::facts::symbols::KnownExecutionTypes,
    pages: pages::OperandPages,
    family_offsets: Vec<u32>,
    families: Vec<Family>,
    instances: Vec<TypeId>,
    flags: Vec<u16>,
    exact_atom_aliases: Vec<(TypeId, TypeId)>,
    freezable_types: Vec<u64>,
    scoped_handles: Vec<u64>,
    names: HashMap<TypeId, String>,
    parameter_owners: HashMap<TypeId, etas_code::descriptor::GenericOwner>,
    rows: Vec<EffectRowRef>,
    effect_classes: HashMap<etas_types::EffectRef, u32>,
    row_order: Vec<u32>,
}

impl TypeOperands {
    pub(crate) fn effect_rows(&self) -> impl Iterator<Item = &EffectRowRef> {
        self.rows.iter()
    }
    pub(crate) fn same_type(&self, left: TypeId, right: TypeId) -> bool {
        if left == right {
            return true;
        }
        match (self.pages.get(left), self.pages.get(right)) {
            (Some((a, ax)), Some((b, bx))) if a < PARAMETER && b < PARAMETER => a == b && ax == bx,
            (Some((a, _)), Some((b, _))) if a == b && a >= PARAMETER => {
                let canonical = |id| {
                    self.exact_atom_aliases
                        .binary_search_by_key(&id, |(alias, _)| *alias)
                        .map_or(id, |index| self.exact_atom_aliases[index].1)
                };
                canonical(left) == canonical(right)
            }
            _ => false,
        }
    }

    pub(crate) fn kind(&self, ty: TypeId) -> Option<ValueKind> {
        let (family, _) = self.pages.get(ty)?;
        self.families.get(family as usize).map(|family| family.kind)
    }

    pub(crate) fn applied(&self, ty: TypeId) -> Option<(TypeId, &[u32])> {
        let (family, operands, _) = self.parts(ty)?;
        Some((self.families.get(family as usize)?.constructor?, operands))
    }

    pub(crate) fn single(&self, ty: TypeId, kind: ValueKind) -> Option<TypeId> {
        let (family, operands, _) = self.parts(ty)?;
        (self.families.get(family as usize)?.kind == kind)
            .then_some(operands)
            .and_then(|operands| match operands {
                [value] => Some(TypeId(*value)),
                _ => None,
            })
    }

    pub(crate) fn pair(&self, ty: TypeId, kind: ValueKind) -> Option<(TypeId, TypeId)> {
        let (family, operands, _) = self.parts(ty)?;
        (self.families.get(family as usize)?.kind == kind)
            .then_some(operands)
            .and_then(|operands| match operands {
                [a, b] => Some((TypeId(*a), TypeId(*b))),
                _ => None,
            })
    }

    fn flag(&self, ty: TypeId, flag: u16) -> bool {
        self.flags
            .get(ty.0 as usize)
            .is_some_and(|flags| flags & flag != 0)
    }

    pub(crate) fn is_nominal(&self, ty: TypeId) -> bool {
        self.flag(ty, NOMINAL)
    }
    pub(crate) fn is_enum(&self, ty: TypeId) -> bool {
        self.flag(ty, ENUM)
    }
    pub(crate) fn is_prompt(&self, ty: TypeId) -> bool {
        self.flag(ty, PROMPT)
    }
    pub(crate) fn is_variable(&self, ty: TypeId) -> bool {
        self.flag(ty, VARIABLE)
    }
    pub(crate) fn is_named(&self, ty: TypeId) -> bool {
        self.flag(ty, NAMED)
    }
    pub(crate) fn is_integer_literal(&self, ty: TypeId) -> bool {
        self.flag(ty, INTEGER_LITERAL)
    }
    pub(crate) fn nominal_name(&self, ty: TypeId) -> Option<&str> {
        self.is_nominal(ty)
            .then(|| self.names.get(&ty).map(String::as_str))
            .flatten()
    }
    pub(crate) fn parameter_owner(
        &self,
        ty: TypeId,
    ) -> Option<&etas_code::descriptor::GenericOwner> {
        self.parameter_owners.get(&ty)
    }
    pub(crate) fn name(&self, ty: TypeId) -> Option<&str> {
        self.names.get(&ty).map(String::as_str)
    }
    pub(crate) fn resource_name(&self, ty: TypeId) -> Option<&str> {
        let (family, _) = self.pages.get(ty)?;
        self.families.get(family as usize)?.label.as_deref()
    }

    pub(crate) fn source_memory_region(&self, ty: TypeId) -> Option<TypeId> {
        let (constructor, args) = self.applied(ty)?;
        match args {
            [schema] if self.nominal_name(constructor) == Some("std.memory.MemoryRegion") => {
                Some(TypeId(*schema))
            }
            _ => None,
        }
    }

    pub(crate) fn source_memory_store(&self, ty: TypeId) -> Option<(TypeId, TypeId)> {
        let (constructor, args) = self.applied(ty)?;
        match args {
            [key, value] if self.nominal_name(constructor) == Some("std.memory.Store") => {
                Some((TypeId(*key), TypeId(*value)))
            }
            _ => None,
        }
    }

    pub(crate) fn memory_region_schema(&self, ty: TypeId) -> Option<TypeId> {
        self.source_memory_region(ty)
            .or_else(|| self.single(ty, ValueKind::MemoryRegion))
            .or_else(|| self.single(ty, ValueKind::ResourceMemoryRegion))
    }
    pub(crate) fn freezable(&self, ty: TypeId) -> bool {
        self.freezable_types
            .get(ty.0 as usize / 64)
            .is_some_and(|bits| bits & (1 << (ty.0 % 64)) != 0)
    }
    pub(crate) fn same_function_abi(&self, left: TypeId, right: TypeId) -> bool {
        left == right
            || match (self.shaped(left), self.shaped(right)) {
                (Some((Shape::Function, a, rows_a)), Some((Shape::Function, b, rows_b))) => {
                    a == b && rows_a == rows_b
                }
                _ => false,
            }
    }
    fn same_effect(&self, left: &etas_types::EffectRef, right: &etas_types::EffectRef) -> bool {
        left == right
            || self
                .effect_classes
                .get(left)
                .zip(self.effect_classes.get(right))
                .is_some_and(|(a, b)| a == b)
    }
    fn parts(&self, id: TypeId) -> Option<(u32, &[u32], &[u32])> {
        let (family, edges) = self.pages.get(id)?;
        let row_count = self.families.get(family as usize)?.rows;
        let (types, rows) = edges.split_at(edges.len().checked_sub(row_count as usize)?);
        Some((family, types, rows))
    }

    fn lookup(&self, family: u32, types: &[u32], rows: &[u32]) -> Option<TypeId> {
        let range = self
            .family_offsets
            .get(family as usize..=family as usize + 1)?;
        let instances = self.instances.get(range[0] as usize..range[1] as usize)?;
        let cmp = |id: &TypeId| self.parts(*id).map(|(_, t, r)| (t, r).cmp(&(types, rows)));
        let i = instances.partition_point(|id| cmp(id) == Some(std::cmp::Ordering::Less));
        instances
            .get(i)
            .copied()
            .filter(|id| cmp(id) == Some(std::cmp::Ordering::Equal))
    }

    pub(crate) fn same_intrinsic_abi(&self, left: TypeId, right: TypeId) -> bool {
        if left == right {
            return true;
        }
        let function = |id| {
            let (shape, types, rows) = self.shaped(id)?;
            (shape == Shape::Function).then_some((types, rows))
        };
        let (Some((args, effects)), Some((other_args, other_effects))) =
            (function(left), function(right))
        else {
            return false;
        };
        // Both None and an explicit empty effect row describe a pure callable ABI.
        let pure = |rows: &[u32]| {
            rows.first().is_none_or(|id| {
                let row = &self.rows[*id as usize];
                row.effects.is_empty() && row.tail.is_none()
            })
        };
        args == other_args && (effects == other_effects || (pure(effects) && pure(other_effects)))
    }

    fn shaped(&self, id: TypeId) -> Option<(Shape, &[u32], &[u32])> {
        let (family, types, rows) = self.parts(id)?;
        Some((self.families[family as usize].shape, types, rows))
    }

    pub(crate) fn option(&self, id: TypeId) -> Option<(TypeId, bool)> {
        match self.shaped(id)? {
            (Shape::Option, [inner], _) => Some((TypeId(*inner), false)),
            (Shape::SourceOption, [inner], _) => Some((TypeId(*inner), true)),
            _ => None,
        }
    }

    pub(crate) fn result(&self, id: TypeId) -> Option<(TypeId, TypeId, bool)> {
        match self.shaped(id)? {
            (Shape::Result, [ok, error], _) => Some((TypeId(*ok), TypeId(*error), false)),
            (Shape::SourceResult, [ok, error], _) => Some((TypeId(*ok), TypeId(*error), true)),
            _ => None,
        }
    }

    pub(crate) fn tuple(&self, id: TypeId) -> Option<&[u32]> {
        let (shape, fields, _) = self.shaped(id)?;
        (shape == Shape::Tuple).then_some(fields)
    }

    pub(crate) fn is_handler(&self, id: TypeId) -> bool {
        matches!(self.shaped(id), Some((Shape::Handler, ..)))
    }

    pub(crate) fn is_existential(&self, id: TypeId) -> bool {
        self.flags
            .get(id.0 as usize)
            .is_some_and(|flags| flags & EXISTENTIAL != 0)
    }

    pub(crate) fn builtin_scheduler(&self, id: TypeId) -> bool {
        self.flags
            .get(id.0 as usize)
            .is_some_and(|flags| flags & SCHEDULER != 0)
    }

    pub(crate) fn is_scoped_handle(&self, id: TypeId) -> bool {
        self.scoped_handles
            .get(id.0 as usize / 64)
            .is_some_and(|word| word & (1 << (id.0 % 64)) != 0)
    }

    pub(crate) fn continuation(&self, id: TypeId) -> Option<(TypeId, bool)> {
        match self.shaped(id)? {
            (Shape::Continuation, [output, ..], _) => Some((TypeId(*output), false)),
            (Shape::SourceContinuation, [output], _) => Some((TypeId(*output), true)),
            _ => None,
        }
    }

    pub(crate) fn source_task(&self, id: TypeId) -> bool {
        matches!(self.shaped(id), Some((Shape::SourceTask, ..)))
    }

    pub(crate) fn zero_argument_flow(&self, id: TypeId) -> bool {
        matches!(self.shaped(id), Some((Shape::Function, [_], _)))
    }

    pub(crate) fn function(&self, id: TypeId) -> Option<etas_types::FlowType> {
        let (Shape::Function, types, rows) = self.shaped(id)? else {
            return None;
        };
        let (&output, input) = types.split_last()?;
        Some(etas_types::FlowType {
            input: input.iter().copied().map(TypeId).collect(),
            output: TypeId(output),
            effects: rows.first().map(|row| self.rows[*row as usize].clone()),
        })
    }

    pub(crate) fn task(&self, id: TypeId) -> Option<etas_types::source_execution::TaskView<'_>> {
        let (output, row) = match self.shaped(id)? {
            (Shape::Task, [output], [row]) => (*output, *row),
            (Shape::SourceTask, [output, handler], _) => {
                let (Shape::Handler, _, [handled, ..]) = self.shaped(TypeId(*handler))? else {
                    return None;
                };
                (*output, *handled)
            }
            _ => return None,
        };
        Some(etas_types::source_execution::TaskView {
            output: TypeId(output),
            effects: self.rows.get(row as usize)?,
        })
    }

    pub(crate) fn contains(&self, id: TypeId) -> bool {
        (id.0 as usize) < self.flags.len()
    }
    pub(crate) fn is_parameter(&self, id: TypeId) -> bool {
        self.flags
            .get(id.0 as usize)
            .is_some_and(|v| v & BINDER != 0)
    }
    pub(crate) fn closed(&self, id: TypeId) -> bool {
        self.flags
            .get(id.0 as usize)
            .is_some_and(|v| v & CLOSED != 0)
    }

    pub(crate) fn closed_value(&self, id: TypeId) -> bool {
        self.flags
            .get(id.0 as usize)
            .is_some_and(|v| v & CLOSED_VALUE != 0)
    }

    pub(crate) fn closed_row(&self, row: &EffectRowRef) -> bool {
        row.tail.is_none() && row_types(row).all(|ty| self.closed(ty))
    }

    pub(crate) fn fixed(&self, id: TypeId, bindings: &GenericBindings) -> Option<TypeId> {
        let flags = *self.flags.get(id.0 as usize)?;
        if bindings.is_empty() && flags & EMPTY_FIXED != 0 {
            return Some(id);
        }
        // A closed operand has no named, variable, or row parameters. Only
        // explicit substitutions keyed by a non-parameter type can alter it.
        if self.closed(id)
            && bindings.parameters.keys().all(|key| {
                self.flags
                    .get(key.0 as usize)
                    .is_some_and(|bits| bits & NAMED != 0)
            })
        {
            return Some(id);
        }
        let target = bindings.parameters.get(&id).copied();
        match flags & (ATOMIC | NAMED) {
            ATOMIC if target.is_none_or(|target| target == id) => Some(id),
            NAMED => {
                let actual = target
                    .or_else(|| {
                        self.names
                            .get(&id)
                            .and_then(|name| bindings.types.get(name).copied())
                    })
                    .unwrap_or(id);
                self.contains(actual).then_some(actual)
            }
            _ => None,
        }
    }

    pub(crate) fn instantiate<'a>(&'a self, bindings: &'a GenericBindings) -> Instantiation<'a> {
        Instantiation {
            table: self,
            bindings,
            resolved: HashMap::new(),
        }
    }
}

pub(crate) struct Instantiation<'a> {
    table: &'a TypeOperands,
    bindings: &'a GenericBindings,
    resolved: HashMap<TypeId, TypeId>,
}

impl Instantiation<'_> {
    fn ready(&self, ty: TypeId) -> Option<TypeId> {
        self.resolved
            .get(&ty)
            .copied()
            .or_else(|| self.table.fixed(ty, self.bindings))
    }

    pub(crate) fn substitute(&mut self, ty: TypeId) -> Result<TypeId, String> {
        if let Some(result) = self.ready(ty) {
            return Ok(result);
        }
        let mut work = vec![(ty, false)];
        let mut active = HashSet::new();
        while let Some((id, finish)) = work.pop() {
            if self.ready(id).is_some() {
                continue;
            }
            let flags = self
                .table
                .flags
                .get(id.0 as usize)
                .ok_or_else(|| format!("missing runtime type operand {id:?}"))?;
            if !finish {
                if !active.insert(id) {
                    return Err(format!("cyclic generic type operand {id:?}"));
                }
                work.push((id, true));
            }
            if let Some(&other) = self.bindings.parameters.get(&id).filter(|t| **t != id) {
                if flags & NAMED != 0 && !self.table.contains(other) {
                    return Err(format!("missing generic type argument {other:?}"));
                }
                if finish {
                    self.resolved
                        .insert(id, self.ready(other).expect("evaluated replacement"));
                } else {
                    work.push((other, false));
                    continue;
                }
            } else {
                if flags & NAMED != 0 {
                    return Err(format!("missing generic type argument for {id:?}"));
                }
                let (family, types, rows) = self
                    .table
                    .parts(id)
                    .ok_or_else(|| format!("missing constructor operands for {id:?}"))?;
                if !finish {
                    work.extend(types.iter().map(|&child| (TypeId(child), false)));
                    for &row in rows {
                        work.extend(
                            row_types(&self.table.rows[row as usize]).map(|child| (child, false)),
                        );
                    }
                    continue;
                }
                let args: Vec<_> = types
                    .iter()
                    .map(|&v| self.ready(TypeId(v)).expect("evaluated type operand").0)
                    .collect();
                let row_ids = rows
                    .iter()
                    .map(|&row| self.instance_row(id, row))
                    .collect::<Result<Vec<_>, _>>()?;
                let result = if args == types && row_ids == rows {
                    id
                } else {
                    self.table.lookup(family, &args, &row_ids).ok_or_else(|| {
                        format!("generic type {id:?} has no linked instance for operands {args:?}, rows {row_ids:?}")
                    })?
                };
                self.resolved.insert(id, result);
            }
            active.remove(&id);
        }
        Ok(self.resolved[&ty])
    }

    fn instance_row(&self, ty: TypeId, id: u32) -> Result<u32, String> {
        let original = &self.table.rows[id as usize];
        let specialized = bind_row(original, self.bindings, self.table, |child| {
            Ok(self.ready(child).expect("evaluated effect operand"))
        })?;
        if &specialized == original {
            return Ok(id);
        }
        let index = self
            .table
            .row_order
            .binary_search_by(|n| self.table.rows[*n as usize].cmp(&specialized))
            .map_err(|_| {
                format!("generic type {ty:?} has no linked instance for effect row {specialized:?}")
            })?;
        Ok(self.table.row_order[index])
    }

    pub(crate) fn flow(
        &mut self,
        template: &etas_types::FlowType,
    ) -> Result<etas_types::FlowType, String> {
        Ok(etas_types::FlowType {
            input: template
                .input
                .iter()
                .map(|ty| self.substitute(*ty))
                .collect::<Result<_, _>>()?,
            output: self.substitute(template.output)?,
            effects: template
                .effects
                .as_ref()
                .map(|row| self.substitute_effect_row(row))
                .transpose()?,
        })
    }

    pub(crate) fn substitute_effect_row(
        &mut self,
        row: &EffectRowRef,
    ) -> Result<EffectRowRef, String> {
        bind_row(row, self.bindings, self.table, |ty| self.substitute(ty))
    }
}

fn row_types(row: &EffectRowRef) -> impl Iterator<Item = TypeId> + '_ {
    row.effects
        .iter()
        .flat_map(|member| &member.args)
        .filter_map(|arg| match arg {
            EffectArgRef::Type(ty) => Some(*ty),
            _ => None,
        })
}

fn bind_row(
    row: &EffectRowRef,
    bindings: &GenericBindings,
    table: &TypeOperands,
    mut substitute: impl FnMut(TypeId) -> Result<TypeId, String>,
) -> Result<EffectRowRef, String> {
    let mut result = row.clone();
    for member in &mut result.effects {
        for arg in &mut member.args {
            if let EffectArgRef::Type(ty) = arg {
                *ty = substitute(*ty)?;
            }
        }
    }
    if let Some(actual) = row.tail.as_ref().and_then(|name| bindings.rows.get(name)) {
        // The row argument already belongs to the caller's binder namespace.
        for ty in row_types(actual) {
            if !table.contains(ty) {
                return Err(format!("missing effect argument type {ty:?}"));
            }
        }
        result.tail = actual.tail.clone();
        let mut seen: HashSet<_> = result.effects.iter().collect();
        let additional = actual
            .effects
            .iter()
            .filter(|member| seen.insert(member))
            .cloned()
            .collect::<Vec<_>>();
        result.effects.extend(additional);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use etas_types::{EffectRef, FlowType, NamedTypeRef, PrimitiveType, Type, TypeInterner};

    #[test]
    fn installed_dictionary_instantiates_nested_arguments_and_caller_effect_rows() {
        let mut types = TypeInterner::new();
        let int = types.primitive(PrimitiveType::I32);
        let param = types.intern(Type::Named(NamedTypeRef {
            name: "T".into(),
            source_parameter: None,
        }));
        let outer = types.intern(Type::Named(NamedTypeRef {
            name: "U".into(),
            source_parameter: None,
        }));
        let array = types.intern(Type::Array(param));
        let concrete = types.intern(Type::Array(int));
        let effect = |ty| EffectRef {
            name: "E".into(),
            args: vec![EffectArgRef::Type(ty)],
        };
        let flow = |arg, out, row| {
            Type::Function(FlowType {
                input: vec![arg],
                output: out,
                effects: Some(row),
            })
        };
        let signature = types.intern(flow(
            array,
            param,
            EffectRowRef {
                effects: vec![effect(param)],
                tail: Some("E".into()),
            },
        ));
        let result = types.intern(flow(
            concrete,
            int,
            EffectRowRef {
                effects: vec![effect(int), effect(outer)],
                tail: None,
            },
        ));
        let table = TypeOperands::lower(types.store(), &Default::default(), false, |t| t == param);
        let wire = bincode::serde::encode_to_vec(table, bincode::config::standard()).unwrap();
        drop(types);
        let (table, _): (TypeOperands, _) =
            bincode::serde::decode_from_slice(&wire, bincode::config::standard()).unwrap();
        let mut env = GenericBindings::default();
        env.types.insert("U".into(), int);
        env.parameters.insert(param, int);
        env.rows.insert(
            "E".into(),
            EffectRowRef {
                effects: vec![effect(int), effect(outer)],
                tail: None,
            },
        );
        let mut instance = table.instantiate(&env);
        assert_eq!(instance.substitute(signature), Ok(result));
        assert_eq!(instance.substitute(array), Ok(concrete));
        env.parameters.insert(param, outer);
        assert_eq!(table.instantiate(&env).substitute(param), Ok(outer));
    }
}
