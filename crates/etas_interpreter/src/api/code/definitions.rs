use std::sync::Arc;

use etas_frontend::{CheckedProject, code::definition::NativeDefinitionStore};

/// Explicit native composition: the driver/embedding supplies a catalog built
/// from canonical package origins. The evaluator never synthesizes those IDs.
pub(crate) type ToolIdentities =
    std::collections::BTreeMap<etas_hir::SymbolId, Result<(String, String), String>>;

pub(crate) fn freeze_tool_identities(definitions: &NativeDefinitionStore) -> ToolIdentities {
    definitions
        .catalog()
        .checked_program()
        .types
        .symbol_types
        .iter()
        .filter_map(|(&symbol, fact)| {
            matches!(fact, etas_types::SymbolTypeFact::Tool { .. }).then_some(symbol)
        })
        .map(|symbol| {
            (
                symbol,
                definitions
                    .catalog()
                    .tool_reference_for_symbol(symbol, definitions.syntax_operations())
                    .map(|(identity, revision)| {
                        (
                            identity.fingerprint().to_string(),
                            revision.key().fingerprint().to_string(),
                        )
                    })
                    .map_err(|error| error.to_string()),
            )
        })
        .collect()
}

pub struct PreparedCodeDefinitions {
    pub(crate) tool_identities: ToolIdentities,
    definitions: std::sync::OnceLock<Result<Arc<NativeDefinitionStore>, String>>,
    encoded: Option<Vec<u8>>,
    revision: Option<(Arc<super::RevisionCompilerServices>, bool)>,
    syntax: Arc<etas_frontend::code::service::NativeCodeSyntaxOperations>,
    runtime: std::sync::OnceLock<Result<Arc<crate::plan::PreparedProgram>, String>>,
}

impl PreparedCodeDefinitions {
    pub fn new(definitions: Arc<NativeDefinitionStore>) -> Self {
        Self {
            tool_identities: freeze_tool_identities(&definitions),
            syntax: definitions.syntax_operations().clone(),
            definitions: std::sync::OnceLock::from(Ok(definitions)),
            encoded: None,
            revision: None,
            runtime: Default::default(),
        }
    }
    /// Encode the compiler service independently of executable ownership. Its
    /// native analysis graph is restored only on the first compiler operation.
    pub fn detached(&self, plan: &crate::api::InterpreterPlan) -> Result<Self, String> {
        let encoded = etas_frontend::CompilerContextImage::encode(self.definitions().catalog())?;
        let mut detached = Self::from_execution_image(encoded, plan.prepared_program());
        detached.syntax = self.syntax.clone();
        detached.tool_identities = self.tool_identities.clone();
        Ok(detached)
    }
    pub(crate) fn from_revision(
        compiler: Arc<super::RevisionCompilerServices>,
        source: bool,
        runtime: &Arc<crate::plan::PreparedProgram>,
    ) -> Self {
        Self {
            tool_identities: if source {
                compiler.source_tools.clone()
            } else {
                compiler.candidate_tools.clone()
            },
            definitions: Default::default(),
            encoded: None,
            syntax: compiler.syntax.clone(),
            revision: Some((compiler, source)),
            runtime: std::sync::OnceLock::from(Ok(runtime.clone())),
        }
    }
    pub(crate) fn from_execution_image(
        encoded: Vec<u8>,
        runtime: &Arc<crate::plan::PreparedProgram>,
    ) -> Self {
        Self {
            tool_identities: Default::default(),
            definitions: Default::default(),
            encoded: Some(encoded),
            revision: None,
            syntax: Arc::default(),
            runtime: std::sync::OnceLock::from(Ok(runtime.clone())),
        }
    }
    pub(crate) fn syntax_operations(
        &self,
    ) -> &Arc<etas_frontend::code::service::NativeCodeSyntaxOperations> {
        &self.syntax
    }
    pub(crate) fn ensure(&self) -> Result<(), String> {
        self.load_definitions().map(|_| ())
    }
    fn load_definitions(&self) -> Result<&Arc<NativeDefinitionStore>, String> {
        self.definitions
            .get_or_init(|| {
                if let Some((compiler, source)) = &self.revision {
                    let context = compiler.load()?;
                    return Ok(if *source {
                        context.bindings.source().clone()
                    } else {
                        context.definitions.clone()
                    });
                }
                let bytes = self
                    .encoded
                    .as_ref()
                    .ok_or("compiler context has no encoded source extension")?;
                let catalog =
                    etas_frontend::CompilerContextImage::decode(bytes, self.syntax.clone())?;
                let runtime = self
                    .runtime
                    .get()
                    .ok_or("compiler extension has no executable owner")?
                    .as_ref()
                    .map_err(Clone::clone)?;
                let entry_item = runtime
                    .runtime
                    .entry
                    .ok_or("compiler extension has no entry")?;
                let expected = runtime
                    .runtime
                    .identity
                    .for_entry(&runtime.runtime.hir, entry_item)?;
                let actual = crate::orchestration::CheckpointCompilationIdentity::for_project(
                    catalog.checked_program(),
                    entry_item,
                )?;
                if expected != actual {
                    return Err(
                        "compiler extension belongs to a different executable revision".into(),
                    );
                }
                Ok(Arc::new(NativeDefinitionStore::new(
                    catalog,
                    self.syntax.clone(),
                    Default::default(),
                )))
            })
            .as_ref()
            .map_err(Clone::clone)
            .map(|definitions| {
                if let Some(Ok(runtime)) = self.runtime.get() {
                    crate::plan::compiler_links::bind(
                        definitions.catalog().checked_program(),
                        runtime,
                    );
                }
                definitions
            })
    }

    pub fn bind_execution_plan(&self, plan: &crate::api::InterpreterPlan) -> Result<(), String> {
        if !self.is_for_runtime(plan.runtime_program()) {
            return Err("compiler context has a different executable revision".into());
        }
        self.bind_runtime(plan.prepared_program());
        Ok(())
    }
    pub(crate) fn bind_runtime(&self, prepared: &Arc<crate::plan::PreparedProgram>) {
        let _ = self.runtime.set(Ok(prepared.clone()));
        if let Some(Ok(definitions)) = self.definitions.get() {
            crate::plan::compiler_links::bind(definitions.catalog().checked_program(), prepared);
        }
    }
    pub(crate) fn runtime(&self) -> Result<&Arc<crate::plan::PreparedProgram>, String> {
        self.runtime
            .get_or_init(|| {
                crate::plan::prepare_program(self.definitions().catalog().checked_program())
                    .map_err(|errors| format!("compiler context cannot be lowered: {errors:?}"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }
    pub fn is_for_runtime(&self, program: &crate::plan::RuntimeProgram) -> bool {
        if let Some(Ok(prepared)) = self.runtime.get() {
            return Arc::ptr_eq(&prepared.runtime, program);
        }
        self.definitions
            .get()
            .and_then(|result| result.as_ref().ok())
            .is_some_and(|definitions| {
                Arc::ptr_eq(
                    definitions.catalog().checked_program().hir.shared_program(),
                    program.hir.shared_program(),
                )
            })
    }
    pub fn native_definitions(&self) -> Result<Arc<NativeDefinitionStore>, String> {
        self.load_definitions().cloned()
    }

    pub fn definitions(&self) -> &Arc<NativeDefinitionStore> {
        self.load_definitions()
            .expect("compiler operation must initialize its checked service context")
    }
    pub fn is_for(&self, project: &CheckedProject) -> bool {
        Arc::ptr_eq(self.definitions().catalog().checked_program(), project)
    }

    /// Reifies code data under this checked program's AgentDef ABI. It does not
    /// compile the definition, grant Code authority, or accept caller TypeIds.
    pub fn definition_value(
        &self,
        definition: etas_code::definition::DefinitionRef,
    ) -> Result<crate::api::InterpValue, etas_frontend::code::definition::NativeDefinitionError>
    {
        use etas_frontend::code::{definition::NativeDefinitionError, descriptor::ProjectionError};
        let view = self.definitions().resolve(&definition)?;
        let catalog = self.definitions().catalog();
        let ty = catalog
            .agent_component(view.identity())
            .and_then(|component| catalog.checked_program().types.agent_signature(component))
            .and_then(|signature| signature.definition_type)
            .ok_or_else(|| {
                NativeDefinitionError::Projection(ProjectionError::MissingIdentity(
                    "checked AgentDef ABI for definition value".into(),
                ))
            })?;
        Ok(crate::api::InterpValue::AgentDefinition(
            crate::value::AgentDefinitionValue::new(
                ty,
                definition,
                self.definitions().clone(),
                self.runtime()
                    .map_err(|error| {
                        NativeDefinitionError::Projection(ProjectionError::Invalid(error))
                    })?
                    .runtime
                    .clone(),
            ),
        ))
    }

    /// Reifies a flow definition using a reflection site in the checked project.
    pub fn callable_definition_value_at(
        &self,
        expression: etas_hir::HirExprId,
        definition: etas_code::definition::DefinitionRef,
    ) -> Result<crate::api::InterpValue, etas_frontend::code::definition::NativeDefinitionError>
    {
        use etas_frontend::code::{
            definition::{NativeDefinitionError, StaticReflectionView},
            descriptor::ProjectionError,
        };
        let catalog = self.definitions().catalog();
        let view = self.definitions().resolve(&definition)?;
        let fact = catalog
            .checked_program()
            .checked_reflections()
            .get(&expression)
            .ok_or_else(|| {
                NativeDefinitionError::Projection(ProjectionError::MissingIdentity(
                    "checked callable reflection site".into(),
                ))
            })?;
        let StaticReflectionView::Callable(header) = catalog
            .static_reflection(expression)
            .map_err(NativeDefinitionError::Projection)?
        else {
            return Err(NativeDefinitionError::Projection(ProjectionError::Invalid(
                "reflection site does not identify a callable".into(),
            )));
        };
        if header.id.as_declaration() != Some(view.identity())
            || view.identity().kind() != etas_code::DefinitionKind::Flow
        {
            return Err(NativeDefinitionError::Projection(ProjectionError::Invalid(
                "reflection site and flow definition have different identities".into(),
            )));
        }
        let graph = catalog.callable_descriptors(&header.id).ok_or_else(|| {
            NativeDefinitionError::Projection(ProjectionError::MissingIdentity(
                "checked callable descriptor graph".into(),
            ))
        })?;
        let snapshot_type = view.signature_type().ok_or_else(|| {
            NativeDefinitionError::Projection(ProjectionError::MissingIdentity(
                "checked flow snapshot signature".into(),
            ))
        })?;
        let fingerprint = |graph: &etas_code::descriptor::DescriptorGraph, ty| {
            graph.type_fingerprint(ty).map_err(|error| {
                NativeDefinitionError::Projection(ProjectionError::Invalid(error.to_string()))
            })
        };
        if fingerprint(graph, header.signature)?
            != fingerprint(view.signature_descriptors(), snapshot_type)?
        {
            return Err(NativeDefinitionError::Projection(ProjectionError::Invalid(
                "reflection site and flow definition have different checked signatures".into(),
            )));
        }
        let value = crate::value::CallableDefinitionValue::new(
            fact.descriptor_type,
            header.clone(),
            view.body().cloned(),
            self.definitions().clone(),
            self.runtime()
                .map_err(|error| {
                    NativeDefinitionError::Projection(ProjectionError::Invalid(error))
                })?
                .runtime
                .clone(),
        )
        .and_then(|value| value.with_definition(definition))
        .map_err(|error| NativeDefinitionError::Projection(ProjectionError::Invalid(error)))?;
        Ok(crate::api::InterpValue::CallableDefinition(value))
    }
}

impl std::fmt::Debug for PreparedCodeDefinitions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedCodeDefinitions")
            .finish_non_exhaustive()
    }
}
