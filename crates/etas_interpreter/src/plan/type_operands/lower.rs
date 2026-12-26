use super::*;
use etas_types::{HandlerProducedEffects, ResourceHandleType, Type, TypeStore};

impl TypeOperands {
    pub(crate) fn lower(
        store: &TypeStore,
        known: &etas_types::KnownStdTypes,
        source_values: bool,
        is_binder: impl Fn(TypeId) -> bool,
    ) -> Self {
        let mut table = Self {
            source_values,
            execution: known.execution.clone(),
            ..Default::default()
        };
        table.freezable_types = vec![0; store.len().div_ceil(64)];
        for (id, allowed) in etas_frontend::compiled_freezable_types(store)
            .into_iter()
            .enumerate()
        {
            if allowed {
                table.freezable_types[id / 64] |= 1 << (id % 64);
            }
        }
        let mut families = HashMap::new();
        let mut row_ids = HashMap::new();
        let empty = GenericBindings::default();
        let mut substitution = empty.substitution(store);
        let native_name = |id| {
            known.runtime_types.values().any(|&ty| ty == id) || known.opaque_values.contains(&id)
        };
        let mut value_substitution = empty
            .substitution(store)
            .require_closed_parameters(&native_name);
        let mut site_rows = Vec::new();
        let mut atom_ids = HashMap::new();
        for (id, ty) in store.iter() {
            if let Some(identity) = store.parameter_identity(id) {
                table.parameter_owners.insert(id, identity.owner().clone());
            }
            if etas_types::source_execution::is_scoped_handle(store, known, id) {
                let word = id.0 as usize / 64;
                table.scoped_handles.resize(word + 1, 0);
                table.scoped_handles[word] |= 1 << (id.0 % 64);
            }
            let page = table.pages.build_slot(id);
            let start = page.edges.len() as u32;
            let family = match ty {
                Type::Named(named) => {
                    if store.parameter_identity(id).is_none() {
                        table.names.insert(id, named.name.clone());
                    }
                    PARAMETER
                }
                Type::Primitive(_)
                | Type::Var(_)
                | Type::Enum(_)
                | Type::IntegerLiteral { .. }
                | Type::Nominal(_)
                | Type::AgentContext(_)
                | Type::SchedulerHandle
                | Type::Prompt
                | Type::PromptPart
                | Type::MemoryPlace(_) => ATOM,
                _ => {
                    let mut skeleton = ty.clone();
                    site_rows.clear();
                    split(&mut skeleton, &mut page.edges, |row| {
                        let next = row_ids.len() as u32;
                        let n = *row_ids.entry(row.clone()).or_insert(next);
                        if n == next {
                            table.rows.push(row);
                        }
                        site_rows.push(n);
                    });
                    page.edges.extend_from_slice(&site_rows);
                    let n = *families.entry(skeleton).or_insert_with(|| {
                        table.families.push(Family {
                            rows: site_rows.len() as u8,
                            shape: value_shape(ty, known),
                            kind: value_kind(ty),
                            constructor: match ty {
                                Type::Applied { constructor, .. } => Some(TypeId(constructor.0)),
                                _ => None,
                            },
                            label: match ty {
                                Type::ResourceHandle(ResourceHandleType::Other {
                                    name, ..
                                }) => Some(name.clone().into_boxed_str()),
                                _ => None,
                            },
                        });
                        (table.families.len() - 1) as u32
                    });
                    if store.nominal_identity(id).is_none()
                        && store.parameter_identity(id).is_none()
                    {
                        table.instances.push(id);
                    }
                    n
                }
            };
            page.nodes.push(Node { family, start });
            if family >= PARAMETER {
                let canonical = *atom_ids.entry(ty).or_insert(id);
                if canonical != id {
                    table.exact_atom_aliases.push((id, canonical));
                }
            }
            let mut flags = match family {
                ATOM if matches!(ty, Type::SchedulerHandle) => ATOMIC | SCHEDULER,
                ATOM => ATOMIC,
                PARAMETER => NAMED,
                _ => 0,
            };
            if substitution.substitute(id) == Ok(id) {
                flags |= EMPTY_FIXED;
            }
            if substitution.validate_closed_argument(id).is_ok() {
                flags |= CLOSED | CLOSED_VALUE;
            } else if value_substitution.substitute(id) == Ok(id) {
                // Value contracts allow abstract effect rows and canonical
                // native atoms, but all type parameters must be bound.
                flags |= CLOSED_VALUE;
            }
            if is_binder(id) {
                flags |= BINDER;
            }
            if matches!(ty, Type::Existential { .. }) {
                flags |= EXISTENTIAL;
            }
            match ty {
                Type::Nominal(nominal) => {
                    flags |= NOMINAL;
                    table.names.insert(id, nominal.name.clone());
                }
                Type::Enum(_) => flags |= ENUM,
                Type::Prompt => flags |= PROMPT,
                Type::Var(_) => flags |= VARIABLE,
                Type::IntegerLiteral { .. } => flags |= INTEGER_LITERAL,
                _ => {}
            }
            table.flags.push(flags);
        }
        let effects: std::collections::BTreeSet<_> = table
            .rows
            .iter()
            .flat_map(|row| row.effects.iter())
            .collect();
        let mut classes = HashMap::<_, Vec<(u32, &etas_types::EffectRef)>>::new();
        let mut next_class = 0;
        for effect in effects {
            let group = classes
                .entry((effect.name.as_str(), effect.args.len()))
                .or_default();
            let class = if let Some((class, _)) = group.iter().find(|(_, representative)| {
                etas_types::solver::effect_row::effect_refs_equal(store, effect, representative)
            }) {
                *class
            } else {
                let class = next_class;
                next_class += 1;
                group.push((class, effect));
                class
            };
            table.effect_classes.insert(effect.clone(), class);
        }
        let mut instances = std::mem::take(&mut table.instances);
        let key = |id| {
            table
                .pages
                .get(id)
                .expect("all candidate instances have linked operands")
        };
        instances.sort_unstable_by(|&a, &b| key(a).cmp(&key(b)).then(a.cmp(&b)));
        // Multiple modules may carry structurally identical instances. Keep
        // the first eligible ID, as the compiler's structural lookup does.
        instances.dedup_by(|a, b| key(*a) == key(*b));
        let mut offsets = vec![0; table.families.len() + 1];
        for &id in &instances {
            offsets[key(id).0 as usize + 1] += 1u32;
        }
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        table.family_offsets = offsets;
        table.instances = instances;
        table.row_order = (0..table.rows.len() as u32).collect();
        table
            .row_order
            .sort_unstable_by(|&a, &b| table.rows[a as usize].cmp(&table.rows[b as usize]));
        table.pages.finish();
        table
    }
}

fn value_kind(ty: &Type) -> ValueKind {
    match ty {
        Type::Array(_) => ValueKind::Array,
        Type::List(_) => ValueKind::List,
        Type::Set(_) => ValueKind::Set,
        Type::Slice(_) => ValueKind::Slice,
        Type::Record(_) => ValueKind::Record,
        Type::Map { .. } => ValueKind::Map,
        Type::Store { .. } => ValueKind::Store,
        Type::Range { .. } => ValueKind::Range,
        Type::Schema(_) => ValueKind::Schema,
        Type::Message(_) => ValueKind::Message,
        Type::MemorySelection(_) => ValueKind::MemorySelection,
        Type::MemoryRegion(_) => ValueKind::MemoryRegion,
        Type::ResourceHandle(ResourceHandleType::MemoryRegion { .. }) => {
            ValueKind::ResourceMemoryRegion
        }
        Type::ResourceHandle(ResourceHandleType::ExternalTool { .. }) => {
            ValueKind::ResourceExternal
        }
        Type::ResourceHandle(ResourceHandleType::Other { .. }) => ValueKind::ResourceOther,
        Type::Function(_) => ValueKind::Function,
        Type::Handler(_) => ValueKind::Handler,
        Type::Task(_) => ValueKind::Task,
        Type::Continuation(_) => ValueKind::Continuation,
        Type::Tuple(_) => ValueKind::Tuple,
        Type::Option(_) => ValueKind::Option,
        Type::Result { .. } => ValueKind::Result,
        Type::Applied { .. } => ValueKind::Applied,
        Type::Trust { wrapper, .. } => ValueKind::Trust(*wrapper),
        Type::Refined { .. } => ValueKind::Refined,
        _ => ValueKind::Other,
    }
}

fn value_shape(ty: &Type, known: &etas_types::KnownStdTypes) -> Shape {
    match ty {
        Type::Function(_) => Shape::Function,
        Type::Handler(_) => Shape::Handler,
        Type::Continuation(_) => Shape::Continuation,
        Type::Tuple(_) => Shape::Tuple,
        Type::Option(_) => Shape::Option,
        Type::Result { .. } => Shape::Result,
        Type::Task(_) => Shape::Task,
        Type::Applied { constructor, .. } if known.option_enum == Some(TypeId(constructor.0)) => {
            Shape::SourceOption
        }
        Type::Applied { constructor, .. } if known.result_enum == Some(TypeId(constructor.0)) => {
            Shape::SourceResult
        }
        Type::Applied { constructor, .. }
            if known.execution.task == Some(TypeId(constructor.0)) =>
        {
            Shape::SourceTask
        }
        Type::Applied { constructor, .. }
            if known.execution.continuation == Some(TypeId(constructor.0)) =>
        {
            Shape::SourceContinuation
        }
        _ => Shape::Other,
    }
}

// Static labels and generic constructor identity stay in the compile-time key.
// Only the dense family ID and its actual operands are emitted.
fn split(ty: &mut Type, edges: &mut Vec<u32>, mut push_row: impl FnMut(EffectRowRef)) {
    let mut child = |ty: &mut TypeId| edges.push(std::mem::replace(ty, TypeId(0)).0);
    let mut row = |r: &mut EffectRowRef| {
        let original = std::mem::replace(
            r,
            EffectRowRef {
                effects: vec![],
                tail: None,
            },
        );
        push_row(original);
    };
    match ty {
        Type::Existential { bounds } => {
            for bound in bounds {
                bound.args.iter_mut().for_each(&mut child);
            }
        }
        Type::Array(t)
        | Type::List(t)
        | Type::Set(t)
        | Type::Slice(t)
        | Type::Range { index: t }
        | Type::Option(t)
        | Type::Schema(t)
        | Type::Message(t)
        | Type::MemorySelection(t)
        | Type::MemoryRegion(t)
        | Type::Trust { inner: t, .. }
        | Type::Refined { base: t, .. }
        | Type::ResourceHandle(
            ResourceHandleType::ExternalTool { signature: t }
            | ResourceHandleType::MemoryRegion { schema: t },
        ) => child(t),
        Type::Map { key, value }
        | Type::Store { key, value }
        | Type::Result {
            ok: key,
            err: value,
        } => {
            child(key);
            child(value);
        }
        Type::Tuple(args)
        | Type::Applied { args, .. }
        | Type::ResourceHandle(ResourceHandleType::Other { args, .. }) => {
            args.iter_mut().for_each(child)
        }
        Type::Record(record) => {
            for field in &mut record.fields {
                child(&mut field.ty);
            }
        }
        Type::Function(flow) => {
            flow.input.iter_mut().for_each(&mut child);
            child(&mut flow.output);
            if let Some(r) = &mut flow.effects {
                row(r);
            }
        }
        Type::Handler(handler) => {
            if let Some(t) = &mut handler.result {
                child(t);
            }
            row(&mut handler.handled);
            if let HandlerProducedEffects::Explicit(r) = &mut handler.produced {
                row(r);
            }
        }
        Type::Task(task) => {
            child(&mut task.output);
            row(&mut task.effects);
        }
        Type::Continuation(k) => {
            child(&mut k.action_output);
            if let Some(t) = &mut k.handled_answer {
                child(t);
            }
            if let Some(r) = &mut k.residual_effects {
                row(r);
            }
        }
        _ => unreachable!("only structural types have a constructor family"),
    }
}
