use crate::value::{ArrayValue, InterpValue as V, NumericValue as N};
use etas_frontend::kernels::words::*;
use etas_types::PrimitiveType as P;
fn read<'a>(input: &Input, args: &'a [V]) -> Option<&'a V> {
    let mut v = args.get(input.arg)?;
    for step in &input.steps {
        v = match (step, v) {
            (Step::Tuple(n, width), V::Tuple(fields)) if fields.len() == *width => {
                fields.get(*n)?
            }
            (Step::Element(n), V::Array(values)) => values.borrow().get(*n)?,
            _ => return None,
        }
    }
    Some(v)
}

#[inline]
fn execute(group: &AddRotateGroup, r: &mut [u32; MAX_REGS], dest: usize) {
    let a = r[group.left as usize]
        .wrapping_add(r[group.right as usize])
        .wrapping_add(r[group.extra as usize]);
    r[dest] = a;
    let b = (r[group.xor1 as usize] ^ a).rotate_right(group.shift1);
    r[dest + 1] = b;
    let c = r[group.add as usize].wrapping_add(b);
    r[dest + 2] = c;
    r[dest + 3] = (r[group.xor2 as usize] ^ c).rotate_right(group.shift2);
}

pub(super) fn run(kernel: &Kernel, args: &[V], body_work: u64) -> Option<(V, u64)> {
    let iterations = match &kernel.fold {
        None => 1,
        Some(fold) => {
            let V::Number(N::USize(count)) = args.get(fold.count)? else {
                return None;
            };
            if *count == 0 {
                return Some((args.get(fold.seed)?.clone(), 1));
            }
            // Keep a single unsuspended numeric region bounded. Larger folds
            // use their normal HIR loop and its scheduler safe points.
            if *count > 32 {
                return None;
            }
            *count as u32
        }
    };
    let mut r = [0u32; MAX_REGS];
    let mut carried = [0u32; MAX_CARRY];
    for index in 0..iterations {
        for segment in &kernel.code {
            let (start, ops) = match segment {
                Segment::AddRotates { start, groups } => {
                    let mut dest = *start as usize;
                    for group in groups {
                        execute(group, &mut r, dest);
                        dest += 4;
                    }
                    continue;
                }
                Segment::Scalar { start, ops } => (*start as usize, ops),
            };
            for (n, op) in ops.iter().enumerate() {
                let dest = start + n;
                let get = |i: Reg| r[i as usize];
                r[dest] = match *op {
                    Op::Read(i) => {
                        let (input, kind) = &kernel.inputs[i as usize];
                        if let Some(fold) = &kernel.fold
                            && input.arg == args.len()
                        {
                            let [Step::Element(n)] = input.steps.as_slice() else {
                                return None;
                            };
                            if index == 0 {
                                let V::Array(seed) = args.get(fold.seed)? else {
                                    return None;
                                };
                                let V::Number(N::U128(x)) = seed.borrow().get(*n)? else {
                                    return None;
                                };
                                u32::try_from(*x).ok()?
                            } else {
                                let Shape::Array(out) = &kernel.output else {
                                    return None;
                                };
                                if *n >= out.len() {
                                    return None;
                                }
                                *carried.get(*n)?
                            }
                        } else {
                            match (read(input, args)?, kind) {
                                (V::Number(N::U128(x)), P::U128) => u32::try_from(*x).ok()?,
                                (V::Number(N::USize(x)), P::USize) => u32::try_from(*x).ok()?,
                                (V::Bool(x), P::Bool) => u32::from(*x),
                                _ => return None,
                            }
                        }
                    }
                    Op::LoadLe32 { bytes, offset } => {
                        let V::Bytes(data) = args.get(bytes)? else {
                            return None;
                        };
                        let from = get(offset) as usize;
                        u32::from_le_bytes(data.get(from..)?.first_chunk::<4>().copied()?)
                    }
                    Op::Const(x) => x,
                    Op::Index => index,
                    Op::Equal(a, b) => u32::from(get(a) == get(b)),
                    Op::Add(a, b) => get(a).checked_add(get(b))?,
                    Op::Mul(a, b) => get(a).checked_mul(get(b))?,
                    Op::WrapAdd(a, b) => get(a).wrapping_add(get(b)),
                    Op::WrapAdd3(a, b, c) => get(a).wrapping_add(get(b)).wrapping_add(get(c)),
                    Op::Xor(a, b) => get(a) ^ get(b),
                    Op::Rotate(a, n) => get(a).rotate_right(n),
                    Op::XorRotate(a, b, n) => (get(a) ^ get(b)).rotate_right(n),
                    Op::Mask(a, mask) => get(a) & mask,
                    Op::Shr(a, n) => get(a).checked_shr(n).unwrap_or(0),
                    Op::Select(a, yes, no) => {
                        if get(a) != 0 {
                            yes
                        } else {
                            no
                        }
                    }
                };
            }
        }
        if index + 1 < iterations {
            let Shape::Array(out) = &kernel.output else {
                return None;
            };
            for (dest, reg) in carried.get_mut(..out.len())?.iter_mut().zip(out) {
                *dest = r[*reg as usize];
            }
        }
    }
    let value = |n: &Reg| V::Number(N::U128(r[*n as usize] as u128));
    let output = match &kernel.output {
        Shape::Word(n) => value(n),
        Shape::Bytes(ns) => V::Bytes(
            ns.iter()
                .map(|n| r[*n as usize] as u8)
                .collect::<Vec<_>>()
                .into(),
        ),
        Shape::Tuple(ns) => V::Tuple(ns.iter().map(value).collect::<Vec<_>>().into()),
        Shape::Array(ns) => V::Array(ArrayValue::new(ns.iter().map(value).collect())),
    };
    Some((output, body_work * u64::from(iterations)))
}
