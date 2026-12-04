use std::collections::{HashMap, HashSet};

use etas_frontend::CheckedProject;
use etas_hir::{HirExpr, HirExprId, SymbolId};
use etas_types::{
    SpecMethodIdentity, TypeId, TypeSubstitutionEngine,
    facts::CheckedMethodCallFact,
    method::{MethodEvidence, MethodReceiver, MethodSignatureFact, MethodTarget},
    ty::TypeLookupIndex,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum RequirementKey {
    Source(SymbolId),
    External { package: u32, path: Vec<String> },
}

impl From<&SpecMethodIdentity> for RequirementKey {
    fn from(member: &SpecMethodIdentity) -> Self {
        match member {
            SpecMethodIdentity::Source(symbol) => Self::Source(*symbol),
            SpecMethodIdentity::External { package, path } => Self::External {
                package: *package,
                path: path.clone(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TargetKey {
    Source(SymbolId),
    Agent(SymbolId),
    Standard { path: Vec<String>, overload: usize },
    External(etas_code::MethodId),
    Bound(RequirementKey),
}

impl From<&MethodTarget> for TargetKey {
    fn from(target: &MethodTarget) -> Self {
        match target {
            MethodTarget::Source { symbol, .. } => Self::Source(*symbol),
            MethodTarget::Agent { symbol, .. } => Self::Agent(*symbol),
            MethodTarget::Standard {
                qualified_path,
                overload,
                ..
            } => Self::Standard {
                path: qualified_path.clone(),
                overload: *overload,
            },
            MethodTarget::External { identity } => Self::External(identity.clone()),
            MethodTarget::BoundSpec { member, .. } => Self::Bound(member.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
struct WitnessKey {
    receiver: TypeId,
    member: RequirementKey,
    args: Vec<TypeId>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct PreparedWitness {
    pub target: MethodTarget,
    pub parameters: Vec<(String, String)>,
    pub parameter_types: Vec<(TypeId, TypeId)>,
    pub owner_bindings: Vec<(TypeId, TypeId)>,
}

struct WitnessSelection<'a> {
    target: &'a MethodTarget,
    parameters: &'a [(String, String)],
    parameter_types: &'a [(TypeId, TypeId)],
    owner_bindings: &'a [(TypeId, TypeId)],
}

pub(crate) struct ResolvedMethodCall<'a> {
    pub target: &'a MethodTarget,
    pub bindings: crate::control::CheckedCallBindings,
}

type WitnessTable = HashMap<WitnessKey, PreparedWitness>;

/// Executable operands of a checked HIR method call. The declaration signature
/// and the evidence used to select it belong to the lowering pass.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct MethodCallSite {
    pub(crate) target: MethodTarget,
    pub(crate) receiver: MethodReceiver,
    pub(crate) update_binding: Option<SymbolId>,
    witness: Option<ReceiverWitness>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ReceiverWitness {
    subject: TypeId,
    args: Vec<TypeId>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct MethodDispatchPlan {
    calls: HashMap<HirExprId, MethodCallSite>,
    witnesses: WitnessTable,
    policy_members: HashMap<etas_hir::HirItemId, SpecMethodIdentity>,
    packs: HashMap<
        HirExprId,
        HashMap<RequirementKey, Vec<etas_types::facts::existentials::ExistentialMethodWitnessFact>>,
    >,
}

impl MethodDispatchPlan {
    pub(super) fn policy_member(&self, item: etas_hir::HirItemId) -> Option<&SpecMethodIdentity> {
        self.policy_members.get(&item)
    }

    pub(super) fn prepare(project: &CheckedProject) -> Result<Self, String> {
        let mut result = Self::default();
        for &item in &project.reachability.analysis_items {
            if !matches!(
                project.hir.items.get(item),
                Some(etas_hir::HirItem::Flow(etas_hir::HirFlowDecl {
                    body: etas_hir::HirFlowBody::Runtime {
                        role: etas_std::StdExecutionRole::ScopeEnter,
                        ..
                    },
                    ..
                }))
            ) {
                continue;
            }
            let Some(etas_types::ItemSignature::Flow(signature)) =
                project.types.item_signatures.get(&item)
            else {
                continue;
            };
            let Some(etas_types::Type::Existential { bounds }) = signature
                .params
                .first()
                .and_then(|ty| project.type_store.get(*ty))
            else {
                continue;
            };
            let member = bounds
                .first()
                .and_then(|bound| match &bound.spec {
                    etas_types::CheckedSpecRef::Source(spec) => {
                        project.types.spec_signatures.get(spec)?.methods.first()
                    }
                    etas_types::CheckedSpecRef::External(spec) => project
                        .types
                        .external_specs
                        .signatures
                        .get(spec)?
                        .methods
                        .first(),
                    _ => None,
                })
                .ok_or("scope policy has no checked method declaration")?;
            result.policy_members.insert(item, member.identity.clone());
        }
        if project.types.checked_method_calls.is_empty()
            && project.types.bound_method_values.is_empty()
            && project.types.existential_packs.is_empty()
            && result.policy_members.is_empty()
        {
            return Ok(result);
        }
        let mut declarations = HashMap::<TargetKey, Vec<&MethodSignatureFact>>::new();
        let requirements = project
            .types
            .spec_signatures
            .values()
            .flat_map(|spec| &spec.methods)
            .chain(
                project
                    .types
                    .external_specs
                    .signatures
                    .values()
                    .flat_map(|spec| &spec.methods),
            )
            .map(|method| (RequirementKey::from(&method.identity), method))
            .collect::<HashMap<_, _>>();
        for entry in project.types.methods.entries() {
            declarations
                .entry((&entry.target).into())
                .or_default()
                .push(entry);
        }
        let specs = etas_types::SpecFacts::from(project.types.as_ref());
        let lookup = TypeLookupIndex::new(&project.type_store);
        for (expr, pack) in &project.types.existential_packs {
            if project.types.expr_types.get(expr) != Some(&pack.object_type)
                || !matches!(
                    project.type_store.get(pack.object_type),
                    Some(etas_types::Type::Existential { .. })
                )
            {
                return Err("existential packing has no checked interface result".into());
            }
            let symbolic = matches!(
                project.type_store.get(pack.source_type),
                Some(etas_types::Type::Existential { .. })
            ) || matches!(project.type_store.get(pack.source_type), Some(etas_types::Type::Named(named)) if named.source_parameter.is_some());
            let mut members = HashMap::<
                RequirementKey,
                Vec<etas_types::facts::existentials::ExistentialMethodWitnessFact>,
            >::new();
            for witness in &pack.witnesses {
                if !requirements.contains_key(&RequirementKey::from(&witness.member)) {
                    return Err(
                        "existential packing references a missing checked spec member".into(),
                    );
                }
                if symbolic {
                    if !matches!(&witness.target, MethodTarget::BoundSpec { spec, member, .. } if *spec == witness.bound.spec && *member == witness.member)
                    {
                        return Err(
                            "symbolic existential packing changed its witness recipe".into()
                        );
                    }
                } else if project
                    .types
                    .methods
                    .resolve_witness(
                        &project.type_store,
                        &specs,
                        pack.source_type,
                        &witness.bound.args,
                        &witness.member,
                    )?
                    .is_none_or(|resolved| resolved.declaration.target != witness.target)
                {
                    return Err(
                        "existential packing differs from its checked implementation witness"
                            .into(),
                    );
                }
                let entries = members.entry((&witness.member).into()).or_default();
                if entries
                    .iter()
                    .any(|existing| existing.bound == witness.bound)
                {
                    return Err("existential packing contains duplicate member evidence".into());
                }
                entries.push(witness.clone());
            }
            result.packs.insert(*expr, members);
        }
        let view = project.hir.view();
        for (expr, fact) in project.types.checked_method_calls.iter().chain(
            project
                .types
                .bound_method_values
                .iter()
                .map(|(expr, value)| (expr, &value.method)),
        ) {
            let candidates = declarations
                .get(&(&fact.target).into())
                .ok_or("checked method target is absent from its declaration environment")?;
            let mut matching = candidates.iter().filter(|entry| {
                entry.target == fact.target && same_evidence_kind(&entry.evidence, &fact.evidence)
            });
            let entry = matching
                .next()
                .ok_or("checked method target has no matching implementation evidence")?;
            if matching.next().is_some() {
                return Err("checked method target has ambiguous declaration identities".into());
            }
            let (receiver_type, argument_count) = if let Some(bound) =
                project.types.bound_method_values.get(expr)
            {
                let receiver = match &bound.receiver {
                    etas_types::facts::BoundMethodReceiver::Expr(base) => {
                        if !matches!(project.hir.exprs.get(*expr), Some(HirExpr::Field { base: actual, .. }) if actual == base)
                        {
                            return Err(
                                "bound method receiver differs from its field expression".into()
                            );
                        }
                        *project
                            .types
                            .expr_types
                            .get(base)
                            .ok_or("bound receiver has no checked type")?
                    }
                    etas_types::facts::BoundMethodReceiver::Path { symbol, fields } => {
                        if !matches!(project.hir.exprs.get(*expr), Some(HirExpr::Path(path))
                            if matches!(&path.resolution, etas_hir::ResolveResult::PartiallyResolved(partial)
                                if partial.resolved_prefix == Some(*symbol) && partial.remaining.len() == fields.len() + 1
                                    && partial.remaining[..fields.len()] == fields[..]))
                        {
                            return Err("bound receiver differs from its checked value path".into());
                        }
                        if fields.is_empty() {
                            match project.types.symbol_types.get(symbol) {
                                Some(
                                    etas_types::SymbolTypeFact::Param { ty }
                                    | etas_types::SymbolTypeFact::Local { ty, .. }
                                    | etas_types::SymbolTypeFact::Value { ty }
                                    | etas_types::SymbolTypeFact::Field { ty }
                                    | etas_types::SymbolTypeFact::TopLevelLet { ty, .. },
                                ) => *ty,
                                _ => {
                                    return Err(
                                        "bound receiver symbol has no checked value type".into()
                                    );
                                }
                            }
                        } else {
                            project
                                .types
                                .field_projections
                                .get(expr)
                                .and_then(|fields| fields.last())
                                .ok_or("bound receiver path has no checked projections")?
                                .output
                        }
                    }
                };
                let Some(etas_types::Type::Function(signature)) = project
                    .types
                    .expr_types
                    .get(expr)
                    .and_then(|ty| project.type_store.get(*ty))
                else {
                    return Err("bound method has no checked function type".into());
                };
                let (MethodReceiver::Value { slot } | MethodReceiver::Updating { slot }) =
                    fact.receiver
                else {
                    return Err("bound method has no value receiver".into());
                };
                let expected = fact
                    .signature
                    .params
                    .iter()
                    .enumerate()
                    .filter_map(|(index, ty)| (index != slot as usize).then_some(*ty))
                    .collect::<Vec<_>>();
                if signature.input != expected || signature.output != fact.signature.output {
                    return Err(
                        "bound method function differs from its checked receiver ABI".into(),
                    );
                }
                (receiver, signature.input.len())
            } else {
                let (receiver, args) = match project.hir.exprs.get(*expr) {
                    Some(
                        HirExpr::MethodCall { receiver, args, .. }
                        | HirExpr::SpecMethodCall { receiver, args, .. },
                    ) => (*receiver, args),
                    _ => {
                        return Err(
                            "checked method fact does not belong to a method call expression"
                                .into(),
                        );
                    }
                };
                (
                    *project
                        .types
                        .expr_types
                        .get(&receiver)
                        .ok_or("checked method receiver is missing its value type")?,
                    args.len(),
                )
            };
            let owner = view
                .index()
                .expr_item
                .get(expr)
                .ok_or("checked method has no source owner")?;
            if !entry.public && entry.defining_module != project.hir.item_module(*owner) {
                return Err("checked method target is private to another module".into());
            }
            if fact.receiver != entry.receiver || receiver_type != fact.receiver_type {
                return Err("checked method receiver differs from its declaration ABI".into());
            }
            validate_signature(project, &lookup, entry, fact)?;
            let mut slots = HashSet::new();
            if let Some(slot) = fact.receiver.value_slot() {
                slots.insert(slot);
            }
            let update_binding = if fact.receiver.is_updating() && !fact.kind.is_agent() {
                Some(etas_types::method::updating_receiver_symbol(
                    &project.hir,
                    &project.types,
                    *expr,
                )?)
            } else {
                None
            };
            if argument_count != fact.argument_slots.len()
                || fact.argument_slots.iter().any(|slot| {
                    *slot as usize >= fact.signature.params.len() || !slots.insert(*slot)
                })
                || fact.defaults.iter().any(|default| {
                    default.slot as usize >= fact.signature.params.len()
                        || !slots.insert(default.slot)
                        || fact
                            .signature
                            .parameter_interface
                            .as_ref()
                            .and_then(|parameters| parameters.get(default.slot as usize))
                            .and_then(|parameter| parameter.default.as_ref())
                            != Some(&default.source)
                })
                || slots.len() != fact.signature.params.len()
            {
                return Err(
                    "checked method arguments do not cover its receiver and parameter ABI".into(),
                );
            }
            if let MethodTarget::Source {
                symbol,
                callable,
                body,
            } = fact.target
            {
                if !project.reachability.analysis_items.contains(&callable) {
                    return Err("checked method target has no analyzed source body".into());
                }
                if !matches!(project.hir.items.get(callable), Some(etas_hir::HirItem::Flow(flow)) if flow.symbol == symbol)
                    || match body {
                        Some(body) => view
                            .body(body)
                            .is_none_or(|body| body.item().id() != callable),
                        None => !matches!(
                            project.hir.items.get(callable),
                            Some(etas_hir::HirItem::Flow(etas_hir::HirFlowDecl {
                                body: etas_hir::HirFlowBody::Runtime { .. },
                                ..
                            }))
                        ),
                    }
                {
                    return Err("checked method target differs from its real source body".into());
                }
            }
            let witness = if matches!(fact.target, MethodTarget::BoundSpec { .. }) {
                let MethodEvidence::Bound { args, .. } = &fact.evidence else {
                    return Err("generic method has no checked witness recipe".into());
                };
                Some(ReceiverWitness {
                    subject: fact.receiver_type,
                    args: args.clone(),
                })
            } else {
                None
            };
            result.calls.insert(
                *expr,
                MethodCallSite {
                    target: fact.target.clone(),
                    receiver: fact.receiver,
                    update_binding,
                    witness,
                },
            );
        }
        // Only bound calls, existential packages and the implicit scheduling
        // policy call consume implementation witnesses. Keep the complete set
        // of implementations of those members, including downstream impls in
        // this linked revision. Ordinary methods already have a direct target.
        let members: HashSet<_> = result
            .calls
            .values()
            .filter_map(|call| match &call.target {
                MethodTarget::BoundSpec { member, .. } => Some(member),
                _ => None,
            })
            .chain(
                project
                    .types
                    .existential_packs
                    .values()
                    .flat_map(|pack| pack.witnesses.iter().map(|witness| &witness.member)),
            )
            .chain(result.policy_members.values())
            .collect();
        if !members.is_empty() {
            let entries = project
                .types
                .methods
                .entries()
                .filter(|entry| {
                    entry
                        .spec_member
                        .as_ref()
                        .is_some_and(|member| members.contains(member))
                })
                .cloned()
                .collect();
            let methods = etas_types::method::MethodIndex::build(&project.type_store, entries);
            result.witnesses =
                Self::prepare_all_witnesses(project, &methods, &requirements, &specs, &lookup)?;
        }
        Ok(result)
    }

    fn prepare_all_witnesses(
        project: &CheckedProject,
        methods: &etas_types::method::MethodIndex,
        requirements: &HashMap<RequirementKey, &etas_types::SpecMethodFact>,
        specs: &etas_types::SpecFacts,
        lookup: &TypeLookupIndex,
    ) -> Result<WitnessTable, String> {
        // Witnesses for one concrete receiver are independent of every other
        // receiver. Partition large linked programs and merge disjoint keys.
        let receivers: Vec<_> = project.type_store.iter().map(|(ty, _)| ty).collect();
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(4)
            .min(receivers.len().div_ceil(256));
        let prepare = |receivers: &[TypeId]| {
            Self::prepare_witnesses(project, methods, requirements, specs, lookup, receivers)
        };
        if workers <= 1 {
            prepare(&receivers)
        } else {
            std::thread::scope(|scope| {
                let threads: Vec<_> = receivers
                    .chunks(receivers.len().div_ceil(workers))
                    .map(|chunk| {
                        std::thread::Builder::new()
                            .stack_size(8 << 20)
                            .spawn_scoped(scope, move || prepare(chunk))
                            .map_err(|e| e.to_string())
                    })
                    .collect::<Result<_, _>>()?;
                let mut result = HashMap::new();
                for thread in threads {
                    result.extend(
                        thread
                            .join()
                            .expect("method witness preparation panicked")?,
                    );
                }
                Ok::<_, String>(result)
            })
        }
    }

    fn prepare_witnesses(
        project: &CheckedProject,
        methods: &etas_types::method::MethodIndex,
        requirements: &HashMap<RequirementKey, &etas_types::SpecMethodFact>,
        specs: &etas_types::SpecFacts,
        lookup: &TypeLookupIndex,
        receivers: &[TypeId],
    ) -> Result<WitnessTable, String> {
        let mut witnesses = HashMap::new();
        let mut lookup_witnesses =
            methods.indexed_witness_lookup(&project.type_store, lookup, specs);
        for &receiver in receivers {
            for resolved in lookup_witnesses(receiver)? {
                let entry = resolved.declaration;
                if let MethodTarget::Source { callable, .. } | MethodTarget::Agent { callable, .. } =
                    entry.target
                    && !project.reachability.analysis_items.contains(&callable)
                {
                    continue;
                }
                let member = entry
                    .spec_member
                    .as_ref()
                    .ok_or("prepared implementation has no checked spec member")?;
                let required = requirements
                    .get(&RequirementKey::from(member))
                    .ok_or("method witness has no checked requirement declaration")?;
                let signature = required
                    .signature_in(&project.types)
                    .ok_or("method witness has no checked requirement signature")?;
                let pairs =
                    required.implementation_generic_parameters(signature, &entry.signature)?;
                let parameter_types = pairs
                    .iter()
                    .map(|(required, provided)| (required.subject, provided.subject))
                    .collect();
                let parameters = pairs
                    .into_iter()
                    .map(|(required, provided)| (required.name.clone(), provided.name.clone()))
                    .collect();
                let key = WitnessKey {
                    receiver,
                    member: member.into(),
                    args: resolved.spec_args,
                };
                let mut owner_bindings = resolved.owner_bindings.into_iter().collect::<Vec<_>>();
                owner_bindings.sort_unstable();
                let witness = PreparedWitness {
                    target: entry.target.clone(),
                    parameters,
                    parameter_types,
                    owner_bindings,
                };
                if witnesses.insert(key, witness).is_some() {
                    return Err(
                        "method environment has duplicate implementation witness identities".into(),
                    );
                }
            }
        }
        Ok(witnesses)
    }

    pub(super) fn call(&self, expr: HirExprId) -> Option<&MethodCallSite> {
        self.calls.get(&expr)
    }

    fn witness(
        &self,
        receiver: TypeId,
        args: &[TypeId],
        member: &SpecMethodIdentity,
    ) -> Option<&PreparedWitness> {
        self.witnesses.get(&WitnessKey {
            receiver,
            member: member.into(),
            args: args.to_vec(),
        })
    }

    pub(super) fn resolve<'lookup>(
        &self,
        project: &CheckedProject,
        call: HirExprId,
        current: &crate::control::GenericBindings,
        object: Option<crate::value::ExistentialEvidence<'_>>,
        mut bindings: crate::control::CheckedCallBindings,
        lookup: impl FnOnce() -> &'lookup TypeLookupIndex,
    ) -> Result<ResolvedMethodCall<'_>, String> {
        let fact = self
            .call(call)
            .ok_or("method call has no prepared target")?;
        let target = if let MethodTarget::BoundSpec { member, .. } = &fact.target {
            let witness = fact
                .witness
                .as_ref()
                .ok_or("generic method has no witness operands")?;
            let lookup = lookup();
            let mut substitution = current.indexed_substitution(&project.type_store, lookup);
            let subject = substitution
                .substitute(witness.subject)
                .map_err(|error| error.to_string())?;
            let args = witness
                .args
                .iter()
                .map(|ty| {
                    substitution
                        .substitute(*ty)
                        .map_err(|error| error.to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            let WitnessSelection {
                target,
                parameters,
                parameter_types,
                owner_bindings,
            } = if let Some(object) = object {
                if object.object_type() != subject {
                    return Err(
                        "existential receiver differs from its checked method interface".into(),
                    );
                }
                self.object_witness(project, object, &args, member)?
            } else {
                let witness = self
                    .witness(subject, &args, member)
                    .ok_or("generic method has no prepared implementation witness")?;
                WitnessSelection {
                    target: &witness.target,
                    parameters: &witness.parameters,
                    parameter_types: &witness.parameter_types,
                    owner_bindings: &witness.owner_bindings,
                }
            };
            for (name, _) in &mut bindings.types {
                *name = parameters
                    .iter()
                    .find(|(required, _)| required == name)
                    .map(|(_, actual)| actual.clone())
                    .ok_or("method witness has no type binder mapping")?;
            }
            for (name, _) in &mut bindings.rows {
                *name = parameters
                    .iter()
                    .find(|(required, _)| required == name)
                    .map(|(_, actual)| actual.clone())
                    .ok_or("method witness has no effect binder mapping")?;
            }
            // Requirement-local Self and parent binders are not implementation
            // parameters. Rebind only the declaration's checked method binders.
            let mut parameter_bindings = bindings
                .parameters
                .into_iter()
                .filter_map(|(parameter, argument)| {
                    parameter_types
                        .iter()
                        .find(|(required, _)| *required == parameter)
                        .map(|(_, provided)| (*provided, argument))
                })
                .collect::<HashMap<_, _>>();
            for ((_, provided), (_, name)) in parameter_types.iter().zip(parameters) {
                if let Some((_, argument)) = bindings.types.iter().find(|(bound, _)| bound == name)
                {
                    parameter_bindings.insert(*provided, *argument);
                }
            }
            parameter_bindings.extend(owner_bindings.iter().copied());
            bindings.parameters = parameter_bindings.into_iter().collect();
            target
        } else {
            &fact.target
        };
        Ok(ResolvedMethodCall { target, bindings })
    }

    pub(super) fn policy_witness(
        &self,
        project: &CheckedProject,
        object: crate::value::ExistentialEvidence<'_>,
        member: &SpecMethodIdentity,
    ) -> Result<(MethodTarget, crate::control::GenericBindings), String> {
        let selected = self.object_witness(project, object, &[], member)?;
        Ok((
            selected.target.clone(),
            crate::control::GenericBindings {
                types: Default::default(),
                parameters: selected.owner_bindings.iter().copied().collect(),
                rows: Default::default(),
            },
        ))
    }

    fn object_witness(
        &self,
        project: &CheckedProject,
        mut object: crate::value::ExistentialEvidence<'_>,
        args: &[TypeId],
        member: &SpecMethodIdentity,
    ) -> Result<WitnessSelection<'_>, String> {
        loop {
            if object.is_scoped() {
                object.bindings(project)?;
                if let Some(inner) = object.inner() {
                    if inner.object_type() != object.source_type() {
                        return Err(
                            "repacked existential has a different checked producer interface"
                                .into(),
                        );
                    }
                    object = inner;
                    continue;
                }
                let prepared = self
                    .witness(object.source_type(), args, member)
                    .ok_or("scoped existential has no checked receiving implementation witness")?;
                return Ok(WitnessSelection {
                    target: &prepared.target,
                    parameters: &prepared.parameters,
                    parameter_types: &prepared.parameter_types,
                    owner_bindings: &prepared.owner_bindings,
                });
            }
            let members = self.packs.get(&object.pack()).ok_or_else(|| {
                format!(
                    "existential value has no prepared packing site {:?}",
                    object.pack()
                )
            })?;
            let candidates = members.get(&member.into()).ok_or_else(|| {
                let mut available = members.keys().map(|key| format!("{key:?}")).collect::<Vec<_>>();
                available.sort();
                format!(
                    "existential packing site {:?} has no prepared member {member:?}; available members: {available:?}",
                    object.pack()
                )
            })?;
            let bindings = object.bindings(project)?;
            let mut substitute = bindings.substitution(&project.type_store);
            let mut selected = None;
            for witness in candidates {
                let actual = witness
                    .bound
                    .args
                    .iter()
                    .map(|arg| substitute.substitute(*arg))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| error.to_string())?;
                if actual == args && selected.replace(witness).is_some() {
                    return Err("existential member evidence is ambiguous".into());
                }
            }
            let witness =
                selected.ok_or("existential member has different checked spec arguments")?;
            if matches!(witness.target, MethodTarget::BoundSpec { .. }) {
                if let Some(inner) = object.inner() {
                    if inner.object_type() != object.source_type() {
                        return Err(
                            "repacked existential has a different checked producer interface"
                                .into(),
                        );
                    }
                    object = inner;
                    continue;
                }
            }
            let prepared = self
                .witness(object.source_type(), args, member)
                .ok_or("existential recipe has no prepared implementation")?;
            if !matches!(witness.target, MethodTarget::BoundSpec { .. })
                && prepared.target != witness.target
            {
                return Err("existential recipe differs from its prepared implementation".into());
            }
            return Ok(WitnessSelection {
                target: &prepared.target,
                parameters: &prepared.parameters,
                parameter_types: &prepared.parameter_types,
                owner_bindings: &prepared.owner_bindings,
            });
        }
    }
}

fn same_evidence_kind(left: &MethodEvidence, right: &MethodEvidence) -> bool {
    match (left, right) {
        (MethodEvidence::Inherent, MethodEvidence::Inherent) => true,
        (
            MethodEvidence::Implementation { spec: left, .. },
            MethodEvidence::Implementation { spec: right, .. },
        )
        | (MethodEvidence::Bound { spec: left, .. }, MethodEvidence::Bound { spec: right, .. }) => {
            left == right
        }
        _ => false,
    }
}

fn validate_signature(
    project: &CheckedProject,
    lookup: &TypeLookupIndex,
    entry: &MethodSignatureFact,
    fact: &CheckedMethodCallFact,
) -> Result<(), String> {
    let types = fact.instantiation.type_bindings.iter().cloned().collect();
    let rows = fact
        .instantiation
        .effect_row_bindings
        .iter()
        .cloned()
        .collect();
    let mut parameters = fact
        .owner_bindings
        .iter()
        .copied()
        .collect::<HashMap<_, _>>();
    for parameter in &entry.signature.generic_params {
        if let Some((_, actual)) = fact
            .instantiation
            .type_bindings
            .iter()
            .find(|(name, _)| name == &parameter.name)
        {
            parameters.insert(parameter.subject, *actual);
        }
    }
    let mut substitute =
        TypeSubstitutionEngine::existing_indexed(&project.type_store, lookup, &types)
            .with_type_parameters(&parameters)
            .with_effect_arguments(&rows);
    let input = entry
        .signature
        .params
        .iter()
        .skip(usize::from(entry.receiver == MethodReceiver::Component))
        .map(|ty| {
            substitute
                .substitute(*ty)
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let output = substitute
        .substitute(entry.signature.output)
        .map_err(|error| error.to_string())?;
    if input != fact.signature.params || output != fact.signature.output {
        return Err(
            "checked method signature differs from its selected declaration substitution".into(),
        );
    }
    Ok(())
}
