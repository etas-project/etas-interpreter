//! Interpret the checked arithmetic of short, effect-free loops in local registers.
//! Commit only completed iterations, after their work has been charged.
use super::arithmetic::NumericLiterals;
use crate::{
    control::Frame,
    value::{InterpValue, NumericValue as N},
};
use etas_frontend::CheckedProject;
use etas_hir::{
    HirBinaryOp as Op, HirBlockId, HirExpr, HirExprId, HirStmt, ResolveResult, SymbolDef, SymbolId,
};
use etas_types::{PrimitiveType, Type};
use serde::{Deserialize, Serialize};

type Reg = u8;
const MAX_REGS: usize = 48;
const MAX_INSTRUCTIONS: usize = 96;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ScalarLoop {
    pub(crate) body: HirBlockId,
    locals: Vec<(SymbolId, Reg, PrimitiveType)>,
    outputs: Vec<(SymbolId, Reg)>,
    constants: Vec<(Reg, N)>,
    code: Vec<Instruction>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Instruction {
    Binary { op: Op, dest: Reg, a: Reg, b: Reg },
    Store(Reg, Reg),
    BranchFalse(Reg, usize),
    BranchTrue(Reg, usize),
    Backedge,
}

fn integer(ty: PrimitiveType) -> bool {
    use PrimitiveType::*;
    matches!(
        ty,
        U8 | U16 | U32 | U64 | U128 | USize | I8 | I16 | I32 | I64 | I128 | ISize
    )
}

struct Builder<'a> {
    project: &'a CheckedProject,
    literals: &'a NumericLiterals,
    plan: ScalarLoop,
    next: usize,
}
impl ScalarLoop {
    pub(super) fn prepare(
        project: &CheckedProject,
        literals: &NumericLiterals,
        cond: HirExprId,
        body: HirBlockId,
    ) -> Option<Self> {
        let mut b = Builder {
            project,
            literals,
            next: 0,
            plan: Self {
                body,
                locals: vec![],
                outputs: vec![],
                constants: vec![],
                code: vec![],
            },
        };
        let condition = b.expr(cond)?;
        let exit = b.emit(Instruction::BranchFalse(condition, 0))?;
        b.block(body)?;
        b.emit(Instruction::Backedge)?;
        b.plan.code[exit] = Instruction::BranchFalse(condition, b.plan.code.len());
        (!b.plan.outputs.is_empty()).then_some(b.plan)
    }

    pub(crate) fn evaluate(&self, frame: &Frame, quantum: u64) -> Option<CompletedLoop> {
        let mut regs = [N::U8(0); MAX_REGS];
        for &(symbol, reg, ty) in &self.locals {
            let number = frame.private_number(symbol)?;
            if number.primitive() != ty {
                return None;
            }
            regs[reg as usize] = number;
        }
        for &(reg, number) in &self.constants {
            regs[reg as usize] = number;
        }
        let mut pc = 0;
        let mut work = 0;
        loop {
            let Some(&instruction) = self.code.get(pc) else {
                return Some(CompletedLoop {
                    regs,
                    work,
                    finished: true,
                });
            };
            work += 1;
            pc += 1;
            match instruction {
                Instruction::Store(dest, src) => regs[dest as usize] = regs[src as usize],
                Instruction::BranchFalse(test, target) if regs[test as usize] == N::U8(0) => {
                    pc = target
                }
                Instruction::BranchTrue(test, target) if regs[test as usize] != N::U8(0) => {
                    pc = target
                }
                Instruction::BranchFalse(..) | Instruction::BranchTrue(..) => (),
                Instruction::Backedge if work >= quantum => {
                    return Some(CompletedLoop {
                        regs,
                        work,
                        finished: false,
                    });
                }
                Instruction::Backedge => pc = 0,
                Instruction::Binary { op, dest, a, b } => {
                    let (a, b) = (regs[a as usize], regs[b as usize]);
                    regs[dest as usize] = match op {
                        Op::Add => a.checked_add(b).ok()?,
                        Op::Sub => a.checked_sub(b).ok()?,
                        Op::Mul => a.checked_mul(b).ok()?,
                        Op::Div => a.checked_div(b).ok()?,
                        Op::Rem => a.checked_rem(b).ok()?,
                        Op::BitXor => a.bit_xor(b).ok()?,
                        op => {
                            let order = a.partial_cmp_same(b).ok()??;
                            let truth = match op {
                                Op::EqEq => order.is_eq(),
                                Op::BangEq => !order.is_eq(),
                                Op::Gt => order.is_gt(),
                                Op::GtEq => order.is_ge(),
                                Op::Lt => order.is_lt(),
                                Op::LtEq => order.is_le(),
                                Op::AndAnd | Op::OrOr => {
                                    unreachable!("logical operations use branches")
                                }
                                _ => unreachable!(),
                            };
                            N::U8(truth.into())
                        }
                    };
                }
            }
        }
    }

    pub(crate) fn commit(&self, result: CompletedLoop, frame: &mut Frame) {
        for &(symbol, reg) in &self.outputs {
            let written = frame.set(symbol, InterpValue::Number(result.regs[reg as usize]));
            debug_assert!(written, "exclusive local verified before pure evaluation");
        }
    }
}

pub(crate) struct CompletedLoop {
    regs: [N; MAX_REGS],
    pub(crate) work: u64,
    pub(crate) finished: bool,
}

impl Builder<'_> {
    fn allocate(&mut self) -> Option<Reg> {
        let slot = self.next;
        if slot >= MAX_REGS {
            return None;
        }
        self.next += 1;
        Some(slot as Reg)
    }
    fn emit(&mut self, inst: Instruction) -> Option<usize> {
        let index = self.plan.code.len();
        if index >= MAX_INSTRUCTIONS {
            return None;
        }
        self.plan.code.push(inst);
        Some(index)
    }
    fn local(&mut self, id: HirExprId) -> Option<(SymbolId, Reg)> {
        let HirExpr::Path(path) = &self.project.hir.exprs[id] else {
            return None;
        };
        let ResolveResult::Resolved(symbol) = path.resolution else {
            return None;
        };
        if !matches!(
            self.project.hir.symbols.get(symbol)?.def,
            SymbolDef::Local { .. } | SymbolDef::Param { .. } | SymbolDef::PatternBinding { .. }
        ) {
            return None;
        }
        let Type::Primitive(ty) = self
            .project
            .type_store
            .get(self.project.types.expression_producer_type(id)?)?
        else {
            return None;
        };
        if !integer(*ty) {
            return None;
        }
        if let Some(&(_, reg, _)) = self.plan.locals.iter().find(|(s, _, _)| *s == symbol) {
            return Some((symbol, reg));
        }
        let reg = self.allocate()?;
        self.plan.locals.push((symbol, reg, *ty));
        Some((symbol, reg))
    }
    fn expr(&mut self, id: HirExprId) -> Option<Reg> {
        if self.project.types.existential_packs.contains_key(&id) {
            return None;
        }
        match &self.project.hir.exprs[id] {
            HirExpr::Literal(_) => {
                let num = self.literals.get(&id)?.1;
                if !integer(num.primitive()) {
                    return None;
                }
                if let Some(&(reg, _)) = self.plan.constants.iter().find(|(_, x)| *x == num) {
                    return Some(reg);
                }
                let reg = self.allocate()?;
                self.plan.constants.push((reg, num));
                Some(reg)
            }
            HirExpr::Path(_) => self.local(id).map(|(_, r)| r),
            HirExpr::Binary { op, lhs, rhs, .. } => {
                let (op, lhs, rhs) = (*op, *lhs, *rhs);
                let dest = self.allocate()?;
                let left = self.expr(lhs)?;
                if matches!(op, Op::AndAnd | Op::OrOr) {
                    self.emit(Instruction::Store(dest, left))?;
                    let branch = |target| {
                        if op == Op::AndAnd {
                            Instruction::BranchFalse(dest, target)
                        } else {
                            Instruction::BranchTrue(dest, target)
                        }
                    };
                    let index = self.emit(branch(0))?;
                    let right = self.expr(rhs)?;
                    self.emit(Instruction::Store(dest, right))?;
                    self.plan.code[index] = branch(self.plan.code.len());
                } else {
                    let right = self.expr(rhs)?;
                    self.emit(Instruction::Binary {
                        op,
                        dest,
                        a: left,
                        b: right,
                    })?;
                }
                Some(dest)
            }
            _ => None,
        }
    }
    fn block(&mut self, id: HirBlockId) -> Option<()> {
        let block = &self.project.hir.blocks[id];
        if block.final_expr.is_some() {
            return None;
        }
        for stmt in &block.stmts {
            match self.project.hir.stmts[*stmt] {
                HirStmt::Assign { target, value, .. } => {
                    let local = self.local(target)?;
                    let src = self.expr(value)?;
                    self.emit(Instruction::Store(local.1, src))?;
                    if !self.plan.outputs.contains(&local) {
                        self.plan.outputs.push(local);
                    }
                }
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
                    let test = self.expr(cond)?;
                    let branch = self.emit(Instruction::BranchFalse(test, 0))?;
                    self.block(then_block)?;
                    self.plan.code[branch] = Instruction::BranchFalse(test, self.plan.code.len());
                }
                _ => return None,
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::SlotLayoutTable;
    use etas_frontend::{EntryPolicy, Frontend, ProjectInput, SourceInput};

    #[test]
    fn partial_iterations_resume_with_the_same_checked_locals() {
        let mut input = ProjectInput::single_source(SourceInput::anonymous(
            "module app; flow reduce(seed: u8) -> u8 {
                var n: u8 = 7; var sum = seed;
                while n > 0 {
                    if n % 2 != 0 { sum = sum + n; }
                    n = n - 1;
                }
                return sum;
            }",
        ));
        input.options.entry_policy = EntryPolicy::Optional;
        let p = Frontend.check_project(input).checked.expect("checked loop");
        let (cond, body) = p
            .hir
            .stmts
            .iter()
            .find_map(|(_, stmt)| match stmt {
                HirStmt::While { cond, body, .. } => Some((*cond, *body)),
                _ => None,
            })
            .unwrap();
        let plan = ScalarLoop::prepare(
            &p,
            &super::super::arithmetic::numeric_literals(&p),
            cond,
            body,
        )
        .unwrap();
        let symbol = |name| {
            plan.locals
                .iter()
                .find(|(s, _, _)| p.hir.symbols.get(*s).unwrap().name == name)
                .unwrap()
                .0
        };
        let (n, sum) = (symbol("n"), symbol("sum"));
        let mut frame = Frame::new(std::sync::Arc::new(SlotLayoutTable::from_symbols(vec![
            n, sum,
        ])));
        frame.insert(n, InterpValue::Number(N::U8(7)));
        frame.insert(sum, InterpValue::Number(N::U8(1)));
        let first = plan.evaluate(&frame, 1).unwrap();
        assert!(!first.finished);
        plan.commit(first, &mut frame);
        assert_eq!(frame.private_number(n), Some(N::U8(6)));
        let rest = plan.evaluate(&frame, 256).unwrap();
        assert!(rest.finished);
        plan.commit(rest, &mut frame);
        assert_eq!(frame.private_number(sum), Some(N::U8(17)));

        // Checked overflow goes back to the source, before any speculative write.
        frame.insert(n, InterpValue::Number(N::U8(2)));
        frame.insert(sum, InterpValue::Number(N::U8(255)));
        assert!(plan.evaluate(&frame, 256).is_none());
        assert_eq!(frame.private_number(n), Some(N::U8(2)));
    }
}
