use super::{Context, Seed, Target, Task, Value};
use crate::plan::type_operands::ValueKind as K;
use crate::{orchestration::ValueSnapshot as S, value::InterpValue as R};
use etas_std::RuntimeTypeRole as Role;
use etas_types::{TypeId, facts::symbols::StdIterableItemFact};

pub(super) fn validate<'a>(
    context: &impl Context,
    value: Value<'a>,
    expected: TypeId,
    pending: &mut Vec<Task<'a>>,
) -> Result<(), String> {
    let checked = context.checked();
    let dispatch = context.dispatch();
    let operands = dispatch.type_operands();
    if !operands.contains(expected) {
        return Err("native input has no emitted value ABI".into());
    }
    let role = dispatch.runtime_role(expected);
    match value {
        Value::Snapshot(S::ClockDomain { ty, domain }) if *ty == expected => {
            crate::value::host_handle::validate_clock_domain(dispatch, *ty, domain)
        }
        Value::Runtime(R::Agent(reference)) => {
            // A generic library transports the checked presentation of an
            // instance without importing its defining program's Active facts.
            // The sealed handle keeps its physical scheduler identity; only
            // a checked revision bridge can change this program/type view.
            if reference.ty != expected
                || reference.program != std::sync::Arc::as_ptr(checked) as usize
            {
                return Err(
                    "Agent reference has a different checked program or type identity".into(),
                );
            }
            Ok(())
        }
        Value::Runtime(R::Existential(object)) => {
            if expected != object.object_type {
                return Err("existential value has a different checked interface".into());
            }
            object.validate(
                checked,
                context.methods(),
                context.dispatch().type_operands(),
            )?;
            pending.push(Task::Visit(
                Seed::new(Value::Runtime(&object.value), object.concrete_type),
                false,
            ));
            Ok(())
        }
        Value::Snapshot(S::Existential { header, value }) => {
            if expected != header.object_type {
                return Err("existential snapshot has a different checked interface".into());
            }
            context.existential_header(header)?;
            pending.push(Task::Visit(
                Seed::new(Value::Snapshot(value), header.concrete_type),
                false,
            ));
            Ok(())
        }
        Value::Runtime(R::StdConstant(value)) | Value::Snapshot(S::StdConstant(value)) => {
            if value.ty() != expected {
                return Err("standard constant has a different checked slot type".into());
            }
            value.validate(dispatch.known_types())
        }
        Value::Runtime(R::Callable(target)) => context.callable(Target::Runtime(target), expected),
        Value::Snapshot(S::Callable(target)) => {
            context.callable(Target::Snapshot(target), expected)
        }
        Value::Runtime(R::Prompt(_)) | Value::Snapshot(S::Prompt(_))
            if operands.is_prompt(expected) =>
        {
            Ok(())
        }
        Value::Runtime(R::Schema(actual)) | Value::Snapshot(S::Schema(actual))
            if operands.single(expected, K::Schema) == Some(*actual)
                && operands.contains(*actual) =>
        {
            Ok(())
        }
        Value::Runtime(R::Json(value)) | Value::Snapshot(S::Json(value))
            if dispatch.known_types().json_value == Some(expected)
                || role == Some(Role::JsonValue) =>
        {
            crate::value::json::validate(value)
        }
        Value::Runtime(R::Provenance(_)) | Value::Snapshot(S::Provenance(_))
            if role == Some(Role::Provenance) =>
        {
            Ok(())
        }
        Value::Runtime(R::ModelResponse(_)) | Value::Snapshot(S::ModelResponse(_))
            if role == Some(Role::ModelResponse) =>
        {
            Ok(())
        }
        Value::Runtime(R::Command { .. }) | Value::Snapshot(S::Command { .. })
            if role == Some(Role::Command) =>
        {
            Ok(())
        }
        Value::Runtime(R::CommandResult { .. }) | Value::Snapshot(S::CommandResult { .. })
            if role == Some(Role::CommandResult) =>
        {
            Ok(())
        }
        Value::Runtime(R::Message(message)) => {
            let Some(payload) = operands.single(expected, K::Message) else {
                return Err("message input has a different checked type".into());
            };
            crate::value::conversation::validate_message(message, context.limits())?;
            pending.push(Task::Visit(
                Seed::new(Value::Runtime(&message.payload), payload),
                false,
            ));
            Ok(())
        }
        Value::Snapshot(S::Message(message)) => {
            let Some(payload) = operands.single(expected, K::Message) else {
                return Err("message input has a different checked type".into());
            };
            crate::value::conversation::validate_message_snapshot(message, context.limits())?;
            pending.push(Task::Visit(
                Seed::new(Value::Snapshot(&message.payload), payload),
                false,
            ));
            Ok(())
        }
        Value::Runtime(R::Conversation(conversation)) if role == Some(Role::Conversation) => {
            crate::value::conversation::validate(conversation, context.limits())?;
            let json = dispatch
                .known_types()
                .runtime_type(Role::JsonValue)
                .ok_or("conversation has no checked JSON payload identity")?;
            pending.push(Task::Children(Box::new(conversation.messages.iter().map(
                move |message| Seed::new(Value::Runtime(&message.payload), json),
            ))));
            Ok(())
        }
        Value::Snapshot(S::Conversation(conversation)) if role == Some(Role::Conversation) => {
            crate::value::conversation::validate_snapshot(conversation, context.limits())?;
            let json = dispatch
                .known_types()
                .runtime_type(Role::JsonValue)
                .ok_or("conversation has no checked JSON payload identity")?;
            pending.push(Task::Children(Box::new(conversation.messages.iter().map(
                move |message| Seed::new(Value::Snapshot(&message.payload), json),
            ))));
            Ok(())
        }
        Value::Runtime(R::WorkspacePath(path)) => {
            etas_host::WorkspacePathRef::new(path.region.clone(), &path.relative)
                .map_err(|error| error.message)?;
            workspace_path(context, expected, path.region.as_str())
        }
        Value::Snapshot(S::WorkspacePath { region, .. }) => {
            workspace_path(context, expected, region)
        }
        Value::Runtime(R::MemoryWriteIntent(intent))
        | Value::Snapshot(S::MemoryWriteIntent(intent)) => {
            let Some((_, args)) = operands.applied(expected) else {
                return Err("memory write intent is not an applied checked type".into());
            };
            if role != Some(Role::MemoryWriteIntent)
                || expected != intent.ty
                || args != [intent.key_type.0, intent.value_type.0]
            {
                return Err("memory write intent has a different checked generic identity".into());
            }
            intent
                .intent()
                .validate(context.limits())
                .map_err(|error| error.message)
        }
        Value::Runtime(R::ResourceHandle {
            name,
            stable_id,
            ty: actual,
        })
        | Value::Snapshot(S::ResourceHandle {
            name,
            stable_id,
            ty: actual,
        }) => {
            if *actual != expected || stable_id.is_empty() {
                return Err("resource handle has a different checked identity".into());
            }
            let valid = match operands.kind(expected) {
                Some(K::MemoryRegion | K::ResourceMemoryRegion) => name == "MemoryRegion",
                Some(K::ResourceExternal) => name == "ExternalTool",
                Some(K::ResourceOther) => operands.resource_name(expected) == Some(name),
                _ => false,
            };
            valid
                .then_some(())
                .ok_or_else(|| "resource handle kind differs from checked facts".into())
        }
        Value::Runtime(R::MemoryStore {
            region_stable_id,
            path,
            key_type,
            value_type,
        })
        | Value::Snapshot(S::MemoryStore {
            region_stable_id,
            path,
            key_type,
            value_type,
        }) => {
            if operands.pair(expected, K::Store) != Some((*key_type, *value_type)) {
                return Err("memory store has different checked payload types".into());
            }
            memory_place(region_stable_id, path)
        }
        Value::Runtime(R::MemorySelection {
            region_stable_id,
            path,
            key_type,
            value_type,
            kind,
            predicate_type,
            predicate,
            ..
        }) => {
            selection(
                context,
                expected,
                *key_type,
                *value_type,
                region_stable_id,
                path,
            )?;
            if let Some(seed) = selection_query(
                kind,
                *predicate_type,
                predicate.as_deref().map(Value::Runtime),
            )? {
                pending.push(Task::Visit(seed, false));
            }
            Ok(())
        }
        Value::Runtime(R::TextSequence(sequence)) => {
            text_sequence(context, expected, sequence.item_type())
        }
        Value::Snapshot(S::TextSequence { item_type, .. }) => {
            text_sequence(context, expected, *item_type)
        }
        Value::Snapshot(S::MemorySelection {
            region_stable_id,
            path,
            key_type,
            value_type,
            kind,
            predicate_type,
            predicate,
            ..
        }) => {
            selection(
                context,
                expected,
                *key_type,
                *value_type,
                region_stable_id,
                path,
            )?;
            if let Some(seed) = selection_query(
                kind,
                *predicate_type,
                predicate.as_deref().map(Value::Snapshot),
            )? {
                pending.push(Task::Visit(seed, false));
            }
            Ok(())
        }
        Value::Runtime(
            R::HostHandle(_)
            | R::Task(_)
            | R::Scheduler(_)
            | R::Continuation(_)
            | R::Handler { .. }
            | R::ScopedHandler(_)
            | R::CodeMetadata(_)
            | R::SyntaxBlock(_)
            | R::AgentDefinition(_)
            | R::CallableDefinition(_),
        )
        | Value::Snapshot(
            S::CodeIdentity { .. }
            | S::Handler { .. }
            | S::ScopedHandler { .. }
            | S::TaskRuntime(_),
        ) => context.native(value, expected),
        _ => Err("native input does not match its checked type identity".into()),
    }
}

fn text_sequence(
    context: &impl Context,
    expected: TypeId,
    item_type: TypeId,
) -> Result<(), String> {
    let dispatch = context.dispatch();
    let Some((constructor, args)) = dispatch.type_operands().applied(expected) else {
        return Err("text sequence has no checked iterable identity".into());
    };
    if !dispatch
        .known_types()
        .intrinsic_only_constructors
        .contains(&constructor)
    {
        return Err("text sequence constructor is not intrinsic-only".into());
    }
    let Some(fact) = dispatch.known_types().iterables.get(&constructor) else {
        return Err("text sequence constructor is not iterable".into());
    };
    let StdIterableItemFact::Element { parameter } = fact.item else {
        return Err("text sequence requires an element iterable".into());
    };
    if fact.arity != args.len() || args.get(parameter).copied() != Some(item_type.0) {
        return Err("text sequence item type differs from its checked iterable".into());
    }
    Ok(())
}

fn workspace_path(context: &impl Context, ty: TypeId, region: &str) -> Result<(), String> {
    let dispatch = context.dispatch();
    let Some((_, args)) = dispatch.type_operands().applied(ty) else {
        return Err("path has no checked region argument".into());
    };
    if dispatch.runtime_role(ty) != Some(Role::WorkspacePath) || args.len() != 1 {
        return Err("path has no canonical WorkspacePath identity".into());
    }
    let Some(name) = dispatch.type_operands().nominal_name(TypeId(args[0])) else {
        return Err("path region has no checked nominal identity".into());
    };
    if name != region {
        return Err("path belongs to a different checked region".into());
    }
    Ok(())
}

fn memory_place(region: &str, path: &[String]) -> Result<(), String> {
    if region.is_empty() || path.iter().any(String::is_empty) {
        return Err("memory place has an empty identity segment".into());
    }
    Ok(())
}

fn selection(
    context: &impl Context,
    expected: TypeId,
    key: TypeId,
    value: TypeId,
    region: &str,
    path: &[String],
) -> Result<(), String> {
    let operands = context.dispatch().type_operands();
    if operands.single(expected, K::MemorySelection) != Some(value) || !operands.contains(key) {
        return Err("memory selection has different checked payload types".into());
    }
    memory_place(region, path)
}

pub(crate) fn selection_query<'a>(
    kind: &crate::value::MemorySelectionKind,
    ty: Option<TypeId>,
    value: Option<Value<'a>>,
) -> Result<Option<Seed<'a>>, String> {
    match (kind, ty, value) {
        (crate::value::MemorySelectionKind::Scan, None, None) => Ok(None),
        (crate::value::MemorySelectionKind::Scan, _, _) => {
            Err("memory scan carries an unexpected query".into())
        }
        (_, Some(ty), Some(value)) => Ok(Some(Seed::new(value, ty))),
        _ => Err("memory query is missing its checked argument type or value".into()),
    }
}

/// Private ABI used by the runtime Money constructor. Public source cannot
/// inspect or construct this payload without its checked native role.
pub(crate) fn money_payload(value: Value<'_>) -> Result<(), String> {
    use super::view::Node;
    let Node::Record(2, fields) = value.node() else {
        return Err("Money requires its private amount/currency payload".into());
    };
    let (mut amount, mut currency) = (false, false);
    for (name, value) in fields {
        match (name, value.node()) {
            ("amount", Node::Number(_)) if !amount => amount = true,
            ("currency", Node::String(_)) if !currency => currency = true,
            _ => return Err("Money has an invalid private payload field".into()),
        }
    }
    if amount && currency {
        Ok(())
    } else {
        Err("Money private payload is incomplete".into())
    }
}
