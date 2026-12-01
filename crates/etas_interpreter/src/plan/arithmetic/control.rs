//! Keep the scalar control flow between word kernels in the same evaluator.
//! A call outside the selected graph deoptimizes the whole pure region to HIR.
use super::{ArithmeticBody, ArithmeticPrograms, NumericLiterals, Output};
use crate::{
    plan::{FieldAccessSite, RecordLayoutTable, residual::PreparedResidualPlans},
    value::{InterpValue as V, NumericValue as N},
};
use etas_frontend::CheckedProject;
use etas_hir::{
    HirArg, HirBinaryOp as Bin, HirBlockId, HirExpr, HirExprId, HirItem, HirItemId, HirPat,
    HirStmt, ResolveResult, SymbolId,
};
use etas_types::{
    ItemSignature, PrimitiveType as P, Type,
    value_representation::{ValueLength, ValueProjection},
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Calls {
    params: usize,
    slots: usize,
    code: Vec<Stmt>,
}
#[derive(Debug, Serialize, Deserialize)]
enum Stmt {
    Store(usize, Expr),
    If(Expr, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    Return(Expr),
}
#[derive(Debug, Serialize, Deserialize)]
enum Expr {
    Slot(usize),
    Number(N),
    BytesLength(Box<Expr>),
    Bits(Box<Expr>),
    Binary(Bin, Box<Expr>, Box<Expr>),
    Call(HirItemId, Vec<Expr>),
}

struct Builder<'a> {
    project: &'a CheckedProject,
    records: &'a RecordLayoutTable,
    literals: &'a NumericLiterals,
    slots: HashMap<SymbolId, usize>,
    targets: Vec<HirItemId>,
    size: usize,
}
pub(super) fn prepare(
    project: &CheckedProject,
    literals: &NumericLiterals,
    records: &RecordLayoutTable,
    bodies: &mut ArithmeticPrograms,
) {
    let agents: HashSet<_> = project
        .types
        .agent_methods
        .values()
        .map(|m| m.body)
        .collect();
    let mut candidates = HashMap::new();
    let mut callers = HashMap::<HirItemId, Vec<HirItemId>>::new();
    for (id, item) in project.hir.items.iter() {
        let HirItem::Flow(f) = item else {
            continue;
        };
        let Some(ItemSignature::Flow(sig)) = project.types.item_signatures.get(&id) else {
            continue;
        };
        if bodies.contains_key(&id)
            || f.receiver_mode != etas_hir::HirReceiverMode::None
            || agents.contains(&id)
            || project.hir.item_annotations.contains_key(&id)
            || !sig.generic_params.is_empty()
            || !f.type_params.is_empty()
            || f.params.len() != sig.params.len()
        {
            continue;
        }
        let supported = |t| match project.type_store.get(t) {
            Some(Type::Primitive(P::Bytes | P::U128 | P::USize)) => true,
            Some(Type::Array(element)) => matches!(
                project.type_store.get(*element),
                Some(Type::Primitive(P::U128))
            ),
            _ => false,
        };
        if !supported(sig.output) || !sig.params.iter().all(|t| supported(*t)) {
            continue;
        }
        let Some(block) = f.body.as_block() else {
            continue;
        };
        let mut builder = Builder {
            project,
            literals,
            records,
            slots: f.params.iter().enumerate().map(|(i, s)| (*s, i)).collect(),
            targets: vec![],
            size: 0,
        };
        if let Some(code) = builder.block(block)
            && !builder.targets.is_empty()
        {
            for target in builder.targets {
                callers.entry(target).or_default().push(id);
            }
            candidates.insert(
                id,
                Calls {
                    params: f.params.len(),
                    slots: builder.slots.len(),
                    code,
                },
            );
        }
    }
    let mut reachable: Vec<_> = bodies.keys().copied().collect();
    while let Some(callee) = reachable.pop() {
        for caller in callers.remove(&callee).unwrap_or_default() {
            if let Some(plan) = candidates.remove(&caller) {
                bodies.insert(
                    caller,
                    ArithmeticBody {
                        inputs: vec![],
                        instructions: vec![],
                        output: Output::Calls(plan),
                        work: 0,
                    },
                );
                reachable.push(caller);
            }
        }
    }
}
impl Builder<'_> {
    fn block(&mut self, id: HirBlockId) -> Option<Vec<Stmt>> {
        let block = &self.project.hir.blocks[id];
        if block.final_expr.is_some() {
            return None;
        }
        let mut code = Vec::with_capacity(block.stmts.len());
        for id in &block.stmts {
            let stmt = match self.project.hir.stmts[*id] {
                HirStmt::Let { pat, value, .. } | HirStmt::Var { pat, value, .. } => {
                    let HirPat::Binding { symbol, .. } = self.project.hir.pats[pat] else {
                        return None;
                    };
                    let value = self.expr(value)?;
                    let slot = self.slots.len();
                    self.slots.insert(symbol, slot);
                    Stmt::Store(slot, value)
                }
                HirStmt::Assign { target, value, .. } => {
                    let Expr::Slot(slot) = self.expr(target)? else {
                        return None;
                    };
                    Stmt::Store(slot, self.expr(value)?)
                }
                HirStmt::Return { value: Some(x), .. } => Stmt::Return(self.expr(x)?),
                HirStmt::If(id) => {
                    let HirExpr::If {
                        cond,
                        then_block,
                        else_branch: None,
                        ..
                    } = self.project.hir.exprs[id]
                    else {
                        return None;
                    };
                    Stmt::If(self.expr(cond)?, self.block(then_block)?)
                }
                HirStmt::While { cond, body, .. } => {
                    Stmt::While(self.expr(cond)?, self.block(body)?)
                }
                _ => return None,
            };
            code.push(stmt);
        }
        Some(code)
    }
    fn projection(&self, v: Expr, site: FieldAccessSite<'_>) -> Option<Expr> {
        match self.records.value_projection(site)? {
            ValueProjection::Length(ValueLength::Bytes) => Some(Expr::BytesLength(Box::new(v))),
            ValueProjection::NumericBits(P::USize) | ValueProjection::NumericFamilyBits => {
                Some(Expr::Bits(Box::new(v)))
            }
            _ => None,
        }
    }
    fn expr(&mut self, id: HirExprId) -> Option<Expr> {
        self.size += 1;
        if self.size > 128 || self.project.types.existential_packs.contains_key(&id) {
            return None;
        }
        Some(match &self.project.hir.exprs[id] {
            HirExpr::Literal(_) => Expr::Number(self.literals.get(&id)?.1),
            HirExpr::Path(p) => match &p.resolution {
                ResolveResult::Resolved(s) => Expr::Slot(*self.slots.get(s)?),
                ResolveResult::PartiallyResolved(p) => {
                    let prefix = p.resolved_prefix?;
                    let mut val = Expr::Slot(*self.slots.get(&prefix)?);
                    for index in 0..p.remaining.len() {
                        val = self.projection(
                            val,
                            FieldAccessSite::Path {
                                prefix,
                                remaining: &p.remaining,
                                index,
                            },
                        )?;
                    }
                    val
                }
                _ => return None,
            },
            HirExpr::Field { base, .. } => {
                let val = self.expr(*base)?;
                self.projection(val, FieldAccessSite::Expr(id))?
            }
            HirExpr::Binary { op, lhs, rhs, .. }
                if matches!(
                    op,
                    Bin::Add
                        | Bin::Sub
                        | Bin::Mul
                        | Bin::Div
                        | Bin::Rem
                        | Bin::Lt
                        | Bin::LtEq
                        | Bin::EqEq
                ) =>
            {
                let ty = self
                    .project
                    .type_store
                    .get(self.project.types.expression_producer_type(*lhs)?)?;
                if !matches!(ty, Type::Primitive(P::U128 | P::USize))
                    && !matches!((op, ty), (Bin::Add, Type::Array(_)))
                {
                    return None;
                }
                Expr::Binary(*op, Box::new(self.expr(*lhs)?), Box::new(self.expr(*rhs)?))
            }
            HirExpr::Call {
                args, generic_args, ..
            }
            | HirExpr::MethodCall {
                args, generic_args, ..
            } if generic_args.is_empty() => {
                let target = super::direct_target(self.project, id, args.len())?;
                self.targets.push(target);
                Expr::Call(
                    target,
                    args.iter()
                        .map(|arg| {
                            let HirArg::Positional(x) = arg else {
                                return None;
                            };
                            self.expr(*x)
                        })
                        .collect::<Option<_>>()?,
                )
            }
            _ => return None,
        })
    }
}

// Bound a speculative pure region between scheduler safe points. On deoptimization,
// the caller resumes ordinary HIR from its still-unmodified input values.
const MAX_CALL_DEPTH: u32 = 8;
const MAX_CONTROL_STEPS: u32 = 1024;
const MAX_REGION_WORK: u64 = 192 * 1024;
pub(super) struct Region<'a> {
    pub(super) programs: &'a ArithmeticPrograms,
    pub(super) residual: &'a PreparedResidualPlans,
    steps: u32,
    depth: u32,
    pub(super) work: u64,
}
impl<'a> Region<'a> {
    pub(super) fn new(
        programs: &'a ArithmeticPrograms,
        residual: &'a PreparedResidualPlans,
    ) -> Self {
        Self {
            programs,
            residual,
            steps: 0,
            depth: 0,
            work: 0,
        }
    }
    fn step(&mut self) -> Option<()> {
        self.steps += 1;
        (self.steps < MAX_CONTROL_STEPS && self.work < MAX_REGION_WORK).then_some(())
    }
    pub(super) fn evaluate(&mut self, body: &Calls, args: Vec<V>) -> Option<V> {
        if self.depth >= MAX_CALL_DEPTH || args.len() != body.params {
            return None;
        }
        self.depth += 1;
        let mut slots = args;
        slots.resize(body.slots, V::Unit);
        let result = self.block(&body.code, &mut slots)?;
        self.depth -= 1;
        result
    }
    fn block(&mut self, body: &[Stmt], slots: &mut [V]) -> Option<Option<V>> {
        for s in body {
            self.step()?;
            match s {
                Stmt::Store(slot, x) => slots[*slot] = self.expr(x, slots)?,
                Stmt::Return(x) => return Some(Some(self.expr(x, slots)?)),
                Stmt::If(cond, then) => {
                    if self.condition(cond, slots)?
                        && let Some(v) = self.block(then, slots)?
                    {
                        return Some(Some(v));
                    }
                }
                Stmt::While(cond, body) => {
                    while self.condition(cond, slots)? {
                        if let Some(v) = self.block(body, slots)? {
                            return Some(Some(v));
                        }
                    }
                }
            }
        }
        Some(None)
    }
    fn condition(&mut self, e: &Expr, slots: &[V]) -> Option<bool> {
        match self.expr(e, slots)? {
            V::Bool(b) => Some(b),
            _ => None,
        }
    }
    fn expr(&mut self, e: &Expr, slots: &[V]) -> Option<V> {
        self.step()?;
        self.work += 1;
        Some(match e {
            Expr::Slot(i) => slots[*i].clone(),
            Expr::Number(n) => V::Number(*n),
            Expr::BytesLength(e) => {
                let V::Bytes(b) = self.expr(e, slots)? else {
                    return None;
                };
                V::usize(b.len())
            }
            Expr::Bits(e) => {
                let n = self.expr(e, slots)?.as_number()?;
                V::Number(N::U128(n.raw_bits()))
            }
            Expr::Call(id, arguments) => {
                let body = self.programs.get(id)?;
                if self.residual.scope(*id).is_some() || !body.permits_inlining(self.residual) {
                    return None;
                }
                let args = arguments
                    .iter()
                    .map(|a| self.expr(a, slots))
                    .collect::<Option<Vec<_>>>()?;
                match &body.output {
                    Output::Calls(call) => self.evaluate(call, args)?,
                    _ => {
                        let (v, work) = body.evaluate_metered(&args)?;
                        self.work += work;
                        v
                    }
                }
            }
            Expr::Binary(op, l, r) => {
                let left = self.expr(l, slots)?;
                let right = self.expr(r, slots)?;
                if let (V::Array(left), V::Array(right)) = (&left, &right) {
                    if *op != Bin::Add || left.borrow().len() + right.borrow().len() > 128 {
                        return None;
                    }
                }
                match (left, right) {
                    (V::Array(left), V::Array(right)) => V::Array(left.concat(right)),
                    (V::Number(a), V::Number(b)) => match op {
                        Bin::Lt => V::Bool(a.partial_cmp_same(b).ok()??.is_lt()),
                        Bin::LtEq => V::Bool(a.partial_cmp_same(b).ok()??.is_le()),
                        Bin::EqEq => V::Bool(a.partial_cmp_same(b).ok()??.is_eq()),
                        Bin::Add => V::Number(a.checked_add(b).ok()?),
                        Bin::Sub => V::Number(a.checked_sub(b).ok()?),
                        Bin::Mul => V::Number(a.checked_mul(b).ok()?),
                        Bin::Div => V::Number(a.checked_div(b).ok()?),
                        Bin::Rem => V::Number(a.checked_rem(b).ok()?),
                        _ => return None,
                    },
                    _ => return None,
                }
            }
        })
    }
}
