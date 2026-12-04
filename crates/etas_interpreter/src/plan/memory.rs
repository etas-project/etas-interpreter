//! Optional structural estimates for checked programs and prepared layouts.
use super::{InterpreterPlan, PreparedProgram};
use etas_core::memory::MemoryFootprint;
use std::collections::BTreeMap;

impl InterpreterPlan {
    /// Estimated heap bytes reachable from each named table at the time of the call.
    /// Shared backing is deduplicated within a row, but can appear in multiple rows.
    /// Traversal and its temporary accounting storage are allocated only on request.
    pub fn retained_memory_by_component(
        &self,
    ) -> BTreeMap<&'static str, BTreeMap<&'static str, u64>> {
        let mut owners = BTreeMap::from([("application", estimates(&self.prepared))]);
        if let Some(library) = &self.standard_library {
            owners.insert("standard_library", estimates(library.prepared()));
        }
        owners
    }
}

fn estimates(prepared: &PreparedProgram) -> BTreeMap<&'static str, u64> {
    let project = &prepared.program;
    let (_, abi) = prepared.dispatch.installed_dispatch();
    BTreeMap::from([
        ("abi_archive_backing", abi.archive_backing_bytes() as u64),
        ("hir", MemoryFootprint::of(&project.hir).estimated_bytes()),
        (
            "type_store",
            MemoryFootprint::of(&project.type_store).estimated_bytes(),
        ),
        (
            "type_facts",
            MemoryFootprint::of(&project.types).estimated_bytes(),
        ),
        (
            "effect_facts",
            project.effect_analysis_memory().estimated_bytes(),
        ),
        (
            "spec_facts",
            prepared
                .spec_facts
                .get()
                .map_or(0, |facts| MemoryFootprint::of(facts).estimated_bytes()),
        ),
        (
            "concurrency_facts",
            MemoryFootprint::of(&project.concurrency).estimated_bytes(),
        ),
        (
            "slot_layouts",
            MemoryFootprint::of(&prepared.slots).estimated_bytes(),
        ),
        (
            "frame_layouts",
            MemoryFootprint::of(&prepared.frames).estimated_bytes(),
        ),
        (
            "closure_layouts",
            MemoryFootprint::of(&prepared.closures).estimated_bytes(),
        ),
        (
            "variant_layouts",
            MemoryFootprint::of(&prepared.named_variants).estimated_bytes(),
        ),
        (
            "record_layouts",
            MemoryFootprint::of(&prepared.records).estimated_bytes(),
        ),
        (
            "call_arguments",
            MemoryFootprint::of(&prepared.arguments).estimated_bytes(),
        ),
    ])
}
