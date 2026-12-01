//! Register evaluation of bounded, straight-line numeric HIR. Calls, branches
//! and observable operations stay in the ordinary continuation machine.
use std::collections::{HashMap, HashSet};

use etas_frontend::{CheckedProject, OptimizationLevel};
use etas_hir::{
    HirBinaryOp, HirExpr, HirExprId, HirItem, HirItemId, HirLiteral, HirPat, HirStmt,
    ResolveResult, SymbolId,
};
use etas_types::{ItemSignature, PrimitiveType, Type};

use crate::value::{InterpValue, NumericValue};

const MAX_NODES: usize = 128;

#[derive(serde::Serialize, serde::Deserialize, Debug)]
enum Instruction {
    Literal(NumericValue),
    Binary(HirBinaryOp, usize, usize),
    MaskU128 { input: usize, mask: u128 },
    ShiftRightU128 { input: usize, shift: u32 },
    RotateRight32 { input: usize, shift: u32 },
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
enum Output {
    Number(usize),
    Tuple(Vec<usize>),
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub(crate) struct ArithmeticBody {
    inputs: Vec<PrimitiveType>,
    instructions: Vec<Instruction>,
    output: Output,
    work: u64,
}

pub(super) type NumericLiterals = HashMap<HirExprId, (etas_types::TypeId, NumericValue)>;

pub(super) fn numeric_literals(project: &CheckedProject) -> NumericLiterals {
    project
        .hir
        .exprs
        .iter()
        .filter_map(|(expr, value)| {
            let HirExpr::Literal(literal) = value else {
                return None;
            };
            let ty = project.types.expression_producer_type(expr)?;
            let kind = match project.type_store.get(ty)? {
                Type::Primitive(kind) => *kind,
                Type::IntegerLiteral { .. } => PrimitiveType::I32,
                _ => return None,
            };
            let number = match literal {
                HirLiteral::Int { text, .. } => NumericValue::parse_integer(text, kind).ok()?,
                HirLiteral::Float { text, .. } => NumericValue::parse_float(text, kind).ok()?,
                _ => return None,
            };
            Some((expr, (ty, number)))
        })
        .collect()
}

pub(super) fn prepare(
    project: &CheckedProject,
    literals: &NumericLiterals,
) -> HashMap<HirItemId, ArithmeticBody> {
    if !project
        .compile_options
        .optimization_level
        .enables(OptimizationLevel::O2)
    {
        return HashMap::new();
    }
    let agent_methods: HashSet<_> = project
        .types
        .agent_methods
        .values()
        .map(|method| method.body)
        .collect();
    project
        .hir
        .items
        .iter()
        .filter_map(|(id, item)| {
            let HirItem::Flow(flow) = item else {
                return None;
            };
            let ItemSignature::Flow(signature) = project.types.item_signatures.get(&id)? else {
                return None;
            };
            if agent_methods.contains(&id)
                || project.hir.item_annotations.contains_key(&id)
                || flow.params.len() != signature.params.len()
                || !signature.generic_params.is_empty()
                || !flow.type_params.is_empty()
                || flow.receiver_mode != etas_hir::HirReceiverMode::None
                || signature.params.len() > MAX_NODES
            {
                return None;
            }
            let inputs = flow
                .params
                .iter()
                .zip(&signature.params)
                .map(|(symbol, ty)| {
                    let Type::Primitive(kind) = project.type_store.get(*ty)? else {
                        return None;
                    };
                    Some((*symbol, *kind))
                })
                .collect::<Option<Vec<_>>>()?;
            let block = &project.hir.blocks[flow.body.as_block()?];
            let mut builder = Builder {
                project,
                literals,
                locals: inputs
                    .iter()
                    .enumerate()
                    .map(|(i, (symbol, _))| (*symbol, i))
                    .collect(),
                input_len: inputs.len(),
                instructions: Vec::new(),
                nodes: 0,
                saved_instructions: 0,
            };
            let (last, lets) = match block.final_expr {
                Some(value) => (value, block.stmts.as_slice()),
                None => {
                    let (last, prior) = block.stmts.split_last()?;
                    let HirStmt::Return {
                        value: Some(value), ..
                    } = project.hir.stmts[*last]
                    else {
                        return None;
                    };
                    (value, prior)
                }
            };
            for stmt in lets {
                let HirStmt::Let { pat, value, .. } = project.hir.stmts[*stmt] else {
                    return None;
                };
                let HirPat::Binding { symbol, .. } = project.hir.pats[pat] else {
                    return None;
                };
                let index = builder.expr(value)?;
                builder.locals.insert(symbol, index);
            }
            if project.types.expression_producer_type(last) != Some(signature.output)
                || project.types.existential_packs.contains_key(&last)
            {
                return None;
            }
            let output = match &project.hir.exprs[last] {
                HirExpr::Tuple { elems, .. } => Output::Tuple(
                    elems
                        .iter()
                        .map(|e| builder.expr(*e))
                        .collect::<Option<_>>()?,
                ),
                _ => Output::Number(builder.expr(last)?),
            };
            if builder.instructions.is_empty() || builder.nodes > MAX_NODES {
                return None;
            }
            Some((
                id,
                ArithmeticBody {
                    inputs: inputs.into_iter().map(|(_, kind)| kind).collect(),
                    work: (builder.instructions.len() + builder.saved_instructions) as u64,
                    instructions: builder.instructions,
                    output,
                },
            ))
        })
        .collect()
}

struct Builder<'a> {
    project: &'a CheckedProject,
    literals: &'a NumericLiterals,
    locals: HashMap<SymbolId, usize>,
    input_len: usize,
    instructions: Vec<Instruction>,
    nodes: usize,
    saved_instructions: usize,
}

impl Builder<'_> {
    fn power_of_two(&self, expr: HirExprId) -> Option<u32> {
        let (_, NumericValue::U128(n)) = self.literals.get(&expr)? else {
            return None;
        };
        n.is_power_of_two().then(|| n.trailing_zeros())
    }

    fn binary(&self, expr: HirExprId, operator: HirBinaryOp) -> Option<(HirExprId, HirExprId)> {
        let HirExpr::Binary { op, lhs, rhs, .. } = self.project.hir.exprs[expr] else {
            return None;
        };
        (op == operator && !self.project.types.existential_packs.contains_key(&expr))
            .then_some((lhs, rhs))
    }

    // x / 2^s + (x % 2^s) * 2^(32-s), with both reads of the same local.
    fn rotate32(&self, left: HirExprId, right: HirExprId) -> Option<(usize, u32)> {
        let (x, divisor) = self.binary(left, HirBinaryOp::Div)?;
        let (low, scale) = self.binary(right, HirBinaryOp::Mul)?;
        let (y, modulus) = self.binary(low, HirBinaryOp::Rem)?;
        let shift = self.power_of_two(divisor)?;
        if !(1..32).contains(&shift)
            || self.power_of_two(modulus)? != shift
            || self.power_of_two(scale)? != 32 - shift
        {
            return None;
        }
        let symbol = |expr| match &self.project.hir.exprs[expr] {
            HirExpr::Path(path) => match path.resolution {
                ResolveResult::Resolved(sym) => Some(sym),
                _ => None,
            },
            _ => None,
        };
        let source = symbol(x)?;
        if source != symbol(y)? {
            return None;
        }
        Some((*self.locals.get(&source)?, shift))
    }

    fn expr(&mut self, expr: HirExprId) -> Option<usize> {
        self.nodes += 1;
        if self.nodes > MAX_NODES || self.project.types.existential_packs.contains_key(&expr) {
            return None;
        }
        if !matches!(
            self.project
                .type_store
                .get(self.project.types.expression_producer_type(expr)?),
            Some(Type::Primitive(_) | Type::IntegerLiteral { .. })
        ) {
            return None;
        }
        let instruction = match &self.project.hir.exprs[expr] {
            HirExpr::Path(path) => {
                let ResolveResult::Resolved(symbol) = path.resolution else {
                    return None;
                };
                return self.locals.get(&symbol).copied();
            }
            HirExpr::Literal(_) => Instruction::Literal(self.literals.get(&expr)?.1),
            HirExpr::Binary { op, lhs, rhs, .. }
                if matches!(
                    op,
                    HirBinaryOp::Add
                        | HirBinaryOp::Sub
                        | HirBinaryOp::Mul
                        | HirBinaryOp::Div
                        | HirBinaryOp::Rem
                        | HirBinaryOp::BitXor
                ) =>
            {
                if *op == HirBinaryOp::Add
                    && let Some((input, shift)) = self.rotate32(*lhs, *rhs)
                {
                    self.saved_instructions += 6;
                    self.nodes += 8;
                    Instruction::RotateRight32 { input, shift }
                } else if matches!(op, HirBinaryOp::Div | HirBinaryOp::Rem)
                    && let Some(shift) = self.power_of_two(*rhs)
                {
                    let input = self.expr(*lhs)?;
                    self.saved_instructions += 1;
                    self.nodes += 1;
                    if *op == HirBinaryOp::Rem {
                        Instruction::MaskU128 {
                            input,
                            mask: (1u128 << shift) - 1,
                        }
                    } else {
                        Instruction::ShiftRightU128 { input, shift }
                    }
                } else {
                    Instruction::Binary(*op, self.expr(*lhs)?, self.expr(*rhs)?)
                }
            }
            _ => return None,
        };
        let register = self.input_len + self.instructions.len();
        self.instructions.push(instruction);
        Some(register)
    }
}

impl ArithmeticBody {
    pub(crate) fn evaluate(&self, args: &[InterpValue]) -> Option<InterpValue> {
        let mut registers = Vec::with_capacity(self.inputs.len() + self.instructions.len());
        if args.len() != self.inputs.len() {
            return None;
        }
        for (kind, arg) in self.inputs.iter().zip(args) {
            let InterpValue::Number(input) = arg else {
                return None;
            };
            if input.primitive() != *kind {
                return None;
            }
            registers.push(*input);
        }
        for instruction in &self.instructions {
            let result = match *instruction {
                Instruction::Literal(value) => value,
                Instruction::MaskU128 { input, mask } => {
                    let NumericValue::U128(x) = registers[input] else {
                        return None;
                    };
                    NumericValue::U128(x & mask)
                }
                Instruction::ShiftRightU128 { input, shift } => {
                    let NumericValue::U128(x) = registers[input] else {
                        return None;
                    };
                    NumericValue::U128(x >> shift)
                }
                Instruction::RotateRight32 { input, shift } => {
                    let NumericValue::U128(x) = registers[input] else {
                        return None;
                    };
                    let word = u32::try_from(x).ok()?;
                    NumericValue::U128(word.rotate_right(shift) as u128)
                }
                Instruction::Binary(op, a, b) => {
                    let (a, b) = (registers[a], registers[b]);
                    match op {
                        HirBinaryOp::Add => a.checked_add(b),
                        HirBinaryOp::Sub => a.checked_sub(b),
                        HirBinaryOp::Mul => a.checked_mul(b),
                        HirBinaryOp::Div => a.checked_div(b),
                        HirBinaryOp::Rem => a.checked_rem(b),
                        HirBinaryOp::BitXor => a.bit_xor(b),
                        _ => unreachable!(),
                    }
                    .ok()?
                }
            };
            registers.push(result);
        }
        Some(match &self.output {
            Output::Number(i) => InterpValue::Number(registers[*i]),
            Output::Tuple(indices) => InterpValue::Tuple(
                indices
                    .iter()
                    .map(|i| InterpValue::Number(registers[*i]))
                    .collect::<Vec<_>>()
                    .into(),
            ),
        })
    }

    pub(crate) fn work(&self) -> u64 {
        self.work
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_rotation_uses_one_instruction_and_preserves_wide_integer_execution() {
        let mut input = etas_frontend::ProjectInput::single_source(
            etas_frontend::SourceInput::anonymous(
                "module app; flow rotate(x: u128) -> u128 { return x / 128 + (x % 128) * 33554432; }",
            ),
        );
        input.options.entry_policy = etas_frontend::EntryPolicy::Optional;
        input.options.optimization_level = OptimizationLevel::O2;
        let result = etas_frontend::Frontend.check_project(input);
        let project = result.checked.expect("checked arithmetic fixture");
        let programs = prepare(&project, &numeric_literals(&project));
        let body = programs
            .values()
            .find(|p| {
                matches!(
                    p.instructions.as_slice(),
                    [Instruction::RotateRight32 { shift: 7, .. }]
                )
            })
            .expect("selected 32-bit rotate");
        assert_eq!(body.work(), 7);
        let run = |n| body.evaluate(&[InterpValue::Number(NumericValue::U128(n))]);
        assert_eq!(
            run(0x12345678),
            Some(InterpValue::Number(NumericValue::U128(
                0x12345678_u32.rotate_right(7) as u128
            )))
        );
        assert!(run(u128::MAX).is_none());
    }
}
