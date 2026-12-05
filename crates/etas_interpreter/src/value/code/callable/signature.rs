use super::*;

pub(crate) fn validate_snapshot_signature(
    checked: &CheckedProgram,
    dispatch: &crate::plan::IntrinsicDispatchTable,
    root: CheckedCallableRoot,
    expected: &FlowType,
    bindings: &crate::control::GenericBindings,
) -> Result<(), String> {
    dispatch.verify_callable_application(root, bindings)?;
    validate_execution_signature_bindings(dispatch, root, expected, bindings)?;
    super::effects::validate_snapshot_effects(
        checked,
        dispatch,
        dispatch.escaping_effects(root)?,
        expected,
        bindings,
    )
}
