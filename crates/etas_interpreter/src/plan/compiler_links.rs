//! Native compiler contexts can be rehydrated independently of their already
//! lowered code. Both sides of this association are weak; executable ownership
//! never keeps a compiler session alive.
use super::PreparedProgram;
use etas_code::RevisionKey;
use etas_frontend::{CheckedProgramData, CheckedProject, CheckedResidualBinding};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
};

type Revisions = Vec<(u32, RevisionKey)>;
struct Link {
    compiler: Weak<CheckedProgramData>,
    executable: Weak<PreparedProgram>,
}
fn links() -> &'static Mutex<HashMap<(usize, Revisions), Link>> {
    static LINKS: OnceLock<Mutex<HashMap<(usize, Revisions), Link>>> = OnceLock::new();
    LINKS.get_or_init(Default::default)
}
fn requested(
    project: &CheckedProject,
    binding: Option<&CheckedResidualBinding>,
) -> Option<Revisions> {
    let mut keys = std::collections::BTreeMap::new();
    for plan in project.residual_plans().plans() {
        keys.insert(plan.item().0, binding?.revision(plan.item())?.key());
    }
    Some(keys.into_iter().collect())
}
pub(super) fn find(
    project: &CheckedProject,
    binding: Option<&CheckedResidualBinding>,
) -> Option<Arc<PreparedProgram>> {
    let key = (Arc::as_ptr(project) as usize, requested(project, binding)?);
    let links = links().lock().expect("compiler execution associations");
    let link = links.get(&key)?;
    link.compiler
        .upgrade()
        .filter(|owner| Arc::ptr_eq(owner, project))?;
    link.executable.upgrade()
}
pub(crate) fn bind(project: &CheckedProject, prepared: &Arc<PreparedProgram>) {
    let mut keys = std::collections::BTreeMap::new();
    for plan in project.residual_plans().plans() {
        let scope = prepared
            .residual
            .scope(plan.item())
            .expect("lowered residual owner");
        keys.insert(plan.item().0, scope.revision);
    }
    let mut links = links().lock().expect("compiler execution associations");
    links
        .retain(|_, link| link.compiler.strong_count() != 0 && link.executable.strong_count() != 0);
    links.insert(
        (Arc::as_ptr(project) as usize, keys.into_iter().collect()),
        Link {
            compiler: Arc::downgrade(project),
            executable: Arc::downgrade(prepared),
        },
    );
}

/// Rehydration associates a native compiler context with its already lowered
/// owner. The association carries no authority and owns neither side.
pub(crate) fn matches(project: &CheckedProject, runtime: &super::RuntimeProgram) -> bool {
    links()
        .lock()
        .expect("compiler execution associations")
        .values()
        .any(|link| {
            link.compiler
                .upgrade()
                .is_some_and(|owner| Arc::ptr_eq(&owner, project))
                && link
                    .executable
                    .upgrade()
                    .is_some_and(|owner| Arc::ptr_eq(&owner.runtime, runtime))
        })
}
