//! Value ABI operands attached to HIR sites. No inference or method facts are
//! retained: these are handles into the emitted value layouts and dictionaries.
use etas_frontend::CheckedProject;
use etas_hir::{HirExprId, HirPatId, HirTypeId};
use etas_types::{KnownStdTypes, TypeId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct ValueSites {
    expressions: Vec<(HirExprId, TypeId)>,
    generic_sites: std::collections::BTreeMap<HirExprId, u8>,
    reflection_sites: std::collections::BTreeMap<HirExprId, ReflectionSite>,
    tool_sites: std::collections::BTreeSet<HirExprId>,
    tools: std::collections::BTreeMap<etas_hir::SymbolId, Result<(String, String), String>>,
    patterns: Vec<(HirPatId, TypeId)>,
    type_arguments: Vec<(HirTypeId, TypeId)>,
    trusted_literals: Vec<HirExprId>,
    parametric_continuations: Vec<HirExprId>,
    named_types: std::collections::BTreeMap<String, TypeId>,
    pub known: KnownStdTypes,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReflectionSite {
    pub target: etas_types::CheckedReflectionTarget,
    pub descriptor_type: TypeId,
}

fn ordered<K: Ord, V>(values: impl IntoIterator<Item = (K, V)>) -> Vec<(K, V)> {
    let mut values: Vec<_> = values.into_iter().collect();
    values.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    values
}

fn lookup<K: Ord + Copy>(values: &[(K, TypeId)], key: K) -> Option<&TypeId> {
    values
        .binary_search_by_key(&key, |(id, _)| *id)
        .ok()
        .map(|index| &values[index].1)
}

impl ValueSites {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let mut trusted_literals: Vec<_> = project.types.trusted_literals.iter().copied().collect();
        trusted_literals.sort_unstable();
        let mut named_types = std::collections::BTreeMap::new();
        for symbol in project.symbols.iter() {
            let etas_hir::SymbolDef::ImportAlias { path, .. } = &symbol.def else {
                continue;
            };
            let ty = match project.types.symbol_types.get(&symbol.id) {
                Some(etas_types::SymbolTypeFact::Type { constructor })
                | Some(etas_types::SymbolTypeFact::NominalType { constructor, .. }) => {
                    TypeId(constructor.0)
                }
                Some(etas_types::SymbolTypeFact::TypeAlias { target, .. }) => *target,
                _ => continue,
            };
            named_types.entry(path.join(".")).or_insert(ty);
        }
        for (id, ty) in project.type_store.iter() {
            let name = match ty {
                etas_types::Type::Nominal(ty) => &ty.name,
                etas_types::Type::Enum(ty) => &ty.name,
                etas_types::Type::Named(ty) => &ty.name,
                _ => continue,
            };
            named_types.entry(name.clone()).or_insert(id);
        }
        let tool_sites = project
            .hir
            .exprs
            .iter()
            .filter_map(|(expr, _)| {
                (etas_types::source_execution::call_target(&project.hir, &project.types, expr)
                    == Some(etas_std::StdExecutionRole::ToolReference)
                    || project
                        .types
                        .std_intrinsic_calls
                        .get(&expr)
                        .is_some_and(|call| {
                            call.intrinsic == etas_std::intrinsic::runtime::TOOL_REFERENCE
                        }))
                .then_some(expr)
            })
            .collect();
        let tool_symbols: Vec<_> = project
            .types
            .symbol_types
            .iter()
            .filter_map(|(&symbol, ty)| {
                matches!(ty, etas_types::SymbolTypeFact::Tool { .. }).then_some(symbol)
            })
            .collect();
        let tools = if tool_symbols.is_empty() {
            Default::default()
        } else {
            let catalog = super::super::standard_library::catalog(project);
            let syntax = etas_frontend::code::service::NativeCodeSyntaxOperations::default();
            tool_symbols
                .into_iter()
                .map(|symbol| {
                    let identity = catalog.as_ref().map_err(Clone::clone).and_then(|catalog| {
                        catalog
                            .tool_reference_for_symbol(symbol, &syntax)
                            .map(|(identity, revision)| {
                                (
                                    identity.fingerprint().to_string(),
                                    revision.key().fingerprint().to_string(),
                                )
                            })
                            .map_err(|error| error.to_string())
                    });
                    (symbol, identity)
                })
                .collect()
        };
        Self {
            generic_sites: project
                .types
                .generic_instantiations
                .iter()
                .map(|(&expr, fact)| {
                    (
                        expr,
                        1 | (u8::from(!fact.type_bindings.is_empty()) << 1)
                            | (u8::from(!fact.effect_row_bindings.is_empty()) << 2),
                    )
                })
                .collect(),
            reflection_sites: project
                .types
                .reflections
                .iter()
                .map(|(&expr, fact)| {
                    (
                        expr,
                        ReflectionSite {
                            target: fact.target.clone(),
                            descriptor_type: fact.descriptor_type,
                        },
                    )
                })
                .collect(),
            tools,
            tool_sites,
            expressions: ordered(project.types.expr_types.iter().map(|(&id, &ty)| (id, ty))),
            patterns: ordered(
                project
                    .types
                    .pattern_types
                    .iter()
                    .map(|(&id, &ty)| (id, ty)),
            ),
            type_arguments: ordered(project.types.type_refs.iter().map(|(&id, &ty)| (id, ty))),
            trusted_literals,
            parametric_continuations: project
                .hir
                .exprs
                .iter()
                .filter_map(|(expr, _)| {
                    compiler_parametric_continuation_call(project, etas_hir::HirOwner::Expr(expr))
                        .then_some(expr)
                })
                .collect(),
            named_types,
            known: project.types.known_std_types.clone(),
        }
    }

    pub(super) fn expression(&self, expr: HirExprId) -> Option<&TypeId> {
        lookup(&self.expressions, expr)
    }

    pub(super) fn pattern(&self, pat: HirPatId) -> Option<&TypeId> {
        lookup(&self.patterns, pat)
    }

    pub(super) fn type_argument(&self, ty: HirTypeId) -> Option<&TypeId> {
        lookup(&self.type_arguments, ty)
    }

    pub(super) fn trusted_literal(&self, expr: HirExprId) -> bool {
        self.trusted_literals.binary_search(&expr).is_ok()
    }
}

impl super::IntrinsicDispatchTable {
    pub(crate) fn has_generic_site(&self, expr: HirExprId) -> bool {
        self.program.value_sites.generic_sites.contains_key(&expr)
    }
    pub(crate) fn has_generic_arguments(&self, expr: HirExprId) -> bool {
        self.program
            .value_sites
            .generic_sites
            .get(&expr)
            .is_some_and(|bits| bits & 6 != 0)
    }
    pub(crate) fn has_generic_rows(&self, expr: HirExprId) -> bool {
        self.program
            .value_sites
            .generic_sites
            .get(&expr)
            .is_some_and(|bits| bits & 4 != 0)
    }
    pub(crate) fn reflection_site(&self, expr: HirExprId) -> Option<&ReflectionSite> {
        self.program.value_sites.reflection_sites.get(&expr)
    }
    pub(crate) fn is_tool_reference(&self, expr: HirExprId) -> bool {
        self.program.value_sites.tool_sites.contains(&expr)
    }
    pub(crate) fn tool_identity(
        &self,
        symbol: etas_hir::SymbolId,
    ) -> Result<&(String, String), String> {
        self.program
            .value_sites
            .tools
            .get(&symbol)
            .ok_or("tool has no compiled canonical identity")?
            .as_ref()
            .map_err(Clone::clone)
    }

    pub(crate) fn parametric_continuation(&self, expr: HirExprId) -> bool {
        self.program
            .value_sites
            .parametric_continuations
            .binary_search(&expr)
            .is_ok()
    }

    pub(crate) fn value_type_ref(
        &self,
        expr: impl std::borrow::Borrow<HirExprId>,
    ) -> Option<&TypeId> {
        self.program.value_sites.expression(*expr.borrow())
    }

    pub(crate) fn value_type(&self, expr: HirExprId) -> Option<TypeId> {
        self.value_type_ref(expr).copied()
    }

    pub(crate) fn pattern_type(&self, pat: impl std::borrow::Borrow<HirPatId>) -> Option<&TypeId> {
        self.program.value_sites.pattern(*pat.borrow())
    }

    pub(crate) fn type_argument(&self, ty: impl std::borrow::Borrow<HirTypeId>) -> Option<&TypeId> {
        self.program.value_sites.type_argument(*ty.borrow())
    }

    pub(crate) fn trusted_literal(&self, expr: HirExprId) -> bool {
        self.program.value_sites.trusted_literal(expr)
    }

    pub(crate) fn known_types(&self) -> &KnownStdTypes {
        &self.program.value_sites.known
    }

    pub(crate) fn resolve_type(&self, path: &[&str]) -> Option<TypeId> {
        self.program
            .value_sites
            .named_types
            .get(&path.join("."))
            .copied()
    }

    pub(crate) fn runtime_role(&self, ty: TypeId) -> Option<etas_std::RuntimeTypeRole> {
        let constructor = self
            .type_operands()
            .applied(ty)
            .map_or(ty, |(constructor, _)| constructor);
        self.known_types()
            .runtime_types
            .iter()
            .find_map(|(&role, &ty)| (ty == constructor).then_some(role))
    }

    pub(crate) fn type_label(&self, ty: TypeId) -> String {
        if let Some(primitive) = self.host_codecs().primitive(ty) {
            return format!("{primitive:?}").to_ascii_lowercase();
        }
        if let Some(name) = self.type_operands().name(ty) {
            return name.to_owned();
        }
        if let Some((constructor, args)) = self.type_operands().applied(ty) {
            return format!(
                "{}<{}>",
                self.type_label(constructor),
                args.iter()
                    .map(|&ty| self.type_label(TypeId(ty)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        format!("{ty:?}")
    }
}

fn compiler_parametric_continuation_call(
    checked: &CheckedProject,
    owner: etas_hir::HirOwner,
) -> bool {
    let etas_hir::HirOwner::Expr(expr) = owner else {
        return false;
    };
    let descriptor = checked
        .types
        .std_intrinsic_calls
        .get(&expr)
        .and_then(|fact| {
            checked
                .std_registry
                .intrinsic(etas_std::StdIntrinsicId(fact.intrinsic))
        })
        .or_else(|| {
            let etas_hir::HirExpr::Path(path) = checked.hir.exprs.get(expr)? else {
                return None;
            };
            let etas_hir::ResolveResult::Resolved(symbol) = path.resolution else {
                return None;
            };
            let etas_hir::SymbolDef::ImportAlias { path, .. } = &checked.symbols.get(symbol)?.def
            else {
                return None;
            };
            checked
                .std_registry
                .lookup_qualified(path)?
                .intrinsic
                .as_ref()
        });
    matches!(
        descriptor.map(|descriptor| &descriptor.lowering),
        Some(etas_std::LoweringHint::Task(
            etas_std::StdTaskIntrinsic::Park | etas_std::StdTaskIntrinsic::Requeue
        ))
    )
}
