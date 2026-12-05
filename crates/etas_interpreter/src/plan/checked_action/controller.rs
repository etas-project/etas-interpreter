use super::CheckedActionAbi;
use crate::value::CheckedExecutionProgram;

pub(crate) fn controller_step(
    execution: &CheckedExecutionProgram,
    inference: etas_hir::HirExprId,
) -> Result<CheckedActionAbi, String> {
    let abi = execution
        .plan
        .dispatch
        .agent_controller(inference)?
        .step_action
        .clone();
    abi.require_mediation(execution)?;
    Ok(abi)
}
