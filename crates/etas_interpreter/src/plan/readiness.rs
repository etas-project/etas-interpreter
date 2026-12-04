use etas_effects::InterpreterSupport;

mod dispatch;
pub(in crate::plan) use dispatch::late_bound;

#[derive(Clone, Debug, Default)]
pub struct HostRequirementTable {
    pub entry: Option<InterpreterSupport>,
    pub(crate) service_check: HostServiceCheck,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HostServiceCheck {
    #[default]
    Preflight,
    EscapedBoundary,
}
