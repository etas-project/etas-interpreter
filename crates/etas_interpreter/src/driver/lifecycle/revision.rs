use std::sync::Arc;

use etas_frontend::CheckedProject;
use etas_hir::HirItemId;

use crate::{
    api::{RunOptions, code::RuntimeCodeRevision},
    orchestration::{CheckpointCodeRevision, InterpreterCheckpoint},
};

pub(super) fn bind_checked_options(
    project: &CheckedProject,
    entry: HirItemId,
    prepared: Option<&Arc<RuntimeCodeRevision>>,
    options: &mut RunOptions,
) -> Result<(), String> {
    if let Some(revision) = prepared {
        let same_input = Arc::ptr_eq(
            project.hir.shared_program(),
            revision.program().hir.shared_program(),
        ) || crate::plan::compiler_links::matches(project, revision.program());
        if !same_input || entry != revision.entry().item {
            return Err("prepared revision belongs to a different compiler input".into());
        }
        bind_options(revision.runtime_program(), entry, Some(revision), options)
    } else if project.definition_sources.requires_revision_context() {
        Err("compiled code requires its runtime revision owner".into())
    } else {
        Ok(())
    }
}

pub(super) fn bind_options(
    project: &crate::plan::RuntimeProgram,
    entry: HirItemId,
    prepared: Option<&Arc<RuntimeCodeRevision>>,
    options: &mut RunOptions,
) -> Result<(), String> {
    let Some(revision) = prepared else {
        return if project.revision_required {
            Err("compiled program execution requires its prepared code revision".into())
        } else {
            Ok(())
        };
    };
    if !Arc::ptr_eq(project, revision.runtime_program()) || entry != revision.entry().item {
        return Err(
            "prepared revision disagrees with the requested program or default entry".into(),
        );
    }
    if options
        .code_definitions
        .as_ref()
        .is_some_and(|definitions| !Arc::ptr_eq(definitions, &revision.definitions))
    {
        return Err(
            "prepared revision definitions cannot be replaced by invocation options".into(),
        );
    }
    options.code_definitions = Some(revision.definitions.clone());
    Ok(())
}

pub(super) fn validate_checkpoint(
    project: &crate::plan::RuntimeProgram,
    checkpoint: &InterpreterCheckpoint,
    prepared: Option<&Arc<RuntimeCodeRevision>>,
) -> Result<(), String> {
    match (&checkpoint.code_revision, prepared) {
        (None, None) if !project.revision_required => Ok(()),
        (Some(saved), Some(revision)) => {
            saved.validate()?;
            if saved != &CheckpointCodeRevision::for_revision(revision) {
                return Err("checkpoint requires its exact freshly prepared code revision".into());
            }
            Ok(())
        }
        _ => Err("checkpoint requires its exact freshly prepared code revision".into()),
    }
}

pub(super) fn restore_arguments(
    program: crate::value::CheckedExecutionProgram,
    checkpoint: &InterpreterCheckpoint,
    revisions: Option<Arc<crate::api::code::PreparedRevisionSet>>,
    ordering: crate::eval::machine::snapshot::ordering::OrderedRestoreChecks,
) -> Result<Vec<crate::value::InterpValue>, String> {
    let mut context =
        crate::eval::machine::snapshot::RestoreContext::for_execution(program, revisions, ordering);
    checkpoint
        .args
        .iter()
        .cloned()
        .map(|argument| argument.restore_with(&mut context))
        .collect()
}
