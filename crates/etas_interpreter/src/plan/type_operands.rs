//! Type operands after applying an empty dictionary to a checked program.
//! Declarations whose bodies are opaque to substitution (such as an enum)
//! also have fixed identity inside generic calls, unless explicitly rebound.
use crate::control::GenericBindings;
use etas_types::{Type, TypeId, TypeStore};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct TypeOperands {
    // Two bits per TypeId. Zero leaves the operand to dictionary evaluation.
    modes: Vec<u8>,
    remapped: HashMap<TypeId, TypeId>,
}

impl TypeOperands {
    const IDENTITY: u8 = 1;
    const ATOMIC: u8 = 2;
    const REMAPPED: u8 = 3;

    pub(super) fn lower(store: &TypeStore) -> Self {
        let bindings = GenericBindings::new();
        let mut substitution = bindings.substitution(store);
        let mut table = Self {
            modes: vec![0; store.len().div_ceil(4)],
            remapped: HashMap::new(),
        };
        for (id, data) in store.iter() {
            let mode = match data {
                Type::Primitive(_)
                | Type::IntegerLiteral { .. }
                | Type::Enum(_)
                | Type::Nominal(_)
                | Type::AgentContext(_)
                | Type::SchedulerHandle
                | Type::Prompt
                | Type::PromptPart => Self::ATOMIC,
                _ => match substitution.substitute(id) {
                    Ok(output) if id == output => Self::IDENTITY,
                    Ok(output) => {
                        table.remapped.insert(id, output);
                        Self::REMAPPED
                    }
                    Err(_) => continue,
                },
            };
            table.modes[id.0 as usize / 4] |= mode << (2 * (id.0 % 4));
        }
        table
    }

    pub(crate) fn fixed(&self, id: TypeId, bindings: &GenericBindings) -> Option<TypeId> {
        let mode = (self.modes.get(id.0 as usize / 4)? >> (2 * (id.0 % 4))) & 3;
        match mode {
            Self::ATOMIC if !bindings.parameters.contains_key(&id) => Some(id),
            Self::IDENTITY if bindings.is_empty() => Some(id),
            Self::REMAPPED if bindings.is_empty() => self.remapped.get(&id).copied(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etas_types::{PrimitiveType, TypeInterner, ty::NamedTypeRef};

    #[test]
    fn fixed_operands_preserve_generic_array_instantiation() {
        let mut types = TypeInterner::new();
        let i32_type = types.primitive(PrimitiveType::I32);
        let parameter = types.intern(Type::Named(NamedTypeRef {
            name: "T".into(),
            source_parameter: None,
        }));
        let array = types.intern(Type::Array(parameter));
        let concrete = types.intern(Type::Array(i32_type));
        let store = types.store();
        let table = TypeOperands::lower(store);
        let empty = GenericBindings::new();
        assert_eq!(table.fixed(array, &empty), Some(array));
        let mut dictionary = GenericBindings::new();
        dictionary.parameters.insert(parameter, i32_type);
        assert_eq!(table.fixed(i32_type, &dictionary), Some(i32_type));
        assert_eq!(table.fixed(array, &dictionary), None);
        assert_eq!(
            dictionary.substitution(store).substitute(array).unwrap(),
            concrete
        );
    }
}
