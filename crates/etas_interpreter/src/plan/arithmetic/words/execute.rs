use super::*;

// A chain of modular add / XOR-rotate pairs needs one dispatch for the
// entire run. Its SSA destinations (including intermediate results) stay live.
#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Segment {
    Scalar {
        start: Reg,
        ops: Vec<Op>,
    },
    AddRotates {
        start: Reg,
        groups: Vec<AddRotateGroup>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AddRotateGroup {
    left: Reg,
    right: Reg,
    extra: Reg,
    xor1: Reg,
    add: Reg,
    xor2: Reg,
    shift1: u32,
    shift2: u32,
}
impl AddRotateGroup {
    fn select(ops: &[Op], i: usize) -> Option<Self> {
        let [
            Op::WrapAdd3(left, right, extra),
            Op::XorRotate(a, b, shift1),
            Op::WrapAdd(c, d),
            Op::XorRotate(e, f, shift2),
        ] = *ops.get(i..i + 4)?
        else {
            return None;
        };
        let other = |a, b, dest| {
            if a == dest {
                Some(b)
            } else if b == dest {
                Some(a)
            } else {
                None
            }
        };
        let first = i as Reg;
        Some(Self {
            left,
            right,
            extra,
            xor1: other(a, b, first)?,
            add: other(c, d, first + 1)?,
            xor2: other(e, f, first + 2)?,
            shift1,
            shift2,
        })
    }
    #[inline]
    fn execute(&self, r: &mut [u32; MAX_REGS], dest: usize) {
        let a = r[self.left as usize]
            .wrapping_add(r[self.right as usize])
            .wrapping_add(r[self.extra as usize]);
        r[dest] = a;
        let b = (r[self.xor1 as usize] ^ a).rotate_right(self.shift1);
        r[dest + 1] = b;
        let c = r[self.add as usize].wrapping_add(b);
        r[dest + 2] = c;
        r[dest + 3] = (r[self.xor2 as usize] ^ c).rotate_right(self.shift2);
    }
}
pub(super) fn segments(ops: &[Op]) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        let start = i as Reg;
        if let Some(group) = AddRotateGroup::select(ops, i) {
            let mut groups = vec![group];
            i += 4;
            while let Some(next) = AddRotateGroup::select(ops, i) {
                groups.push(next);
                i += 4;
            }
            segments.push(Segment::AddRotates { start, groups });
        } else {
            i += 1;
            while i < ops.len() && AddRotateGroup::select(ops, i).is_none() {
                i += 1;
            }
            segments.push(Segment::Scalar {
                start,
                ops: ops[start as usize..i].to_vec(),
            });
        }
    }
    segments
}
impl Kernel {
    pub(in super::super) fn allows(
        &self,
        residual: &crate::plan::residual::PreparedResidualPlans,
    ) -> bool {
        residual.is_empty()
            || self
                .callees
                .iter()
                .all(|item| residual.scope(*item).is_none())
    }

    pub(in super::super) fn run(&self, args: &[V], body_work: u64) -> Option<(V, u64)> {
        let iterations = match &self.fold {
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
            for segment in &self.code {
                let (start, ops) = match segment {
                    Segment::AddRotates { start, groups } => {
                        let mut dest = *start as usize;
                        for group in groups {
                            group.execute(&mut r, dest);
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
                            let (input, kind) = &self.inputs[i as usize];
                            if let Some(fold) = &self.fold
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
                                    let Shape::Array(out) = &self.output else {
                                        return None;
                                    };
                                    if *n >= out.len() {
                                        return None;
                                    }
                                    *carried.get(*n)?
                                }
                            } else {
                                match (input.read(args)?, kind) {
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
                let Shape::Array(out) = &self.output else {
                    return None;
                };
                for (dest, reg) in carried.get_mut(..out.len())?.iter_mut().zip(out) {
                    *dest = r[*reg as usize];
                }
            }
        }
        let value = |n: &Reg| V::Number(N::U128(r[*n as usize] as u128));
        let output = match &self.output {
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
}
