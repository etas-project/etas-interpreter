//! Materialized literal data belongs to the checked program that owns its type IDs.
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use crate::plan::RuntimeProgram as CheckedProgram;
use etas_hir::{HirExpr, HirExprId, HirFieldInit, HirProgram, ResolveResult, SymbolId};

use crate::value::InterpValue;

#[derive(Default)]
pub(in crate::eval) struct ConstantTables {
    programs: HashMap<usize, ProgramTables>,
}

struct ProgramTables {
    owner: Weak<crate::plan::RuntimeProgramData>,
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
        initializer: HirExprId,
        value: &InterpValue,
    ) {
        let key = Arc::as_ptr(program) as usize;
        if !self.programs.contains_key(&key) {
            // A weak owner reserves its address without retaining retired code revisions.
            self.programs
                .retain(|_, tables| tables.owner.strong_count() != 0);
        }
        let tables = self.programs.entry(key).or_insert_with(|| ProgramTables {
            owner: Arc::downgrade(program),
            symbols: HashMap::new(),
        });
        let reusable = program.constant_tables.contains(initializer)
            || is_literal_data(&program.hir, initializer, |symbol| {
                matches!(tables.symbols.get(&symbol), Some(Some(_)))
            });
        tables
            .symbols
            .insert(symbol, reusable.then(|| value.clone()));
    }
}

/// Dependencies have already been evaluated. Reuse their data classification
/// without following names across a program or rewalking their initializers.
fn is_literal_data(
    hir: &HirProgram,
    root: HirExprId,
    known_data: impl Fn(SymbolId) -> bool,
) -> bool {
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        match &hir.exprs[id] {
            HirExpr::Literal(_)
            | HirExpr::EmptySequence { .. }
            | HirExpr::EmptyRecordOrMap { .. } => (),
            HirExpr::Path(path) if matches!(path.resolution, ResolveResult::Resolved(s) if known_data(s)) => {
                ()
            }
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
                    match field {
                        HirFieldInit::Named { value, .. } => pending.push(*value),
                        HirFieldInit::Shorthand {
                            resolution: ResolveResult::Resolved(s),
                            ..
                        } if known_data(*s) => (),
                        _ => return false,
                    }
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
