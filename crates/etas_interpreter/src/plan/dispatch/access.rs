//! Indexed access instructions and their bounds-error ABI, keyed by HIR site.
use crate::plan::iteration::SourceIteratorProtocol;
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirStmtId};
use etas_types::{CheckedIndexKind, CheckedSliceKind, PrimitiveType, Type, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Container {
    Array,
    List,
    Slice,
    SourceSlice,
    Bytes,
    Range,
    Map,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub(crate) struct IndexOp {
    pub container: Container,
    pub base_type: TypeId,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub(crate) struct SliceOp {
    pub container: Container,
    pub source_output: Option<TypeId>,
    pub base_type: TypeId,
    pub start_type: TypeId,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
enum Access {
    Index(IndexOp),
    Slice(SliceOp),
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub(crate) struct AccessSites {
    sites: HashMap<HirExprId, (Access, Option<TypeId>)>,
    slice_types: Vec<TypeId>,
    iterators: HashMap<HirExprId, (HirStmtId, SourceIteratorProtocol)>,
    cursor_types: Vec<TypeId>,
}

impl AccessSites {
    pub(super) fn lower(project: &CheckedProject) -> Result<Self, String> {
        let facts = &project.types;
        let store = &project.type_store;
        let slice_types: Vec<_> = store
            .iter()
            .filter_map(|(ty, _)| facts.known_std_types.slice_element(store, ty).map(|_| ty))
            .collect();
        let container = |ty: TypeId| {
            Ok(match store.get(ty) {
                Some(Type::Array(_)) => Container::Array,
                Some(Type::List(_)) => Container::List,
                Some(Type::Slice(_)) => Container::Slice,
                Some(Type::Primitive(PrimitiveType::Bytes)) => Container::Bytes,
                Some(Type::Range { .. }) => Container::Range,
                Some(Type::Applied { .. }) if slice_types.binary_search(&ty).is_ok() => {
                    Container::SourceSlice
                }
                _ => {
                    return Err(format!(
                        "indexed access has no executable container for {ty:?}"
                    ));
                }
            })
        };
        let mut sites = HashMap::with_capacity(facts.index_facts.len() + facts.slice_facts.len());
        for (&site, fact) in &facts.index_facts {
            let operand = match project.hir.exprs.get(site) {
                Some(HirExpr::Index { base, .. }) => base,
                Some(HirExpr::MethodCall { receiver, .. }) => receiver,
                _ => continue, // The optimizer can replace a checked expression.
            };
            let base_type = *facts
                .expr_types
                .get(operand)
                .ok_or("index base has no checked value type")?;
            let base = match fact {
                CheckedIndexKind::MapLookup { .. } => Container::Map,
                CheckedIndexKind::Sequence { base, .. } => container(*base)?,
            };
            sites.insert(
                site,
                (
                    Access::Index(IndexOp {
                        container: base,
                        base_type,
                    }),
                    facts.checked_index_errors.get(&site).copied(),
                ),
            );
        }
        for (&site, fact) in &facts.slice_facts {
            let Some(HirExpr::Slice {
                base: operand,
                start,
                ..
            }) = project.hir.exprs.get(site)
            else {
                continue;
            };
            let base_type = *facts
                .expr_types
                .get(operand)
                .ok_or("slice base has no checked value type")?;
            let start_type = *facts
                .expr_types
                .get(start)
                .ok_or("slice start has no checked value type")?;
            let (base, output) = match fact {
                CheckedSliceKind::Range { range, output, .. } => (*range, *output),
                CheckedSliceKind::Sequence { base, output, .. } => (*base, *output),
            };
            let base = container(base)?;
            let source_output = (matches!(base, Container::Array | Container::SourceSlice)
                && facts.known_std_types.source_slice.is_some())
            .then_some(output);
            sites.insert(
                site,
                (
                    Access::Slice(SliceOp {
                        container: base,
                        source_output,
                        base_type,
                        start_type,
                    }),
                    facts.checked_index_errors.get(&site).copied(),
                ),
            );
        }
        let mut iterators = HashMap::new();
        let mut iterator_types = None;
        // An entry-scoped check keeps HIR for other flows, but only publishes
        // body facts for the selected execution closure.
        for stmt in project.types.stmt_types.keys() {
            if let etas_hir::HirStmt::For { iter, .. } = &project.hir.stmts[*stmt] {
                let lookup = iterator_types.get_or_insert_with(|| {
                    etas_types::ty::TypeLookupIndex::new(&project.type_store)
                });
                match SourceIteratorProtocol::checked(
                    project,
                    project.types.expression_producer_type(*iter),
                    lookup,
                )? {
                    Some(protocol) => {
                        iterators.insert(*iter, (*stmt, protocol));
                    }
                    None if project.hir.source_standard_types => {
                        return Err("source for-loop is missing its checked cursor contract".into());
                    }
                    None => {}
                }
            }
        }
        let cursor_types = store
            .iter()
            .filter_map(|(ty, kind)| {
                let owner = match kind {
                    Type::Applied { constructor, .. } => TypeId(constructor.0),
                    _ => ty,
                };
                (facts.known_std_types.source_iterator == Some(owner)).then_some(ty)
            })
            .collect();
        Ok(Self {
            sites,
            slice_types,
            iterators,
            cursor_types,
        })
    }

    pub(crate) fn iterator(&self, expr: HirExprId) -> Option<&(HirStmtId, SourceIteratorProtocol)> {
        self.iterators.get(&expr)
    }
    pub(crate) fn is_cursor(&self, ty: TypeId) -> bool {
        self.cursor_types.binary_search(&ty).is_ok()
    }
    pub(crate) fn index(&self, expr: HirExprId) -> Option<IndexOp> {
        match self.sites.get(&expr)?.0 {
            Access::Index(kind) => Some(kind),
            _ => None,
        }
    }
    pub(crate) fn slice(&self, expr: HirExprId) -> Option<SliceOp> {
        match self.sites.get(&expr)?.0 {
            Access::Slice(op) => Some(op),
            _ => None,
        }
    }
    pub(crate) fn error(&self, expr: HirExprId) -> Option<TypeId> {
        self.sites.get(&expr)?.1
    }
    pub(crate) fn is_source_slice(&self, ty: TypeId) -> bool {
        self.slice_types.binary_search(&ty).is_ok()
    }
}
