mod action_mediation;
mod arguments;
mod arithmetic;
pub(crate) use arithmetic::{ExecuteArithmetic, read_byte_piece};
#[cfg(test)]
mod callable_tests;
mod captures;
pub(crate) mod checked_action;
pub mod code;
mod context;
mod dispatch;
pub(crate) use dispatch::NativeApplication;
pub(crate) use dispatch::access::{AccessSites, Container, SliceOp};
pub(crate) use dispatch::declarations::GenericParameter;
pub(crate) use dispatch::declarations::ToolInterface;
mod entry;
mod frames;
mod globals;
pub(crate) mod installed;
pub(crate) mod iteration;
mod memory;
mod pipeline;
pub(crate) mod readiness;
mod records;
pub(crate) mod residual;
mod resources;
mod scalar_loop;
mod slots;
mod standard_library;
pub(crate) use standard_library::LibraryTargets;
pub(crate) mod host_codecs;
pub(crate) mod storage;
pub(crate) mod type_operands;
mod types;
pub(crate) use types::ExpressionRoute;
mod validate;
mod variants;

pub use action_mediation::ActionMediationTable;
pub use captures::ClosureLayoutTable;
pub(crate) use dispatch::ValueEqualityTarget;
pub(crate) use dispatch::enum_values;
pub(crate) use dispatch::handler_sites::{
    Application as HandlerApplicationSite, Capture as TryCaptureSite,
};
pub use dispatch::{BraceLiteralShape, IntrinsicDispatchTable};
pub(crate) use dispatch::{DirectCall, MethodDispatchPlan};
pub use globals::GlobalTable;
pub use installed::encode_installed_layouts;
#[cfg(test)]
pub(crate) use pipeline::build_plan_for_entry;
pub use pipeline::{METHOD_LAYOUT_FORMAT, build_plan, encode_runnable_entry};
pub(crate) use pipeline::{build_plan_with_residual_binding, prepare_program};
pub use readiness::HostRequirementTable;
pub(crate) use records::FieldAccessSite;
pub use records::RecordLayoutTable;
pub use resources::ResourceTable;
pub use slots::SlotLayoutTable;
pub use types::InterpreterPlan;
pub(crate) use types::PreparedProgram;
pub use variants::NamedVariantLayoutTable;

/// Projecting an SDK callable can retain distinct slots for the same checked function type.
pub(crate) fn same_checked_abi_type(
    store: &etas_types::TypeStore,
    left: etas_types::TypeId,
    right: etas_types::TypeId,
) -> bool {
    left == right
        || matches!((store.get(left), store.get(right)),
        (Some(etas_types::Type::Function(left)), Some(etas_types::Type::Function(right))) if left == right)
}
