//! The agent's task list (Claude's TodoWrite, Codex's update_plan), as
//! Orca's native chat reads it: each call holds the whole list, so the
//! newest is docked over the message box and each call shows what it changed.

use serde_json::Value;

use crate::model::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub content: String,
    pub status: TaskStatus,
    /// What it reads as while in progress ("Running the tests").
    pub active_form: Option<String>,
}

impl Task {
    /// Its name: the in-progress wording while it runs.
    pub fn label(&self) -> &str {
        match (&self.active_form, self.status) {
            (Some(a), TaskStatus::InProgress) => a,
            _ => &self.content,
        }
    }

    /// Its status icon (Lucide).
    pub fn icon(&self) -> &'static str {
        match self.status {
            TaskStatus::Completed => "circle-check",
            TaskStatus::InProgress => "circle-dot",
            TaskStatus::Skipped => "circle-minus",
            TaskStatus::Failed => "circle-x",
            TaskStatus::Pending => "circle",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskList {
    pub tasks: Vec<Task>,
    pub explanation: Option<String>,
}

impl TaskList {
    pub fn completed(&self) -> usize {
        self.tasks.iter().filter(|t| t.status == TaskStatus::Completed).count()
    }

    /// No task is left to do.
    pub fn finished(&self) -> bool {
        self.tasks.iter().all(|t| !matches!(t.status, TaskStatus::Pending | TaskStatus::InProgress))
    }
}

/// The tool `name` sets the task list: whole (TodoWrite, update_plan), or
/// a task at a time (Claude's TaskCreate, TaskUpdate and TaskList, read as
/// T3 Code reads them).
pub fn is_task_tool(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "todowrite" | "update_plan") || one_at_a_time(name)
}

fn one_at_a_time(name: &str) -> bool {
    matches!(name, "TaskCreate" | "TaskUpdate" | "TaskList")
}

/// Claude's list as its task calls up to `entries[at]` made it, by task id.
fn claude_tasks(entries: &[Entry], at: usize) -> Option<TaskList> {
    let mut tasks: Vec<(String, Task)> = Vec::new();
    for e in &entries[..=at.min(entries.len().checked_sub(1)?)] {
        let Entry::Tool(t) = e else { continue };
        if t.error || !one_at_a_time(&t.name) {
            continue;
        }
        let result = t.result.as_deref().unwrap_or_default();
        let status = |v: Option<&Value>| match v.and_then(Value::as_str) {
            Some("in_progress") => Some(TaskStatus::InProgress),
            Some("completed") => Some(TaskStatus::Completed),
            Some("pending") => Some(TaskStatus::Pending),
            _ => None,
        };
        match t.name.as_str() {
            // "Task #3 created successfully: Write the tests"
            "TaskCreate" => {
                let said = result.strip_prefix("Task #").and_then(|r| r.split_once(" created successfully: "));
                let id = said.map(|(id, _)| id.to_owned()).unwrap_or_else(|| (tasks.len() + 1).to_string());
                let Some(subject) = said.map(|(_, s)| s.trim().to_owned()).or_else(|| text(t.input.get("subject"))) else { continue };
                if !t.done() && said.is_none() {
                    continue;
                }
                let active_form = text(t.input.get("activeForm"));
                tasks.retain(|(i, _)| *i != id);
                tasks.push((id, Task { content: subject, status: TaskStatus::Pending, active_form }));
            },
            "TaskUpdate" if result.starts_with("Updated task #") => {
                let Some(id) = text(t.input.get("taskId")) else { continue };
                if t.input.get("status").and_then(Value::as_str) == Some("deleted") {
                    tasks.retain(|(i, _)| *i != id);
                    continue;
                }
                if let Some((_, task)) = tasks.iter_mut().find(|(i, _)| *i == id) {
                    task.content = text(t.input.get("subject")).unwrap_or(task.content.clone());
                    task.status = status(t.input.get("status")).unwrap_or(task.status);
                }
            },
            // Its answer lists them all: "#1 [completed] Write the tests".
            "TaskList" if t.done() => {
                let listed: Vec<(String, Task)> = result
                    .lines()
                    .filter_map(|l| {
                        let (id, rest) = l.trim().strip_prefix('#')?.split_once(' ')?;
                        let (st, subject) = rest.strip_prefix('[')?.split_once("] ")?;
                        let status = status(Some(&Value::from(st)))?;
                        let subject = subject.split(" (").next().unwrap_or(subject).trim().to_owned();
                        Some((id.to_owned(), Task { content: subject, status, active_form: None }))
                    })
                    .collect();
                if !listed.is_empty() {
                    tasks = listed;
                }
            },
            _ => {},
        }
    }
    Some(TaskList { tasks: tasks.into_iter().map(|(_, t)| t).collect(), explanation: None })
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The list a call of tool `name` sets, from its input.
pub fn from_call(name: &str, input: &Value) -> Option<TaskList> {
    let todo = match name.to_ascii_lowercase().as_str() {
        "todowrite" => true,
        "update_plan" => false,
        _ => return None,
    };
    let parsed;
    let input = match input {
        Value::String(s) => {
            parsed = serde_json::from_str::<Value>(s).ok()?;
            &parsed
        },
        v => v,
    };
    let entries = input.get(if todo { "todos" } else { "plan" })?.as_array()?;
    let tasks: Vec<Task> = entries
        .iter()
        .filter_map(|e| {
            let content = text(e.get(if todo { "content" } else { "step" }))?;
            let status = match e.get("status").and_then(Value::as_str) {
                Some("in_progress") => TaskStatus::InProgress,
                Some("inProgress") if !todo => TaskStatus::InProgress,
                Some("completed") => TaskStatus::Completed,
                _ => TaskStatus::Pending,
            };
            let active_form = if todo { text(e.get("activeForm")) } else { None };
            Some(Task { content, status, active_form })
        })
        .collect();
    if !entries.is_empty() && tasks.is_empty() {
        return None;
    }
    let explanation = if todo { None } else { text(input.get("explanation")) };
    Some(TaskList { tasks, explanation })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Started,
    Completed,
    Skipped,
    Failed,
    Pending,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub task: Task,
}

impl Change {
    /// How it reads: "Started Run the tests".
    pub fn sentence(&self) -> String {
        let t = &self.task.content;
        match self.kind {
            ChangeKind::Added => format!("Added {t}"),
            ChangeKind::Removed => format!("Removed {t}"),
            ChangeKind::Started => format!("Started {t}"),
            ChangeKind::Completed => format!("Completed {t}"),
            ChangeKind::Skipped => format!("Skipped {t}"),
            ChangeKind::Failed => format!("Failed {t}"),
            ChangeKind::Pending => format!("Marked pending: {t}"),
            ChangeKind::Updated => format!("Updated {}", self.task.label()),
        }
    }
}

/// What `current` changed from `previous`: tasks are known by their
/// wording and how many times it came before (all the providers give).
pub fn diff(previous: &TaskList, current: &TaskList) -> Vec<Change> {
    let mut used = vec![false; previous.tasks.len()];
    let mut changes = Vec::new();
    for task in &current.tasks {
        let found = previous.tasks.iter().enumerate().find(|(i, p)| !used[*i] && p.content == task.content).map(|(i, _)| i);
        let Some(i) = found else {
            changes.push(Change { kind: ChangeKind::Added, task: task.clone() });
            continue;
        };
        used[i] = true;
        let before = &previous.tasks[i];
        if before.status != task.status {
            let kind = match task.status {
                TaskStatus::Completed => ChangeKind::Completed,
                TaskStatus::InProgress => ChangeKind::Started,
                TaskStatus::Skipped => ChangeKind::Skipped,
                TaskStatus::Failed => ChangeKind::Failed,
                TaskStatus::Pending => ChangeKind::Pending,
            };
            changes.push(Change { kind, task: task.clone() });
        } else if before.active_form != task.active_form {
            changes.push(Change { kind: ChangeKind::Updated, task: task.clone() });
        }
    }
    for (i, task) in previous.tasks.iter().enumerate() {
        if !used[i] {
            changes.push(Change { kind: ChangeKind::Removed, task: task.clone() });
        }
    }
    changes
}

/// The list call `entries[at]` sets, unless it failed.
pub fn list_at(entries: &[Entry], at: usize) -> Option<TaskList> {
    match entries.get(at)? {
        Entry::Tool(t) if !t.error && one_at_a_time(&t.name) => claude_tasks(entries, at),
        Entry::Tool(t) if !t.error => from_call(&t.name, &t.input),
        _ => None,
    }
}

/// The list the task call before `at` set (of the same tool), to show
/// what `at` changed.
pub fn previous(entries: &[Entry], at: usize) -> Option<TaskList> {
    let Some(Entry::Tool(me)) = entries.get(at) else { return None };
    let name = me.name.to_ascii_lowercase();
    let same = |t: &str| t.to_ascii_lowercase() == name || (one_at_a_time(&me.name) && one_at_a_time(t));
    entries[..at].iter().enumerate().rev().find_map(|(i, e)| match e {
        Entry::Tool(t) if same(&t.name) => list_at(entries, i),
        _ => None,
    })
}

/// The list docked over the message box: the newest, gone once emptied,
/// and a finished one gone once a later turn starts.
pub fn docked(entries: &[Entry]) -> Option<TaskList> {
    let mut later_turn = false;
    for (i, e) in entries.iter().enumerate().rev() {
        match e {
            Entry::User { .. } => later_turn = true,
            Entry::Tool(t) if is_task_tool(&t.name) && !t.error => {
                let Some(list) = list_at(entries, i) else { continue };
                // A running empty list (a call about to fail) must not hide the dock.
                if !t.done() && list.tasks.is_empty() {
                    continue;
                }
                return (!list.tasks.is_empty() && !(later_turn && list.finished())).then_some(list);
            },
            _ => {},
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::Tool;

    fn todo(items: &[(&str, &str)]) -> Value {
        json!({ "todos": items.iter().map(|(c, s)| json!({ "content": c, "status": s, "activeForm": format!("Doing {c}") })).collect::<Vec<_>>() })
    }

    fn call(input: Value) -> Entry {
        let mut t = Tool::new("TodoWrite".into(), input);
        t.result = Some("ok".into());
        Entry::Tool(t)
    }

    #[test]
    fn reads_todowrite_and_update_plan() {
        let l = from_call("TodoWrite", &todo(&[("a", "completed"), ("b", "in_progress"), ("c", "pending")])).unwrap();
        assert_eq!(l.completed(), 1);
        assert_eq!(l.tasks[1].label(), "Doing b");
        assert_eq!(l.tasks[2].label(), "c");
        let p = from_call("update_plan", &json!({ "explanation": "why", "plan": [{ "step": "x", "status": "inProgress" }] })).unwrap();
        assert_eq!(p.tasks[0].status, TaskStatus::InProgress);
        assert_eq!(p.explanation.as_deref(), Some("why"));
        assert!(from_call("Bash", &json!({})).is_none());
    }

    #[test]
    fn claude_task_calls_build_the_list_one_task_at_a_time() {
        let tool = |name: &str, input: Value, result: &str| {
            let mut t = Tool::new(name.into(), input);
            t.result = Some(result.into());
            Entry::Tool(t)
        };
        let e = vec![
            tool("TaskCreate", json!({ "subject": "Write tests" }), "Task #1 created successfully: Write tests"),
            tool("TaskCreate", json!({ "subject": "Ship" }), "Task #2 created successfully: Ship"),
            tool("TaskUpdate", json!({ "taskId": "1", "status": "in_progress" }), "Updated task #1 status"),
            tool("TaskUpdate", json!({ "taskId": "2", "status": "deleted" }), "Updated task #2 deleted"),
        ];
        let l = list_at(&e, 3).unwrap();
        assert_eq!(l.tasks.len(), 1);
        assert_eq!((l.tasks[0].content.as_str(), l.tasks[0].status), ("Write tests", TaskStatus::InProgress));
        let before = previous(&e, 3).unwrap();
        assert_eq!(before.tasks.len(), 2);
        assert_eq!(docked(&e).unwrap().tasks.len(), 1);
    }

    #[test]
    fn diffs_by_wording() {
        let a = from_call("TodoWrite", &todo(&[("a", "pending"), ("b", "pending")])).unwrap();
        let b = from_call("TodoWrite", &todo(&[("a", "completed"), ("c", "pending")])).unwrap();
        let s: Vec<String> = diff(&a, &b).iter().map(Change::sentence).collect();
        assert_eq!(s, ["Completed a", "Added c", "Removed b"]);
    }

    #[test]
    fn docks_newest_until_a_later_turn_finds_it_done() {
        let mut e = vec![call(todo(&[("a", "pending")]))];
        assert_eq!(docked(&e).unwrap().tasks.len(), 1);
        e.push(Entry::User { text: "next".into(), images: Vec::new(), at: None, id: None });
        assert!(docked(&e).is_some(), "an unfinished list stays");
        e.push(call(todo(&[("a", "completed")])));
        assert!(docked(&e).is_some(), "finished, in its own turn");
        e.push(Entry::User { text: "more".into(), images: Vec::new(), at: None, id: None });
        assert!(docked(&e).is_none());
        let e = vec![call(todo(&[]))];
        assert!(docked(&e).is_none());
    }

    #[test]
    fn previous_finds_the_last_list() {
        let e = vec![call(todo(&[("a", "pending")])), call(todo(&[("a", "completed")]))];
        assert_eq!(previous(&e, 1).unwrap().tasks[0].status, TaskStatus::Pending);
        assert!(previous(&e, 0).is_none());
    }
}
