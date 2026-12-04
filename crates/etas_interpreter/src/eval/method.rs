use super::*;
use crate::control::ExecutionFault;

struct PromptMemorySelectionRequest {
    messages: crate::value::PromptValue,
    method: String,
    role: crate::value::PromptRole,
    allow_plain_system_content: bool,
    region_stable_id: String,
    path: Vec<String>,
    kind: crate::value::MemorySelectionKind,
    predicate: Option<InterpValue>,
    limit: Option<u32>,
    span: Span,
}

pub(super) struct MethodDispatch<'a> {
    pub expr: HirExprId,
    pub method: &'a str,
    pub type_args: &'a [etas_hir::HirTypeId],
    pub args: &'a etas_hir::HirArguments,
    pub span: Span,
}

mod constructors;
mod dispatch;
pub(super) mod helpers;
mod local;
mod message;
mod prompt;

use helpers::*;
