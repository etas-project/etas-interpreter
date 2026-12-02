use super::{ArithmeticPrograms, ExecuteArithmetic, Output};
use crate::{
    plan::residual::PreparedResidualPlans,
    value::{InterpValue as V, NumericValue as N},
};
use etas_frontend::kernels::control::{Calls, Expr, Stmt};
use etas_hir::HirBinaryOp as Bin;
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
