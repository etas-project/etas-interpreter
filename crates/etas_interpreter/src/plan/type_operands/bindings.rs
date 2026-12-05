//! Binder extraction programs for already checked Handler request ABIs.
//! Nodes share the template's structure; execution reads fixed operand slots.
use super::*;

const ABI_ERROR: &str = "Handler request differs from its instantiated payload or result ABI";
const ROW_ERROR: &str = "Handler request effect arguments are not closed";

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct RequestBindings {
    roots: Box<[u32]>,
    nodes: Vec<Instruction>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Instruction {
    Ignore,
    Bind(TypeId),
    Operands(Box<[Projection]>),
}

#[derive(Debug, Serialize, Deserialize)]
enum Projection {
    Child(u32, u32),
    Row(u32, u32),
}

enum Task {
    Visit(usize, u32, TypeId),
    Capture(usize, u32, u32),
}

fn node(
    ty: TypeId,
    operands: &TypeOperands,
    allowed: &[TypeId],
    ids: &mut HashMap<TypeId, u32>,
    nodes: &mut Vec<Instruction>,
    pending: &mut Vec<TypeId>,
) -> u32 {
    if operands.closed(ty) && allowed.binary_search(&ty).is_err() {
        return 0;
    }
    *ids.entry(ty).or_insert_with(|| {
        let id = nodes.len() as u32;
        nodes.push(Instruction::Ignore);
        pending.push(ty);
        id
    })
}

impl RequestBindings {
    pub(crate) fn lower(
        roots: impl IntoIterator<Item = TypeId>,
        allowed: &[TypeId],
        parameters: &[String],
        operands: &TypeOperands,
    ) -> Self {
        let mut result = Self {
            nodes: vec![Instruction::Ignore],
            ..Self::default()
        };
        let mut ids = HashMap::new();
        let mut pending = Vec::new();
        result.roots = roots
            .into_iter()
            .map(|ty| {
                node(
                    ty,
                    operands,
                    allowed,
                    &mut ids,
                    &mut result.nodes,
                    &mut pending,
                )
            })
            .collect();
        while let Some(ty) = pending.pop() {
            let instruction = if allowed.binary_search(&ty).is_ok() {
                Instruction::Bind(ty)
            } else if !operands.is_existential(ty)
                && let Some((family, types, rows)) = operands.parts(ty)
            {
                let children: Vec<_> = types
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, &ty)| {
                        let child = node(
                            TypeId(ty),
                            operands,
                            allowed,
                            &mut ids,
                            &mut result.nodes,
                            &mut pending,
                        );
                        (child != 0).then_some(Projection::Child(slot as u32, child))
                    })
                    .collect();
                let rows: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, &row)| {
                        operands.rows[row as usize]
                            .tail
                            .as_ref()
                            .is_some_and(|name| parameters.contains(name))
                            .then_some(Projection::Row(slot as u32, row))
                    })
                    .collect();
                let projections: Box<[_]> =
                    if operands.families[family as usize].shape == Shape::Handler {
                        rows.into_iter().chain(children).collect()
                    } else {
                        children.into_iter().chain(rows).collect()
                    };
                Instruction::Operands(projections)
            } else {
                Instruction::Ignore
            };
            result.nodes[ids[&ty] as usize] = instruction;
        }
        result
    }

    pub(crate) fn bind(
        &self,
        actual: &[TypeId],
        names: &[(String, TypeId, bool)],
        outer: &GenericBindings,
        operands: &TypeOperands,
    ) -> Result<GenericBindings, String> {
        if actual.len() != self.roots.len() {
            return Err(ABI_ERROR.into());
        }
        let mut bindings = outer.clone();
        let mut equations = vec![Vec::new(); actual.len()];
        let mut visited = HashSet::new();
        let mut pending: Vec<_> = self
            .roots
            .iter()
            .zip(actual)
            .enumerate()
            .rev()
            .map(|(root, (&instruction, &ty))| Task::Visit(root, instruction, ty))
            .collect();
        while let Some(task) = pending.pop() {
            let (root, id, ty) = match task {
                Task::Capture(root, expected, actual) => {
                    equations[root].push((expected, actual));
                    continue;
                }
                Task::Visit(root, id, ty) => (root, id, ty),
            };
            if !visited.insert((root, id, ty)) {
                continue;
            }
            match &self.nodes[id as usize] {
                Instruction::Ignore => (),
                Instruction::Bind(subject) => {
                    if bindings
                        .parameters
                        .insert(*subject, ty)
                        .is_some_and(|previous| previous != ty)
                    {
                        return Err(
                            "Handler generic parameter has conflicting request types".into()
                        );
                    }
                }
                Instruction::Operands(projections) => {
                    let (_, actual_types, actual_rows) = operands.parts(ty).ok_or(ABI_ERROR)?;
                    for projection in projections.iter().rev() {
                        let task = match *projection {
                            Projection::Child(slot, instruction) => Task::Visit(
                                root,
                                instruction,
                                TypeId(*actual_types.get(slot as usize).ok_or(ABI_ERROR)?),
                            ),
                            Projection::Row(slot, expected) => Task::Capture(
                                root,
                                expected,
                                *actual_rows.get(slot as usize).ok_or(ROW_ERROR)?,
                            ),
                        };
                        pending.push(task);
                    }
                }
            }
        }
        let mut row_bindings = bindings.clone();
        row_bindings.rows.clear();
        for (name, subject, use_name) in names {
            if let Some(&actual) = bindings.parameters.get(subject) {
                row_bindings.types.insert(name.clone(), actual);
                if *use_name {
                    bindings.types.insert(name.clone(), actual);
                }
            }
        }
        for root in equations {
            bind_rows(&root, &row_bindings, &mut bindings, operands)?;
        }
        Ok(bindings)
    }
}

struct Equation {
    fixed: EffectRowRef,
    actual: EffectRowRef,
}

fn bind_rows(
    equations: &[(u32, u32)],
    row_bindings: &GenericBindings,
    bindings: &mut GenericBindings,
    operands: &TypeOperands,
) -> Result<(), String> {
    let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
    let mut instance = operands.instantiate(row_bindings);
    for &(expected, actual) in equations {
        let expected = &operands.rows[expected as usize];
        let name = expected
            .tail
            .as_deref()
            .expect("compiled Handler row binder");
        let fixed = instance.substitute_effect_row(&EffectRowRef {
            effects: expected.effects.clone(),
            tail: None,
        })?;
        let actual = &operands.rows[actual as usize];
        let mut actual_effects = instance.substitute_effect_row(&EffectRowRef {
            effects: actual.effects.clone(),
            tail: None,
        })?;
        actual_effects.tail = actual.tail.clone();
        let actual = actual_effects;
        if actual.tail.as_deref() == Some(name) {
            return Err(ROW_ERROR.into());
        }
        groups
            .entry(name)
            .or_default()
            .push(Equation { fixed, actual });
    }
    for (name, group) in groups {
        let mut bound = bindings.rows.get(name).cloned();
        let explicit = bound.is_some();
        for equation in &group {
            if !equation.fixed.effects.iter().all(|fixed| {
                equation
                    .actual
                    .effects
                    .iter()
                    .any(|actual| operands.same_effect(fixed, actual))
            }) {
                return Err(ROW_ERROR.into());
            }
            if !explicit {
                let bound = bound.get_or_insert_with(|| EffectRowRef {
                    effects: vec![],
                    tail: equation.actual.tail.clone(),
                });
                if bound.tail != equation.actual.tail {
                    return Err(ROW_ERROR.into());
                }
                for effect in &equation.actual.effects {
                    if !equation
                        .fixed
                        .effects
                        .iter()
                        .any(|fixed| operands.same_effect(fixed, effect))
                        && !bound
                            .effects
                            .iter()
                            .any(|existing| operands.same_effect(existing, effect))
                    {
                        bound.effects.push(effect.clone());
                    }
                }
            }
        }
        let bound = bound.expect("compiled row extraction has an equation");
        let mut normalized = instance.substitute_effect_row(&EffectRowRef {
            effects: bound.effects.clone(),
            tail: None,
        })?;
        normalized.tail = bound.tail.clone();
        for equation in &group {
            let combined = equation.fixed.effects.iter().chain(&normalized.effects);
            if normalized.tail != equation.actual.tail
                || !combined.clone().all(|effect| {
                    equation
                        .actual
                        .effects
                        .iter()
                        .any(|actual| operands.same_effect(effect, actual))
                })
                || !equation.actual.effects.iter().all(|actual| {
                    combined
                        .clone()
                        .any(|effect| operands.same_effect(effect, actual))
                })
            {
                return Err(ROW_ERROR.into());
            }
        }
        bindings.rows.insert(name.to_owned(), bound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use etas_types::{EffectRef, FlowType, NamedTypeRef, PrimitiveType, Type, TypeInterner};

    #[test]
    fn restored_handler_program_binds_nested_types_and_rows_without_the_type_store() {
        let mut types = TypeInterner::new();
        let int = types.primitive(PrimitiveType::I32);
        let parameter = types.intern(Type::Named(NamedTypeRef {
            name: "T".into(),
            source_parameter: None,
        }));
        let error = |ty| EffectRef {
            name: "Error".into(),
            args: vec![EffectArgRef::Type(ty)],
        };
        let console = EffectRef {
            name: "Console.stdout_write".into(),
            args: vec![],
        };
        let function = |ty, effects, tail| {
            Type::Function(FlowType {
                input: vec![ty],
                output: ty,
                effects: Some(EffectRowRef { effects, tail }),
            })
        };
        let template = types.intern(function(
            parameter,
            vec![error(parameter)],
            Some("E".into()),
        ));
        let concrete = types.intern(function(int, vec![error(int), console.clone()], None));
        let operands = TypeOperands::lower(types.store(), &Default::default(), false, |ty| {
            ty == parameter
        });
        let program = RequestBindings::lower(
            [template, parameter],
            &[parameter],
            &["E".into()],
            &operands,
        );
        let wire =
            bincode::serde::encode_to_vec((&operands, &program), bincode::config::standard())
                .unwrap();
        drop(program);
        drop(operands);
        drop(types);
        let ((operands, program), _): ((TypeOperands, RequestBindings), _) =
            bincode::serde::decode_from_slice(&wire, bincode::config::standard()).unwrap();
        let bindings = program
            .bind(
                &[concrete, int],
                &[("T".into(), parameter, true)],
                &GenericBindings::default(),
                &operands,
            )
            .unwrap();
        assert_eq!(bindings.parameters[&parameter], int);
        assert_eq!(
            bindings.rows["E"],
            EffectRowRef {
                effects: vec![console],
                tail: None
            }
        );
        assert_eq!(
            operands.instantiate(&bindings).substitute(template),
            Ok(concrete)
        );
    }
}
