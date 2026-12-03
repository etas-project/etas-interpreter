//! Evaluation of optional numeric forms emitted by the checked HIR kernel pass.
mod control;
mod words;
use crate::value::{InterpValue, NumericValue};
pub(super) use etas_frontend::kernels::NumericLiterals;
use etas_frontend::kernels::{ArithmeticBody, ArithmeticPrograms, Instruction, Output};
use etas_hir::HirBinaryOp;

pub(super) fn numeric_literals(project: &etas_frontend::CheckedProject) -> NumericLiterals {
    etas_frontend::kernels::numeric_literals(&project.hir, &project.types, &project.type_store)
}
pub(crate) fn read_byte_piece(
    reader: &etas_frontend::kernels::byte_cursor::BytePiece,
    bytes: &[u8],
    at: usize,
) -> Option<(char, usize)> {
    let data = bytes.get(at..)?;
    let first = *data.first()?;
    let case = reader.cases.iter().find(|c| u16::from(first) < c.below)?;
    let mut bits = 0;
    for lane in &case.lanes {
        bits += u32::from(data.get(usize::from(lane.offset))? & lane.mask) * lane.scale;
    }
    Some((char::from_u32(bits)?, usize::from(case.stride)))
}
pub(crate) trait ExecuteArithmetic {
    fn permits_inlining(&self, residual: &super::residual::PreparedResidualPlans) -> bool;
    fn run(
        &self,
        args: &[InterpValue],
        programs: &ArithmeticPrograms,
        residual: &super::residual::PreparedResidualPlans,
    ) -> Option<(InterpValue, u64)>;
    fn evaluate_metered(&self, args: &[InterpValue]) -> Option<(InterpValue, u64)>;
    fn evaluate(&self, args: &[InterpValue]) -> Option<InterpValue>;
}
impl ExecuteArithmetic for ArithmeticBody {
    fn permits_inlining(&self, residual: &super::residual::PreparedResidualPlans) -> bool {
        match &self.output {
            Output::Words(k) => {
                residual.is_empty() || k.callees.iter().all(|id| residual.scope(*id).is_none())
            }
            _ => true,
        }
    }
    fn run(
        &self,
        args: &[InterpValue],
        programs: &ArithmeticPrograms,
        residual: &super::residual::PreparedResidualPlans,
    ) -> Option<(InterpValue, u64)> {
        if !self.permits_inlining(residual) {
            return None;
        }
        if let Output::Calls(body) = &self.output {
            let mut region = control::Region::new(programs, residual);
            let v = region.evaluate(body, args.to_vec())?;
            return Some((v, region.work));
        }
        self.evaluate_metered(args)
    }
    fn evaluate_metered(&self, args: &[InterpValue]) -> Option<(InterpValue, u64)> {
        match &self.output {
            Output::Words(k) => words::run(k, args, self.work),
            Output::ByteCursor(_) | Output::Reductions(_) => None,
            Output::BytePiece(reader) => {
                let [InterpValue::Bytes(bytes), at] = args else {
                    return None;
                };
                let (scalar, stride) = read_byte_piece(reader, bytes, at.as_number()?.as_usize()?)?;
                Some((
                    InterpValue::Tuple(
                        vec![
                            InterpValue::String(scalar.to_string().into()),
                            InterpValue::usize(stride),
                        ]
                        .into(),
                    ),
                    stride as u64 * 4,
                ))
            }
            Output::ByteTableSum(k) => {
                let bytes = |pos| match args.get(pos)? {
                    InterpValue::Bytes(data) => Some(data),
                    _ => None,
                };
                let array = |pos| match args.get(pos)? {
                    InterpValue::Array(data) => Some(data.borrow()),
                    _ => None,
                };
                let start = args.get(k.start)?.as_number()?.as_usize()?;
                let end = args.get(k.end)?.as_number()?.as_usize()?;
                let mut state = args.get(k.initial)?.as_number()?.as_usize()?;
                let InterpValue::Number(NumericValue::USize(factor)) = args.get(k.factor)? else {
                    return None;
                };
                let result = |total, state| {
                    InterpValue::Tuple(
                        vec![
                            InterpValue::Number(NumericValue::USize(total)),
                            InterpValue::usize(state),
                        ]
                        .into(),
                    )
                };
                if start >= end {
                    return Some((result(0, state), 1));
                }
                if end - start > 4096 {
                    return None;
                }
                let input = bytes(k.bytes)?.get(start..end)?;
                let (hi, lo) = (bytes(k.high)?, bytes(k.low)?);
                let (bases, weights) = (array(k.bases)?, array(k.weights)?);
                let mut total = 0u64;
                for &byte in input {
                    let base = bases.get(state)?.as_number()?.as_usize()?;
                    let edge = base.checked_add(usize::from(byte))?;
                    let high = u64::from(*hi.get(edge)?).checked_sub(k.bias_high)?;
                    let low = u64::from(*lo.get(edge)?).checked_sub(k.bias_low)?;
                    state = high
                        .checked_mul(k.radix)?
                        .checked_add(low)?
                        .try_into()
                        .ok()?;
                    let InterpValue::Number(NumericValue::USize(weight)) = weights.get(state)?
                    else {
                        return None;
                    };
                    total = total.checked_mul(*factor)?.checked_add(*weight)?;
                }
                Some((result(total, state), 1 + 30 * input.len() as u64))
            }
            Output::ByteWeightSum(kernel) => {
                let InterpValue::Bytes(bytes) = args.get(kernel.bytes)? else {
                    return None;
                };
                let InterpValue::Array(weights) = args.get(kernel.weights)? else {
                    return None;
                };
                let start = args.get(kernel.start)?.as_number()?.as_usize()?;
                let end = args.get(kernel.end)?.as_number()?.as_usize()?;
                if start >= end {
                    return Some((InterpValue::usize(0), 1));
                }
                if end - start > 4096 {
                    return None;
                }
                let weights = weights.borrow();
                let mut total = 0_u64;
                for b in bytes.get(start..end)? {
                    let InterpValue::Number(NumericValue::USize(weight)) =
                        weights.get(usize::from(*b))?
                    else {
                        return None;
                    };
                    total = total.checked_add(*weight)?;
                }
                Some((
                    InterpValue::Number(NumericValue::USize(total)),
                    1 + 12 * (end - start) as u64,
                ))
            }
            _ => self.evaluate(args).map(|v| (v, self.work)),
        }
    }
    fn evaluate(&self, args: &[InterpValue]) -> Option<InterpValue> {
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
            Output::Words(_)
            | Output::Calls(_)
            | Output::ByteTableSum(_)
            | Output::ByteWeightSum(_)
            | Output::BytePiece(_)
            | Output::ByteCursor(_)
            | Output::Reductions(_) => unreachable!(),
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use etas_frontend::OptimizationLevel;

    #[test]
    fn checked_tuple_calls_round_trip_as_a_word_plan() {
        let mut input =
            etas_frontend::ProjectInput::single_source(etas_frontend::SourceInput::anonymous(
                r#"module app;
                flow turn(x: u128, y: u128) -> (u128, u128) {
                    let z = (x + y) % 4294967296;
                    return (z, z ^ y);
                }
                flow twice(pair: (u128, u128)) -> (u128, u128) {
                    let (x, y) = pair;
                    let (a, b) = turn(x, y);
                    return turn(a, b);
                }"#,
            ));
        input.options.entry_policy = etas_frontend::EntryPolicy::Optional;
        input.options.optimization_level = OptimizationLevel::O2;
        let project = etas_frontend::Frontend
            .check_project(input)
            .checked
            .expect("checked tuple calls");
        let plans = &project.kernels;
        let plan = plans
            .values()
            .find(|plan| matches!(plan.output, Output::Words(_)))
            .expect("inlined tuple calls");
        let bytes = super::super::pipeline::encode(plan).unwrap();
        let restored: ArithmeticBody = super::super::pipeline::decode(&bytes).unwrap();
        let number = |n| InterpValue::Number(NumericValue::U128(n));
        let pair = |a, b| InterpValue::Tuple(vec![number(a), number(b)].into());
        let (result, work) = restored
            .evaluate_metered(&[pair(u32::MAX as u128, 1)])
            .unwrap();
        assert_eq!(result, pair(1, 0));
        assert!(work > 0);
    }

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
        let programs = &project.kernels;
        let body = programs
            .values()
            .find(|p| {
                matches!(
                    p.instructions.as_slice(),
                    [Instruction::RotateRight32 { shift: 7, .. }]
                )
            })
            .expect("selected 32-bit rotate");
        assert_eq!(body.work, 7);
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
