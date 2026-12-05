pub mod api;
mod control;
mod diagnostics;
mod driver;
mod eval;
pub mod host;
mod intrinsic;
mod orchestration;
mod paged_table;
mod plan;
mod value;

pub use orchestration::identity::CompilationIdentitySource;
pub use plan::residual::interpreter_residual_capabilities;
pub use plan::{
    LoadedRuntimeEntry, METHOD_LAYOUT_FORMAT, RuntimeProgram, encode_installed_layouts,
    encode_runnable_entry, load_runnable_entry, load_runtime_entry,
};

use api::{
    EntryPoint, InterpValue, InterpreterCheckpoint, PlanOptions, PlanResult,
    RunInfrastructureError, RunInvocation, RunOptions, RunResult,
};
use etas_frontend::CheckedProject;
use host::HostServices;

pub struct Interpreter;

impl Interpreter {
    pub fn plan(&self, project: &CheckedProject, options: PlanOptions) -> PlanResult {
        plan::build_plan(project, options)
    }

    pub fn create_run<'a>(
        &self,
        project: &'a CheckedProject,
        entry: EntryPoint,
        args: Vec<InterpValue>,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> RunInvocation<'a> {
        RunInvocation::run(project, entry, args, host, options)
    }

    /// Execute an already-lowered HIR image without constructing a compiler session.
    pub fn create_runtime_run<'a>(
        &self,
        plan: &'a api::InterpreterPlan,
        args: Vec<InterpValue>,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> RunInvocation<'a> {
        RunInvocation::runtime(plan, args, host, options)
    }

    pub fn create_runtime_resume<'a>(
        &self,
        plan: &'a api::InterpreterPlan,
        checkpoint: &'a InterpreterCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> RunInvocation<'a> {
        RunInvocation::runtime_resume(plan, checkpoint, host, options)
    }
    pub fn create_runtime_source_resume<'a>(
        &self,
        plan: &'a api::InterpreterPlan,
        checkpoint: &'a api::codec::SourceCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> RunInvocation<'a> {
        RunInvocation::runtime_source_resume(plan, checkpoint, host, options)
    }

    pub fn create_resume<'a>(
        &self,
        project: &'a CheckedProject,
        checkpoint: &'a InterpreterCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> RunInvocation<'a> {
        RunInvocation::resume(project, checkpoint, host, options)
    }

    pub fn create_source_resume<'a>(
        &self,
        project: &'a CheckedProject,
        checkpoint: &'a api::codec::SourceCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> RunInvocation<'a> {
        RunInvocation::resume_source(project, checkpoint, host, options)
    }

    pub fn run_checked<'a>(
        &self,
        project: &'a CheckedProject,
        entry: EntryPoint,
        args: Vec<InterpValue>,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> impl std::future::Future<Output = Result<RunResult, RunInfrastructureError>> + 'a {
        self.create_run(project, entry, args, host, options)
            .execute()
    }

    pub fn resume_checkpoint<'a>(
        &self,
        project: &'a CheckedProject,
        checkpoint: &'a InterpreterCheckpoint,
        host: &'a dyn HostServices,
        options: RunOptions,
    ) -> impl std::future::Future<Output = Result<RunResult, RunInfrastructureError>> + 'a {
        self.create_resume(project, checkpoint, host, options)
            .execute()
    }
}

#[cfg(test)]
mod testing;
