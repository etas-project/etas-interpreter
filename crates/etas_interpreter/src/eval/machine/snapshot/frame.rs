use crate::control::{CallTargetChildren, CallTargetLink, ContinuationLink, Frame, ScopeExitGuard};
use crate::orchestration::{
    CallTargetSnapshot, CallTargetSnapshotChildren, CallTargetSnapshotLink, ContinuationSnapshot,
    ContinuationSnapshotLink, LocalsSnapshot,
};

type RestoredScopeGuards =
    std::collections::HashMap<(u64, etas_hir::HirBlockId), std::rc::Weak<ScopeExitGuard>>;

#[derive(Default)]
struct SharedFrameRestoreState {
    frames: std::cell::RefCell<std::collections::HashMap<u64, (LocalsSnapshot, Frame)>>,
    scopes: std::cell::RefCell<RestoredScopeGuards>,
    records: std::cell::RefCell<
        std::collections::HashMap<u64, std::rc::Rc<crate::control::RecordConstruction>>,
    >,
    bindings: std::rc::Rc<std::cell::RefCell<SharedBindingRestore>>,
    record_contexts: std::cell::RefCell<Vec<std::rc::Weak<crate::control::RecordContext>>>,
    validation: super::validator::SharedFrameValidation,
}

#[derive(Clone, Default)]
pub(crate) struct SharedFrameRestore(std::rc::Rc<SharedFrameRestoreState>);

impl SharedFrameRestore {
    pub(crate) fn for_tasks(
        logical_tasks: std::collections::BTreeMap<
            crate::driver::scheduler::TaskId,
            crate::driver::scheduler::TaskIdentity,
        >,
    ) -> Self {
        Self(std::rc::Rc::new(SharedFrameRestoreState {
            validation: super::validator::SharedFrameValidation::for_tasks(logical_tasks),
            ..Default::default()
        }))
    }
    pub(crate) fn record_constructions(
        &self,
    ) -> Vec<std::rc::Rc<crate::control::RecordConstruction>> {
        self.0.records.borrow().values().cloned().collect()
    }
    pub(crate) fn record_contexts(&self) -> Vec<std::rc::Weak<crate::control::RecordContext>> {
        self.0.record_contexts.borrow().clone()
    }
    pub(crate) fn validation(&self) -> super::validator::SharedFrameValidation {
        self.0.validation.clone()
    }
    pub(crate) fn validate_bindings(&self) -> Result<(), String> {
        self.0.validation.validate()
    }
}

#[derive(Default)]
struct SharedBindingRestore {
    scopes: RestoredScopeGuards,
    records: std::collections::HashMap<u64, std::rc::Rc<crate::control::RecordConstruction>>,
    record_contexts: Vec<std::rc::Weak<crate::control::RecordContext>>,
    frames: std::collections::HashMap<u64, u64>,
    bindings: std::collections::HashMap<
        u64,
        (
            u64,
            crate::orchestration::ValueSnapshot,
            crate::control::SharedBinding,
        ),
    >,
}

#[derive(Default)]
pub(crate) struct RestoreContext {
    // Allocate this graph only when mutable bindings or related programs need it.
    shared_bindings: Option<std::rc::Rc<std::cell::RefCell<SharedBindingRestore>>>,
    pub(crate) task_handles: bool,
    pub(crate) shared_frames: Option<SharedFrameRestore>,
    pub(in crate::eval::machine) current_host: Option<crate::api::HostExecutionContext>,
    pub(in crate::eval::machine) locked_model: Option<etas_host::ModelName>,
    pub(in crate::eval::machine) suspensions: Option<SuspensionRestoreTable>,
    pub(super) revision_program: Option<etas_frontend::CheckedProgram>,
    pub(in crate::eval::machine) execution_program: Option<crate::value::CheckedExecutionProgram>,
    pub(in crate::eval::machine) ordering: Option<super::ordering::OrderedRestoreChecks>,
    pub(super) revisions: Option<std::sync::Arc<crate::api::code::PreparedRevisionSet>>,
    frames: std::collections::HashMap<u64, (LocalsSnapshot, Frame)>,
    pub(super) caches: ProgramRestoreCaches,
    parked_caches: std::collections::HashMap<usize, ProgramRestoreCaches>,
    pub(in crate::eval::machine) residual: Option<std::rc::Rc<RestoredResidualState>>,
}

/// Residual scopes and attempts restored before any frame references them.
pub(in crate::eval::machine) struct RestoredResidualState {
    pub(in crate::eval::machine) scopes: Vec<crate::control::residual::SharedResidualScope>,
    pub(in crate::eval::machine) attempts: Vec<crate::control::residual::ResidualAttemptTag>,
}

pub(in crate::eval::machine) type SuspensionRestoreTable = std::rc::Rc<
    std::cell::RefCell<
        std::collections::HashMap<u32, crate::eval::machine::suspension::SuspendedExecution>,
    >,
>;

#[derive(Default)]
pub(super) struct ProgramRestoreCaches {
    // Consuming restore retains the source owner with each cached node so its
    // address cannot be recycled while this restore operation is still active.
    // Only completed nodes are cached; no cache survives into another restore.
    pub(super) continuations: std::collections::HashMap<
        std::ptr::NonNull<ContinuationSnapshot>,
        (ContinuationSnapshotLink, ContinuationLink),
    >,
    pub(super) call_nodes: std::collections::HashMap<
        *const CallTargetSnapshot,
        (CallTargetSnapshotLink, CallTargetLink),
    >,
    pub(super) call_tables: std::collections::HashMap<
        *const Vec<CallTargetSnapshot>,
        (CallTargetSnapshotChildren, CallTargetChildren),
    >,
}

impl RestoreContext {
    pub(crate) fn for_task(
        program: crate::value::CheckedExecutionProgram,
        current: &crate::api::HostExecutionContext,
        locked_model: Option<etas_host::ModelName>,
        revisions: Option<std::sync::Arc<crate::api::code::PreparedRevisionSet>>,
        ordering: Option<super::ordering::OrderedRestoreChecks>,
        frames: SharedFrameRestore,
    ) -> Self {
        Self {
            current_host: Some(current.clone()),
            locked_model,
            revisions,
            ordering,
            task_handles: true,
            shared_bindings: Some(frames.0.bindings.clone()),
            shared_frames: Some(frames),
            ..Self::for_program(program.checked.clone(), None)
        }
        .with_execution_program(program)
    }

    pub(in crate::eval::machine) fn share_frames(&mut self, frames: SharedFrameRestore) {
        self.shared_bindings = Some(frames.0.bindings.clone());
        self.shared_frames = Some(frames);
    }

    pub(super) fn related_program(
        &mut self,
        program: crate::value::CheckedExecutionProgram,
    ) -> Self {
        let shared_bindings = self
            .shared_bindings
            .get_or_insert_with(Default::default)
            .clone();
        Self {
            shared_bindings: Some(shared_bindings),
            task_handles: self.task_handles,
            shared_frames: self.shared_frames.clone(),
            current_host: self.current_host.clone(),
            locked_model: self.locked_model.clone(),
            suspensions: self.suspensions.clone(),
            ordering: self.ordering.clone(),
            residual: self.residual.clone(),
            ..Self::for_program(program.checked.clone(), self.revisions.clone())
        }
        .with_execution_program(program)
    }

    fn with_execution_program(mut self, program: crate::value::CheckedExecutionProgram) -> Self {
        self.execution_program = Some(program);
        self
    }

    pub(crate) fn for_execution(
        program: crate::value::CheckedExecutionProgram,
        revisions: Option<std::sync::Arc<crate::api::code::PreparedRevisionSet>>,
        ordering: super::ordering::OrderedRestoreChecks,
    ) -> Self {
        Self {
            revision_program: Some(program.checked.clone()),
            execution_program: Some(program),
            revisions,
            ordering: Some(ordering),
            ..Default::default()
        }
    }
    pub(super) fn restore_ordered_map(
        &self,
        entries: Vec<(crate::value::InterpValue, crate::value::InterpValue)>,
        comparator: Option<crate::control::CallTarget>,
    ) -> Result<crate::value::OrderedMapValue, String> {
        use crate::value::{OrderedMapValue, ordered::OrderedTree};
        if comparator.is_none() {
            return OrderedMapValue::try_from_entries(entries);
        }
        let ordering = self
            .ordering
            .as_ref()
            .ok_or("key comparison restoration requires a checked run-owned restore context")?;
        let program = self
            .execution_program
            .clone()
            .ok_or("key comparison restoration has no checked execution owner")?;
        let value =
            OrderedMapValue::from_tree(OrderedTree::from_pending_entries(entries)?, comparator);
        ordering.register(
            program,
            super::ordering::RestoredOrderedValue::Map(value.clone()),
        )?;
        Ok(value)
    }
    pub(super) fn restore_ordered_set(
        &self,
        keys: Vec<crate::value::InterpValue>,
        comparator: Option<crate::control::CallTarget>,
    ) -> Result<crate::value::OrderedSetValue, String> {
        use crate::value::{InterpValue, OrderedSetValue, ordered::OrderedTree};
        if comparator.is_none() {
            return OrderedSetValue::try_from_values(keys);
        }
        let ordering = self
            .ordering
            .as_ref()
            .ok_or("key comparison restoration requires a checked run-owned restore context")?;
        let program = self
            .execution_program
            .clone()
            .ok_or("key comparison restoration has no checked execution owner")?;
        let entries = keys
            .into_iter()
            .map(|key| (key, InterpValue::Unit))
            .collect();
        let value =
            OrderedSetValue::from_tree(OrderedTree::from_pending_entries(entries)?, comparator);
        ordering.register(
            program,
            super::ordering::RestoredOrderedValue::Set(value.clone()),
        )?;
        Ok(value)
    }
    pub(super) fn residual_scope(
        &self,
        id: u32,
    ) -> Result<crate::control::residual::SharedResidualScope, String> {
        self.residual
            .as_ref()
            .ok_or("residual scope reference has no restored residual state")?
            .scopes
            .get(id as usize)
            .cloned()
            .ok_or_else(|| "residual scope reference was not restored".into())
    }

    pub(super) fn residual_attempt(
        &self,
        id: u32,
    ) -> Result<crate::control::residual::ResidualAttemptTag, String> {
        self.residual
            .as_ref()
            .ok_or("residual attempt reference has no restored residual state")?
            .attempts
            .get(id as usize)
            .cloned()
            .ok_or_else(|| "residual attempt reference was not restored".into())
    }

    pub(super) fn suspension(
        &self,
        id: u32,
    ) -> Result<crate::eval::machine::suspension::ProgramContinuation, String> {
        match self.execution_suspension(id)? {
            crate::eval::machine::suspension::SuspendedExecution::Program(value) => Ok(value),
            _ => Err("program continuation refers to a task suspension".into()),
        }
    }
    pub(super) fn task_suspension(
        &self,
        id: u32,
    ) -> Result<crate::eval::machine::TaskHandlerContinuation, String> {
        match self.execution_suspension(id)? {
            crate::eval::machine::suspension::SuspendedExecution::Task(value) => Ok(value),
            _ => Err("task continuation refers to a program suspension".into()),
        }
    }
    fn execution_suspension(
        &self,
        id: u32,
    ) -> Result<crate::eval::machine::suspension::SuspendedExecution, String> {
        self.suspensions
            .as_ref()
            .ok_or("suspended continuation has no checked restore graph")?
            .try_borrow()
            .map_err(|_| "suspended restore graph is already borrowed")?
            .get(&id)
            .cloned()
            .ok_or_else(|| "suspended continuation dependency has not been restored".into())
    }
    pub(super) fn program_key(&self) -> usize {
        self.revision_program
            .as_ref()
            .map_or(0, |program| std::sync::Arc::as_ptr(program) as usize)
    }
    pub(super) fn select_program(&mut self, program: etas_frontend::CheckedProgram) {
        let old = self.program_key();
        let next = std::sync::Arc::as_ptr(&program) as usize;
        if old != next {
            let restored = self.parked_caches.remove(&next).unwrap_or_default();
            let parked = std::mem::replace(&mut self.caches, restored);
            if !parked.continuations.is_empty()
                || !parked.call_nodes.is_empty()
                || !parked.call_tables.is_empty()
            {
                self.parked_caches.insert(old, parked);
            }
        }
        self.revision_program = Some(program);
    }
    pub(crate) fn restore_call_target(
        &mut self,
        target: CallTargetSnapshot,
    ) -> Result<crate::control::CallTarget, String> {
        super::call_target::restore_call_target(target, self)
    }
    pub(crate) fn for_program(
        program: etas_frontend::CheckedProgram,
        revisions: Option<std::sync::Arc<crate::api::code::PreparedRevisionSet>>,
    ) -> Self {
        Self {
            revision_program: Some(program),
            revisions,
            ..Default::default()
        }
    }

    pub(super) fn agent_reference(
        &self,
        reference: &crate::orchestration::CheckpointAgentReference,
    ) -> Result<crate::value::AgentRevisionValue, String> {
        let program = self
            .revision_program
            .as_ref()
            .ok_or("checkpoint agent reference has no checked caller program")?;
        self.revisions
            .as_ref()
            .ok_or("checkpoint agent reference requires freshly prepared revisions")?
            .restore(reference, program)
    }

    pub(in crate::eval::machine) fn record_context(
        &mut self,
        owner: crate::driver::scheduler::TaskIdentity,
        source: crate::driver::scheduler::TaskIdentity,
        order: u64,
        guards: &[(
            u64,
            crate::driver::scheduler::TaskIdentity,
            crate::driver::scheduler::TaskScopeId,
        )],
    ) -> Result<crate::control::RecordContextLease, String> {
        let guards = guards
            .iter()
            .map(|(id, task, owner)| {
                self.record_construction(*id, *task, *owner)
                    .map(|guard| std::rc::Rc::downgrade(&guard))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let lease = crate::control::RecordContextLease::restore(owner, source, order, guards)?;
        if let Some(shared) = &self.shared_frames {
            shared
                .0
                .record_contexts
                .borrow_mut()
                .push(std::rc::Rc::downgrade(&lease.0));
        } else {
            self.shared_bindings
                .get_or_insert_with(Default::default)
                .borrow_mut()
                .record_contexts
                .push(std::rc::Rc::downgrade(&lease.0));
        }
        Ok(lease)
    }
    pub(super) fn record_construction(
        &mut self,
        id: u64,
        task: crate::driver::scheduler::TaskIdentity,
        owner: crate::driver::scheduler::TaskScopeId,
    ) -> Result<std::rc::Rc<crate::control::RecordConstruction>, String> {
        fn restore(
            records: &mut std::collections::HashMap<
                u64,
                std::rc::Rc<crate::control::RecordConstruction>,
            >,
            id: u64,
            task: crate::driver::scheduler::TaskIdentity,
            owner: crate::driver::scheduler::TaskScopeId,
        ) -> Result<std::rc::Rc<crate::control::RecordConstruction>, String> {
            if let Some(guard) = records.get(&id) {
                if guard.task != task || guard.owner != owner {
                    return Err("conflicting record construction identity".into());
                }
                return Ok(guard.clone());
            }
            let guard = crate::control::RecordConstruction::new(task, owner);
            records.insert(id, guard.clone());
            Ok(guard)
        }
        if let Some(shared) = &self.shared_frames {
            restore(&mut shared.0.records.borrow_mut(), id, task, owner)
        } else {
            let shared = self.shared_bindings.get_or_insert_with(Default::default);
            restore(&mut shared.borrow_mut().records, id, task, owner)
        }
    }

    pub(super) fn scope_exit_guard(
        &mut self,
        block: etas_hir::HirBlockId,
        frame: &Frame,
        keep: std::rc::Rc<std::collections::HashSet<etas_hir::SymbolId>>,
    ) -> Result<std::rc::Rc<ScopeExitGuard>, String> {
        fn restore(
            scopes: &mut RestoredScopeGuards,
            block: etas_hir::HirBlockId,
            frame: &Frame,
            keep: std::rc::Rc<std::collections::HashSet<etas_hir::SymbolId>>,
        ) -> Result<std::rc::Rc<ScopeExitGuard>, String> {
            let key = (frame.snapshot_id(), block);
            if let Some(guard) = scopes.get(&key).and_then(std::rc::Weak::upgrade) {
                if !guard.matches(frame, &keep) {
                    return Err("conflicting definitions for lexical scope identity".into());
                }
                return Ok(guard);
            }
            let guard = ScopeExitGuard::new(frame.clone(), keep);
            scopes.insert(key, std::rc::Rc::downgrade(&guard));
            Ok(guard)
        }
        if let Some(shared) = &self.shared_frames {
            restore(&mut shared.0.scopes.borrow_mut(), block, frame, keep)
        } else {
            let shared = self.shared_bindings.get_or_insert_with(Default::default);
            restore(&mut shared.borrow_mut().scopes, block, frame, keep)
        }
    }

    pub(super) fn frame(&mut self, snapshot: LocalsSnapshot) -> Result<Frame, String> {
        if let Some(restored) = self.cached_frame(&snapshot)? {
            return Ok(restored);
        }
        // An empty root has no dependency graph or shared cells to order.
        if snapshot.parent.is_none()
            && snapshot.locals.is_empty()
            && snapshot.shared_bindings.is_empty()
        {
            let frame = self.allocate_frame(&snapshot)?;
            self.frames.insert(snapshot.id, (snapshot.clone(), frame));
            self.restore_frame_metadata(&snapshot)?;
            return self
                .cached_frame(&snapshot)
                .map(|frame| frame.expect("restored empty root frame"));
        }
        let root = snapshot.id;
        let mut pending = vec![(snapshot, false)];
        let mut ready = Vec::new();
        while let Some((snapshot, complete)) = pending.pop() {
            if complete {
                ready.push(snapshot);
            } else if self.cached_frame(&snapshot)?.is_none() {
                let frame = self.allocate_frame(&snapshot)?;
                self.frames
                    .insert(snapshot.id, (snapshot.clone(), frame.clone()));
                if let Some(shared) = &self.shared_frames {
                    shared
                        .0
                        .frames
                        .borrow_mut()
                        .insert(snapshot.id, (snapshot.clone(), frame));
                }
                let mut children = Vec::new();
                if let Some(parent) = &snapshot.parent {
                    children.push(((**parent).clone(), false));
                }
                for (_, value) in snapshot.locals.iter() {
                    super::frame_dependencies::snapshot_frames(value, &mut children);
                }
                pending.push((snapshot, true));
                pending.extend(children.into_iter().rev());
            }
        }
        let new_frames = ready
            .iter()
            .map(|snapshot| snapshot.id)
            .collect::<std::collections::HashSet<_>>();
        let mut metadata_done = std::collections::HashSet::new();
        for snapshot in &ready {
            let mut pending = vec![(snapshot.clone(), false)];
            let mut active = std::collections::HashSet::new();
            while let Some((snapshot, complete)) = pending.pop() {
                if metadata_done.contains(&snapshot.id) {
                    continue;
                }
                if complete {
                    self.restore_frame_metadata(&snapshot)?;
                    metadata_done.insert(snapshot.id);
                    active.remove(&snapshot.id);
                } else {
                    if !active.insert(snapshot.id) {
                        return Err("cyclic lexical frame parents".into());
                    }
                    let parent = snapshot.parent.as_ref().map(|parent| (**parent).clone());
                    pending.push((snapshot, true));
                    if let Some(parent) = parent {
                        if new_frames.contains(&parent.id) {
                            let definition = self.frames[&parent.id].0.clone();
                            pending.push((definition, false));
                        } else if self.cached_frame(&parent)?.is_none() {
                            return Err("lexical parent has no restored frame definition".into());
                        }
                    }
                }
            }
        }
        for snapshot in &ready {
            self.restore_ready_frame(snapshot.clone())?;
        }
        if ready
            .iter()
            .any(|snapshot| self.frames[&snapshot.id].1.may_retain_scoped_bindings())
        {
            crate::value::graph::refresh_scoped_captures(
                ready
                    .iter()
                    .map(|snapshot| self.frames[&snapshot.id].1.clone())
                    .collect(),
            );
        }
        self.frames
            .get(&root)
            .map(|(_, frame)| frame.clone())
            .ok_or_else(|| "restored frame dependency graph did not produce its root".into())
    }

    fn cached_frame(&self, snapshot: &LocalsSnapshot) -> Result<Option<Frame>, String> {
        if snapshot.id == 0 {
            return Err("snapshot frame identity must be nonzero".into());
        }
        if snapshot.reference {
            snapshot.validate_reference()?;
        }
        let checked = |definition: &LocalsSnapshot, frame: &Frame| {
            if !snapshot.reference && definition != snapshot {
                return Err("conflicting definitions for snapshot frame identity".into());
            }
            Ok(Some(frame.clone()))
        };
        if let Some((definition, frame)) = self.frames.get(&snapshot.id) {
            return checked(definition, frame);
        }
        if let Some(shared) = &self.shared_frames
            && let Some((definition, frame)) = shared.0.frames.borrow().get(&snapshot.id)
        {
            return checked(definition, frame);
        }
        if snapshot.reference {
            return Err("captured frame reference has no declaring definition".into());
        }
        Ok(None)
    }

    fn allocate_frame(&mut self, snapshot: &LocalsSnapshot) -> Result<Frame, String> {
        let mut frame = Frame::from_snapshot_with_generic_bindings(
            snapshot
                .locals
                .iter()
                .map(|(symbol, _)| (*symbol, crate::value::InterpValue::Unit))
                .collect(),
            crate::control::GenericBindings {
                types: snapshot.type_bindings.iter().cloned().collect(),
                parameters: snapshot.type_parameter_bindings.iter().copied().collect(),
                rows: snapshot.effect_row_bindings.iter().cloned().collect(),
            },
        )?;
        if !snapshot.shared_bindings.is_empty() {
            let mut shared = self
                .shared_bindings
                .get_or_insert_with(Default::default)
                .borrow_mut();
            let id = *shared
                .frames
                .entry(snapshot.id)
                .or_insert(frame.snapshot_id());
            frame.set_snapshot_id(id)?;
        }
        for binding in &snapshot.shared_bindings {
            let value = snapshot
                .locals
                .iter()
                .find(|(symbol, _)| *symbol == binding.symbol)
                .map(|(_, value)| value)
                .ok_or("captured binding metadata has no local value")?;
            let mut shared = self
                .shared_bindings
                .as_ref()
                .expect("mutable binding restore graph")
                .borrow_mut();
            let owner = *shared
                .frames
                .entry(binding.owner)
                .or_insert_with(Frame::fresh_snapshot_id);
            let restored = match shared.bindings.entry(binding.id) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    let (owner, definition, cell) = entry.get();
                    if *owner != binding.owner || definition != value {
                        return Err("conflicting definitions for captured binding identity".into());
                    }
                    cell.clone()
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let cell =
                        crate::control::SharedBinding::new(owner, crate::value::InterpValue::Unit);
                    entry.insert((binding.owner, value.clone(), cell.clone()));
                    cell
                }
            };
            frame.install_shared_binding(binding.symbol, restored);
        }
        Ok(frame)
    }

    fn restore_ready_frame(&mut self, snapshot: LocalsSnapshot) -> Result<(), String> {
        let mut frame = self
            .cached_frame(&snapshot)?
            .expect("allocated restore frame");
        for (symbol, value) in snapshot.locals.iter() {
            let value = value.clone().restore_with(self)?;
            if crate::value::graph::has_scoped_bindings(crate::value::graph::Node::Value(&value)) {
                frame.mark_scoped_value(*symbol);
            }
            frame.insert(*symbol, value);
        }
        Ok(())
    }

    fn restore_frame_metadata(&mut self, snapshot: &LocalsSnapshot) -> Result<(), String> {
        let mut frame = self
            .cached_frame(snapshot)?
            .expect("allocated restore frame");
        if let Some(parent) = &snapshot.parent {
            frame.restore_lexical_parent(
                self.cached_frame(parent)?
                    .expect("lexical parent restored before child"),
            );
        }
        for saved in &snapshot.handler_activations {
            let revisions = self
                .revisions
                .as_ref()
                .ok_or("Handler frame requires freshly prepared code")?;
            let checked = self
                .revision_program
                .as_ref()
                .ok_or("Handler frame has no checked owner")?;
            let dispatch = match &self.execution_program {
                Some(execution) if std::sync::Arc::ptr_eq(&execution.checked, checked) => {
                    &execution.plan.dispatch
                }
                _ => revisions.program_dispatch(checked)?,
            };
            frame.bind_handler_activation(saved.restore(
                checked,
                dispatch,
                revisions,
                frame.generic_bindings(),
            )?);
        }
        if let Some(invocation) = snapshot.residual_invocation {
            frame.bind_residual_invocation(invocation)?;
        }
        if let Some(shared) = &self.shared_frames {
            shared
                .0
                .frames
                .borrow_mut()
                .insert(snapshot.id, (snapshot.clone(), frame.clone()));
        }
        self.frames.insert(snapshot.id, (snapshot.clone(), frame));
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn capture_frame(frame: &Frame) -> Result<LocalsSnapshot, String> {
    super::capture_context::CaptureContext::default().frame(frame)
}

pub(super) fn restore_frame(
    snapshot: LocalsSnapshot,
    context: &mut RestoreContext,
) -> Result<Frame, String> {
    context.frame(snapshot)
}

#[cfg(test)]
mod tests {
    use etas_hir::SymbolId;

    use super::*;
    use crate::value::{ArrayValue, InterpValue};

    #[test]
    fn installed_scope_slots_are_shared_reused_and_captured_without_identity_conflicts() {
        use crate::{plan::SlotLayoutTable, testing::allocation::measure};
        use std::sync::Arc;
        for count in [1000, 2000, 4000] {
            let mut frame = Frame::new(Arc::new(SlotLayoutTable::from_symbols(vec![SymbolId(0)])));
            frame.insert(SymbolId(0), InterpValue::i32(42));
            let keep = frame.snapshot_symbols();
            let alias = frame.clone();
            let layout = SlotLayoutTable::from_symbols((1..=count).map(SymbolId).collect());
            let (_, cost) = measure(|| frame.install_scope_layout(&layout));
            eprintln!("install {count} handler slots: {cost:?}");
            assert!(cost.count <= 2, "{cost:?}");
            let (_, repeat) = measure(|| frame.install_scope_layout(&layout));
            assert_eq!(repeat.count, 0, "{repeat:?}");
            frame.insert(
                SymbolId(count),
                InterpValue::Array(vec![InterpValue::i32(1)].into()),
            );
            assert_eq!(alias.get(SymbolId(count)), frame.get(SymbolId(count)));
            let saved = capture_frame(&frame).unwrap();
            assert_eq!(saved, capture_frame(&alias).unwrap());
            let mut context = RestoreContext::default();
            let mut restored = restore_frame(saved.clone(), &mut context).unwrap();
            let restored_alias =
                restore_frame(capture_frame(&alias).unwrap(), &mut context).unwrap();
            restored.install_scope_layout(&layout);
            assert!(restored.set(SymbolId(count), InterpValue::i32(99)));
            assert_eq!(
                restored_alias.get(SymbolId(count)),
                Some(InterpValue::i32(99))
            );
            frame.cleanup_to(&keep);
            assert_eq!(alias.get(SymbolId(count)), None);
            assert_eq!(alias.get(SymbolId(0)), Some(InterpValue::i32(42)));
            let old = restore_frame(saved, &mut RestoreContext::default()).unwrap();
            assert_eq!(
                old.get(SymbolId(count)),
                Some(InterpValue::Array(vec![InterpValue::i32(1)].into()))
            );
        }
    }

    #[test]
    fn capturing_frame_shares_strings_and_only_allocates_the_local_table() {
        for count in [1000, 2000, 4000] {
            let frame = Frame::from_snapshot(
                (0..count)
                    .map(|i| (SymbolId(i), InterpValue::String("x".repeat(128).into())))
                    .collect(),
            )
            .unwrap();
            let (snapshot, allocations) =
                crate::testing::allocation::measure(|| capture_frame(&frame).unwrap());
            assert_eq!(
                allocations.count, 2,
                "only local slots and immutable backing header"
            );
            assert_eq!(snapshot.locals.len(), count as usize);
            assert_eq!(snapshot.locals[0].0, SymbolId(0));
        }
    }

    #[test]
    fn captured_frame_definition_clone_and_shared_comparison_do_not_copy_payloads() {
        for count in [1000, 2000, 4000] {
            let frame = Frame::from_snapshot(
                (0..count)
                    .map(|i| (SymbolId(i), InterpValue::Bytes(vec![7; 1024].into())))
                    .collect(),
            )
            .unwrap();
            let snapshot = capture_frame(&frame).unwrap();
            let (alias, cost) = crate::testing::allocation::measure(|| snapshot.clone());
            assert_eq!(cost.count, 0, "n={count}: {cost:?}");
            assert_eq!(cost.bytes, 0);
            assert!(std::rc::Rc::ptr_eq(&alias.locals, &snapshot.locals));
            let (equal, cost) = crate::testing::allocation::measure(|| alias == snapshot);
            assert!(equal);
            assert_eq!(cost.count, 0);
            // Malformed independent definitions must still be compared by value.
            let mut changed = alias.clone();
            std::rc::Rc::make_mut(&mut changed.locals)[0].1 =
                crate::orchestration::ValueSnapshot::Unit;
            assert_ne!(changed, snapshot);
            assert_eq!(alias, snapshot);
        }
    }

    #[test]
    fn cloned_checkpoint_definitions_remain_independent_of_restored_frame_mutations() {
        let symbol = SymbolId(1);
        let frame = Frame::from_snapshot(vec![(
            symbol,
            InterpValue::Array(ArrayValue::new(vec![InterpValue::Record(
                crate::value::RecordValue::new(vec![(
                    "bytes".into(),
                    InterpValue::Bytes(vec![7; 4096].into()),
                )]),
            )])),
        )])
        .unwrap();
        let snapshot = capture_frame(&frame).unwrap();
        let retained = snapshot.clone();
        let mut context = RestoreContext::default();
        let mut restored = restore_frame(snapshot, &mut context).unwrap();
        restored
            .with_local_mut(symbol, |value| {
                let InterpValue::Array(values) = value else {
                    panic!("array")
                };
                let values = values.borrow_mut();
                let InterpValue::Record(fields) = &mut values[0] else {
                    panic!("record")
                };
                *fields.field_mut("bytes").unwrap() = InterpValue::Bytes(vec![9; 4096].into());
            })
            .unwrap();
        assert_eq!(retained, capture_frame(&frame).unwrap());
        let independent = restore_frame(retained, &mut RestoreContext::default()).unwrap();
        assert_eq!(independent.get(symbol), frame.get(symbol));
        assert_ne!(independent.get(symbol), restored.get(symbol));
    }

    #[test]
    fn restoration_preserves_shared_frames_but_not_distinct_equal_frames() {
        let symbol = SymbolId(7);
        let frame = Frame::from_snapshot(vec![(symbol, InterpValue::i32(1))]).unwrap();
        let distinct = Frame::from_snapshot(vec![(symbol, InterpValue::i32(1))]).unwrap();
        let mut context = RestoreContext::default();
        let snapshot = capture_frame(&frame).unwrap();
        let mut first = restore_frame(snapshot.clone(), &mut context).unwrap();
        let shared = restore_frame(snapshot, &mut context).unwrap();
        let distinct = restore_frame(capture_frame(&distinct).unwrap(), &mut context).unwrap();
        assert!(first.set(symbol, InterpValue::i32(2)));
        assert_eq!(shared.get(symbol), Some(InterpValue::i32(2)));
        assert_eq!(distinct.get(symbol), Some(InterpValue::i32(1)));
        assert_ne!(first.snapshot_id(), frame.snapshot_id());
    }

    #[test]
    fn restoration_rejects_inconsistent_frame_identity_definitions() {
        let symbol = SymbolId(7);
        let frame = Frame::from_snapshot(vec![(symbol, InterpValue::i32(1))]).unwrap();
        let snapshot = capture_frame(&frame).unwrap();
        let mut context = RestoreContext::default();
        restore_frame(snapshot.clone(), &mut context).unwrap();
        let mut bad = snapshot;
        std::rc::Rc::make_mut(&mut bad.locals)[0].1 =
            crate::orchestration::ValueSnapshot::capture(&InterpValue::i32(2)).unwrap();
        assert!(
            restore_frame(bad.clone(), &mut context)
                .unwrap_err()
                .contains("conflicting definitions")
        );
        bad.id = 0;
        assert!(
            restore_frame(bad, &mut context)
                .unwrap_err()
                .contains("nonzero")
        );
    }

    #[test]
    fn typed_frame_snapshot_is_detached_from_mutable_runtime_values() {
        let symbol = SymbolId(7);
        let mut frame = Frame::from_snapshot(vec![(
            symbol,
            InterpValue::Array(ArrayValue::new(vec![InterpValue::i32(1)])),
        )])
        .expect("test frame should build");
        let snapshot = capture_frame(&frame).expect("frame should snapshot");

        frame
            .with_local_mut(symbol, |value| {
                let InterpValue::Array(array) = value else {
                    panic!("runtime value should remain an array");
                };
                array.borrow_mut().push(InterpValue::i32(2));
                assert_eq!(array.borrow().len(), 2);
            })
            .expect("existing runtime slot");

        let restored = restore_frame(snapshot, &mut RestoreContext::default())
            .expect("snapshot should restore");
        let InterpValue::Array(array) = restored.get(symbol).expect("snapshot value should exist")
        else {
            panic!("snapshot value should remain an array");
        };
        assert_eq!(array.snapshot(), vec![InterpValue::i32(1)]);
    }
}
