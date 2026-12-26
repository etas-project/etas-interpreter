//! Inline routes are keyed by checked expression ID. Store the common tags in
//! bitmaps; only a local read or a scalar loop has an operand.
use super::{scalar_loop::ScalarLoop, types::ExpressionRoute};
use etas_hir::{HirExprId, ImageMap, SymbolId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default, Debug)]
struct Block {
    page: u32,
    first_local: usize,
    literal: u64,
    shallow: u64,
    local: u64,
    tool: u64,
}

#[derive(Default, Debug)]
pub(crate) struct ExpressionRoutes {
    blocks: Vec<Block>,
    locals: Vec<SymbolId>,
    loops: BTreeMap<HirExprId, Box<ScalarLoop>>,
}

impl ExpressionRoutes {
    fn from_sorted(rows: impl IntoIterator<Item = (HirExprId, ExpressionRoute)>) -> Self {
        let mut table = Self::default();
        for (id, route) in rows {
            if let ExpressionRoute::ScalarLoop(plan) = route {
                table.loops.insert(id, plan);
                continue;
            }
            let page = id.0 / 64;
            if table.blocks.last().is_none_or(|b| b.page != page) {
                table.blocks.push(Block {
                    page,
                    first_local: table.locals.len(),
                    ..Block::default()
                });
            }
            let block = table.blocks.last_mut().unwrap();
            let mask = 1u64 << (id.0 % 64);
            match route {
                ExpressionRoute::Literal => block.literal |= mask,
                ExpressionRoute::Shallow => block.shallow |= mask,
                ExpressionRoute::Local(symbol) => {
                    block.local |= mask;
                    table.locals.push(symbol);
                }
                ExpressionRoute::ToolReference => block.tool |= mask,
                ExpressionRoute::ScalarLoop(_) => unreachable!(),
            }
        }
        table.blocks.shrink_to_fit();
        table.locals.shrink_to_fit();
        table
    }

    pub(crate) fn get(&self, id: &HirExprId) -> Option<ExpressionRoute<&ScalarLoop>> {
        let page = id.0 / 64;
        let direct = self.blocks.get(page as usize).filter(|b| b.page == page);
        let block = direct.or_else(|| {
            let i = self.blocks.binary_search_by_key(&page, |b| b.page).ok()?;
            self.blocks.get(i)
        });
        block
            .and_then(|b| self.read(b, 1u64 << (id.0 % 64)))
            .or_else(|| {
                self.loops
                    .get(id)
                    .map(|plan| ExpressionRoute::ScalarLoop(plan.as_ref()))
            })
    }

    fn read(&self, b: &Block, mask: u64) -> Option<ExpressionRoute<&ScalarLoop>> {
        if b.local & mask != 0 {
            let offset = (b.local & (mask - 1)).count_ones() as usize;
            Some(ExpressionRoute::Local(self.locals[b.first_local + offset]))
        } else if b.literal & mask != 0 {
            Some(ExpressionRoute::Literal)
        } else if b.shallow & mask != 0 {
            Some(ExpressionRoute::Shallow)
        } else if b.tool & mask != 0 {
            Some(ExpressionRoute::ToolReference)
        } else {
            None
        }
    }

    pub(crate) fn remove_folded(&mut self, ids: &HashSet<HirExprId>) {
        let mut next_local = 0;
        for b in &mut self.blocks {
            let mut present = b.literal | b.shallow | b.local | b.tool;
            let mut old_local = b.first_local;
            b.first_local = next_local;
            while present != 0 {
                let pos = present.trailing_zeros();
                let bit = 1u64 << pos;
                let keep = !ids.contains(&HirExprId(b.page * 64 + pos));
                if b.local & bit != 0 {
                    if keep {
                        self.locals[next_local] = self.locals[old_local];
                        next_local += 1;
                    }
                    old_local += 1;
                }
                if !keep {
                    b.literal &= !bit;
                    b.shallow &= !bit;
                    b.local &= !bit;
                    b.tool &= !bit;
                }
                present &= present - 1;
            }
        }
        self.locals.truncate(next_local);
        self.blocks
            .retain(|b| b.literal | b.shallow | b.local | b.tool != 0);
        self.loops.retain(|id, _| !ids.contains(id));
    }
}

impl From<HashMap<HirExprId, ExpressionRoute>> for ExpressionRoutes {
    fn from(map: HashMap<HirExprId, ExpressionRoute>) -> Self {
        let mut rows: Vec<_> = map.into_iter().collect();
        rows.sort_unstable_by_key(|row| row.0);
        Self::from_sorted(rows)
    }
}

impl Serialize for ExpressionRoutes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut rows = Vec::new();
        for b in &self.blocks {
            let mut mask = b.literal | b.shallow | b.local | b.tool;
            while mask != 0 {
                let pos = mask.trailing_zeros();
                rows.push((
                    HirExprId(b.page * 64 + pos),
                    self.read(b, 1u64 << pos).unwrap(),
                ));
                mask &= mask - 1;
            }
        }
        if !self.loops.is_empty() {
            rows.extend(
                self.loops
                    .iter()
                    .map(|(&id, plan)| (id, ExpressionRoute::ScalarLoop(plan.as_ref()))),
            );
            rows.sort_unstable_by_key(|row| row.0);
        }
        etas_hir::serialize_sorted_image_map(&rows, s)
    }
}

impl<'de> Deserialize<'de> for ExpressionRoutes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let image = ImageMap::<HirExprId, ExpressionRoute>::deserialize(d)?;
        Ok(Self::from_sorted(image.into_sorted_rows()))
    }
}
