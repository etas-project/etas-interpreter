//! Closed array initializers are immutable data. Lower homogeneous leaves into
//! contiguous columns and share the shape of repeated records and nested arrays.
use std::collections::{BTreeMap, HashSet};

use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirFieldInit, HirItem, HirLiteral, ResolveResult};
use etas_types::{TypeId, numeric::NumericValue};
use serde::{Deserialize, Serialize};

use super::types::PreparedLayouts;
use crate::value::{ArrayValue, InterpValue, RecordValue, SharedValue};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct ConstantTables(BTreeMap<HirExprId, Column>);

#[derive(Debug, Serialize, Deserialize)]
enum Column {
    Empty,
    Numbers(Numbers),
    Bools {
        len: u32,
        bits: Vec<u8>,
    },
    Arrays {
        offsets: Vec<u32>,
        elements: Box<Column>,
    },
    Records {
        nominal: Option<TypeId>,
        fields: Vec<(String, Column)>,
    },
}

macro_rules! numeric_columns {
    ($($tag:ident($ty:ty)),+ $(,)?) => {
        #[derive(Debug, Serialize, Deserialize)]
        enum Numbers { $($tag(Vec<$ty>)),+ }

        impl Numbers {
            fn collect(values: &[HirExprId], project: &CheckedProject, layouts: &PreparedLayouts) -> Option<Self> {
                let number = |id: &HirExprId| layouts.numeric_literals.get(id).copied().or_else(|| {
                    // Cached execution layouts omit the operands already folded into constant data.
                    let HirExpr::Literal(literal) = project.hir.exprs.get(*id)? else { return None };
                    etas_frontend::kernels::numeric_literal(*id, literal, &project.types, &project.type_store)
                }).map(|(_, n)| n);
                match number(values.first()?)? {
                    $(NumericValue::$tag(_) => values.iter().map(|id| match number(id)? {
                        NumericValue::$tag(n) => Some(n), _ => None,
                    }).collect::<Option<Vec<_>>>().map(Self::$tag)),+
                }
            }

            fn len(&self) -> usize {
                match self { $(Self::$tag(values) => values.len()),+ }
            }
            fn at(&self, i: usize) -> NumericValue {
                match self { $(Self::$tag(values) => NumericValue::$tag(values[i])),+ }
            }
        }
    };
}
numeric_columns!(
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    I128(i128),
    ISize(i64),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    U128(u128),
    USize(u64),
    F32(u32),
    F64(u64)
);

impl ConstantTables {
    pub(super) fn lower(
        project: &CheckedProject,
        layouts: &PreparedLayouts,
    ) -> (Self, HashSet<HirExprId>) {
        let mut tables = BTreeMap::new();
        let mut lowered = HashSet::new();
        for (_, item) in project.hir.items.iter() {
            let HirItem::TopLevelLet(decl) = item else {
                continue;
            };
            let Some(root) = decl.value else { continue };
            let Some(HirExpr::Array { elems, .. }) = project.hir.exprs.get(root) else {
                continue;
            };
            // Below this size column descriptors can cost more than the literal.
            if elems.len() < 16 {
                continue;
            }
            let mut ids = Vec::new();
            if let Some(table) = Column::lower(&[root], project, layouts, &mut ids) {
                tables.insert(root, table);
                lowered.extend(ids);
            }
        }
        (Self(tables), lowered)
    }

    pub(crate) fn contains(&self, root: HirExprId) -> bool {
        self.0.contains_key(&root)
    }

    pub(super) fn deserialize_image<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Self, D::Error> {
        if super::pipeline::legacy_layout() {
            return Ok(Self::default());
        }
        let tables = Self::deserialize(d)?;
        if !tables.0.values().all(|root| root.valid_rows(1)) {
            return Err(serde::de::Error::custom("invalid constant table layout"));
        }
        Ok(tables)
    }

    pub(crate) fn get(&self, root: HirExprId) -> Option<InterpValue> {
        self.0.get(&root).map(|column| column.at(0))
    }
}

impl Column {
    fn lower(
        ids: &[HirExprId],
        project: &CheckedProject,
        layouts: &PreparedLayouts,
        lowered: &mut Vec<HirExprId>,
    ) -> Option<Self> {
        let Some(&first) = ids.first() else {
            return Some(Self::Empty);
        };
        lowered.extend_from_slice(ids);
        match &project.hir.exprs[first] {
            HirExpr::Literal(HirLiteral::Int { .. } | HirLiteral::Float { .. }) => {
                Numbers::collect(ids, project, layouts).map(Self::Numbers)
            }
            HirExpr::Literal(HirLiteral::Bool { .. }) => {
                let mut bits = vec![0; ids.len().div_ceil(8)];
                for (i, &id) in ids.iter().enumerate() {
                    let HirExpr::Literal(HirLiteral::Bool { value, .. }) = &project.hir.exprs[id]
                    else {
                        return None;
                    };
                    bits[i / 8] |= u8::from(*value) << (i % 8);
                }
                Some(Self::Bools {
                    len: u32::try_from(ids.len()).ok()?,
                    bits,
                })
            }
            HirExpr::Array { .. } => {
                let mut offsets = Vec::with_capacity(ids.len() + 1);
                let mut children = Vec::new();
                offsets.push(0);
                for &id in ids {
                    let HirExpr::Array { elems, .. } = &project.hir.exprs[id] else {
                        return None;
                    };
                    children.extend_from_slice(elems);
                    offsets.push(u32::try_from(children.len()).ok()?);
                }
                Some(Self::Arrays {
                    offsets,
                    elements: Box::new(Self::lower(&children, project, layouts, lowered)?),
                })
            }
            HirExpr::Record(_) => Self::records(ids, project, layouts, lowered),
            _ => None,
        }
    }

    fn records(
        ids: &[HirExprId],
        project: &CheckedProject,
        layouts: &PreparedLayouts,
        lowered: &mut Vec<HirExprId>,
    ) -> Option<Self> {
        let mut columns = Vec::<(&str, Vec<HirExprId>)>::new();
        let mut nominal = None;
        for (row, &id) in ids.iter().enumerate() {
            let HirExpr::Record(record) = &project.hir.exprs[id] else {
                return None;
            };
            if record.injections.is_some() || record.base.is_some()
                || layouts.records.range_constructor(id) || layouts.records.primitive_constructor(id).is_some()
                || record.path.as_deref().is_some_and(|p| matches!(p.resolution,
                    ResolveResult::Resolved(symbol) if layouts.dispatch.enum_constructor(symbol).is_some())) {
                return None;
            }
            let names = layouts.records.literal_field_names(id)?;
            let ty = if record.path.is_some() {
                Some(*layouts.dispatch.value_type_ref(id)?)
            } else {
                None
            };
            if row == 0 {
                nominal = ty;
                columns.extend(
                    names
                        .iter()
                        .map(|n| (n.as_str(), Vec::with_capacity(ids.len()))),
                );
            }
            if ty != nominal || columns.len() != record.fields.len() || columns.len() != names.len()
            {
                return None;
            }
            for (((expected, children), field), checked) in
                columns.iter_mut().zip(&record.fields).zip(names)
            {
                let HirFieldInit::Named { name, value, .. } = field else {
                    return None;
                };
                if name != expected || name != checked {
                    return None;
                }
                children.push(*value);
            }
        }
        let fields = columns
            .into_iter()
            .map(|(name, ids)| {
                Some((
                    name.to_owned(),
                    Self::lower(&ids, project, layouts, lowered)?,
                ))
            })
            .collect::<Option<_>>()?;
        Some(Self::Records { nominal, fields })
    }

    fn valid_rows(&self, rows: usize) -> bool {
        match self {
            Self::Empty => rows == 0,
            Self::Numbers(n) => n.len() == rows,
            Self::Bools { len, bits } => *len as usize == rows && bits.len() == rows.div_ceil(8),
            Self::Arrays { offsets, elements } => {
                offsets.len() == rows + 1
                    && offsets.first() == Some(&0)
                    && offsets.windows(2).all(|pair| pair[0] <= pair[1])
                    && elements.valid_rows(*offsets.last().unwrap() as usize)
            }
            Self::Records { fields, .. } => {
                fields.iter().all(|(_, column)| column.valid_rows(rows))
            }
        }
    }

    fn at(&self, i: usize) -> InterpValue {
        match self {
            Self::Empty => unreachable!("empty column has no element"),
            Self::Numbers(numbers) => InterpValue::Number(numbers.at(i)),
            Self::Bools { bits, .. } => InterpValue::Bool(bits[i / 8] & (1 << (i % 8)) != 0),
            Self::Arrays { offsets, elements } => InterpValue::Array(ArrayValue::new(
                (offsets[i]..offsets[i + 1])
                    .map(|row| elements.at(row as usize))
                    .collect(),
            )),
            Self::Records { nominal, fields } => {
                let value = InterpValue::Record(RecordValue::new(
                    fields
                        .iter()
                        .map(|(name, column)| (name.clone(), column.at(i)))
                        .collect(),
                ));
                match nominal {
                    Some(ty) => InterpValue::Nominal {
                        ty: *ty,
                        value: SharedValue::new(value),
                    },
                    None => value,
                }
            }
        }
    }
}
