//! A node supplies a type-family ID and a page-local offset into the edge list.
//! Select the smallest lossless width for each column once per installed page.
use super::Node;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug)]
pub(in crate::plan::type_operands) enum Nodes {
    Building(Vec<Node>),
    Installed {
        len: usize,
        families: Column,
        starts: Column,
    },
}

impl Default for Nodes {
    fn default() -> Self {
        Self::Building(Vec::new())
    }
}

#[derive(Debug)]
pub(in crate::plan::type_operands) enum Column {
    Constant(u32),
    Bytes(u32, Box<[u8]>),
    Words(u32, Box<[u16]>),
    Full(Box<[u32]>),
}

impl Column {
    fn pack(rows: &[Node], value: impl Fn(&Node) -> u32) -> Self {
        let Some(first) = rows.first() else {
            return Self::Constant(0);
        };
        let (mut lo, mut hi) = (value(first), value(first));
        for row in &rows[1..] {
            let x = value(row);
            lo = lo.min(x);
            hi = hi.max(x);
        }
        match hi - lo {
            0 => Self::Constant(lo),
            1..=255 => Self::Bytes(lo, rows.iter().map(|n| (value(n) - lo) as u8).collect()),
            256..=65535 => Self::Words(lo, rows.iter().map(|n| (value(n) - lo) as u16).collect()),
            _ => Self::Full(rows.iter().map(value).collect()),
        }
    }
    fn at(&self, i: usize) -> u32 {
        match self {
            Self::Constant(x) => *x,
            Self::Bytes(base, data) => base + u32::from(data[i]),
            Self::Words(base, data) => base + u32::from(data[i]),
            Self::Full(data) => data[i],
        }
    }
}

impl Nodes {
    pub(in crate::plan::type_operands) fn push(&mut self, node: Node) {
        let Self::Building(rows) = self else {
            unreachable!("only lowering appends type operands")
        };
        rows.push(node);
    }
    pub(super) fn finish(&mut self) {
        if let Self::Building(rows) = self {
            *self = Self::pack(rows);
        }
    }
    fn pack(rows: &[Node]) -> Self {
        Self::Installed {
            len: rows.len(),
            families: Column::pack(rows, |r| r.family),
            starts: Column::pack(rows, |r| r.start),
        }
    }
    pub(super) fn get(&self, i: usize) -> Option<Node> {
        match self {
            Self::Building(rows) => rows.get(i).copied(),
            Self::Installed {
                len,
                families,
                starts,
            } => (i < *len).then(|| Node {
                family: families.at(i),
                start: starts.at(i),
            }),
        }
    }
}
impl Serialize for Nodes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Building(rows) => rows.serialize(s),
            Self::Installed { len, .. } => s.collect_seq((0..*len).map(|i| self.get(i).unwrap())),
        }
    }
}
impl<'de> Deserialize<'de> for Nodes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let rows = Vec::<Node>::deserialize(d)?;
        Ok(Self::pack(&rows))
    }
}
