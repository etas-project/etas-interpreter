//! Standalone execution images. The compiler and SDK analysis stores are not
//! part of the wire representation or the loaded program's ownership graph.
use super::{InterpreterPlan, PreparedProgram, RuntimeProgram};
use etas_core::Diagnostic;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const ENTRY_FORMAT: &[u8; 8] = b"ETASEX02";

#[derive(Serialize, Deserialize)]
struct EntryImage {
    program: RuntimeProgram,
    library: Vec<u8>,
    diagnostics: Vec<Diagnostic>,
    sources: Vec<etas_frontend::SourceInput>,
    compiler_context: Option<Vec<u8>>,
}

pub(super) fn encode(
    prepared: &Arc<PreparedProgram>,
    diagnostics: &[Diagnostic],
    compiler_context: Option<Vec<u8>>,
    sources: Vec<etas_frontend::SourceInput>,
) -> Result<Vec<u8>, String> {
    let mut diagnostics = diagnostics.to_vec();
    diagnostics.extend(prepared.diagnostics.iter().cloned());
    let image = EntryImage {
        program: prepared.runtime.clone(),
        library: prepared
            .standard_library
            .as_ref()
            .map(|library| library.encode_runtime())
            .transpose()?
            .unwrap_or_default(),
        diagnostics,
        sources,
        compiler_context,
    };
    let raw = etas_hir::with_hir_image_mode(etas_hir::HirImageMode::Runtime, || {
        super::pipeline::encode(&image)
    })
    .ok_or("cannot encode runtime entry image")?;
    let mut bytes = ENTRY_FORMAT.to_vec();
    bytes.extend(zstd::bulk::compress(&raw, 1).map_err(|error| error.to_string())?);
    Ok(bytes)
}

pub struct LoadedRuntimeEntry {
    pub plan: InterpreterPlan,
    pub definitions: Option<Arc<crate::api::code::PreparedCodeDefinitions>>,
    pub diagnostics: Vec<Diagnostic>,
    pub sources: Vec<(std::path::PathBuf, etas_core::SourceFile)>,
}

pub fn load_runnable_entry(bytes: &[u8]) -> Result<InterpreterPlan, String> {
    load_runtime_entry(bytes).map(|entry| entry.plan)
}

pub fn load_runtime_entry(bytes: &[u8]) -> Result<LoadedRuntimeEntry, String> {
    let (frame, mode) = if let Some(frame) = bytes.strip_prefix(ENTRY_FORMAT) {
        (frame, etas_hir::HirImageMode::Runtime)
    } else if let Some(frame) = bytes.strip_prefix(b"ETASEX01") {
        (frame, etas_hir::HirImageMode::Compiler)
    } else {
        return Err("invalid runtime entry format".into());
    };
    let size = zstd::zstd_safe::get_frame_content_size(frame)
        .map_err(|_| "invalid runtime entry compression")?
        .ok_or("runtime entry has no decoded size")?;
    if size > 536870912 {
        return Err("runtime entry exceeds the execution image size limit".into());
    }
    let decoded =
        zstd::bulk::decompress(frame, size as usize).map_err(|error| error.to_string())?;
    let mut image: EntryImage =
        etas_hir::with_hir_image_mode(mode, || super::pipeline::decode(&decoded))
            .ok_or("invalid runtime entry image or execution ABI")?;
    drop(decoded);
    Arc::get_mut(&mut image.program)
        .ok_or("loaded entry has shared ownership before linking")?
        .restore_runtime();
    let library = if image.library.is_empty() {
        None
    } else {
        Some(etas_hir::with_hir_image_mode(mode, || {
            super::standard_library::StandardLibraryProgram::decode_runtime(
                &image.library,
                &image.program,
            )
        })?)
    };
    let entry = image
        .program
        .entry
        .ok_or("runtime entry image has no executable root")?;
    let sources = image
        .sources
        .into_iter()
        .filter_map(|source| {
            let path = source.path?;
            let file = etas_core::SourceFile::new(source.id, Some(path.clone()), source.text);
            Some((path, file))
        })
        .collect();
    let diagnostics = image.diagnostics;
    let prepared = PreparedProgram::from_runtime(image.program, library, diagnostics.clone());
    let definitions = image.compiler_context.map(|encoded| {
        Arc::new(
            crate::api::code::PreparedCodeDefinitions::from_execution_image(encoded, &prepared),
        )
    });
    let plan = prepared
        .select_callable(etas_frontend::CheckedCallableRoot::Item(entry))
        .map_err(|errors| format!("runtime entry is not executable: {errors:?}"))?;
    Ok(LoadedRuntimeEntry {
        plan,
        definitions,
        diagnostics,
        sources,
    })
}
