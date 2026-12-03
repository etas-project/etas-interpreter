//! Queue operations live in std.task.channel. The scheduler owns atomic state
//! replacement and the transition between observing a revision and parking.
use super::*;
use crate::value::InterpValue;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ChannelInfo {
    pub(crate) owner: TaskScopeId,
    pub(crate) capacity: usize,
    pub(crate) length: usize,
    pub(crate) version: u64,
    pub(crate) closed: bool,
    pub(crate) reader: Option<TaskId>,
    pub(crate) writers: VecDeque<TaskId>,
}

#[derive(Clone, Debug)]
pub(crate) struct SavedChannel {
    pub(crate) info: ChannelInfo,
    pub(crate) program: crate::orchestration::ExecutionProgramSnapshot,
    pub(crate) ty: etas_types::TypeId,
    pub(crate) value: crate::orchestration::ValueSnapshot,
}

pub(crate) struct ChannelCell {
    pub(crate) program: crate::value::CheckedExecutionProgram,
    pub(crate) ty: etas_types::TypeId,
    pub(crate) info: ChannelInfo,
    pub(crate) value: InterpValue,
}

#[derive(Default)]
pub(crate) struct Channels {
    pub(crate) next: u64,
    pub(crate) by_scope: BTreeMap<TaskScopeId, Vec<u64>>,
    pub(crate) cells: BTreeMap<u64, ChannelCell>,
    // Includes a woken task until it commits, closes or is cancelled.
    pub(crate) registrations: std::collections::BTreeSet<(TaskId, u64, bool)>,
}

impl TaskScheduler {
    pub(crate) fn install_channel_input(
        &mut self,
        handle: TaskHandle,
        signal: crate::control::ControlSignal,
    ) {
        self.tasks
            .get_mut(&handle.task)
            .expect("parked channel waiter")
            .machine
            .resume(signal);
    }

    pub(crate) fn channel_valid(&self, scope: TaskScopeId, owner: TaskScopeId) -> bool {
        self.groups.contains_key(&owner) && self.is_descendant_of(scope, owner)
    }

    pub(crate) fn create_channel(
        &mut self,
        owner: TaskScopeId,
        capacity: usize,
        value: InterpValue,
        program: crate::value::CheckedExecutionProgram,
        ty: etas_types::TypeId,
    ) -> u64 {
        let id = self.channels.next;
        self.channels.next = id.checked_add(1).expect("channel id exhausted");
        self.channels.by_scope.entry(owner).or_default().push(id);
        self.channels.cells.insert(
            id,
            ChannelCell {
                value,
                program,
                ty,
                info: ChannelInfo {
                    owner,
                    capacity,
                    length: 0,
                    version: 0,
                    closed: false,
                    reader: None,
                    writers: Default::default(),
                },
            },
        );
        id
    }

    fn wake_channel(&mut self, id: u64) {
        let cell = &mut self.channels.cells.get_mut(&id).expect("live channel").info;
        let mut wake = Vec::new();
        if (cell.length > 0 || cell.closed)
            && let Some(reader) = cell.reader
        {
            wake.push(reader);
        }
        let count = if cell.closed {
            cell.writers.len()
        } else {
            cell.capacity - cell.length
        };
        wake.extend(cell.writers.drain(..count.min(cell.writers.len())));
        for task in wake {
            if let Some(entry) = self.tasks.get_mut(&task)
                && matches!(entry.state, TaskState::Waiting(TaskWait::Channel(channel, _)) if channel == id)
            {
                entry.state = TaskState::Ready;
                self.enqueue(task);
            }
        }
    }

    // Relaying a lexical Handler may temporarily run the owner of a parked
    // receive. Its receive reservation survives until it retries or exits.
    pub(super) fn detach_channel_wait(&mut self, id: u64, task: TaskId, reader: bool) {
        if !reader && let Some(cell) = self.channels.cells.get_mut(&id) {
            cell.info.writers.retain(|waiter| *waiter != task);
        }
    }

    pub(super) fn unregister_task_channels(&mut self, task: TaskId) {
        while let Some(&(_, id, reader)) = self
            .channels
            .registrations
            .range((task, 0, false)..=(task, u64::MAX, true))
            .next()
        {
            self.unregister_channel(task, id, reader);
        }
    }

    pub(crate) fn unregister_channel(&mut self, task: TaskId, id: u64, reader: bool) {
        if self.channels.registrations.remove(&(task, id, reader))
            && let Some(cell) = self.channels.cells.get_mut(&id)
        {
            if reader {
                cell.info.reader = None;
            } else {
                cell.info.writers.retain(|w| *w != task);
            }
            self.wake_channel(id);
        }
    }

    pub(crate) fn commit_channel(
        &mut self,
        task: TaskId,
        id: u64,
        version: u64,
        value: InterpValue,
        length: usize,
        closed: bool,
        receive: bool,
    ) -> bool {
        let cell = self.channels.cells.get_mut(&id).expect("checked channel");
        if cell.info.version != version || (receive && cell.info.reader.is_some_and(|r| r != task))
        {
            return false;
        }
        cell.info.version = version.checked_add(1).expect("channel version exhausted");
        cell.info.length = length;
        cell.info.closed = closed;
        cell.value = value;
        if self.channels.registrations.remove(&(task, id, receive)) && receive {
            cell.info.reader = None;
        }
        self.wake_channel(id);
        true
    }

    /// Returns (result, parked). The same scheduler turn both checks the
    /// observed version and registers the waiter.
    pub(crate) fn wait_channel(
        &mut self,
        handle: TaskHandle,
        id: u64,
        version: u64,
        reader: bool,
    ) -> Result<(bool, bool), SchedulerError> {
        let task = self.resolve_id(handle)?;
        let owner = self
            .channels
            .cells
            .get(&id)
            .ok_or(SchedulerError::WrongOwner)?
            .info
            .owner;
        if !self.channel_valid(handle.owner, owner) {
            return Err(SchedulerError::WrongOwner);
        }
        let cell = &mut self
            .channels
            .cells
            .get_mut(&id)
            .expect("validated channel")
            .info;
        if reader && cell.reader.is_some_and(|r| r != task) {
            return Ok((false, false));
        }
        if cell.version != version || cell.closed {
            return Ok((true, false));
        }
        if reader {
            cell.reader = Some(task);
        } else {
            cell.writers.push_back(task);
        }
        self.channels.registrations.insert((task, id, reader));
        let entry = self.tasks.get_mut(&task).expect("running waiter");
        entry.state = TaskState::Waiting(TaskWait::Channel(id, reader));
        if std::mem::take(&mut entry.active_slot) {
            self.change_active(handle.owner, false);
        }
        Ok((true, true))
    }
}
