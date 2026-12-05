use super::{RevisionValueFailure as Failure, Walk};
use crate::value::{AgentDefinitionValue, CodeMetadataValue, InterpValue};
use etas_types::{Type, TypeId};

impl Walk<'_> {
    pub(super) fn code_value(
        &self,
        from: TypeId,
        to: TypeId,
        value: InterpValue,
    ) -> Result<InterpValue, Failure> {
        let source = &self.source.dispatch().known_types().code;
        let target = &self.target.dispatch().known_types().code;
        let paired = |left, right| left == Some(from) && right == Some(to);
        let retained = self.source.hir.source_standard_types
            && self.target.hir.source_standard_types
            && paired(
                crate::value::source_code::retained_type(self.source.dispatch()),
                crate::value::source_code::retained_type(self.target.dispatch()),
            );
        let callable_definition = |program: &crate::plan::RuntimeProgram, ty, known| {
            let constructor = program
                .dispatch()
                .type_operands()
                .applied(ty)
                .filter(|(_, args)| args.len() == 1)
                .map_or(ty, |(constructor, _)| constructor);
            known == Some(constructor)
        };
        match value {
            InterpValue::AgentDefinition(value) => {
                let applied = |program: &crate::plan::RuntimeProgram, ty, known| {
                    program.dispatch().type_operands().applied(ty).is_some_and(
                        |(constructor, args)| Some(constructor) == known && args.len() == 1,
                    )
                };
                if value.ty() != from
                    || !(retained
                        || (applied(self.source, from, source.agent_definition)
                            && applied(self.target, to, target.agent_definition)))
                {
                    return Err(Failure::UnsupportedType);
                }
                if !std::sync::Arc::ptr_eq(value.program(), self.source) {
                    return Err(Failure::WrongProgram);
                }
                Ok(InterpValue::AgentDefinition(
                    AgentDefinitionValue::with_abi(
                        to,
                        value.definition().clone(),
                        value.backend().clone(),
                        self.target.clone(),
                    ),
                ))
            }
            InterpValue::CallableDefinition(value)
                if value.ty() == from
                    && (retained
                        || (callable_definition(
                            self.source,
                            from,
                            source.callable_definition,
                        ) && callable_definition(
                            self.target,
                            to,
                            target.callable_definition,
                        ))) =>
            {
                if !std::sync::Arc::ptr_eq(value.program(), self.source) {
                    return Err(Failure::WrongProgram);
                }
                Ok(InterpValue::CallableDefinition(
                    value.in_revision(to, self.target.clone()),
                ))
            }
            InterpValue::SyntaxBlock(value)
                if value.ty() == from
                    && (paired(source.syntax_block, target.syntax_block)
                        || (self.source.hir.source_standard_types
                            && self.target.hir.source_standard_types
                            && paired(
                                crate::value::source_code::retained_syntax_type(
                                    self.source.dispatch(),
                                ),
                                crate::value::source_code::retained_syntax_type(
                                    self.target.dispatch(),
                                ),
                            ))) =>
            {
                Ok(InterpValue::SyntaxBlock(value.in_revision(to)))
            }
            InterpValue::CodeMetadata(value) if value.ty() == from => {
                CodeMetadataValue::new(target, to, value.payload().clone())
                    .map(InterpValue::CodeMetadata)
                    .map_err(|_| Failure::InconsistentLayout)
            }
            _ => Err(Failure::UnsupportedType),
        }
    }
}
