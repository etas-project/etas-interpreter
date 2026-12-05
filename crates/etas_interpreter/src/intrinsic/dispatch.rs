use etas_std::{IntrinsicDescriptor, IntrinsicDispatch, StdIntrinsicId, StdLimitKind, intrinsic};
use etas_types::{TrustWrapper, TypeId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedPureIntrinsicCall {
    pub intrinsic: StdIntrinsicId,
    pub parameter_types: Vec<TypeId>,
    pub result_type: TypeId,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct StdIntrinsicIdentity {
    pub intrinsic: StdIntrinsicId,
    pub dispatch: IntrinsicDispatch,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct IntrinsicSubstitutionStep {
    pub types: Vec<(String, TypeId)>,
    pub parameters: Vec<(TypeId, TypeId)>,
    pub rows: Vec<(String, etas_types::EffectRowRef)>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CheckedStdIntrinsicCall {
    pub identity: StdIntrinsicIdentity,
    pub origin: etas_hir::HirExprId,
    pub substitutions: Vec<IntrinsicSubstitutionStep>,
    pub parameter_types: Vec<TypeId>,
    pub result_type: TypeId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleCallable {
    ReadAll,
    ReadLine,
    Print,
    PrintLn,
    EPrint,
    EPrintLn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandCallable {
    New,
    WithEnv,
    WithCwd,
    WithStdin,
    Run,
    Start,
    Reconnect,
    Read,
    Write,
    CloseStdin,
    Stop,
    HandleId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilesystemCallable {
    Root,
    RelativeName,
    ListLimited,
    Path,
    ReadBytes,
    ReadBytesLimited,
    WriteBytes,
    List,
    Stat,
    AtomicReplace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TcpCallable {
    Connect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamCallable {
    Read,
    ReadUntilLimit,
    WriteAll,
    Flush,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsCallable {
    Connect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretCallable {
    Read,
    HmacSha256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonCallable {
    Parse,
    Stringify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserCallable {
    Attach,
    Create,
    Send,
    Recv,
    Screenshot,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryStoreCallable {
    Page,
    GetEntry,
    Get,
    Put,
    PutVersioned,
    Contains,
    Keys,
    Insert,
    Delete,
    DeleteVersioned,
    Update,
    Clear,
    Select,
    Query,
    Scan,
    RelatedTo,
    Upsert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryIntentCallable {
    Commit,
    Reconcile,
    PreparePut,
    PrepareDelete,
    OperationRef,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionContextCallable {
    Prepare,
    Publish,
    Reconcile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeSyntaxCallable {
    WithBody,
    ParseBody,
    Format,
    Diff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentSupportCallable {
    ConversationFromPrompt,
    ConversationAppendStep,
    ConversationAppendResults,
    PromptNew,
    PromptSystem,
    PromptUser,
    PromptAssistant,
    PromptData,
    MessageNew,
    MessageCast,
    MessageWithSession,
    SessionContinueOrNew,
    ConversationLoad,
    MemorySelectionLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StdCallable {
    ToolInvoke,
    AgentStep,
    ToolReference,
    AgentSupport(AgentSupportCallable),
    Collection(etas_std::StdCollectionIntrinsic),
    Task(etas_std::StdTaskIntrinsic),
    ForwardAction,
    CodeSyntax(CodeSyntaxCallable),
    SessionHistoryPage,
    SessionContext(SessionContextCallable),
    Approval,
    Checkpoint,
    MemoryRegion,
    MemoryStore(MemoryStoreCallable),
    MemoryIntent(MemoryIntentCallable),
    MemoryVersionConstructor,
    MoneyUsdConstructor,
    CurrentSession,
    SessionPolicyConstructor(&'static str),
    RuntimeLimitConstructor(StdLimitKind),
    TrustWrapper(TrustWrapper),
    Console(ConsoleCallable),
    Command(CommandCallable),
    Filesystem(FilesystemCallable),
    Tcp(TcpCallable),
    Stream(StreamCallable),
    Tls(TlsCallable),
    Secret(SecretCallable),
    Json(JsonCallable),
    Browser(BrowserCallable),
}

pub(crate) fn std_callable_for_descriptor(descriptor: &IntrinsicDescriptor) -> Option<StdCallable> {
    std_callable_for_abi(descriptor.id, descriptor.dispatch, &descriptor.lowering)
}

pub(crate) fn std_callable_for_abi(
    id: StdIntrinsicId,
    dispatch: IntrinsicDispatch,
    lowering: &etas_std::LoweringHint,
) -> Option<StdCallable> {
    if let etas_std::LoweringHint::Task(operation) = *lowering {
        return Some(StdCallable::Task(operation));
    }
    if let etas_std::LoweringHint::Collection(operation) = *lowering {
        return (operation.is_supported()
            && id == operation.id()
            && dispatch == IntrinsicDispatch::Runtime)
            .then_some(StdCallable::Collection(operation));
    }
    if matches!(*lowering, etas_std::LoweringHint::ForwardAction { .. }) {
        return Some(StdCallable::ForwardAction);
    }
    let callable = match id.0 {
        intrinsic::runtime::AGENT_STEP => StdCallable::AgentStep,
        intrinsic::runtime::CONVERSATION_FROM_PROMPT => {
            StdCallable::AgentSupport(AgentSupportCallable::ConversationFromPrompt)
        }
        intrinsic::runtime::CONVERSATION_APPEND_STEP => {
            StdCallable::AgentSupport(AgentSupportCallable::ConversationAppendStep)
        }
        intrinsic::runtime::CONVERSATION_APPEND_RESULTS => {
            StdCallable::AgentSupport(AgentSupportCallable::ConversationAppendResults)
        }
        intrinsic::runtime::TOOL_REFERENCE => StdCallable::ToolReference,
        intrinsic::runtime::TOOL_INVOKE => StdCallable::ToolInvoke,
        intrinsic::runtime::PROMPT_NEW => {
            StdCallable::AgentSupport(AgentSupportCallable::PromptNew)
        }
        intrinsic::runtime::PROMPT_SYSTEM => {
            StdCallable::AgentSupport(AgentSupportCallable::PromptSystem)
        }
        intrinsic::runtime::PROMPT_USER => {
            StdCallable::AgentSupport(AgentSupportCallable::PromptUser)
        }
        intrinsic::runtime::PROMPT_ASSISTANT => {
            StdCallable::AgentSupport(AgentSupportCallable::PromptAssistant)
        }
        intrinsic::runtime::PROMPT_DATA => {
            StdCallable::AgentSupport(AgentSupportCallable::PromptData)
        }
        intrinsic::runtime::MESSAGE_NEW => {
            StdCallable::AgentSupport(AgentSupportCallable::MessageNew)
        }
        intrinsic::runtime::MESSAGE_CAST => {
            StdCallable::AgentSupport(AgentSupportCallable::MessageCast)
        }
        intrinsic::runtime::MESSAGE_WITH_SESSION => {
            StdCallable::AgentSupport(AgentSupportCallable::MessageWithSession)
        }
        intrinsic::runtime::SESSION_CONTINUE_OR_NEW => {
            StdCallable::AgentSupport(AgentSupportCallable::SessionContinueOrNew)
        }
        intrinsic::runtime::SESSION_LOAD => {
            StdCallable::AgentSupport(AgentSupportCallable::ConversationLoad)
        }
        intrinsic::runtime::MEMORY_SELECTION_LIMIT => {
            StdCallable::AgentSupport(AgentSupportCallable::MemorySelectionLimit)
        }
        intrinsic::runtime::CODE_PARSE_BODY => {
            StdCallable::CodeSyntax(CodeSyntaxCallable::ParseBody)
        }
        intrinsic::runtime::CODE_FORMAT => StdCallable::CodeSyntax(CodeSyntaxCallable::Format),
        intrinsic::runtime::CODE_WITH_BODY => StdCallable::CodeSyntax(CodeSyntaxCallable::WithBody),
        intrinsic::runtime::CODE_DIFF => StdCallable::CodeSyntax(CodeSyntaxCallable::Diff),
        intrinsic::pure::JSON_PARSE => StdCallable::Json(JsonCallable::Parse),
        intrinsic::pure::JSON_STRINGIFY => StdCallable::Json(JsonCallable::Stringify),
        intrinsic::pure::SESSION_LAST_TURNS => StdCallable::SessionPolicyConstructor("LastTurns"),
        intrinsic::pure::SESSION_SUMMARY_PLUS_RECENT => {
            StdCallable::SessionPolicyConstructor("SummaryPlusRecent")
        }
        intrinsic::pure::SESSION_DAYS => StdCallable::SessionPolicyConstructor("Days"),
        intrinsic::pure::MEMORY_VERSION => StdCallable::MemoryVersionConstructor,
        intrinsic::pure::TRUST_TRUSTED => StdCallable::TrustWrapper(TrustWrapper::Trusted),
        intrinsic::pure::TRUST_UNTRUSTED => StdCallable::TrustWrapper(TrustWrapper::Untrusted),
        intrinsic::pure::TRUST_SECRET => StdCallable::TrustWrapper(TrustWrapper::Secret),
        intrinsic::pure::TRUST_PUBLIC => StdCallable::TrustWrapper(TrustWrapper::Public),
        intrinsic::pure::TRUST_SANITIZED => StdCallable::TrustWrapper(TrustWrapper::Sanitized),
        intrinsic::pure::LIMIT_ITERATIONS => {
            StdCallable::RuntimeLimitConstructor(StdLimitKind::Iterations)
        }
        intrinsic::pure::LIMIT_TOKENS => StdCallable::RuntimeLimitConstructor(StdLimitKind::Tokens),
        intrinsic::pure::LIMIT_CONTEXT_TOKENS => {
            StdCallable::RuntimeLimitConstructor(StdLimitKind::ContextTokens)
        }
        intrinsic::pure::LIMIT_COST => StdCallable::RuntimeLimitConstructor(StdLimitKind::Cost),
        intrinsic::pure::LIMIT_WALL_TIME => {
            StdCallable::RuntimeLimitConstructor(StdLimitKind::WallTime)
        }
        intrinsic::pure::LIMIT_ATTEMPTS => {
            StdCallable::RuntimeLimitConstructor(StdLimitKind::Attempts)
        }
        intrinsic::pure::LIMIT_CONCURRENCY => {
            StdCallable::RuntimeLimitConstructor(StdLimitKind::Concurrency)
        }
        intrinsic::runtime::APPROVE => StdCallable::Approval,
        intrinsic::runtime::CHECKPOINT => StdCallable::Checkpoint,
        intrinsic::runtime::CURRENT_SESSION => StdCallable::CurrentSession,
        intrinsic::runtime::SESSION_HISTORY_PAGE => StdCallable::SessionHistoryPage,
        intrinsic::runtime::SESSION_PREPARE_CONTEXT => {
            StdCallable::SessionContext(SessionContextCallable::Prepare)
        }
        intrinsic::runtime::SESSION_PUBLISH_CONTEXT => {
            StdCallable::SessionContext(SessionContextCallable::Publish)
        }
        intrinsic::runtime::SESSION_RECONCILE_CONTEXT => {
            StdCallable::SessionContext(SessionContextCallable::Reconcile)
        }
        intrinsic::runtime::USD => StdCallable::MoneyUsdConstructor,
        intrinsic::runtime::IO_READ_ALL => StdCallable::Console(ConsoleCallable::ReadAll),
        intrinsic::runtime::IO_READ_LINE => StdCallable::Console(ConsoleCallable::ReadLine),
        intrinsic::runtime::IO_PRINT => StdCallable::Console(ConsoleCallable::Print),
        intrinsic::runtime::IO_PRINTLN => StdCallable::Console(ConsoleCallable::PrintLn),
        intrinsic::runtime::IO_EPRINT => StdCallable::Console(ConsoleCallable::EPrint),
        intrinsic::runtime::IO_EPRINTLN => StdCallable::Console(ConsoleCallable::EPrintLn),
        intrinsic::runtime::MEMORY_REGION => StdCallable::MemoryRegion,
        intrinsic::runtime::MEMORY_PREPARE_PUT => {
            StdCallable::MemoryIntent(MemoryIntentCallable::PreparePut)
        }
        intrinsic::runtime::MEMORY_PREPARE_DELETE => {
            StdCallable::MemoryIntent(MemoryIntentCallable::PrepareDelete)
        }
        intrinsic::runtime::MEMORY_OPERATION_REF => {
            StdCallable::MemoryIntent(MemoryIntentCallable::OperationRef)
        }
        intrinsic::runtime::MEMORY_COMMIT => {
            StdCallable::MemoryIntent(MemoryIntentCallable::Commit)
        }
        intrinsic::runtime::MEMORY_RECONCILE => {
            StdCallable::MemoryIntent(MemoryIntentCallable::Reconcile)
        }
        intrinsic::runtime::MEMORY_PAGE => StdCallable::MemoryStore(MemoryStoreCallable::Page),
        intrinsic::runtime::MEMORY_GET_ENTRY => {
            StdCallable::MemoryStore(MemoryStoreCallable::GetEntry)
        }
        intrinsic::runtime::MEMORY_GET => StdCallable::MemoryStore(MemoryStoreCallable::Get),
        intrinsic::runtime::MEMORY_PUT => StdCallable::MemoryStore(MemoryStoreCallable::Put),
        intrinsic::runtime::MEMORY_PUT_VERSIONED => {
            StdCallable::MemoryStore(MemoryStoreCallable::PutVersioned)
        }
        intrinsic::runtime::MEMORY_CONTAINS => {
            StdCallable::MemoryStore(MemoryStoreCallable::Contains)
        }
        intrinsic::runtime::MEMORY_KEYS => StdCallable::MemoryStore(MemoryStoreCallable::Keys),
        intrinsic::runtime::MEMORY_INSERT => StdCallable::MemoryStore(MemoryStoreCallable::Insert),
        intrinsic::runtime::MEMORY_DELETE => StdCallable::MemoryStore(MemoryStoreCallable::Delete),
        intrinsic::runtime::MEMORY_DELETE_VERSIONED => {
            StdCallable::MemoryStore(MemoryStoreCallable::DeleteVersioned)
        }
        intrinsic::runtime::MEMORY_UPDATE => StdCallable::MemoryStore(MemoryStoreCallable::Update),
        intrinsic::runtime::MEMORY_CLEAR => StdCallable::MemoryStore(MemoryStoreCallable::Clear),
        intrinsic::runtime::MEMORY_SELECT => StdCallable::MemoryStore(MemoryStoreCallable::Select),
        intrinsic::runtime::MEMORY_QUERY => StdCallable::MemoryStore(MemoryStoreCallable::Query),
        intrinsic::runtime::MEMORY_SCAN => StdCallable::MemoryStore(MemoryStoreCallable::Scan),
        intrinsic::runtime::MEMORY_RELATED_TO => {
            StdCallable::MemoryStore(MemoryStoreCallable::RelatedTo)
        }
        intrinsic::runtime::MEMORY_UPSERT => StdCallable::MemoryStore(MemoryStoreCallable::Upsert),
        intrinsic::runtime::COMMAND_NEW => StdCallable::Command(CommandCallable::New),
        intrinsic::runtime::COMMAND_WITH_ENV => StdCallable::Command(CommandCallable::WithEnv),
        intrinsic::runtime::COMMAND_WITH_CWD => StdCallable::Command(CommandCallable::WithCwd),
        intrinsic::runtime::COMMAND_WITH_STDIN => StdCallable::Command(CommandCallable::WithStdin),
        intrinsic::runtime::COMMAND_RUN => StdCallable::Command(CommandCallable::Run),
        intrinsic::runtime::COMMAND_START => StdCallable::Command(CommandCallable::Start),
        intrinsic::runtime::COMMAND_RECONNECT => StdCallable::Command(CommandCallable::Reconnect),
        intrinsic::runtime::COMMAND_READ => StdCallable::Command(CommandCallable::Read),
        intrinsic::runtime::COMMAND_WRITE => StdCallable::Command(CommandCallable::Write),
        intrinsic::runtime::COMMAND_CLOSE_STDIN => {
            StdCallable::Command(CommandCallable::CloseStdin)
        }
        intrinsic::runtime::COMMAND_STOP => StdCallable::Command(CommandCallable::Stop),
        intrinsic::runtime::COMMAND_HANDLE_ID => StdCallable::Command(CommandCallable::HandleId),
        intrinsic::runtime::FS_ROOT => StdCallable::Filesystem(FilesystemCallable::Root),
        intrinsic::runtime::FS_RELATIVE_NAME => {
            StdCallable::Filesystem(FilesystemCallable::RelativeName)
        }
        intrinsic::runtime::FS_LIST_LIMITED => {
            StdCallable::Filesystem(FilesystemCallable::ListLimited)
        }
        intrinsic::runtime::FS_PATH => StdCallable::Filesystem(FilesystemCallable::Path),
        intrinsic::runtime::FS_READ_BYTES => StdCallable::Filesystem(FilesystemCallable::ReadBytes),
        intrinsic::runtime::FS_READ_BYTES_LIMITED => {
            StdCallable::Filesystem(FilesystemCallable::ReadBytesLimited)
        }
        intrinsic::runtime::FS_WRITE_BYTES => {
            StdCallable::Filesystem(FilesystemCallable::WriteBytes)
        }
        intrinsic::runtime::FS_LIST => StdCallable::Filesystem(FilesystemCallable::List),
        intrinsic::runtime::FS_STAT => StdCallable::Filesystem(FilesystemCallable::Stat),
        intrinsic::runtime::FS_ATOMIC_REPLACE => {
            StdCallable::Filesystem(FilesystemCallable::AtomicReplace)
        }
        intrinsic::runtime::NET_TCP_CONNECT => StdCallable::Tcp(TcpCallable::Connect),
        intrinsic::runtime::STREAM_READ => StdCallable::Stream(StreamCallable::Read),
        intrinsic::runtime::STREAM_READ_UNTIL_LIMIT => {
            StdCallable::Stream(StreamCallable::ReadUntilLimit)
        }
        intrinsic::runtime::STREAM_WRITE_ALL => StdCallable::Stream(StreamCallable::WriteAll),
        intrinsic::runtime::STREAM_FLUSH => StdCallable::Stream(StreamCallable::Flush),
        intrinsic::runtime::STREAM_CLOSE => StdCallable::Stream(StreamCallable::Close),
        intrinsic::runtime::TLS_CONNECT => StdCallable::Tls(TlsCallable::Connect),
        intrinsic::runtime::SECRET_READ => StdCallable::Secret(SecretCallable::Read),
        intrinsic::runtime::SECRET_HMAC_SHA256 => StdCallable::Secret(SecretCallable::HmacSha256),
        intrinsic::runtime::BROWSER_ATTACH => StdCallable::Browser(BrowserCallable::Attach),
        intrinsic::runtime::BROWSER_CREATE => StdCallable::Browser(BrowserCallable::Create),
        intrinsic::runtime::BROWSER_SEND => StdCallable::Browser(BrowserCallable::Send),
        intrinsic::runtime::BROWSER_RECV => StdCallable::Browser(BrowserCallable::Recv),
        intrinsic::runtime::BROWSER_SCREENSHOT => StdCallable::Browser(BrowserCallable::Screenshot),
        intrinsic::runtime::BROWSER_CLOSE => StdCallable::Browser(BrowserCallable::Close),
        _ => return None,
    };
    Some(callable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn callable(path: &[&str]) -> Option<StdCallable> {
        let registry = etas_std::standard_registry();
        registry
            .lookup_qualified(path)
            .and_then(|symbol| symbol.intrinsic.as_ref())
            .and_then(std_callable_for_descriptor)
    }

    #[test]
    fn pure_intrinsics_are_owned_by_the_pure_kernel_registry() {
        assert_eq!(callable(&["std", "option", "None"]), None);
        assert_eq!(callable(&["std", "result", "unwrap"]), None);
    }

    #[test]
    fn resolves_host_callables_from_registry_descriptors() {
        for (path, expected) in [
            (
                &["std", "host", "command", "run"][..],
                StdCallable::Command(CommandCallable::Run),
            ),
            (
                &["std", "stream", "read"][..],
                StdCallable::Stream(StreamCallable::Read),
            ),
            (
                &["std", "stream", "read_until_limit"][..],
                StdCallable::Stream(StreamCallable::ReadUntilLimit),
            ),
            (
                &["std", "browser", "protocol", "screenshot"][..],
                StdCallable::Browser(BrowserCallable::Screenshot),
            ),
        ] {
            assert_eq!(callable(path), Some(expected));
        }
    }

    #[test]
    fn unresolved_path_has_no_descriptor_driven_callable() {
        assert_eq!(callable(&["std", "missing", "call"]), None);
    }
}
