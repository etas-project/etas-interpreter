//! Executable revision ownership. Native candidates and frozen compiler
//! environments live in an independently encoded, lazy compiler service.
use super::*;
use crate::plan::{PreparedProgram, RuntimeProgram};
use std::sync::OnceLock;

pub struct RuntimeCodeRevision {
    identity: DefinitionKey,
    revision: RevisionInfo,
    snapshot: CodeFingerprint,
    plan: Arc<InterpreterPlan>,
    source_entries: Arc<plans::RevisionEntryPlans>,
    candidate_entries: Arc<plans::RevisionEntryPlans>,
    type_bridge: Arc<crate::plan::code::RevisionTypeBridge>,
    external_type_bridge: Option<Arc<crate::plan::code::RevisionTypeBridge>>,
    external_signature: Option<etas_types::FlowType>,
    external_proof: Option<etas_frontend::code::definition::CheckedExternalDefinitionProof>,
    pub(crate) targets: Arc<crate::plan::code::RevisionTargets>,
    pub(crate) definitions: Arc<super::super::PreparedCodeDefinitions>,
    pub(crate) source_definitions: Arc<super::super::PreparedCodeDefinitions>,
    pub(crate) compiler: Arc<RevisionCompilerServices>,
    pub(crate) frozen_fingerprint: CodeFingerprint,
    pub(crate) contract_fingerprint: CodeFingerprint,
    pub(crate) application: Option<RuntimeRevisionApplication>,
    agent_components: std::collections::BTreeMap<DefinitionKey, etas_types::TypeId>,
    saved_source: Option<Result<SavedCodeRevision, String>>,
    lease: Option<etas_code::artifact::ExecutionCodeRef>,
}
#[derive(Clone)]
pub(crate) struct RuntimeRevisionApplication {
    pub arguments: Vec<etas_types::CallableGenericArg>,
    pub signature: etas_types::CallableSignature,
    pub target_types: Vec<(String, etas_types::TypeId)>,
    pub target_rows: Vec<(String, etas_types::EffectRowRef)>,
}

pub(crate) struct RevisionCompilerServices {
    pub(crate) candidate_tools: super::super::definitions::ToolIdentities,
    pub(crate) source_tools: super::super::definitions::ToolIdentities,
    encoded: Vec<u8>,
    runtime: std::sync::Weak<PreparedProgram>,
    source_runtime: std::sync::Weak<PreparedProgram>,
    pub(crate) syntax: Arc<etas_frontend::code::service::NativeCodeSyntaxOperations>,
    restored:
        OnceLock<Result<Arc<etas_frontend::code::definition::RestoredRevisionReflection>, String>>,
}
impl RevisionCompilerServices {
    pub(crate) fn load(
        &self,
    ) -> Result<&Arc<etas_frontend::code::definition::RestoredRevisionReflection>, String> {
        self.restored
            .get_or_init(|| {
                let context = etas_frontend::code::definition::RevisionReflectionImage::decode(
                    &self.encoded,
                    self.syntax.clone(),
                )?;
                if let Some(runtime) = self.runtime.upgrade() {
                    crate::plan::compiler_links::bind(context.candidate.program(), &runtime);
                }
                if let Some(source) = self.source_runtime.upgrade() {
                    crate::plan::compiler_links::bind(
                        context.bindings.source().catalog().checked_program(),
                        &source,
                    );
                }
                Ok(Arc::new(context))
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

impl RuntimeCodeRevision {
    pub(super) fn lower(owner: &PreparedCodeRevision) -> Result<Arc<Self>, String> {
        let encoded = etas_frontend::code::definition::RevisionReflectionImage::encode(
            &owner.candidate,
            owner.definitions.definitions(),
            &owner.frozen_bindings,
            owner
                .reflection
                .as_ref()
                .map(|reflection| (reflection.backend.as_ref(), &reflection.definition)),
        )?;
        let compiler = Arc::new(RevisionCompilerServices {
            candidate_tools: owner.definitions.tool_identities.clone(),
            source_tools: owner.source_definitions.tool_identities.clone(),
            encoded,
            syntax: owner.definitions.syntax_operations().clone(),
            runtime: Arc::downgrade(owner.plan.prepared_program()),
            source_runtime: Arc::downgrade(owner.source_program()),
            restored: OnceLock::new(),
        });
        let definitions = Arc::new(super::super::PreparedCodeDefinitions::from_revision(
            compiler.clone(),
            false,
            owner.plan.prepared_program(),
        ));
        let source_definitions = Arc::new(super::super::PreparedCodeDefinitions::from_revision(
            compiler.clone(),
            true,
            owner.source_program(),
        ));
        let application = owner
            .candidate
            .frozen()
            .callable_application()
            .map(|application| {
                let signature = owner
                    .candidate
                    .program()
                    .types
                    .item_signatures
                    .get(&owner.entry().item)
                    .and_then(|signature| match signature {
                        etas_types::ItemSignature::Flow(signature) => Some(signature),
                        _ => None,
                    })
                    .ok_or("compiled application has no flow signature")?;
                if signature.generic_params.len() != application.arguments().len() {
                    return Err(
                        "compiled application has inconsistent generic arguments".to_owned()
                    );
                }
                let mut target_types = Vec::new();
                let mut target_rows = Vec::new();
                for (parameter, argument) in
                    signature.generic_params.iter().zip(application.arguments())
                {
                    match argument {
                        etas_types::CallableGenericArg::Type(ty) => target_types.push((
                            parameter.name.clone(),
                            owner
                                .type_bridge
                                .runtime_to_candidate(owner.type_bridge.original_program(), *ty)
                                .map_err(|error| error.to_string())?,
                        )),
                        etas_types::CallableGenericArg::EffectRow(row) => target_rows.push((
                            parameter.name.clone(),
                            owner
                                .type_bridge
                                .runtime_row_to_candidate(
                                    owner.type_bridge.original_program(),
                                    row.clone(),
                                )
                                .map_err(|error| error.to_string())?,
                        )),
                    }
                }
                Ok::<_, String>(RuntimeRevisionApplication {
                    arguments: application.arguments().to_vec(),
                    signature: application.signature().clone(),
                    target_types,
                    target_rows,
                })
            })
            .transpose()?;
        let external_signature = owner
            .reflection
            .as_ref()
            .map(|reflection| {
                let view = reflection
                    .backend
                    .resolve(&reflection.definition)
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>(view.external_application().map(|application| {
                    etas_types::FlowType {
                        input: application.signature().params.clone(),
                        output: application.signature().output,
                        effects: application.signature().effects.clone(),
                    }
                }))
            })
            .transpose()?
            .flatten();
        let catalog = owner.original_definitions().catalog();
        let agent_components = owner
            .targets
            .frozen_callables
            .keys()
            .filter_map(|callable| {
                let identity = callable.as_method()?.implementation().subject();
                Some((identity.clone(), catalog.agent_component(identity)?))
            })
            .collect();
        Ok(Arc::new(Self {
            identity: owner.identity().clone(),
            revision: owner.revision().clone(),
            snapshot: owner.snapshot_fingerprint(),
            plan: owner.plan.clone(),
            source_entries: owner.source_entries.clone(),
            candidate_entries: owner.candidate_entries.clone(),
            type_bridge: owner.type_bridge.clone(),
            external_type_bridge: owner.external_type_bridge.clone(),
            external_signature,
            external_proof: owner.external_proof.clone(),
            targets: owner.targets.clone(),
            definitions,
            source_definitions,
            compiler,
            frozen_fingerprint: owner.candidate.frozen().fingerprint(),
            contract_fingerprint: owner.candidate.frozen().contract().fingerprint(),
            application,
            agent_components,
            saved_source: owner.reflection.as_ref().map(|_| {
                owner
                    .save_source(Default::default())
                    .map_err(|error| error.to_string())
            }),
            lease: owner.lease.as_ref().map(|lease| lease.execution_lease()),
        }))
    }
    pub fn identity(&self) -> &DefinitionKey {
        &self.identity
    }
    pub fn revision(&self) -> &RevisionInfo {
        &self.revision
    }
    pub fn snapshot_fingerprint(&self) -> CodeFingerprint {
        self.snapshot
    }
    pub fn program(&self) -> &RuntimeProgram {
        self.plan.runtime_program()
    }
    pub fn runtime_program(&self) -> &RuntimeProgram {
        self.program()
    }
    pub fn plan(&self) -> &Arc<InterpreterPlan> {
        &self.plan
    }
    pub fn entry(&self) -> EntryPoint {
        self.plan.entry
    }
    pub fn type_bridge(&self) -> &Arc<crate::plan::code::RevisionTypeBridge> {
        &self.type_bridge
    }
    pub(crate) fn source_program(&self) -> &Arc<crate::plan::PreparedProgram> {
        self.source_entries.program()
    }
    pub(crate) fn callable_plan(
        &self,
        item: etas_hir::HirItemId,
        frozen: bool,
    ) -> Result<&Arc<InterpreterPlan>, String> {
        if frozen {
            self.source_entries.get(item)
        } else {
            self.candidate_entries.get(item)
        }
    }
    pub(crate) fn saved_external_type_bridge(
        &self,
    ) -> Option<&Arc<crate::plan::code::RevisionTypeBridge>> {
        self.external_type_bridge.as_ref()
    }
    pub(crate) fn external_type_bridge(
        &self,
        caller: &RuntimeProgram,
        expected: etas_types::TypeId,
    ) -> Result<Option<&Arc<crate::plan::code::RevisionTypeBridge>>, String> {
        let Some(bridge) = self.external_type_bridge.as_ref() else {
            return Ok(None);
        };
        if !Arc::ptr_eq(caller, bridge.original_program())
            || caller
                .dispatch()
                .type_operands()
                .function(expected)
                .as_ref()
                != self.external_signature.as_ref()
        {
            return Err("external revision has a different caller or applied signature".into());
        }
        Ok(Some(bridge))
    }
    pub(crate) fn matches_external_definition(
        &self,
        backend: &etas_frontend::code::definition::NativeDefinitionStore,
        definition: &etas_code::definition::DefinitionRef,
    ) -> bool {
        self.external_proof
            .as_ref()
            .is_some_and(|proof| proof.matches(backend, definition))
    }
    pub(crate) fn frozen_agent_component(
        &self,
        identity: &DefinitionKey,
    ) -> Option<etas_types::TypeId> {
        self.agent_components.get(identity).copied()
    }
    pub(crate) fn reflection_context(
        &self,
    ) -> Result<&etas_frontend::code::definition::RestoredRevisionReflection, String> {
        self.compiler.load().map(Arc::as_ref)
    }
    pub(crate) fn reflected_definition(&self) -> Result<super::PreparedRevisionDefinition, String> {
        let (backend, definition) = self
            .reflection_context()?
            .reflected
            .as_ref()
            .ok_or("compiled revision has no retained reflection definition")?;
        Ok(super::PreparedRevisionDefinition {
            backend: backend.clone(),
            definition: definition.clone(),
        })
    }
    pub fn save_source(
        &self,
        limits: etas_code::definition::SourceBundleLimits,
    ) -> Result<SavedCodeRevision, RevisionCheckpointError> {
        let source = self
            .saved_source
            .as_ref()
            .ok_or(RevisionCheckpointError::MissingRetainedSource)?
            .as_ref()
            .map_err(|error| RevisionCheckpointError::Retention(error.clone()))?;
        source.validate(limits)?;
        Ok(source.clone())
    }
    pub fn create_run<'a>(
        self: &'a Arc<Self>,
        args: Vec<crate::api::InterpValue>,
        host: &'a dyn crate::host::HostServices,
        options: crate::api::RunOptions,
    ) -> crate::api::RunInvocation<'a> {
        self.type_bridge.bind_runtime_owner(self);
        crate::api::RunInvocation::prepared(self, args, host, options)
    }
    pub fn create_resume<'a>(
        self: &'a Arc<Self>,
        checkpoint: &'a crate::api::InterpreterCheckpoint,
        host: &'a dyn crate::host::HostServices,
        options: crate::api::RunOptions,
    ) -> crate::api::RunInvocation<'a> {
        self.type_bridge.bind_runtime_owner(self);
        crate::api::RunInvocation::resume_prepared(self, checkpoint, host, options)
    }
}
impl std::fmt::Debug for RuntimeCodeRevision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeCodeRevision")
            .field("identity", &self.identity)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}
