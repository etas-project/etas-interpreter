use etas_core::{AnalysisDiagnosticCode, Diagnostic, SourceId, Span, TextSize};
use etas_frontend::CheckedProject;
use etas_hir::{HirItem, HirItemId};
use etas_types::{Type, TypeId};

use crate::{control::PendingPerform, value::InterpValue};

pub(crate) trait DiagnosticProgram {
    fn hir(&self) -> &etas_hir::HirProgram;
    fn primary(&self) -> Span;
    fn type_label(&self, ty: TypeId) -> String;
}
impl DiagnosticProgram for CheckedProject {
    fn hir(&self) -> &etas_hir::HirProgram {
        &self.hir
    }
    fn primary(&self) -> Span {
        Span::empty(
            self.sources
                .sources
                .first()
                .map(|source| source.id)
                .unwrap_or(SourceId(0)),
            TextSize::ZERO,
        )
    }
    fn type_label(&self, ty: TypeId) -> String {
        error_type_name(self, ty)
    }
}
impl DiagnosticProgram for crate::plan::RuntimeProgram {
    fn hir(&self) -> &etas_hir::HirProgram {
        &self.hir
    }
    fn primary(&self) -> Span {
        self.primary_span
    }
    fn type_label(&self, ty: TypeId) -> String {
        self.dispatch().type_label(ty)
    }
}
pub(crate) fn primary_span(project: &impl DiagnosticProgram) -> Span {
    project.primary()
}
pub(crate) fn item_span(project: &impl DiagnosticProgram, item: HirItemId) -> Span {
    project
        .hir()
        .items
        .get(item)
        .map(HirItem::span)
        .unwrap_or_else(|| project.primary())
}

pub(crate) fn analysis(
    code: AnalysisDiagnosticCode,
    span: Span,
    message: impl Into<String>,
) -> Diagnostic {
    Diagnostic::analysis(code, span, message)
}

pub(crate) fn missing_checked_fact(span: Span, message: impl Into<String>) -> Diagnostic {
    analysis(AnalysisDiagnosticCode::MissingCheckedFact, span, message)
}

pub(crate) fn invalid_arguments(span: Span, message: impl Into<String>) -> Diagnostic {
    analysis(AnalysisDiagnosticCode::InvalidArguments, span, message)
}

pub(crate) fn unhandled_error_perform(
    project: &impl DiagnosticProgram,
    perform: &PendingPerform,
) -> Diagnostic {
    if perform.declined_boundary.is_some() {
        return unhandled_effect_action(perform);
    }
    let error_name = perform
        .error_type
        .map(|error| project.type_label(error))
        .unwrap_or_else(|| "unknown".to_owned());
    let detail = runtime_error_detail(&perform.args);
    let message = match detail {
        Some(detail) => format!(
            "unhandled Error[{error_name}] escaped the checked-HIR interpreter entry: {detail}"
        ),
        None => format!("unhandled Error[{error_name}] escaped the checked-HIR interpreter entry"),
    };
    analysis(
        AnalysisDiagnosticCode::UnhandledRuntimeError,
        perform.span,
        message,
    )
}

pub(crate) fn unhandled_effect_action(perform: &PendingPerform) -> Diagnostic {
    if let Some(boundary) = perform.declined_boundary {
        return analysis(
            AnalysisDiagnosticCode::UnhandledRuntimeError,
            perform.span,
            boundary.diagnostic(),
        );
    }
    analysis(
        AnalysisDiagnosticCode::UnhandledEffectAction,
        perform.span,
        format!(
            "unhandled effect action {} escaped the checked-HIR interpreter entry",
            effect_action_name(&perform.action)
        ),
    )
}

pub(crate) fn missing_entry(span: Span, message: impl Into<String>) -> Diagnostic {
    analysis(AnalysisDiagnosticCode::MissingEntry, span, message)
}

pub(crate) fn missing_host_handler(span: Span, message: impl Into<String>) -> Diagnostic {
    analysis(AnalysisDiagnosticCode::MissingHostHandler, span, message)
}

pub(crate) fn unsupported_phase2_runtime_feature(
    span: Span,
    message: impl Into<String>,
) -> Diagnostic {
    analysis(
        AnalysisDiagnosticCode::UnsupportedPhase2RuntimeFeature,
        span,
        message,
    )
}

fn error_type_name(project: &CheckedProject, error: TypeId) -> String {
    match project.type_store.get(error) {
        Some(Type::Named(named)) => named.name.clone(),
        Some(Type::Enum(named)) => named.name.clone(),
        Some(Type::Nominal(nominal)) => nominal.name.clone(),
        Some(other) => format!("{other:?}"),
        None => format!("TypeId({})", error.0),
    }
}

fn runtime_error_detail(args: &[InterpValue]) -> Option<String> {
    runtime_error_detail_value(args.first()?)
}

fn runtime_error_detail_value(value: &InterpValue) -> Option<String> {
    let first = value;
    match first {
        InterpValue::Variant { fields, .. } => fields.iter().find_map(runtime_error_detail_value),
        InterpValue::String(message) => Some(message.to_string()),
        other => Some(format!("{other:?}")),
    }
}

fn effect_action_name(action: &etas_hir::ResolvedActionRef) -> String {
    let owner = action
        .effect
        .path
        .segments
        .iter()
        .map(|segment| segment.name.as_str())
        .collect::<Vec<_>>()
        .join(".");
    if owner.is_empty() {
        action.action.clone()
    } else {
        format!("{owner}.{}", action.action)
    }
}
