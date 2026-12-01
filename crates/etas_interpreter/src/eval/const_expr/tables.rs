//! Materialized literal data belongs to the checked program that owns its type IDs.
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use etas_frontend::{CheckedProgram, CheckedProgramData};
use etas_hir::{HirExpr, HirExprId, HirFieldInit, HirProgram, SymbolId};

use crate::value::InterpValue;

#[derive(Default)]
pub(in crate::eval) struct ConstantTables {
    programs: HashMap<usize, ProgramTables>,
}

struct ProgramTables {
    owner: Weak<CheckedProgramData>,
    // None records an initializer that needs its evaluation context.
    symbols: HashMap<SymbolId, Option<InterpValue>>,
}

impl ConstantTables {
    pub(super) fn get(
        &self,
        program: &CheckedProgram,
        symbol: SymbolId,
    ) -> Option<&Option<InterpValue>> {
        self.programs
            .get(&(Arc::as_ptr(program) as usize))?
            .symbols
            .get(&symbol)
    }

    pub(super) fn remember(
        &mut self,
        program: &CheckedProgram,
        symbol: SymbolId,
        data: Option<InterpValue>,
    ) {
        let key = Arc::as_ptr(program) as usize;
        if !self.programs.contains_key(&key) {
            // A weak owner reserves its address without retaining retired code revisions.
            self.programs
                .retain(|_, tables| tables.owner.strong_count() != 0);
        }
        self.programs
            .entry(key)
            .or_insert_with(|| ProgramTables {
                owner: Arc::downgrade(program),
                symbols: HashMap::new(),
            })
            .symbols
            .insert(symbol, data);
    }
}

/// Only closed data constructors and pure projections are shared. References,
/// captures and source collection calls are evaluated in their calling context.
pub(super) fn is_literal_data(hir: &HirProgram, root: HirExprId) -> bool {
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        match &hir.exprs[id] {
            HirExpr::Literal(_)
            | HirExpr::EmptySequence { .. }
            | HirExpr::EmptyRecordOrMap { .. } => (),
            HirExpr::Array { elems, .. }
            | HirExpr::Tuple { elems, .. }
            | HirExpr::List { elems, .. }
            | HirExpr::Set { elems, .. } => pending.extend(elems),
            HirExpr::Map { entries, .. } => {
                for entry in entries {
                    pending.extend([entry.key, entry.value]);
                }
            }
            HirExpr::Record(record) if record.injections.is_none() => {
                pending.extend(record.base);
                for field in &record.fields {
                    let HirFieldInit::Named { value, .. } = field else {
                        return false;
                    };
                    pending.push(*value);
                }
            }
            HirExpr::Field { base, .. } | HirExpr::Unary { expr: base, .. } => pending.push(*base),
            HirExpr::Binary { lhs, rhs, .. }
            | HirExpr::ListCons {
                head: lhs,
                tail: rhs,
                ..
            }
            | HirExpr::Range {
                start: lhs,
                end: rhs,
                ..
            } => pending.extend([*lhs, *rhs]),
            _ => return false,
        }
    }
    true
}
