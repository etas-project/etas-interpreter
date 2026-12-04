//! Direct execution edges and the Host/intrinsic dispatch decisions local to each body.
use super::{CheckedStdIntrinsicCall, StdIntrinsicIdentity};
use crate::plan::readiness::HostServiceCheck;
use etas_frontend::{CheckedCallableRoot as Root, CheckedProject};
use etas_hir::{
    ExprView, HirExpr, HirExprId, HirItemId, HirVisitor, ResolveResult, SymbolId, walk_expr_tree,
    walk_item,
};
use etas_std::StdIntrinsicId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default, Debug, Serialize, Deserialize)]
pub(super) struct CallGraph {
    nodes: BTreeMap<Root, Result<Node, String>>,
}
#[derive(Debug, Serialize, Deserialize)]
struct Node {
    calls: Box<[HirItemId]>,
    intrinsics: Box<[StdIntrinsicId]>,
    reflection: bool,
    late_bound: bool,
}

pub(in crate::plan) struct CallableSites {
    pub(in crate::plan) items: BTreeSet<HirItemId>,
    pub(super) intrinsics: HashSet<StdIntrinsicId>,
    pub(super) reflection: bool,
    pub(in crate::plan) service_check: HostServiceCheck,
}

impl CallGraph {
    pub(super) fn lower(
        project: &CheckedProject,
        facts: &etas_effects::EffectFacts,
        summaries: &HashMap<HirItemId, etas_effects::EffectSummary>,
        methods: &HashMap<HirExprId, CheckedStdIntrinsicCall>,
        intrinsics: &HashMap<SymbolId, StdIntrinsicIdentity>,
    ) -> Self {
        let mut graph = Self::default();
        let mut pending: Vec<_> = summaries
            .keys()
            .copied()
            .map(Root::Item)
            .chain(facts.latent_effects.keys().copied().map(Root::Lambda))
            .chain(
                facts
                    .std_callable_values
                    .keys()
                    .copied()
                    .map(Root::StdReference),
            )
            .chain(
                project
                    .hir
                    .parameter_defaults
                    .keys()
                    .copied()
                    .map(Root::ParameterDefault),
            )
            .collect();
        let view = project.hir.view();
        while let Some(root) = pending.pop() {
            let std::collections::btree_map::Entry::Vacant(entry) = graph.nodes.entry(root) else {
                continue;
            };
            let node = (|| {
                let edges = project
                    .checked_execution_dependencies(root)
                    .map_err(|e| e.to_string())?;
                let mut body = Body {
                    project,
                    methods,
                    intrinsics,
                    used: Default::default(),
                    reflection: false,
                    late_bound: false,
                    error: None,
                };
                let mut expressions = edges.default_expressions;
                match root {
                    Root::Item(item) => walk_item(&view, item, &mut body),
                    Root::Lambda(expr) | Root::StdReference(expr) => {
                        expressions.insert(expr);
                    }
                    Root::ParameterDefault(_) => {} // its defining expression is among the defaults
                }
                for expr in expressions {
                    walk_expr_tree(&view, expr, &mut body);
                }
                if let Some(reason) = body.error {
                    return Err(reason);
                }
                pending.extend(edges.items.iter().copied().map(Root::Item));
                Ok(Node {
                    calls: edges.items.into_iter().collect(),
                    intrinsics: body.used.into_iter().collect(),
                    reflection: body.reflection,
                    late_bound: body.late_bound,
                })
            })();
            entry.insert(node);
        }
        graph
    }

    pub(super) fn select(&self, root: Root) -> Result<CallableSites, String> {
        let mut sites = CallableSites {
            items: Default::default(),
            intrinsics: Default::default(),
            reflection: false,
            service_check: HostServiceCheck::Preflight,
        };
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            if let Root::Item(item) = node
                && !sites.items.insert(item)
            {
                continue;
            }
            let body = self
                .nodes
                .get(&node)
                .ok_or_else(|| format!("missing execution graph node for {node:?}"))?
                .as_ref()
                .map_err(Clone::clone)?;
            pending.extend(body.calls.iter().copied().map(Root::Item));
            sites.intrinsics.extend(body.intrinsics.iter().copied());
            sites.reflection |= body.reflection;
            if body.late_bound {
                sites.service_check = HostServiceCheck::EscapedBoundary;
            }
        }
        Ok(sites)
    }
}
struct Body<'a> {
    project: &'a CheckedProject,
    methods: &'a HashMap<HirExprId, CheckedStdIntrinsicCall>,
    intrinsics: &'a HashMap<SymbolId, StdIntrinsicIdentity>,
    used: BTreeSet<StdIntrinsicId>,
    reflection: bool,
    late_bound: bool,
    error: Option<String>,
}
impl<'v, 'h> HirVisitor<'v, 'h> for Body<'_> {
    fn enter_expr(&mut self, expr: ExprView<'v, 'h>) {
        if matches!(expr.data(), HirExpr::Reflect(_)) {
            self.reflection = true;
        }
        if let Some(call) = self.methods.get(&expr.id()) {
            self.used.insert(call.identity.intrinsic);
        }
        if let HirExpr::Path(path) = expr.data()
            && let ResolveResult::Resolved(symbol) = path.resolution
            && let Some(identity) = self.intrinsics.get(&symbol)
        {
            self.used.insert(identity.intrinsic);
        }
        match crate::plan::readiness::late_bound(self.project, expr) {
            Ok(late_bound) => self.late_bound |= late_bound,
            Err(reason) => self.error = Some(reason.into()),
        }
    }
}
