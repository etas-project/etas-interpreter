use super::{CheckedActionInvocation, GenericBindings};
use etas_frontend::CheckedProgram;
use etas_hir::{HirHandlerArmId, HirOwner};
use etas_types::{EffectArgRef, Type};
use std::{borrow::Cow, collections::HashSet};

/// An arm's current request, checked in the same type universe as its locals.
/// Shared frame aliases keep the request even without a named continuation.
#[derive(Clone, Debug)]
pub(crate) struct HandlerActivation {
    pub arm: HirHandlerArmId,
    pub request: CheckedActionInvocation,
    pub bindings: GenericBindings,
    pub memory_place: Option<SourceActionTarget>,
}

/// A wildcard in a shared SDK body can acquire a concrete selector from the
/// evaluated resource. The checked action identity remains in the original proof.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum SourceActionTarget {
    Memory { region: String, path: Vec<String> },
    Pty { profile: Vec<String> },
}

impl SourceActionTarget {
    pub fn from_store(store: etas_host::StoreRef) -> Self {
        Self::Memory {
            region: store.region.stable_id,
            path: store.path,
        }
    }

    pub fn matches_action(
        &self,
        checked: &etas_frontend::CheckedProject,
        arm: &etas_effects::Effect,
        request: &etas_effects::Effect,
    ) -> bool {
        let (
            etas_effects::Effect::AppliedAction(arm),
            etas_effects::Effect::AppliedAction(request),
        ) = (arm, request)
        else {
            return false;
        };
        if arm.action != request.action || request.args.as_slice() != [EffectArgRef::Wildcard] {
            return false;
        }
        match self {
            Self::Memory { region, path } => {
                request.action.tag == etas_effects::MEMORY_TAG
                    && Self::matches_selector(checked, &arm.args, region, path) == Some(true)
            }
            Self::Pty { profile } => {
                request.action.tag == etas_effects::COMMAND_TAG
                    && checked
                        .effect_registry
                        .action_signature(&request.action)
                        .is_some_and(|signature| {
                            matches!(
                                signature.name.as_str(),
                                "start_pty" | "read_pty" | "write_pty" | "resize_pty" | "stop_pty"
                            )
                        })
                    && match arm.args.as_slice() {
                        [EffectArgRef::Path(path)] => path == profile,
                        _ => false,
                    }
            }
        }
    }

    pub fn matches_selector(
        checked: &etas_frontend::CheckedProject,
        selector: &[EffectArgRef],
        region: &str,
        store_path: &[String],
    ) -> Option<bool> {
        let path = match selector {
            [EffectArgRef::Path(path)] => path,
            [EffectArgRef::Type(ty)] => match checked.type_store.get(*ty)? {
                Type::MemoryPlace(place) => &place.segments,
                _ => return None,
            },
            _ => return None,
        };
        for (root, fact) in &checked.types.resource_handles {
            let Some(prefix) = checked.hir.declaration_path(*root) else {
                continue;
            };
            let Some(fields) = path.strip_prefix(prefix.as_slice()) else {
                continue;
            };
            let etas_types::ResourceHandleFact::MemoryRegion { stable_id, .. } = fact;
            return Some(stable_id == region && store_path.starts_with(fields));
        }
        None
    }
}

impl HandlerActivation {
    pub fn checked(
        checked: &CheckedProgram,
        dispatch: &crate::plan::IntrinsicDispatchTable,
        arm: HirHandlerArmId,
        request: CheckedActionInvocation,
        outer: &GenericBindings,
        memory_place: Option<SourceActionTarget>,
    ) -> Result<Self, String> {
        request.validate_origin()?;
        if !std::sync::Arc::ptr_eq(checked, &request.program) {
            return Err("Handler request belongs to a different checked program".into());
        }
        let request_layout = dispatch
            .handler_request(arm)
            .ok_or("Handler has no checked request signature")?;
        let effect = dispatch
            .handler_action(arm)
            .ok_or("Handler has no checked action identity")?;
        let mut effect = effect.clone();
        if let etas_effects::Effect::AppliedAction(instance) = &mut effect {
            for argument in &mut instance.args {
                if let etas_types::EffectArgRef::Type(ty) = argument {
                    *ty = outer
                        .substitution(&checked.type_store)
                        .substitute(*ty)
                        .map_err(|error| error.to_string())?;
                }
            }
        }
        let memory_place = if (etas_effects::EffectCoverage {
            registry: &checked.effect_registry,
            types: &checked.type_store,
        })
        .covers(&effect, &request.effect)
        {
            None
        } else {
            Some(
                memory_place
                    .filter(|place| place.matches_action(checked, &effect, &request.effect))
                    .ok_or("Handler activation differs from its checked action selector")?,
            )
        };
        if request_layout.parameters.len() != request.parameters.len() {
            return Err("Handler request parameter arity differs".into());
        }
        if request_layout.ignores_abi {
            return Ok(Self {
                arm,
                request,
                bindings: outer.clone(),
                memory_place,
            });
        }
        let pairs = request_layout
            .parameters
            .iter()
            .copied()
            .zip(request.parameters.iter().copied())
            .chain(std::iter::once((request_layout.output, request.output)))
            .collect::<Vec<_>>();
        let mut bindings = outer.clone();
        let mut pending = pairs.clone();
        let mut visited = HashSet::new();
        while let Some((expected, actual)) = pending.pop() {
            if !visited.insert((expected, actual)) {
                continue;
            }
            if request_layout.allowed.binary_search(&expected).is_ok() {
                if bindings
                    .parameters
                    .insert(expected, actual)
                    .is_some_and(|previous| previous != actual)
                {
                    return Err("Handler generic parameter has conflicting request types".into());
                }
                continue;
            }
            if expected == actual {
                continue;
            }
            match (
                checked.type_store.get(expected),
                checked.type_store.get(actual),
            ) {
                (Some(Type::Array(a)), Some(Type::Array(b)))
                | (Some(Type::List(a)), Some(Type::List(b)))
                | (Some(Type::Set(a)), Some(Type::Set(b)))
                | (Some(Type::Slice(a)), Some(Type::Slice(b)))
                | (Some(Type::Option(a)), Some(Type::Option(b)))
                | (Some(Type::Schema(a)), Some(Type::Schema(b)))
                | (Some(Type::Message(a)), Some(Type::Message(b)))
                | (Some(Type::MemoryRegion(a)), Some(Type::MemoryRegion(b)))
                | (Some(Type::MemorySelection(a)), Some(Type::MemorySelection(b)))
                | (Some(Type::Range { index: a }), Some(Type::Range { index: b }))
                | (Some(Type::Refined { base: a, .. }), Some(Type::Refined { base: b, .. }))
                | (Some(Type::Trust { inner: a, .. }), Some(Type::Trust { inner: b, .. })) => {
                    pending.push((*a, *b))
                }
                (Some(Type::Map { key: a, value: b }), Some(Type::Map { key: c, value: d }))
                | (
                    Some(Type::Store { key: a, value: b }),
                    Some(Type::Store { key: c, value: d }),
                )
                | (Some(Type::Result { ok: a, err: b }), Some(Type::Result { ok: c, err: d })) => {
                    pending.extend([(*a, *c), (*b, *d)])
                }
                (Some(Type::Tuple(a)), Some(Type::Tuple(b)))
                | (Some(Type::Applied { args: a, .. }), Some(Type::Applied { args: b, .. })) => {
                    pending.extend(a.iter().copied().zip(b.iter().copied()))
                }
                (Some(Type::Record(a)), Some(Type::Record(b))) => {
                    for field in &a.fields {
                        if let Some(other) = b.fields.iter().find(|other| other.name == field.name)
                        {
                            pending.push((field.ty, other.ty));
                        }
                    }
                }
                (Some(Type::Function(a)), Some(Type::Function(b))) => {
                    pending.extend(a.input.iter().copied().zip(b.input.iter().copied()));
                    pending.push((a.output, b.output));
                }
                (Some(Type::Task(a)), Some(Type::Task(b))) => pending.push((a.output, b.output)),
                (Some(Type::Continuation(a)), Some(Type::Continuation(b))) => {
                    pending.push((a.action_output, b.action_output));
                    if let (Some(a), Some(b)) = (a.handled_answer, b.handled_answer) {
                        pending.push((a, b));
                    }
                }
                _ => (),
            }
        }
        let mut inference_names = bindings.types.clone();
        for (name, subject, use_name) in &request_layout.names {
            if let Some(actual) = bindings.parameters.get(subject) {
                inference_names.insert(name.clone(), *actual);
                if *use_name {
                    bindings.types.insert(name.clone(), *actual);
                }
            }
        }
        if !request_layout.rows.is_empty() {
            let mut rows = bindings
                .rows
                .iter()
                .map(|(name, row)| (name.clone(), row.clone()))
                .collect();
            for (expected, actual) in &pairs {
                let result = etas_types::solver::effect_row::infer_bindings_from_types(
                    &checked.type_store,
                    *expected,
                    *actual,
                    &inference_names,
                    &Default::default(),
                    &request_layout.rows,
                    &mut rows,
                );
                if !result.matches
                    || !result.deferred.is_empty()
                    || !result.deferred_fixed.is_empty()
                {
                    return Err("Handler request effect arguments are not closed".into());
                }
            }
            bindings.rows = rows.into_iter().collect();
        }
        for (expected, actual) in pairs {
            if bindings
                .substitution(&checked.type_store)
                .substitute(expected)
                .map_err(|error| error.to_string())?
                != actual
            {
                return Err(
                    "Handler request differs from its instantiated payload or result ABI".into(),
                );
            }
        }
        Ok(Self {
            arm,
            request,
            bindings,
            memory_place,
        })
    }
}

pub(crate) fn enclosing_handler(
    checked: &CheckedProgram,
    mut owner: HirOwner,
) -> Option<HirHandlerArmId> {
    let index = checked.hir.index();
    loop {
        owner = match owner {
            HirOwner::HandlerArm(arm) => return Some(arm),
            HirOwner::Body(body) => match body.kind {
                etas_hir::HirBodyKind::HandlerArm(arm) => return Some(arm),
                _ => *index.body_owner.get(&body)?,
            },
            HirOwner::Block(block) => *index.block_owner.get(&block)?,
            HirOwner::Stmt(stmt) => HirOwner::Block(*index.stmt_block.get(&stmt)?),
            HirOwner::Expr(expr) => *index.expr_owner.get(&expr)?,
            HirOwner::Pattern(pat) => *index.pat_owner.get(&pat)?,
            HirOwner::Item(_) | HirOwner::Module(_) => return None,
        };
    }
}

pub(crate) fn activation_bindings<'a>(
    base: &'a GenericBindings,
    activation: Option<&HandlerActivation>,
) -> Cow<'a, GenericBindings> {
    match activation {
        None => Cow::Borrowed(base),
        Some(activation) => {
            let mut result = base.clone();
            result.types.extend(
                activation
                    .bindings
                    .types
                    .iter()
                    .map(|(name, ty)| (name.clone(), *ty)),
            );
            result.parameters.extend(
                activation
                    .bindings
                    .parameters
                    .iter()
                    .map(|(parameter, ty)| (*parameter, *ty)),
            );
            result.rows.extend(
                activation
                    .bindings
                    .rows
                    .iter()
                    .map(|(name, row)| (name.clone(), row.clone())),
            );
            Cow::Owned(result)
        }
    }
}

impl PartialEq for HandlerActivation {
    fn eq(&self, other: &Self) -> bool {
        self.arm == other.arm
            && self.bindings == other.bindings
            && std::sync::Arc::ptr_eq(&self.request.program, &other.request.program)
            && self.request.effect == other.request.effect
            && self.request.parameters == other.request.parameters
            && self.request.output == other.request.output
            && self.request.returns_never == other.request.returns_never
    }
}

/// These primitives consume the checked, parametric Continuation ABI. The
/// scheduler closes its result type from the owned token, preserving the
/// Handler's answer type rather than constructing a new static Continuation.
pub(crate) fn parametric_continuation_call(checked: &CheckedProgram, owner: HirOwner) -> bool {
    let HirOwner::Expr(expr) = owner else {
        return false;
    };
    let descriptor = checked
        .types
        .std_intrinsic_calls
        .get(&expr)
        .and_then(|fact| {
            checked
                .std_registry
                .intrinsic(etas_std::StdIntrinsicId(fact.intrinsic))
        })
        .or_else(|| {
            let etas_hir::HirExpr::Path(path) = checked.hir.exprs.get(expr)? else {
                return None;
            };
            let etas_hir::ResolveResult::Resolved(symbol) = path.resolution else {
                return None;
            };
            let etas_hir::SymbolDef::ImportAlias { path, .. } = &checked.symbols.get(symbol)?.def
            else {
                return None;
            };
            checked
                .std_registry
                .lookup_qualified(path)?
                .intrinsic
                .as_ref()
        });
    matches!(
        descriptor.map(|descriptor| &descriptor.lowering),
        Some(etas_std::LoweringHint::Task(
            etas_std::StdTaskIntrinsic::Park | etas_std::StdTaskIntrinsic::Requeue
        ))
    )
}
