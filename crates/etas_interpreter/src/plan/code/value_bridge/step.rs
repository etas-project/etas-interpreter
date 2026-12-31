use std::collections::{HashMap, HashSet};

use crate::plan::RuntimeProgram as CheckedProject;
use crate::plan::type_operands::ValueKind as K;
use etas_types::{PrimitiveType, TypeId};

use super::{Build, RevisionValueBridgeError, RevisionValueFailure as Failure, Walk, error, wrong};
use crate::value::InterpValue;

impl Walk<'_> {
    pub(super) fn step(
        &mut self,
        from: TypeId,
        to: TypeId,
        value: InterpValue,
    ) -> Result<(), RevisionValueBridgeError> {
        self.step_inner(from, to, value)
            .map_err(|failure| error(from, to, failure))
    }

    fn step_inner(&mut self, from: TypeId, to: TypeId, value: InterpValue) -> Result<(), Failure> {
        let from = unrefined(self.source, from)?;
        let to = unrefined(self.target, to)?;
        let source_program = self.source;
        let target_program = self.target;
        let source = source_program.dispatch();
        let target = target_program.dispatch();
        let left = source.type_operands();
        let right = target.type_operands();
        if source.known_types().opaque_values.contains(&from)
            && target.known_types().opaque_values.contains(&to)
            && source.resolve_type(&["std", "io", "IOError"]) == Some(from)
            && target.resolve_type(&["std", "io", "IOError"]) == Some(to)
        {
            // Legacy Console errors carry an opaque host variant.
            crate::value::contract::console_error_payload(crate::value::contract::Value::Runtime(
                &value,
            ))
            .map_err(Failure::InvalidField)?;
            self.values.push(value);
            return Ok(());
        }
        if let InterpValue::Trust {
            wrapper: etas_types::TrustWrapper::Trusted,
            value: literal,
        } = &value
            && matches!(literal.as_ref(), InterpValue::String(_))
            && source.host_codecs().contracts.trusted_evidence == Some(from)
            && target.host_codecs().contracts.trusted_evidence == Some(to)
        {
            self.values.push(value);
            return Ok(());
        }
        if let InterpValue::Json(json) = &value
            && source.known_types().json_value == Some(from)
            && target.known_types().json_value == Some(to)
        {
            if json.has_source_map() {
                // Source Map storage contains nominal IDs owned by the producing program.
                let (variant, fields) =
                    crate::value::json::project(json, source).map_err(Failure::InvalidField)?;
                let payload = |dispatch| {
                    crate::value::json::payload_type(dispatch, variant)
                        .ok_or(Failure::InconsistentLayout)
                };
                let left = payload(source)?;
                let right = payload(target)?;
                self.children(
                    from,
                    to,
                    Build::Json(variant),
                    fields.into_iter().map(|v| (left, right, v)).collect(),
                );
            } else {
                self.values.push(value);
            }
            return Ok(());
        }
        let comparator_identity = match &self.revision {
            Some(revision) => revision.comparator_identity(),
            None => {
                let path = &["std", "collections", "ComparatorIdentity"];
                source.resolve_type(path).zip(target.resolve_type(path))
            }
        };
        if comparator_identity == Some((from, to)) {
            let InterpValue::Nominal { ty, value } = value else {
                return Err(wrong("Nominal", &value));
            };
            if ty != from {
                return Err(Failure::WrongNominalIdentity { actual: ty });
            }
            if !matches!(value.as_ref(), InterpValue::Callable(_)) {
                return Err(wrong("Callable", value.as_ref()));
            }
            // This opaque observation compares an instance without invoking it.
            // Retain its original callable scope and instance across the bridge.
            self.values.push(InterpValue::Nominal { ty: to, value });
            return Ok(());
        }
        if left.is_existential(from) && right.is_existential(to) {
            let InterpValue::Existential(mut object) = value else {
                return Err(wrong("Existential", &value));
            };
            if object.object_type != from {
                return Err(Failure::WrongNominalIdentity {
                    actual: object.object_type,
                });
            }
            let concrete = object.concrete_type;
            let edge = self
                .revision
                .as_ref()
                .ok_or(Failure::ExecutableScopeRequired)?;
            object
                .project(
                    self.execution.ok_or(Failure::ExecutableScopeRequired)?,
                    edge,
                    to,
                )
                .map_err(Failure::InvalidField)?;
            let target_concrete = object.concrete_type;
            let payload =
                std::mem::replace(&mut object.value, InterpValue::Unit.into()).into_value();
            self.children(
                from,
                to,
                Build::Existential(object),
                vec![(concrete, target_concrete, payload)],
            );
            return Ok(());
        }
        if let InterpValue::Agent(mut reference) = value {
            // A checked nominal correspondence transports the instance handle;
            // its state and owning scheduler remain in the defining program.
            if reference.program != std::sync::Arc::as_ptr(self.source) as usize {
                return Err(Failure::WrongProgram);
            }
            if reference.ty != from {
                return Err(Failure::WrongNominalIdentity {
                    actual: reference.ty,
                });
            }
            if !(left.is_nominal(from) || left.applied(from).is_some())
                || !(right.is_nominal(to) || right.applied(to).is_some())
            {
                return Err(Failure::UnsupportedType);
            }
            reference.ty = to;
            reference.program = std::sync::Arc::as_ptr(self.target) as usize;
            self.values.push(InterpValue::Agent(reference));
            return Ok(());
        }
        if let InterpValue::StdConstant(value) = value {
            if value.ty() != from {
                return Err(Failure::WrongNominalIdentity { actual: value.ty() });
            }
            value
                .validate(&source.known_types())
                .map_err(Failure::InvalidField)?;
            let value =
                crate::value::StdConstantValue::checked(value.role(), to, &target.known_types())
                    .map_err(Failure::InvalidField)?;
            self.values.push(InterpValue::StdConstant(value));
            return Ok(());
        }
        if matches!(&value, InterpValue::Conversation(_)) {
            // The inference controller owns this immutable protocol state even
            // when the installed SDK declares Conversation as a source record.
            let conversation = |dispatch: &crate::plan::IntrinsicDispatchTable| {
                dispatch
                    .known_types()
                    .runtime_type(etas_std::RuntimeTypeRole::Conversation)
                    .or_else(|| dispatch.resolve_type(&["std", "agent", "session", "Conversation"]))
            };
            if conversation(source) != Some(from) || conversation(target) != Some(to) {
                return Err(Failure::UnsupportedType);
            }
            self.values.push(value);
            return Ok(());
        }
        if matches!(&value, InterpValue::CommandResult { .. }) {
            if source
                .known_types()
                .runtime_type(etas_std::RuntimeTypeRole::CommandResult)
                != Some(from)
                || target
                    .known_types()
                    .runtime_type(etas_std::RuntimeTypeRole::CommandResult)
                    != Some(to)
            {
                return Err(Failure::UnsupportedType);
            }
            self.values.push(value);
            return Ok(());
        }
        if let InterpValue::WorkspacePath(path) = value {
            let source_region = super::projection::workspace_path_region(self.source, from)?;
            let target_region = super::projection::workspace_path_region(self.target, to)?;
            if source_region != target_region || path.region.as_str() != source_region {
                return Err(Failure::InvalidField("workspace_path.region".into()));
            }
            self.values.push(InterpValue::WorkspacePath(path));
            return Ok(());
        }
        if source.known_types().filesystem_io_error == Some(from)
            && target.known_types().filesystem_io_error == Some(to)
            && !left.is_enum(from)
            && !right.is_enum(to)
        {
            // The filesystem host boundary constructs this opaque error with
            // a string payload; its representation is not a public type alias.
            let InterpValue::Nominal { ty, value } = value else {
                return Err(wrong("Nominal", &value));
            };
            if ty != from {
                return Err(Failure::WrongNominalIdentity { actual: ty });
            }
            if !matches!(value.as_ref(), InterpValue::String(_)) {
                return Err(wrong("String", value.as_ref()));
            }
            self.values.push(InterpValue::Nominal { ty: to, value });
            return Ok(());
        }
        if source
            .known_types()
            .runtime_type(etas_std::RuntimeTypeRole::Money)
            == Some(from)
            && target
                .known_types()
                .runtime_type(etas_std::RuntimeTypeRole::Money)
                == Some(to)
        {
            // This payload is the runtime's private Money representation, not
            // a public source record. Both types carry the verified native role.
            let InterpValue::Nominal { ty, value } = value else {
                return Err(wrong("Nominal", &value));
            };
            if ty != from {
                return Err(Failure::WrongNominalIdentity { actual: ty });
            }
            crate::value::contract::money_payload(crate::value::contract::Value::Runtime(
                value.as_ref(),
            ))
            .map_err(Failure::InvalidField)?;
            self.values.push(InterpValue::Nominal { ty: to, value });
            return Ok(());
        }
        if let InterpValue::Callable(crate::control::CallTarget::AgentRevision(agent)) = value {
            let revision = self
                .revision
                .as_ref()
                .ok_or(Failure::ExecutableScopeRequired)?;
            let agent = revision
                .agent(self.source, self.target, from, to, agent)
                .map_err(Failure::InvalidCallable)?;
            self.values.push(InterpValue::Callable(
                crate::control::CallTarget::AgentRevision(agent),
            ));
            return Ok(());
        }
        if matches!(
            &value,
            InterpValue::AgentDefinition(_)
                | InterpValue::CallableDefinition(_)
                | InterpValue::SyntaxBlock(_)
                | InterpValue::CodeMetadata(_)
        ) {
            let value = self.code_value(from, to, value)?;
            self.values.push(value);
            return Ok(());
        }
        if let InterpValue::HostHandle(handle) = value {
            let opaque = |program: &CheckedProject, ty| {
                let dispatch = program.dispatch();
                let constructor = dispatch
                    .type_operands()
                    .applied(ty)
                    .map_or(ty, |(constructor, _)| constructor);
                let known = dispatch.known_types();
                !known
                    .runtime_values
                    .values()
                    .any(|value_type| *value_type == ty)
                    && known.opaque_values.contains(&constructor)
            };
            if !opaque(self.source, from) || !opaque(self.target, to) {
                return Err(Failure::UnsupportedType);
            }
            let actual = handle.nominal_type();
            if actual != from {
                return Err(Failure::WrongNominalIdentity { actual });
            }
            self.values
                .push(InterpValue::HostHandle(handle.into_revision_type(to)));
            return Ok(());
        }
        if let (Some(a), Some(b)) = (
            source.host_codecs().primitive(from),
            target.host_codecs().primitive(to),
        ) {
            if a != b {
                return Err(Failure::InconsistentLayout);
            }
            primitive(a, &value)?;
            self.values.push(value);
            return Ok(());
        }
        let source_enum = left.is_enum(from)
            || left
                .applied(from)
                .is_some_and(|(owner, _)| left.is_enum(owner));
        let target_enum = right.is_enum(to)
            || right
                .applied(to)
                .is_some_and(|(owner, _)| right.is_enum(owner));
        if source_enum && target_enum {
            return self.enum_value(from, to, value);
        }
        if (left.is_nominal(from) || left.applied(from).is_some())
            && (right.is_nominal(to) || right.applied(to).is_some())
        {
            let a = &source.known_types().execution;
            let b = &target.known_types().execution;
            if a.task_handle == Some(from) && b.task_handle == Some(to) {
                self.execution.ok_or(Failure::ExecutableScopeRequired)?;
                let InterpValue::Task(handle) = value else {
                    return Err(wrong("TaskHandle", &value));
                };
                self.values.push(InterpValue::Task(handle));
            } else if a.scheduler_state == Some(from) && b.scheduler_state == Some(to) {
                self.execution.ok_or(Failure::ExecutableScopeRequired)?;
                let InterpValue::Scheduler(handle) = value else {
                    return Err(wrong("SchedulerState", &value));
                };
                self.values.push(InterpValue::Scheduler(handle));
            } else if a.continuation_state == Some(from) && b.continuation_state == Some(to) {
                self.execution.ok_or(Failure::ExecutableScopeRequired)?;
                let InterpValue::Continuation(handle) = value else {
                    return Err(wrong("ContinuationState", &value));
                };
                self.values.push(InterpValue::Continuation(handle));
            } else {
                let InterpValue::Nominal { ty, value } = value else {
                    return Err(wrong("Nominal", &value));
                };
                if ty != from {
                    return Err(Failure::WrongNominalIdentity { actual: ty });
                }
                let a = source
                    .host_codecs()
                    .nominal_payload(from)
                    .ok_or(Failure::MissingRepresentation)?;
                let b = target
                    .host_codecs()
                    .nominal_payload(to)
                    .ok_or(Failure::MissingRepresentation)?;
                self.children(
                    from,
                    to,
                    Build::Nominal(to),
                    vec![(a, b, value.into_value())],
                );
            }
            return Ok(());
        }
        if left.is_prompt(from) && right.is_prompt(to) {
            if !matches!(value, InterpValue::Prompt(_)) {
                return Err(wrong("Prompt", &value));
            }
            self.values.push(value);
            return Ok(());
        }
        if left.builtin_scheduler(from) && right.builtin_scheduler(to) {
            self.execution.ok_or(Failure::ExecutableScopeRequired)?;
            if !matches!(value, InterpValue::Scheduler(_)) {
                return Err(wrong("Scheduler", &value));
            }
            self.values.push(value);
            return Ok(());
        }
        let element = |operands: &crate::plan::type_operands::TypeOperands, ty, kind| {
            operands.single(ty, kind).ok_or(Failure::InconsistentLayout)
        };
        match (left.kind(from), right.kind(to)) {
            (Some(kind @ (K::Array | K::List | K::Slice | K::Set)), Some(other))
                if kind == other =>
            {
                let a = element(left, from, kind)?;
                let b = element(right, to, kind)?;
                let (build, values) = match value {
                    InterpValue::Array(values) if kind == K::Array => {
                        if let Some(edge) = &self.revision
                            && let Some((projection, pending)) =
                                values.project_prefix(edge, from, to)
                        {
                            if pending.is_empty() {
                                self.values
                                    .push(InterpValue::Array(projection.finish(pending)));
                            } else {
                                self.sequence(
                                    from,
                                    to,
                                    a,
                                    b,
                                    Build::ProjectArray(Box::new(projection)),
                                    pending,
                                );
                            }
                            return Ok(());
                        }
                        let origin = values.index_origin().0;
                        if let (Some(a), Some(b)) = (
                            source.host_codecs().primitive(a),
                            target.host_codecs().primitive(b),
                        ) && a == b
                            && values
                                .borrow()
                                .iter()
                                .all(|value| primitive(a, value).is_ok())
                        {
                            self.values.push(InterpValue::Array(
                                crate::value::ArrayValue::projected(
                                    values.into_values(),
                                    origin,
                                    to,
                                ),
                            ));
                            return Ok(());
                        }
                        (Build::Array(origin, to), values.into_values())
                    }
                    InterpValue::List(mut values) if kind == K::List => {
                        if let Some(edge) = &self.revision
                            && edge.standard_library_owner().is_some()
                        {
                            if let (Some(left), Some(right)) = (
                                source.host_codecs().primitive(a),
                                target.host_codecs().primitive(b),
                            ) && left == right
                            {
                                values.project_primitive(left, |value| primitive(left, value))?;
                                self.values.push(InterpValue::List(values));
                                return Ok(());
                            }
                            let (plan, pending) = values.project_tail(edge, from, to);
                            if pending.is_empty() {
                                self.values.push(InterpValue::List(plan.finish(pending)));
                                return Ok(());
                            }
                            (Build::ProjectList(Box::new(plan)), pending)
                        } else {
                            (Build::List, values.into_values())
                        }
                    }
                    InterpValue::Slice(values) if kind == K::Slice => {
                        (Build::Slice, values.into_values())
                    }
                    InterpValue::Set(values) if kind == K::Set => {
                        (Build::Set, values.into_values())
                    }
                    value => return Err(wrong("sequence", &value)),
                };
                self.sequence(from, to, a, b, build, values);
            }
            (Some(K::Map), Some(K::Map)) => {
                let (a, b) = left.pair(from, K::Map).ok_or(Failure::InconsistentLayout)?;
                let (c, d) = right.pair(to, K::Map).ok_or(Failure::InconsistentLayout)?;
                let InterpValue::Map(entries) = value else {
                    return Err(wrong("Map", &value));
                };
                self.children(
                    from,
                    to,
                    Build::Map,
                    entries
                        .into_values()
                        .into_iter()
                        .flat_map(|(key, value)| [(a, c, key), (b, d, value)])
                        .collect(),
                );
            }
            (Some(K::Tuple), Some(K::Tuple)) => {
                let a = left.tuple(from).ok_or(Failure::InconsistentLayout)?;
                let b = right.tuple(to).ok_or(Failure::InconsistentLayout)?;
                let InterpValue::Tuple(values) = value else {
                    return Err(wrong("Tuple", &value));
                };
                arity(a.len(), b.len())?;
                arity(a.len(), values.len())?;
                self.children(
                    from,
                    to,
                    Build::Tuple,
                    a.iter()
                        .zip(b)
                        .zip(values.into_values())
                        .map(|((&a, &b), value)| (TypeId(a), TypeId(b), value))
                        .collect(),
                );
            }
            (Some(K::Record), Some(K::Record)) => {
                let a = source
                    .host_codecs()
                    .record_fields(from)
                    .map_err(Failure::InvalidField)?;
                let b = target
                    .host_codecs()
                    .record_fields(to)
                    .map_err(Failure::InvalidField)?;
                let InterpValue::Record(values) = value else {
                    return Err(wrong("Record", &value));
                };
                arity(a.len(), values.borrow().len())?;
                arity(a.len(), b.len())?;
                let mut source_fields: HashMap<_, _> = a.iter().copied().collect();
                let target_fields: HashMap<_, _> = b.iter().copied().collect();
                if source_fields.len() != a.len() || target_fields.len() != b.len() {
                    return Err(Failure::InconsistentLayout);
                }
                let member_tool = values.member_tool_binding();
                let sandbox_selector = values.sandbox_selector();
                let mut children = Vec::with_capacity(a.len());
                let mut names = Vec::with_capacity(a.len());
                for (name, value) in values.into_values() {
                    let a = source_fields
                        .remove(name.as_str())
                        .ok_or_else(|| Failure::InvalidField(name.clone()))?;
                    let b = *target_fields
                        .get(name.as_str())
                        .ok_or(Failure::InconsistentLayout)?;
                    names.push(name);
                    children.push((a, b, value));
                }
                self.children(
                    from,
                    to,
                    Build::Record {
                        names,
                        member_tool,
                        sandbox_selector,
                    },
                    children,
                );
            }
            (Some(K::Option), Some(K::Option)) => match value {
                InterpValue::OptionNone => self.values.push(InterpValue::OptionNone),
                InterpValue::OptionSome(value) => self.children(
                    from,
                    to,
                    Build::Some,
                    vec![(
                        element(left, from, K::Option)?,
                        element(right, to, K::Option)?,
                        value.into_value(),
                    )],
                ),
                value => return Err(wrong("Option", &value)),
            },
            (Some(K::Result), Some(K::Result)) => {
                let (a, b, _) = left.result(from).ok_or(Failure::InconsistentLayout)?;
                let (c, d, _) = right.result(to).ok_or(Failure::InconsistentLayout)?;
                let InterpValue::Variant { name, fields } = value else {
                    return Err(wrong("Result", &value));
                };
                arity(1, fields.len())?;
                let (a, b) = match name.as_str() {
                    "Ok" => (a, c),
                    "Err" => (b, d),
                    _ => return Err(Failure::UnknownVariant(name.to_string())),
                };
                self.sequence(from, to, a, b, Build::Variant(name), fields.into_values());
            }
            (Some(K::Trust(a)), Some(K::Trust(b))) if a == b => {
                let InterpValue::Trust { wrapper, value } = value else {
                    return Err(wrong("Trust", &value));
                };
                if wrapper != a {
                    return Err(Failure::InconsistentLayout);
                }
                self.children(
                    from,
                    to,
                    Build::Trust(wrapper),
                    vec![(
                        element(left, from, K::Trust(a))?,
                        element(right, to, K::Trust(b))?,
                        value.into_value(),
                    )],
                );
            }
            (Some(K::Range), Some(K::Range)) => {
                let a = element(left, from, K::Range)?;
                let b = element(right, to, K::Range)?;
                let InterpValue::Range(range) = value else {
                    return Err(wrong("Range", &value));
                };
                self.children(
                    from,
                    to,
                    Build::Range(range.bounds),
                    vec![(a, b, *range.start), (a, b, *range.end)],
                );
            }
            (Some(K::Schema), Some(K::Schema)) => {
                let a = element(left, from, K::Schema)?;
                let b = element(right, to, K::Schema)?;
                let InterpValue::Schema(actual) = value else {
                    return Err(wrong("Schema", &value));
                };
                if actual != a {
                    return Err(Failure::WrongNominalIdentity { actual });
                }
                self.values.push(InterpValue::Schema(b));
            }
            (Some(K::Message), Some(K::Message)) => {
                let a = element(left, from, K::Message)?;
                let b = element(right, to, K::Message)?;
                let InterpValue::Message(mut message) = value else {
                    return Err(wrong("Message", &value));
                };
                let payload =
                    std::mem::replace(&mut message.payload, InterpValue::Unit.into()).into_value();
                self.children(from, to, Build::Message(message), vec![(a, b, payload)]);
            }
            (Some(K::Task), Some(K::Task)) | (Some(K::Continuation), Some(K::Continuation)) => {
                self.execution.ok_or(Failure::ExecutableScopeRequired)?;
                match value {
                    value @ InterpValue::Task(_) if left.kind(from) == Some(K::Task) => {
                        self.values.push(value)
                    }
                    value @ InterpValue::Continuation(_)
                        if left.kind(from) == Some(K::Continuation) =>
                    {
                        self.values.push(value)
                    }
                    value => return Err(wrong("scoped execution handle", &value)),
                }
            }
            (Some(K::Function), Some(K::Function)) => {
                let execution = self.execution.ok_or(Failure::ExecutableScopeRequired)?;
                let InterpValue::Callable(call) = value else {
                    return Err(wrong("Callable", &value));
                };
                let a = left.function(from).ok_or(Failure::InconsistentLayout)?;
                let b = right.function(to).ok_or(Failure::InconsistentLayout)?;
                arity(a.input.len(), b.input.len())?;
                let projection = super::CallableValueProjection::new(
                    self.source.clone(),
                    self.target.clone(),
                    from,
                    to,
                    a,
                    b,
                    self.revision.clone(),
                );
                let call = crate::value::ScopedCallableValue::project(execution, call, projection)
                    .map_err(Failure::InvalidCallable)?;
                self.values.push(InterpValue::Callable(call));
            }
            (Some(K::Handler), Some(K::Handler)) => {
                let handler = crate::value::ScopedHandlerValue::project(
                    self.execution.ok_or(Failure::ExecutableScopeRequired)?,
                    self.source,
                    from,
                    value,
                    self.revision
                        .clone()
                        .ok_or(Failure::ExecutableScopeRequired)?,
                    to,
                )
                .map_err(Failure::InvalidCallable)?;
                self.values
                    .push(InterpValue::ScopedHandler(Box::new(handler)));
            }
            _ => return Err(Failure::UnsupportedType),
        }
        Ok(())
    }

    fn sequence(
        &mut self,
        from: TypeId,
        to: TypeId,
        left: TypeId,
        right: TypeId,
        kind: Build,
        values: Vec<InterpValue>,
    ) {
        self.children(
            from,
            to,
            kind,
            values
                .into_iter()
                .map(|value| (left, right, value))
                .collect(),
        );
    }

    fn enum_value(&mut self, from: TypeId, to: TypeId, value: InterpValue) -> Result<(), Failure> {
        let InterpValue::Nominal { ty, value } = value else {
            return Err(wrong("Enum", &value));
        };
        if ty != from {
            return Err(Failure::WrongNominalIdentity { actual: ty });
        }
        let value = value.into_value();
        let InterpValue::Variant { name, fields } = value else {
            return Err(wrong("Enum", &value));
        };
        let source = self.source.dispatch().host_codecs();
        let target = self.target.dispatch().host_codecs();
        let left = source
            .enum_variant(from, &name)
            .ok_or_else(|| Failure::UnknownVariant(name.to_string()))?;
        let right = target
            .enum_variant(to, &name)
            .ok_or_else(|| Failure::UnknownVariant(name.to_string()))?;
        let names_match = match (left.names(), right.names()) {
            (Some(a), Some(b)) => a.eq(b),
            (None, None) => true,
            _ => false,
        };
        if !names_match || left.fields.len() != right.fields.len() {
            return Err(Failure::InconsistentLayout);
        }
        arity(left.fields.len(), fields.len())?;
        let children = left
            .fields
            .iter()
            .zip(right.fields)
            .zip(fields.into_values())
            .map(|((&a, &b), value)| {
                if a >= source.type_count || b >= target.type_count {
                    return Err(Failure::UnmaterializedType(
                        "projected enum field has no lowered type operand".into(),
                    ));
                }
                Ok((TypeId(a), TypeId(b), value))
            })
            .collect::<Result<_, _>>()?;
        self.children(from, to, Build::Enum { ty: to, name }, children);
        Ok(())
    }
}

fn arity(expected: usize, actual: usize) -> Result<(), Failure> {
    if expected == actual {
        Ok(())
    } else {
        Err(Failure::WrongArity { expected, actual })
    }
}

fn unrefined(program: &CheckedProject, mut ty: TypeId) -> Result<TypeId, Failure> {
    let mut visited = HashSet::new();
    while let Some(base) = program.dispatch().type_operands().single(ty, K::Refined) {
        if !visited.insert(ty) {
            return Err(Failure::CyclicType);
        }
        ty = base;
    }
    Ok(ty)
}

pub(super) fn primitive(ty: PrimitiveType, value: &InterpValue) -> Result<(), Failure> {
    let valid = match (ty, value) {
        (PrimitiveType::Unit, InterpValue::Unit)
        | (PrimitiveType::Bool, InterpValue::Bool(_))
        | (PrimitiveType::String, InterpValue::String(_))
        | (PrimitiveType::Bytes, InterpValue::Bytes(_)) => true,
        (PrimitiveType::Char, InterpValue::String(text)) => text.chars().count() == 1,
        (primitive, InterpValue::Number(value)) => primitive == value.primitive(),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(Failure::InvalidPrimitive)
    }
}
