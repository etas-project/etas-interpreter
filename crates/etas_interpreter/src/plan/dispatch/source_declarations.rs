//! Declaration metadata already resolved while the compiler session is alive.
//! Runtime imports, constants and budgets do not consult a standard registry.
use super::IntrinsicDispatchTable;
use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, HirItemId, SymbolId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct SourceDeclarations {
    bodies: BTreeMap<SymbolId, etas_std::StdSymbolId>,
    values: BTreeMap<Vec<String>, ValueDeclaration>,
    trace: BTreeMap<SymbolId, String>,
    limits: BTreeMap<SymbolId, etas_std::StdLimitKind>,
    pty: BTreeMap<HirExprId, Result<Option<Vec<String>>, String>>,
    imports: BTreeMap<Vec<String>, HirItemId>,
    exits: BTreeMap<HirExprId, Result<LexicalExits, String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ValueDeclaration {
    pub name: String,
    pub role: Option<etas_std::StdValueRole>,
    pub none: bool,
    pub definition: Option<etas_code::DefinitionKey>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct LexicalExits {
    pub returning: Option<etas_types::TypeId>,
    pub resuming: Option<etas_types::TypeId>,
    pub finishing: Option<etas_types::TypeId>,
}
impl SourceDeclarations {
    pub(super) fn lower(project: &CheckedProject) -> Self {
        let mut result = Self::default();
        for declaration in project.std_registry.symbols() {
            let none = declaration
                .intrinsic
                .as_ref()
                .is_some_and(|intrinsic| intrinsic.id.0 == etas_std::intrinsic::pure::OPTION_NONE);
            if let etas_std::StdDecl::Value(value) = &declaration.decl {
                result.values.insert(
                    declaration.qualified_path.clone(),
                    ValueDeclaration {
                        name: value.name.clone(),
                        role: value.runtime_role,
                        none,
                        definition: project
                            .std_registry
                            .declaration_key(declaration.id)
                            .cloned(),
                    },
                );
            } else if none {
                result.values.insert(
                    declaration.qualified_path.clone(),
                    ValueDeclaration {
                        name: declaration.name.clone(),
                        role: None,
                        none,
                        definition: None,
                    },
                );
            }
        }
        for symbol in project.symbols.iter() {
            if let Some(limit) = etas_types::facts::enums::standard_limit_constructor(
                &project.hir,
                &project.std_registry,
                symbol.id,
            ) {
                result.limits.insert(symbol.id, limit);
            }
            let etas_hir::SymbolDef::ImportAlias { path, .. } = &symbol.def else {
                continue;
            };
            let Some(declaration) = project.std_registry.lookup_qualified(path) else {
                continue;
            };
            // An import may spell a public re-export while the SDK stores the
            // value under its defining path. Keep the canonical definition
            // identity, so both paths evaluate the same checked initializer.
            if path != &declaration.qualified_path
                && let Some(value) = result.values.get(&declaration.qualified_path)
            {
                result.values.insert(path.clone(), value.clone());
            }
            if project.std_registry.body_binding(declaration.id).is_some() {
                result.bodies.insert(symbol.id, declaration.id);
            }
            if declaration.qualified_path.as_slice()
                == ["std", "runtime", "trace", declaration.name.as_str()]
                && let etas_std::StdDecl::Flow(flow) = &declaration.decl
                && flow.public_effects.is_empty()
                && flow.requested_actions.is_empty()
            {
                result.trace.insert(symbol.id, flow.name.clone());
            }
        }
        let mut spans = std::collections::HashMap::new();
        for (item, declaration) in project.hir.items.iter() {
            spans.entry(declaration.span()).or_insert(item);
        }
        for (path, &module) in &project.module_index.by_path {
            let Some(module) = project.module_index.modules.get(module) else {
                continue;
            };
            for (name, export) in &module.visibility_exports.items {
                if let Some(&item) = spans.get(&export.item.span) {
                    let mut path = path.segments.clone();
                    path.push(name.clone());
                    result.imports.insert(path, item);
                }
            }
        }
        for (expr, data) in project.hir.exprs.iter() {
            if matches!(data, HirExpr::Perform { .. }) {
                result.pty.insert(
                    expr,
                    etas_effects::checked_pty_profile_constraint(
                        project.hir.program(),
                        &project.std_registry,
                        expr,
                    )
                    .map_err(str::to_owned),
                );
            }
        }
        if let Ok(effects) = project.compiler_effects() {
            for &expr in effects.handle_applications.keys() {
                result.exits.insert(
                    expr,
                    project.lexical_exit_types(expr).map(|exits| LexicalExits {
                        returning: exits.returning,
                        resuming: exits.resuming,
                        finishing: exits.finishing,
                    }),
                );
            }
        }
        result
    }
}
impl IntrinsicDispatchTable {
    pub(crate) fn standard_body(&self, symbol: SymbolId) -> Option<etas_std::StdSymbolId> {
        self.program
            .source_declarations
            .bodies
            .get(&symbol)
            .copied()
    }
    pub(crate) fn standard_value(&self, path: &[String]) -> Option<&ValueDeclaration> {
        self.program.source_declarations.values.get(path)
    }
    pub(crate) fn trace_constructor(&self, symbol: SymbolId) -> Option<&str> {
        self.program
            .source_declarations
            .trace
            .get(&symbol)
            .map(String::as_str)
    }
    pub(crate) fn limit_constructor(&self, symbol: SymbolId) -> Option<etas_std::StdLimitKind> {
        self.program
            .source_declarations
            .limits
            .get(&symbol)
            .copied()
    }
    pub(crate) fn pty_constraint(&self, expr: HirExprId) -> Result<Option<&[String]>, String> {
        self.program
            .source_declarations
            .pty
            .get(&expr)
            .ok_or("PTY action has no lowered selector constraint")?
            .as_ref()
            .map(|path| path.as_deref())
            .map_err(Clone::clone)
    }
    pub(crate) fn imported_source_item(&self, path: &[String]) -> Option<HirItemId> {
        self.program.source_declarations.imports.get(path).copied()
    }
    pub(crate) fn lexical_exits(&self, expr: HirExprId) -> Result<LexicalExits, String> {
        self.program
            .source_declarations
            .exits
            .get(&expr)
            .ok_or("Handler boundary has no lowered lexical exits")?
            .as_ref()
            .copied()
            .map_err(Clone::clone)
    }
}
