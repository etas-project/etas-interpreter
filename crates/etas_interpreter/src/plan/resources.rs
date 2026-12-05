use etas_hir::{SymbolDef, SymbolId, TopLevelLetClassification};
use etas_utils::{Pass, PassContext, PassManager, PassResult};

use super::context::{PlanContext, plan_pass};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ResourceTable {
    pub handles: Vec<ResourceHandleDescriptor>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResourceHandleDescriptor {
    pub symbol: SymbolId,
    pub stable_id: Option<String>,
}

pub(super) struct BuildResourceHandleTablePass;

impl Pass<PlanContext<'_>> for BuildResourceHandleTablePass {
    fn descriptor(&self) -> etas_utils::PassDescriptor {
        plan_pass("interpreter.plan.build_resource_handles")
    }

    fn run(
        &mut self,
        context: &mut PlanContext<'_>,
        _pass_context: &PassContext<PlanContext<'_>>,
        _manager: &mut PassManager<PlanContext<'_>>,
    ) -> PassResult {
        let handles =
            context
                .project
                .symbols
                .iter()
                .filter_map(|symbol| match &symbol.def {
                    SymbolDef::TopLevelLet {
                        classification: TopLevelLetClassification::ResourceHandle(_),
                        ..
                    } => Some(ResourceHandleDescriptor {
                        symbol: symbol.id,
                        stable_id: context.project.types.resource_handles.get(&symbol.id).map(
                            |fact| match fact {
                                etas_types::ResourceHandleFact::MemoryRegion {
                                    stable_id, ..
                                } => stable_id.clone(),
                            },
                        ),
                    }),
                    _ => None,
                })
                .collect();
        context.resources = Some(ResourceTable { handles });
        PassResult::unchanged()
    }
}

impl ResourceTable {
    pub(crate) fn stable_id(&self, symbol: SymbolId) -> Option<&str> {
        self.handles
            .iter()
            .find(|handle| handle.symbol == symbol)?
            .stable_id
            .as_deref()
    }
}
