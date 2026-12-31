use std::{collections::HashSet, error::Error, fmt};

use serde::{Deserialize, Serialize};

pub const INTERRUPTED_NOTE: &str = "Interrupted when Seigyo exited.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(pub u64);

impl TaskId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for TaskId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
}

impl TaskSpec {
    pub fn new(
        title: impl Into<String>,
        goal: impl Into<String>,
        acceptance_criteria: Vec<String>,
    ) -> Self {
        Self {
            title: title.into(),
            goal: goal.into(),
            acceptance_criteria,
        }
    }

    pub fn format_request(&self) -> String {
        format_request(&self.goal, &self.acceptance_criteria)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskStatus {
    Queued,
    Running,
    Passed,
    NeedsAttention,
    Skipped,
}

impl TaskStatus {
    pub const fn is_editable(self) -> bool {
        matches!(self, Self::Queued | Self::NeedsAttention)
    }

    pub const fn is_completed(self) -> bool {
        matches!(self, Self::Passed | Self::Skipped)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueueMode {
    Auto,
    #[default]
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueuedTask {
    pub id: TaskId,
    pub title: String,
    pub goal: String,
    pub acceptance_criteria: Vec<String>,
    pub coder_profile: String,
    pub reviewer_profile: String,
    pub status: TaskStatus,
    pub note: Option<String>,
}

impl QueuedTask {
    pub fn spec(&self) -> TaskSpec {
        TaskSpec {
            title: self.title.clone(),
            goal: self.goal.clone(),
            acceptance_criteria: self.acceptance_criteria.clone(),
        }
    }

    pub fn format_request(&self) -> String {
        format_request(&self.goal, &self.acceptance_criteria)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueError {
    EmptyTitle,
    EmptyGoal,
    EmptyProfile,
    IdOverflow,
    TaskNotFound(TaskId),
    NoRunningTask,
    InvalidState {
        id: TaskId,
        status: TaskStatus,
        action: &'static str,
    },
    IndexOutOfBounds {
        index: usize,
        len: usize,
    },
    CannotMovePastRunning,
}

impl fmt::Display for QueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTitle => f.write_str("task title must not be empty"),
            Self::EmptyGoal => f.write_str("task goal must not be empty"),
            Self::EmptyProfile => f.write_str("task profile ID must not be empty"),
            Self::IdOverflow => f.write_str("task ID overflow"),
            Self::TaskNotFound(id) => write!(f, "task #{id} not found"),
            Self::NoRunningTask => f.write_str("no task is currently running"),
            Self::InvalidState { id, status, action } => {
                write!(f, "cannot {action} task #{id} in state {status:?}")
            }
            Self::IndexOutOfBounds { index, len } => {
                write!(f, "target index {index} out of bounds for {len} tasks")
            }
            Self::CannotMovePastRunning => f.write_str("cannot move a task past a running task"),
        }
    }
}

impl Error for QueueError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskQueue {
    mode: QueueMode,
    next_id: u64,
    tasks: Vec<QueuedTask>,
}

impl Default for TaskQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskQueue {
    pub fn new() -> Self {
        Self {
            mode: QueueMode::Paused,
            next_id: 1,
            tasks: Vec::new(),
        }
    }

    pub(crate) fn from_persisted(next_id: u64, tasks: Vec<QueuedTask>) -> Result<Self, String> {
        if next_id == 0 {
            return Err("next_id must be at least 1".to_owned());
        }
        let mut seen = HashSet::with_capacity(tasks.len());
        for task in &tasks {
            if task.id.get() == 0 {
                return Err("task id must be at least 1".to_owned());
            }
            if task.id.get() >= next_id {
                return Err(format!(
                    "next_id ({next_id}) must be greater than task id {}",
                    task.id
                ));
            }
            if !seen.insert(task.id) {
                return Err(format!("duplicate task id {}", task.id));
            }
            if task.title.trim().is_empty() {
                return Err(format!("task {} has an empty title", task.id));
            }
            if task.goal.trim().is_empty() {
                return Err(format!("task {} has an empty goal", task.id));
            }
            if task.coder_profile.trim().is_empty() || task.reviewer_profile.trim().is_empty() {
                return Err(format!("task {} has an empty profile ID", task.id));
            }
        }
        Ok(Self {
            mode: QueueMode::Paused,
            next_id,
            tasks,
        })
    }

    pub fn mode(&self) -> QueueMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: QueueMode) {
        self.mode = mode;
    }

    pub fn pause(&mut self) {
        self.mode = QueueMode::Paused;
    }

    pub fn resume(&mut self) {
        self.mode = QueueMode::Auto;
    }

    pub fn toggle_mode(&mut self) -> QueueMode {
        self.mode = match self.mode {
            QueueMode::Auto => QueueMode::Paused,
            QueueMode::Paused => QueueMode::Auto,
        };
        self.mode
    }

    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    pub fn tasks(&self) -> &[QueuedTask] {
        &self.tasks
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub fn get(&self, id: TaskId) -> Option<&QueuedTask> {
        self.tasks.iter().find(|task| task.id == id)
    }

    pub fn running(&self) -> Option<&QueuedTask> {
        self.tasks
            .iter()
            .find(|task| task.status == TaskStatus::Running)
    }

    pub fn next_queued(&self) -> Option<&QueuedTask> {
        self.tasks
            .iter()
            .find(|task| task.status == TaskStatus::Queued)
    }

    pub fn enqueue(
        &mut self,
        spec: TaskSpec,
        coder_profile: impl Into<String>,
        reviewer_profile: impl Into<String>,
    ) -> Result<&QueuedTask, QueueError> {
        validate_spec(&spec)?;
        let coder_profile = coder_profile.into();
        let reviewer_profile = reviewer_profile.into();
        validate_profiles(&coder_profile, &reviewer_profile)?;

        let id = TaskId::new(self.next_id);
        let next_id = self.next_id.checked_add(1).ok_or(QueueError::IdOverflow)?;
        self.next_id = next_id;
        self.tasks.push(QueuedTask {
            id,
            title: spec.title,
            goal: spec.goal,
            acceptance_criteria: spec.acceptance_criteria,
            coder_profile,
            reviewer_profile,
            status: TaskStatus::Queued,
            note: None,
        });
        Ok(self.tasks.last().expect("task was just pushed"))
    }

    pub fn dequeue_next(&mut self) -> Option<&QueuedTask> {
        if self.mode != QueueMode::Auto || self.running().is_some() {
            return None;
        }
        let index = self
            .tasks
            .iter()
            .position(|task| task.status == TaskStatus::Queued)?;
        let task = &mut self.tasks[index];
        task.status = TaskStatus::Running;
        task.note = None;
        Some(&self.tasks[index])
    }

    pub fn finish_running(
        &mut self,
        passed: bool,
        note: Option<String>,
    ) -> Result<&QueuedTask, QueueError> {
        let index = self
            .tasks
            .iter()
            .position(|task| task.status == TaskStatus::Running)
            .ok_or(QueueError::NoRunningTask)?;
        let task = &mut self.tasks[index];
        if passed {
            task.status = TaskStatus::Passed;
            task.note = None;
        } else {
            task.status = TaskStatus::NeedsAttention;
            task.note = clean_note(note);
            self.mode = QueueMode::Paused;
        }
        Ok(&self.tasks[index])
    }

    pub fn mark_passed(&mut self, id: TaskId) -> Result<&QueuedTask, QueueError> {
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if status != TaskStatus::NeedsAttention {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "mark passed",
            });
        }
        let task = &mut self.tasks[index];
        task.status = TaskStatus::Passed;
        task.note = None;
        Ok(&self.tasks[index])
    }

    pub fn mark_needs_attention(
        &mut self,
        id: TaskId,
        note: Option<String>,
    ) -> Result<&QueuedTask, QueueError> {
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if !matches!(status, TaskStatus::Queued | TaskStatus::Running) {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "mark needs attention",
            });
        }
        let task = &mut self.tasks[index];
        task.status = TaskStatus::NeedsAttention;
        task.note = clean_note(note);
        self.mode = QueueMode::Paused;
        Ok(&self.tasks[index])
    }

    pub fn start_manual_recovery(&mut self, id: TaskId) -> Result<&QueuedTask, QueueError> {
        if let Some(running) = self.running() {
            return Err(QueueError::InvalidState {
                id: running.id,
                status: TaskStatus::Running,
                action: "start manual recovery while another task is running",
            });
        }
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if !matches!(status, TaskStatus::NeedsAttention | TaskStatus::Passed) {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "start manual recovery for",
            });
        }
        self.mode = QueueMode::Paused;
        let task = &mut self.tasks[index];
        task.status = TaskStatus::Running;
        Ok(&self.tasks[index])
    }

    pub fn edit(&mut self, id: TaskId, spec: TaskSpec) -> Result<&QueuedTask, QueueError> {
        validate_spec(&spec)?;
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if !status.is_editable() {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "edit",
            });
        }
        let task = &mut self.tasks[index];
        task.title = spec.title;
        task.goal = spec.goal;
        task.acceptance_criteria = spec.acceptance_criteria;
        Ok(&self.tasks[index])
    }

    pub fn set_profiles(
        &mut self,
        id: TaskId,
        coder_profile: impl Into<String>,
        reviewer_profile: impl Into<String>,
    ) -> Result<&QueuedTask, QueueError> {
        let coder_profile = coder_profile.into();
        let reviewer_profile = reviewer_profile.into();
        validate_profiles(&coder_profile, &reviewer_profile)?;
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if !status.is_editable() {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "change profiles for",
            });
        }
        let task = &mut self.tasks[index];
        task.coder_profile = coder_profile;
        task.reviewer_profile = reviewer_profile;
        Ok(&self.tasks[index])
    }

    pub fn reorder(&mut self, id: TaskId, target_index: usize) -> Result<usize, QueueError> {
        let current_index = self.index_of(id)?;
        let status = self.tasks[current_index].status;
        if status != TaskStatus::Queued {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "reorder",
            });
        }
        if target_index >= self.tasks.len() {
            return Err(QueueError::IndexOutOfBounds {
                index: target_index,
                len: self.tasks.len(),
            });
        }
        if target_index == current_index {
            return Ok(current_index);
        }
        let crossed = if target_index < current_index {
            &self.tasks[target_index..current_index]
        } else {
            &self.tasks[current_index + 1..=target_index]
        };
        if crossed
            .iter()
            .any(|task| task.status == TaskStatus::Running)
        {
            return Err(QueueError::CannotMovePastRunning);
        }
        let task = self.tasks.remove(current_index);
        self.tasks.insert(target_index, task);
        Ok(target_index)
    }

    pub fn move_up(&mut self, id: TaskId) -> Result<bool, QueueError> {
        let current_index = self.index_of(id)?;
        let status = self.tasks[current_index].status;
        if status != TaskStatus::Queued {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "reorder",
            });
        }
        if current_index == 0 {
            return Ok(false);
        }
        self.reorder(id, current_index - 1)?;
        Ok(true)
    }

    pub fn move_down(&mut self, id: TaskId) -> Result<bool, QueueError> {
        let current_index = self.index_of(id)?;
        let status = self.tasks[current_index].status;
        if status != TaskStatus::Queued {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "reorder",
            });
        }
        if current_index + 1 >= self.tasks.len() {
            return Ok(false);
        }
        self.reorder(id, current_index + 1)?;
        Ok(true)
    }

    pub fn retry(&mut self, id: TaskId) -> Result<&QueuedTask, QueueError> {
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if status != TaskStatus::NeedsAttention {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "retry",
            });
        }
        let task = &mut self.tasks[index];
        task.status = TaskStatus::Queued;
        task.note = None;
        Ok(&self.tasks[index])
    }

    pub fn skip(&mut self, id: TaskId) -> Result<&QueuedTask, QueueError> {
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if !matches!(status, TaskStatus::Queued | TaskStatus::NeedsAttention) {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "skip",
            });
        }
        self.tasks[index].status = TaskStatus::Skipped;
        Ok(&self.tasks[index])
    }

    pub fn delete(&mut self, id: TaskId) -> Result<QueuedTask, QueueError> {
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if status == TaskStatus::Running {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "delete",
            });
        }
        Ok(self.tasks.remove(index))
    }

    pub fn clear_completed(&mut self) -> usize {
        let before = self.tasks.len();
        self.tasks.retain(|task| !task.status.is_completed());
        before - self.tasks.len()
    }

    pub fn recover_on_load(&mut self) -> usize {
        self.mode = QueueMode::Paused;
        let mut recovered = 0;
        for task in &mut self.tasks {
            if task.status == TaskStatus::Running {
                task.status = TaskStatus::NeedsAttention;
                task.note = Some(INTERRUPTED_NOTE.to_owned());
                recovered += 1;
            }
        }
        recovered
    }

    pub fn recover_running(
        &mut self,
        id: TaskId,
        note: Option<String>,
    ) -> Result<&QueuedTask, QueueError> {
        let index = self.index_of(id)?;
        let status = self.tasks[index].status;
        if status != TaskStatus::Running {
            return Err(QueueError::InvalidState {
                id,
                status,
                action: "recover",
            });
        }
        let task = &mut self.tasks[index];
        task.status = TaskStatus::NeedsAttention;
        task.note = Some(clean_note(note).unwrap_or_else(|| INTERRUPTED_NOTE.to_owned()));
        self.mode = QueueMode::Paused;
        Ok(&self.tasks[index])
    }

    fn index_of(&self, id: TaskId) -> Result<usize, QueueError> {
        self.tasks
            .iter()
            .position(|task| task.id == id)
            .ok_or(QueueError::TaskNotFound(id))
    }
}

fn clean_note(note: Option<String>) -> Option<String> {
    note.filter(|value| !value.trim().is_empty())
}

fn validate_spec(spec: &TaskSpec) -> Result<(), QueueError> {
    if spec.title.trim().is_empty() {
        return Err(QueueError::EmptyTitle);
    }
    if spec.goal.trim().is_empty() {
        return Err(QueueError::EmptyGoal);
    }
    Ok(())
}

fn validate_profiles(coder_profile: &str, reviewer_profile: &str) -> Result<(), QueueError> {
    if coder_profile.trim().is_empty() || reviewer_profile.trim().is_empty() {
        return Err(QueueError::EmptyProfile);
    }
    Ok(())
}

fn format_request(goal: &str, acceptance_criteria: &[String]) -> String {
    let items: Vec<&str> = acceptance_criteria
        .iter()
        .map(String::as_str)
        .filter(|item| !item.trim().is_empty())
        .collect();
    if items.is_empty() {
        return goal.to_owned();
    }
    let mut formatted = goal.trim_end().to_owned();
    formatted.push_str("\n\nAcceptance criteria:\n");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            formatted.push('\n');
        }
        formatted.push_str("- ");
        formatted.push_str(item.trim());
    }
    formatted
}

#[cfg(test)]
#[path = "tests/queue_tests.rs"]
mod tests;
