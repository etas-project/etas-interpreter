//! Automatic Agent entry points selected from the checked implementation
//! witnesses. Execution does not search implementations or restore spec facts.
use etas_frontend::CheckedProject;
use etas_hir::HirItemId;
use etas_types::TypeId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct AgentEntries {
    entries: HashMap<TypeId, Result<AgentEntry, String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AgentEntry {
    pub(crate) body: HirItemId,
    pub(crate) bindings: Box<[(TypeId, TypeId)]>,
}

impl AgentEntries {
    pub(super) fn lower(
        project: &CheckedProject,
        operands: &crate::plan::type_operands::TypeOperands,
    ) -> Self {
        let mut result = Self::default();
        let specs = std::cell::OnceCell::new();
        for (ty, _) in project.type_store.iter() {
            if !operands.closed(ty)
                || !project.types.is_active_agent(&project.type_store, ty)
                || !etas_types::active_agent::has_main(&project.types, &project.type_store, ty)
            {
                continue;
            }
            let selected = etas_types::active_agent::autonomous_main(
                &project.types,
                &project.type_store,
                specs.get_or_init(|| etas_types::SpecFacts::from(project.types.as_ref())),
                ty,
            );
            let entry = match selected {
                Ok(Some(witness)) => {
                    let body = match witness.declaration.target {
                        etas_types::method::MethodTarget::Source { callable, .. }
                        | etas_types::method::MethodTarget::Agent { callable, .. } => callable,
                        _ => {
                            result.entries.insert(
                                ty,
                                Err("Autonomous.main has no linked executable method".into()),
                            );
                            continue;
                        }
                    };
                    let mut bindings = witness.owner_bindings.into_iter().collect::<Vec<_>>();
                    bindings.sort_unstable();
                    Ok(AgentEntry {
                        body,
                        bindings: bindings.into_boxed_slice(),
                    })
                }
                Ok(None) => continue,
                Err(error) => Err(error),
            };
            result.entries.insert(ty, entry);
        }
        result
    }

    pub(super) fn get(&self, ty: TypeId) -> Result<Option<&AgentEntry>, String> {
        self.entries
            .get(&ty)
            .map(|entry| entry.as_ref().map_err(Clone::clone))
            .transpose()
    }
}
