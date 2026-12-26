use std::fmt::Debug;

use etas_frontend::CheckedProject;
use etas_hir::{HirItem, HirItemId};

use super::CheckpointCompilationIdentity;

pub(crate) const CHECKPOINT_ARTIFACT_SCHEMA: &str = "etas.cli.interpreter-checkpoint.v129";

/// Source/toolchain identity consumed by checkpoint validation after the
/// compiler session and its source bundle have been released.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct RuntimeCompilationIdentity {
    compiler_version: String,
    project_fingerprint: String,
    checked_hir_fingerprint: String,
    dependency_metadata_fingerprints: Vec<(String, String)>,
    entry_module: String,
}

impl RuntimeCompilationIdentity {
    pub(crate) fn lower(project: &CheckedProject) -> Self {
        Self {
            compiler_version: project.compiler_version.clone(),
            project_fingerprint: project_fingerprint(project),
            checked_hir_fingerprint: checked_hir_fingerprint(project),
            dependency_metadata_fingerprints: project.dependency_metadata_fingerprints.clone(),
            entry_module: project
                .entry_fact
                .requested
                .module
                .as_ref()
                .map(|module| module.segments.join("."))
                .unwrap_or_else(|| "<single-file>".into()),
        }
    }

    pub(crate) fn for_entry(
        &self,
        hir: &etas_hir::HirProgram,
        entry: HirItemId,
    ) -> Result<CheckpointCompilationIdentity, String> {
        let (kind, symbol) = match hir.items.get(entry) {
            Some(HirItem::Flow(item)) => ("flow", item.symbol),
            Some(HirItem::Agent(item)) => ("agent", item.symbol),
            Some(HirItem::Tool(item)) => ("tool", item.symbol),
            _ => return Err("checkpoint entry has no executable HIR body".into()),
        };
        let symbol = hir
            .symbols
            .get(symbol)
            .ok_or("checkpoint entry has no HIR symbol")?;
        Ok(CheckpointCompilationIdentity {
            schema_version: CHECKPOINT_ARTIFACT_SCHEMA.into(),
            compiler_version: self.compiler_version.clone(),
            project_fingerprint: self.project_fingerprint.clone(),
            checked_hir_fingerprint: self.checked_hir_fingerprint.clone(),
            dependency_metadata_fingerprints: self.dependency_metadata_fingerprints.clone(),
            entry_semantic_identity: format!("{kind}:{}::{}", self.entry_module, symbol.name),
        })
    }
}

pub trait CompilationIdentitySource {
    fn compilation_identity(
        &self,
        entry: HirItemId,
    ) -> Result<CheckpointCompilationIdentity, String>;
}
impl CompilationIdentitySource for CheckedProject {
    fn compilation_identity(
        &self,
        entry: HirItemId,
    ) -> Result<CheckpointCompilationIdentity, String> {
        Ok(CheckpointCompilationIdentity {
            schema_version: CHECKPOINT_ARTIFACT_SCHEMA.to_owned(),
            compiler_version: self.compiler_version.clone(),
            project_fingerprint: project_fingerprint(self),
            checked_hir_fingerprint: checked_hir_fingerprint(self),
            dependency_metadata_fingerprints: self.dependency_metadata_fingerprints.clone(),
            entry_semantic_identity: entry_semantic_identity(self, entry)?,
        })
    }
}
impl CompilationIdentitySource for crate::plan::RuntimeProgram {
    fn compilation_identity(
        &self,
        entry: HirItemId,
    ) -> Result<CheckpointCompilationIdentity, String> {
        self.identity.for_entry(&self.hir, entry)
    }
}

impl CheckpointCompilationIdentity {
    pub(crate) fn for_project(
        checked: &impl CompilationIdentitySource,
        entry: HirItemId,
    ) -> Result<Self, String> {
        checked.compilation_identity(entry)
    }

    pub(crate) fn validate_for_project(
        &self,
        checked: &impl CompilationIdentitySource,
        entry_item: HirItemId,
    ) -> Result<(), String> {
        let expected = Self::for_project(checked, entry_item)?;
        if self.schema_version != expected.schema_version {
            return Err(format!(
                "checkpoint schema identity `{}` does not match runtime schema `{}`",
                self.schema_version, expected.schema_version
            ));
        }
        if self.compiler_version != expected.compiler_version {
            return Err(format!(
                "checkpoint compiler version `{}` does not match current compiler `{}`",
                self.compiler_version, expected.compiler_version
            ));
        }
        if self.project_fingerprint != expected.project_fingerprint {
            return Err("checkpoint project fingerprint does not match current sources".to_owned());
        }
        if self.checked_hir_fingerprint != expected.checked_hir_fingerprint {
            return Err(
                "checkpoint checked-HIR fingerprint does not match current compilation".to_owned(),
            );
        }
        if self.dependency_metadata_fingerprints != expected.dependency_metadata_fingerprints {
            return Err(
                "checkpoint dependency metadata fingerprints do not match current dependencies"
                    .to_owned(),
            );
        }
        if self.entry_semantic_identity != expected.entry_semantic_identity {
            return Err(
                "checkpoint entry semantic identity does not match the selected entry".to_owned(),
            );
        }
        Ok(())
    }
}

fn project_fingerprint(checked: &CheckedProject) -> String {
    let mut sources = checked.sources.sources.iter().collect::<Vec<_>>();
    sources.sort_by(|left, right| {
        left.path
            .as_ref()
            .map(|path| path.to_string_lossy())
            .cmp(&right.path.as_ref().map(|path| path.to_string_lossy()))
            .then_with(|| left.id.0.cmp(&right.id.0))
    });
    let mut hasher = blake3::Hasher::new();
    update(&mut hasher, b"etas-checkpoint-project:v1");
    update(
        &mut hasher,
        checked.project_environment_fingerprint.as_bytes(),
    );
    update(
        &mut hasher,
        checked
            .std_registry
            .version()
            .compatibility_identity()
            .as_bytes(),
    );
    for source in sources {
        update(&mut hasher, &source.id.0.to_le_bytes());
        update(
            &mut hasher,
            source
                .path
                .as_ref()
                .map(|path| path.to_string_lossy())
                .as_deref()
                .unwrap_or("<anonymous>")
                .as_bytes(),
        );
        update(&mut hasher, source.text().as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn checked_hir_fingerprint(checked: &CheckedProject) -> String {
    let mut hasher = blake3::Hasher::new();
    update(&mut hasher, b"etas-checkpoint-hir:v1");
    update(&mut hasher, checked.compiler_version.as_bytes());
    update(
        &mut hasher,
        checked
            .std_registry
            .version()
            .compatibility_identity()
            .as_bytes(),
    );
    for (_, module) in checked.hir.modules_arena.iter() {
        update_debug(&mut hasher, module);
    }
    for (_, item) in checked.hir.items.iter() {
        update_debug(&mut hasher, item);
    }
    for (_, expr) in checked.hir.exprs.iter() {
        update_debug(&mut hasher, &CheckpointExpr(expr));
    }
    for (_, arm) in checked.hir.handler_arms.iter() {
        update_debug(&mut hasher, arm);
    }
    for (_, stmt) in checked.hir.stmts.iter() {
        update_debug(&mut hasher, stmt);
    }
    for (_, pat) in checked.hir.pats.iter() {
        update_debug(&mut hasher, pat);
    }
    for (_, ty) in checked.hir.types.iter() {
        update_debug(&mut hasher, ty);
    }
    for (_, block) in checked.hir.blocks.iter() {
        update_debug(&mut hasher, block);
    }
    for symbol in checked.symbols.iter() {
        update_debug(&mut hasher, symbol);
    }
    for scope in checked.scopes.iter() {
        update_debug(
            &mut hasher,
            &(
                scope.id,
                scope.parent,
                scope.owner,
                &scope.symbols,
                scope.span,
            ),
        );
    }
    hasher.finalize().to_hex().to_string()
}

fn entry_semantic_identity(
    checked: &CheckedProject,
    entry_item: HirItemId,
) -> Result<String, String> {
    let item = checked
        .hir
        .items
        .get(entry_item)
        .ok_or_else(|| format!("entry item {} is missing from checked HIR", entry_item.0))?;
    let (kind, symbol) = match item {
        HirItem::Flow(item) => ("flow", item.symbol),
        HirItem::Agent(item) => ("agent", item.symbol),
        HirItem::Tool(item) => ("tool", item.symbol),
        _ => {
            return Err(format!(
                "checkpoint entry item {} is not an executable callable",
                entry_item.0
            ));
        }
    };
    let symbol = checked
        .symbols
        .get(symbol)
        .ok_or_else(|| "checkpoint entry symbol is missing from checked HIR".to_owned())?;
    let module = checked
        .entry_fact
        .requested
        .module
        .as_ref()
        .map(|module| module.segments.join("."))
        .unwrap_or_else(|| "<single-file>".to_owned());
    Ok(format!("{kind}:{module}::{}", symbol.name))
}

// Version-one checkpoint identities hash the checked expression's semantic fields.
struct CheckpointExpr<'a>(&'a etas_hir::HirExpr);
impl Debug for CheckpointExpr<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            etas_hir::HirExpr::SpecMethodCall {
                receiver,
                selection,
                method,
                args,
                span,
            } => f
                .debug_struct("SpecMethodCall")
                .field("receiver", receiver)
                .field("spec_path", &selection.spec_path)
                .field("spec_args", &selection.spec_args)
                .field("method", method)
                .field("generic_args", &selection.generic_args)
                .field("args", args)
                .field("span", span)
                .finish(),
            expr => Debug::fmt(expr, f),
        }
    }
}

fn update_debug(hasher: &mut blake3::Hasher, value: &impl Debug) {
    update(hasher, format!("{value:?}").as_bytes());
}

fn update(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}
