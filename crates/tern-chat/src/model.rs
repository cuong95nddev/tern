//! A chat's conversation, as any agent's chat driver folds it (see
//! [`crate::driver`]): the entries a chat draws and the session's state.

use std::fmt;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use serde_json::Value;

/// How Claude asks before it acts (`--permission-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    /// Asks before edits and commands.
    Default,
    /// Edits files without asking.
    AcceptEdits,
    /// Only plans, changes nothing.
    Plan,
    /// Decides itself what is safe to run.
    Auto,
    /// Never asks (`--dangerously-skip-permissions`).
    Bypass,
}

impl PermissionMode {
    /// The modes the user cycles through (Bypass only when Claude started in it).
    pub const ALL: [Self; 4] = [Self::Default, Self::AcceptEdits, Self::Plan, Self::Auto];

    /// Its name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::Bypass => "bypassPermissions",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().chain([Self::Bypass]).find(|m| m.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Ask first",
            Self::AcceptEdits => "Accept edits",
            Self::Plan => "Plan",
            Self::Auto => "Auto",
            Self::Bypass => "Bypass",
        }
    }

    /// The one after it, as Shift+Tab cycles them in the terminal.
    pub fn next(self) -> Self {
        match Self::ALL.iter().position(|m| *m == self) {
            Some(i) => Self::ALL[(i + 1) % Self::ALL.len()],
            None => Self::Default,
        }
    }
}

/// The time now, in ms since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// An image sent with a user message.
#[derive(Clone, PartialEq)]
pub struct UserImage {
    /// Its media type, e.g. `image/png`.
    pub media_type: String,
    pub bytes: Arc<[u8]>,
}

impl UserImage {
    /// The image of a message's `image` block (base64 source), if it has one.
    pub(crate) fn from_block(b: &Value) -> Option<Self> {
        let src = b.get("source")?;
        let media_type = src.get("media_type").and_then(Value::as_str)?.to_owned();
        let bytes = STANDARD.decode(src.get("data").and_then(Value::as_str)?).ok()?;
        Some(Self { media_type, bytes: bytes.into() })
    }
}

// Rows are compared by their debug text: not the bytes.
impl fmt::Debug for UserImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UserImage({}, {} bytes, {:p})", self.media_type, self.bytes.len(), self.bytes.as_ptr())
    }
}

/// One thing the chat shows, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// A message the user sent: its text, and the images that came with it.
    User {
        text: String,
        images: Vec<UserImage>,
        /// When it was sent (ms since the Unix epoch), if known.
        at: Option<u64>,
        /// The id the agent saved it under (Claude's `uuid`), for a rewind to find it.
        id: Option<String>,
    },
    /// Claude's reply text (Markdown); `streaming` while it still grows.
    Text {
        text: String,
        streaming: bool,
        /// When Claude wrote it (ms since the Unix epoch), if known.
        at: Option<u64>,
    },
    /// Claude's thinking, as the CLI shows it.
    Thinking {
        text: String,
        streaming: bool,
    },
    Tool(Tool),
    /// Claude asks before a tool runs (or asks the user questions).
    Ask(Ask),
    /// An MCP server asks the user for input (a form, or a page to visit).
    Elicit(Elicit),
    /// A line from the session itself: an error, an interruption, a compaction.
    Notice {
        text: String,
        error: bool,
    },
    /// News of a subagent the agent ran in the background: it ended, as
    /// `state` tells; its card shows by the call that started it
    /// (`tool_id`, see [`Subagent`]).
    AgentNews {
        tool_id: String,
        state: AgentState,
        at: Option<u64>,
    },
    /// The end of a turn.
    TurnEnd(TurnEnd),
    /// Something Claude sent that the chat has no look for, shown as it
    /// came so nothing is lost: what it is, and its text (JSON
    /// pretty-printed).
    Raw {
        title: String,
        body: String,
    },
}

/// A tool call and, once it ran, its result.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub name: String,
    /// Its input: `{}` until it has streamed in whole.
    pub input: Value,
    /// The input's JSON as it streams.
    pub(crate) partial: String,
    /// The result's text, once it ran.
    pub result: Option<String>,
    /// The result is an error (it failed, or the user denied it).
    pub error: bool,
    /// The change it made to a file, as a unified patch with the file's own
    /// line numbers (from the result's `structuredPatch`).
    pub patch: Option<String>,
    /// The images in its result (a screenshot, an image it read).
    pub images: Vec<UserImage>,
    /// What a command printed while it runs, as it came (escapes and all):
    /// the tail of [`MAX_STREAM`] bytes.
    pub stream: Vec<u8>,
    /// All the bytes [`Tool::push_output`] was given, the ones dropped from
    /// the front of `stream` too: a reader knows by it what is new.
    pub streamed: u64,
    /// The background task Claude Code runs the command as, whose output
    /// file holds what it prints: (session, task id).
    pub task: Option<(String, String)>,
}

/// The most of a running command's output a [`Tool`] keeps.
pub const MAX_STREAM: usize = 256 * 1024;

impl Tool {
    /// A call of `name` with `input` that hasn't run.
    pub fn new(name: String, input: Value) -> Self {
        Self {
            id: String::new(),
            name,
            input,
            partial: String::new(),
            result: None,
            error: false,
            patch: None,
            images: Vec::new(),
            stream: Vec::new(),
            streamed: 0,
            task: None,
        }
    }

    /// It ran (or the turn ended without it running).
    pub fn done(&self) -> bool {
        self.result.is_some()
    }

    /// The next bytes the running command printed.
    pub fn push_output(&mut self, bytes: &[u8]) {
        self.streamed += bytes.len() as u64;
        self.stream.extend_from_slice(bytes);
        if self.stream.len() > MAX_STREAM {
            // Cut at a line's start, so no escape is cut in two.
            let cut = self.stream.len() - MAX_STREAM;
            let at = self.stream[cut..].iter().position(|&b| b == b'\n').map_or(cut, |i| cut + i + 1);
            self.stream.drain(..at);
        }
    }
}

/// A permission request (`can_use_tool`): answered with
/// [`crate::Claude::answer`] under its `request_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub request_id: String,
    pub tool_name: String,
    pub tool_use_id: Option<String>,
    pub input: Value,
    /// What "allow for this session" would add (the CLI's own suggestions),
    /// sent back as they came.
    pub suggestions: Value,
    pub answer: Option<Answer>,
    /// The subagent that asks (its task id, Claude's `agent_id`); none for
    /// the agent itself.
    pub agent: Option<String>,
}

impl Ask {
    /// The questions of an `AskUserQuestion` call: each one's text, header,
    /// option labels and whether several can be picked.
    pub fn questions(&self) -> Vec<(String, String, Vec<String>, bool)> {
        if self.tool_name != "AskUserQuestion" {
            return Vec::new();
        }
        let Some(qs) = self.input.get("questions").and_then(Value::as_array) else { return Vec::new() };
        qs.iter()
            .map(|q| {
                let text = q.get("question").and_then(Value::as_str).unwrap_or_default().to_owned();
                let header = q.get("header").and_then(Value::as_str).unwrap_or_default().to_owned();
                let options = q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|o| o.iter().filter_map(|o| o.get("label").and_then(Value::as_str)).map(str::to_owned).collect())
                    .unwrap_or_default();
                let multi = q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false);
                (text, header, options, multi)
            })
            .collect()
    }
}

/// An MCP server's request for input (`elicitation`), answered with
/// [`crate::wire::elicit`].
#[derive(Debug, Clone, PartialEq)]
pub struct Elicit {
    pub request_id: String,
    pub server: String,
    pub message: String,
    /// A page to open instead of a form (`mode: "url"`).
    pub url: Option<String>,
    pub fields: Vec<Field>,
    pub answer: Option<ElicitAnswer>,
}

/// A field of an elicitation's form (a property of its `requested_schema`).
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The property's name: the key of its value in the answer.
    pub name: String,
    /// What the form shows: its `title`, else its name.
    pub title: String,
    pub description: String,
    pub kind: FieldKind,
    pub required: bool,
    pub default: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text,
    Number {
        integer: bool,
    },
    Bool,
    /// One of these values (value, label); `many` takes any number of them.
    Choice {
        options: Vec<(Value, String)>,
        many: bool,
    },
}

impl Field {
    pub(crate) fn parse(name: &str, p: &Value, required: bool) -> Self {
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let options = |p: &Value| -> Option<Vec<(Value, String)>> {
            if let Some(Value::Array(values)) = p.get("enum") {
                let names = p.get("enumNames").and_then(Value::as_array);
                return Some(
                    values
                        .iter()
                        .enumerate()
                        .map(|(i, v)| {
                            let label = names.and_then(|n| n.get(i)).and_then(Value::as_str).map(str::to_owned);
                            (v.clone(), label.unwrap_or_else(|| v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
                        })
                        .collect(),
                );
            }
            let one_of = p.get("oneOf").or_else(|| p.get("anyOf"))?.as_array()?;
            Some(
                one_of
                    .iter()
                    .filter_map(|o| {
                        let v = o.get("const")?.clone();
                        let label = o
                            .get("title")
                            .and_then(Value::as_str)
                            .map_or_else(|| v.as_str().map_or_else(|| v.to_string(), str::to_owned), str::to_owned);
                        Some((v, label))
                    })
                    .collect(),
            )
        };
        let kind = match (p.get("type").and_then(Value::as_str), options(p)) {
            (Some("array"), _) => match p.get("items").and_then(options) {
                Some(options) => FieldKind::Choice { options, many: true },
                None => FieldKind::Text,
            },
            (_, Some(options)) => FieldKind::Choice { options, many: false },
            (Some("boolean"), _) => FieldKind::Bool,
            (Some("number"), _) => FieldKind::Number { integer: false },
            (Some("integer"), _) => FieldKind::Number { integer: true },
            _ => FieldKind::Text,
        };
        let title = Some(s("title")).filter(|t| !t.is_empty()).unwrap_or_else(|| name.to_owned());
        Field { name: name.to_owned(), title, description: s("description"), kind, required, default: p.get("default").cloned() }
    }
}

/// How an elicitation was settled.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitAnswer {
    /// Sent with the form's values.
    Accept(Value),
    Decline,
    /// Claude took the request back.
    Withdrawn,
}

/// How a permission request was settled.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Allow,
    /// Allowed, with the CLI's suggested rules for the rest of the session.
    AllowSession,
    Deny,
    /// Denied, with what the user told the agent to do instead.
    DenyWith(String),
    /// The user's answers to `AskUserQuestion`, by question text.
    Answered(Value),
    /// Claude took the request back (the turn was interrupted).
    Withdrawn,
}

/// The end of a turn, from its `result` frame.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnEnd {
    pub ms: u64,
    /// The user stopped it.
    pub interrupted: bool,
    /// What went wrong, when it failed otherwise.
    pub error: Option<String>,
}

/// A model an agent offers (Claude's `initialize` answer, Codex's `model/list`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Model {
    /// What picking it takes (`default`, `opus`, `gpt-6-luna`, ...).
    pub value: String,
    pub name: String,
    pub description: String,
    /// The effort levels it takes, weakest first; none when it takes none.
    pub efforts: Vec<String>,
    /// The level it runs at unless told otherwise, when the agent says.
    pub default_effort: Option<String>,
    /// The model `value` stands for, as the agent names the one it runs.
    pub resolved: String,
    /// The agent runs it unless told otherwise.
    pub is_default: bool,
    /// It has a fast mode.
    pub fast: bool,
}

/// Whether the agent runs in its fast mode, as it said last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastState {
    pub on: bool,
    /// Why it can't, for the user to read.
    pub blocked: Option<String>,
}

/// How a subagent stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum AgentState {
    #[default]
    Running,
    /// It waits for the user: a request of its own is open.
    Waiting,
    Completed,
    Failed,
    Stopped,
}

impl AgentState {
    /// From a task's `status` (`completed`, `failed`, `killed`, `stopped`, ...).
    pub fn parse(status: &str) -> Option<Self> {
        Some(match status {
            "completed" | "done" | "success" => Self::Completed,
            "failed" | "error" => Self::Failed,
            "killed" | "stopped" | "cancelled" | "canceled" | "interrupted" => Self::Stopped,
            "running" | "pending" | "paused" => Self::Running,
            _ => return None,
        })
    }

    pub fn live(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }

    /// As T3 Code words it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Waiting => "Waiting on you",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
        }
    }
}

/// A subagent the agent started (Claude's Agent tool): what it is, how it
/// stands, and its own conversation, which it holds apart from the one
/// that started it, as T3 Code and Orca show it.
#[derive(Debug, Default)]
pub struct Subagent {
    /// The call that started it, in the conversation it belongs to.
    pub tool_id: String,
    /// Its task id (Claude's `agent_id`): what stops it, and names its
    /// saved conversation.
    pub task_id: Option<String>,
    /// What it was given to do, in a few words (the call's `description`).
    pub title: String,
    /// Its kind (`general-purpose`, `Explore`, ...).
    pub kind: Option<String>,
    pub prompt: String,
    pub model: Option<String>,
    /// It runs on past its call (`run_in_background`).
    pub background: bool,
    pub state: AgentState,
    /// What it does now, as the agent said last ("Running the tests").
    pub progress: Option<String>,
    pub tokens: Option<u64>,
    pub tool_uses: Option<u64>,
    /// When it started (ms since the Unix epoch).
    pub started: Option<u64>,
    /// How long it ran, once it ended.
    pub ms: Option<u64>,
    /// Its final report.
    pub result: Option<String>,
    /// Its own conversation: its prompt, its work, its replies (and the
    /// subagents it started in turn).
    pub transcript: Transcript,
}

impl Subagent {
    /// How long it has run: until now while it runs.
    pub fn elapsed(&self, now: u64) -> Option<u64> {
        self.ms.or_else(|| self.started.filter(|_| self.state.live()).map(|s| now.saturating_sub(s)))
    }

    /// Ended as `state`: its conversation's turn ends too.
    pub(crate) fn settle(&mut self, state: AgentState, at: Option<u64>) {
        // Once ended, a late word of progress doesn't start it again.
        if !self.state.live() && state.live() {
            return;
        }
        self.state = state;
        if state.live() {
            return;
        }
        if self.ms.is_none() {
            self.ms = self.started.zip(at).map(|(s, a)| a.saturating_sub(s));
        }
        let t = &mut self.transcript;
        t.settle();
        t.busy = false;
        if !t.entries.iter().any(|e| matches!(e, Entry::TurnEnd(_))) {
            let error = (state == AgentState::Failed).then(|| self.result.clone().unwrap_or_else(|| "It failed".to_owned()));
            t.entries.push(Entry::TurnEnd(TurnEnd { ms: self.ms.unwrap_or(0), interrupted: state == AgentState::Stopped, error }));
        }
        t.version += 1;
    }
}

/// Work the agent runs in the background (Claude's
/// `background_tasks_changed`): a subagent, a command, a monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundTask {
    pub task_id: String,
    /// Its `task_type` (`local_agent`, `local_bash`, `monitor`, ...).
    pub kind: String,
    pub description: String,
    /// ms since the Unix epoch.
    pub started: Option<u64>,
}

impl BackgroundTask {
    /// A subagent, not a command.
    pub fn is_agent(&self) -> bool {
        is_agent_task(&self.kind)
    }
}

/// Task type `kind` is a subagent's, as Orca classifies them.
pub fn is_agent_task(kind: &str) -> bool {
    matches!(kind, "local_agent" | "local_subagent" | "subagent" | "teammate" | "remote_agent")
}

/// The conversation so far, and the session's state.
#[derive(Debug, Default)]
pub struct Transcript {
    pub entries: Vec<Entry>,
    /// The subagents its calls started, in the order they started.
    pub agents: Vec<Subagent>,
    /// The work running in the background, as the agent told last.
    pub background: Vec<BackgroundTask>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    /// The slash commands the agent takes: name, description.
    pub commands: Vec<(String, String)>,
    /// The skills a message names with `$name` (Codex's).
    pub skills: Vec<Skill>,
    /// What the agent works toward until it is done, as it said last
    /// (Codex's thread goal, set with `/goal`).
    pub goal: Option<Goal>,
    pub models: Vec<Model>,
    pub fast: Option<FastState>,
    /// A turn runs: from a sent message to its end.
    pub busy: bool,
    /// Bumped on every change.
    pub version: u64,
    /// How full the conversation's context window is, once the agent said.
    pub context: Option<tern_bridge::context::Reading>,
    /// What the user or the agent named the conversation.
    pub title: Option<String>,
    /// News of its handoff, for the chat to take: one was written (at this
    /// path), or the conversation was cleared (`None`).
    pub handoff: Option<Option<String>>,
    /// The entries before this one are a conversation's history, loaded as
    /// it opened: their turns are over, ended or not.
    pub history: usize,
    /// The conversation was cleared (`/clear`): its entries went, for the
    /// chat to take and forget what it held of them.
    pub cleared: bool,
    /// The agent's answers to the chat's [`crate::Control`]s, for it to take.
    pub replies: Vec<crate::ControlReply>,
    /// What the agent guesses the user will say next, told after a turn:
    /// the message box offers it until another turn starts.
    pub suggestion: Option<String>,
    /// The agent can't go on until its usage limit resets: told by its
    /// rate-limit event or its limit line, gone once a message is sent.
    pub limit: Option<LimitHit>,
    /// What each turn changed on disk, as snapshots of the files before and
    /// after it saw (T3 Code's checkpoint diffs), by its user message's id:
    /// files a command changed too, not only the edit calls'.
    pub disk: std::collections::HashMap<String, Vec<DiskFile>>,
}

/// A file a turn changed on disk.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DiskFile {
    /// Its absolute path.
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub patch: String,
}

/// A conversation's goal (Codex's `ThreadGoal`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Goal {
    pub objective: String,
    /// `active`, `paused`, `blocked`, `usageLimited`, `budgetLimited`, `complete`.
    pub status: String,
    /// The time spent on it, as the agent last counted (seconds).
    pub used_s: u64,
    /// When the agent last changed it (ms since the Unix epoch).
    pub updated_ms: u64,
}

impl Goal {
    /// How the goal's banner names its state (Orca's
    /// `agentSessionThreadGoalStatusLabel`); none for a goal that is done.
    pub fn label(&self, working: bool) -> Option<&'static str> {
        Some(match self.status.as_str() {
            "active" if working => "Pursuing goal",
            "active" => "Goal set",
            "paused" => "Paused goal",
            "blocked" => "Goal blocked",
            "usageLimited" | "budgetLimited" => "Goal limited",
            _ => return None,
        })
    }

    /// The time spent on it by `now` (ms): an active goal's goes on while a
    /// turn runs, from `turn_ms` (when it started) or when the agent last
    /// counted (Orca's `agentSessionThreadGoalElapsedSeconds`).
    pub fn elapsed_s(&self, now: u64, turn_ms: Option<u64>) -> u64 {
        match turn_ms.filter(|_| self.status == "active") {
            Some(started) => self.used_s + now.saturating_sub(started.max(self.updated_ms)) / 1000,
            None => self.used_s,
        }
    }
}

/// `s` seconds as the goal banner tells them: `1h 5m`, `3m 2s`, `40s`.
pub fn goal_time(s: u64) -> String {
    let (h, m) = (s / 3600, s % 3600 / 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m {}s", s % 60),
        _ => format!("{h}h {m}m"),
    }
}

/// A skill the agent has (Codex's `skills/list`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Skill {
    pub name: String,
    /// Its `SKILL.md`: a message that names it sends this.
    pub path: String,
    pub description: String,
}

/// The skills of `skills` that `text` names as `$name`, each once, as Codex
/// reads a mention: it ends where a name could not go on (Orca's
/// `pickedSkillsInText`).
pub fn named_skills<'a>(text: &str, skills: &'a [Skill]) -> Vec<&'a Skill> {
    let names = |name: &str| {
        let token = format!("${name}");
        text.match_indices(&token)
            .any(|(at, _)| text[at + token.len()..].chars().next().is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | ':' | '-'))))
    };
    let mut seen = std::collections::HashSet::new();
    skills.iter().filter(|s| names(&s.name) && seen.insert(s.path.as_str())).collect()
}

/// A usage limit the agent hit.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LimitHit {
    /// When it resets (ms since the Unix epoch), when the agent said.
    pub resets_at: Option<u64>,
    /// What the agent said of it.
    pub text: String,
}

/// The reset of a limit the CLI told in words (`text` is a rate-limit
/// error or a failed turn's result, never prose): `Some(None)` for a limit
/// with no time it can be read from. As Orca reads them: older builds'
/// "Claude AI usage limit reached|<epoch s>", and "You've hit your session
/// limit · resets 3pm (America/New_York)", the time read on this machine's
/// clock, the next one to come ("Nov 20, 3pm" for another day).
pub fn limit_line(text: &str, now: chrono::DateTime<chrono::Local>) -> Option<Option<u64>> {
    use chrono::{Datelike as _, TimeZone as _};
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("Claude AI usage limit reached|") {
        return Some(rest.trim().parse::<u64>().ok().map(|s| s * 1000));
    }
    let lower = t.to_ascii_lowercase().replace('\u{2019}', "'");
    // "You've hit your [session |weekly |…]limit"
    let hit = lower.strip_prefix("you've hit your ").and_then(|r| r.find("limit")).is_some_and(|at| at < 30);
    if !hit {
        return None;
    }
    let Some(after) = lower.split("resets ").nth(1) else { return Some(None) };
    // "[mon d[, yyyy][,| at] ]h[:mm]am|pm"
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let mut words = after.split_whitespace().peekable();
    let mut date = None;
    if let Some(m) = words.peek().and_then(|w| months.iter().position(|m| w.starts_with(m))) {
        words.next();
        let day: u32 = words.next().map(|d| d.trim_end_matches(',')).and_then(|d| d.parse().ok())?;
        let mut year = None;
        if let Some(y) = words.peek().and_then(|w| w.trim_end_matches(',').parse::<i32>().ok()).filter(|y| *y > 1999) {
            year = Some(y);
            words.next();
        }
        if words.peek() == Some(&"at") {
            words.next();
        }
        // With no year, the next one to come: January's, seen in December.
        let on = |y| chrono::NaiveDate::from_ymd_opt(y, m as u32 + 1, day);
        date = match year {
            Some(y) => on(y),
            None => on(now.year()).filter(|d| *d >= now.date_naive() - chrono::Days::new(1)).or_else(|| on(now.year() + 1)),
        };
    }
    let clock = words.next()?;
    let (digits, pm) = match (clock.strip_suffix("pm"), clock.strip_suffix("am")) {
        (Some(d), _) => (d, true),
        (_, Some(d)) => (d, false),
        _ => match words.next() {
            Some("pm") => (clock, true),
            Some("am") => (clock, false),
            _ => return Some(None),
        },
    };
    let (h, m) = digits.split_once(':').unwrap_or((digits, "0"));
    let (Ok(h), Ok(m)) = (h.parse::<u32>(), m.parse::<u32>()) else { return Some(None) };
    let hour = h % 12 + if pm { 12 } else { 0 };
    let time = chrono::NaiveTime::from_hms_opt(hour, m, 0)?;
    let at = |d: chrono::NaiveDate| chrono::Local.from_local_datetime(&d.and_time(time)).earliest();
    let when = match date {
        Some(d) => at(d),
        None => at(now.date_naive()).filter(|w| *w > now).or_else(|| at(now.date_naive().succ_opt()?)),
    };
    Some(when.map(|w| w.timestamp_millis() as u64))
}

/// The reset Codex's usage-limit error names, in this machine's time: "try
/// again at 3:05 PM." (today) or "try again at Jan 2nd, 2027 3:05 PM.". The
/// text drops seconds, so it is the end of that minute; `None` unless it
/// reads exactly as a time still to come (Orca's
/// `codexUsageLimitResetFromText`).
pub fn codex_limit_reset(text: &str, now: chrono::DateTime<chrono::Local>) -> Option<u64> {
    use chrono::TimeZone as _;
    let lower = text.to_ascii_lowercase();
    let after = &lower[lower.find("try again at ")? + "try again at ".len()..];
    let mut words = after.split_whitespace();
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let first = words.next()?;
    let (date, clock) = match months.iter().position(|m| *m == first) {
        Some(m) => {
            let day = words.next()?.strip_suffix(',')?;
            let day: u32 = ["st", "nd", "rd", "th"].iter().find_map(|s| day.strip_suffix(s))?.parse().ok()?;
            let year: i32 = words.next()?.parse().ok()?;
            (chrono::NaiveDate::from_ymd_opt(year, m as u32 + 1, day)?, words.next()?)
        },
        None => (now.date_naive(), first),
    };
    let meridiem = words.next()?;
    let pm = match meridiem {
        "pm." => true,
        "am." => false,
        _ => return None,
    };
    let (h, m) = clock.split_once(':').filter(|(h, m)| h.len() <= 2 && m.len() == 2)?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    if !(1..=12).contains(&h) || m > 59 {
        return None;
    }
    let time = chrono::NaiveTime::from_hms_opt(h % 12 + if pm { 12 } else { 0 }, m, 0)?;
    let at = chrono::Local.from_local_datetime(&date.and_time(time)).earliest()?;
    let end = at.timestamp_millis() + 60_000;
    (end > now.timestamp_millis()).then_some(end as u64)
}

impl Transcript {
    /// The subagent call `tool_id` started, at any depth.
    pub fn agent(&self, tool_id: &str) -> Option<&Subagent> {
        self.agents.iter().find_map(|a| if a.tool_id == tool_id { Some(a) } else { a.transcript.agent(tool_id) })
    }

    pub fn agent_mut(&mut self, tool_id: &str) -> Option<&mut Subagent> {
        let at = self.agents.iter().position(|a| a.tool_id == tool_id);
        match at {
            Some(at) => self.agents.get_mut(at),
            None => self.agents.iter_mut().find_map(|a| a.transcript.agent_mut(tool_id)),
        }
    }

    /// The subagent of task `task_id`, at any depth.
    pub fn agent_by_task(&self, task_id: &str) -> Option<&Subagent> {
        self.agents.iter().find_map(|a| if a.task_id.as_deref() == Some(task_id) { Some(a) } else { a.transcript.agent_by_task(task_id) })
    }

    /// The subagent whose conversation holds the call that started
    /// subagent `tool_id`: none when this one does (or none has it).
    pub fn agent_parent(&self, tool_id: &str) -> Option<&Subagent> {
        self.agents.iter().find_map(|a| {
            if a.transcript.agents.iter().any(|c| c.tool_id == tool_id) { Some(a) } else { a.transcript.agent_parent(tool_id) }
        })
    }

    /// The tool call of id `id` in this conversation (not its subagents').
    pub fn tool(&self, id: &str) -> Option<&Tool> {
        self.entries.iter().rev().find_map(|e| match e {
            Entry::Tool(t) if t.id == id => Some(t),
            _ => None,
        })
    }

    /// The conversation, its own or a subagent's at any depth, that holds call `id`.
    pub fn holder_of_mut(&mut self, id: &str) -> Option<&mut Transcript> {
        if self.tool(id).is_some() {
            return Some(self);
        }
        self.agents.iter_mut().find_map(|a| a.transcript.holder_of_mut(id))
    }

    /// How subagent `a` stands: waiting when a request of its own is open.
    pub fn agent_state(&self, a: &Subagent) -> AgentState {
        let asks = a.task_id.as_deref().is_some_and(|id| self.open_asks().any(|q| q.agent.as_deref() == Some(id)));
        if asks && a.state.live() { AgentState::Waiting } else { a.state }
    }

    /// The subagents running, at any depth.
    pub fn running_agents(&self) -> usize {
        self.agents.iter().map(|a| usize::from(a.state.live()) + a.transcript.running_agents()).sum()
    }

    /// The ids of the running turn's own tool calls still running (not its
    /// subagents'): what a steer moves to the background.
    pub fn running_calls(&self) -> Vec<String> {
        let turn = self.entries.iter().rposition(|e| matches!(e, Entry::TurnEnd(_))).map_or(0, |i| i + 1);
        self.entries[turn..]
            .iter()
            .filter_map(|e| match e {
                Entry::Tool(t) if !t.done() && !t.id.is_empty() => Some(t.id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Show a message the user sends, and start a turn.
    pub fn push_user(&mut self, text: &str, images: Vec<UserImage>, id: Option<String>) {
        self.entries.push(Entry::User { text: text.to_owned(), images, at: Some(now_ms()), id });
        self.busy = true;
        self.suggestion = None;
        self.limit = None;
        self.version += 1;
    }

    /// Record the answer given to request `request_id` (its latest entry,
    /// as the fold's index of requests points at).
    pub fn set_answer(&mut self, request_id: &str, answer: Answer) {
        let entry = self.entries.iter_mut().rev().find(|e| match e {
            Entry::Ask(a) => a.request_id == request_id,
            Entry::Elicit(e) => e.request_id == request_id,
            _ => false,
        });
        match entry {
            Some(Entry::Ask(a)) => a.answer = Some(answer),
            // The agent took it back.
            Some(Entry::Elicit(e)) if answer == Answer::Withdrawn => e.answer = Some(ElicitAnswer::Withdrawn),
            _ => return,
        }
        self.version += 1;
    }

    /// Record the answer given to elicitation `request_id`.
    pub fn set_elicit_answer(&mut self, request_id: &str, answer: ElicitAnswer) {
        let entry = self.entries.iter_mut().rev().find(|e| matches!(e, Entry::Elicit(e) if e.request_id == request_id));
        if let Some(Entry::Elicit(e)) = entry {
            e.answer = Some(answer);
            self.version += 1;
        }
    }

    /// A request waits for the user: a permission, a question, a form.
    pub fn waiting(&self) -> bool {
        self.entries.iter().any(|e| matches!(e, Entry::Ask(Ask { answer: None, .. }) | Entry::Elicit(Elicit { answer: None, .. })))
    }

    /// The permission requests still waiting for the user.
    pub fn open_asks(&self) -> impl Iterator<Item = &Ask> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Ask(a) if a.answer.is_none() => Some(a),
            _ => None,
        })
    }

    /// After a replay: a turn runs when the program does and its last user
    /// message has no end yet.
    pub fn resume_busy(&mut self, running: bool) {
        let user = self.entries.iter().rposition(|e| matches!(e, Entry::User { .. }));
        let end = self.entries.iter().rposition(|e| matches!(e, Entry::TurnEnd(_)));
        self.busy = running && user.is_some_and(|u| u >= self.history) && user > end;
        self.version += 1;
    }

    /// The process ended: nothing streams or waits any more.
    pub fn ended(&mut self, why: Option<String>) {
        if let Some(text) = why {
            self.entries.push(Entry::Notice { text, error: true });
        }
        self.settle();
        self.busy = false;
        self.version += 1;
    }

    /// Nothing streams any more; requests no one answered are withdrawn;
    /// tools that never answered are left as they are.
    pub fn settle(&mut self) {
        for e in &mut self.entries {
            match e {
                Entry::Text { streaming, .. } | Entry::Thinking { streaming, .. } => *streaming = false,
                Entry::Ask(a) if a.answer.is_none() => a.answer = Some(Answer::Withdrawn),
                _ => {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_lines_say_when_they_reset() {
        use chrono::TimeZone as _;
        let now = chrono::Local.with_ymd_and_hms(2026, 12, 18, 14, 0, 0).unwrap();
        let ms = |y, mo, d, h, mi| chrono::Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp_millis() as u64;
        assert_eq!(limit_line("Claude AI usage limit reached|1797422400", now), Some(Some(1_797_422_400_000)));
        assert_eq!(limit_line("You've hit your session limit · resets 3pm (Asia/Saigon)", now), Some(Some(ms(2026, 12, 18, 15, 0))));
        // A time already past today is tomorrow's.
        assert_eq!(limit_line("You\u{2019}ve hit your limit · resets 9:30am", now), Some(Some(ms(2026, 12, 19, 9, 30))));
        assert_eq!(limit_line("You've hit your weekly limit · resets Dec 21, 3pm", now), Some(Some(ms(2026, 12, 21, 15, 0))));
        assert_eq!(limit_line("You've hit your weekly limit · resets Jan 2 at 1am", now), Some(Some(ms(2027, 1, 2, 1, 0))));
        assert_eq!(limit_line("You've hit your limit", now), Some(None));
        assert_eq!(limit_line("The build failed: you've hit your limit", now), None);
        assert_eq!(limit_line("API Error: 500", now), None);
    }

    #[test]
    fn a_message_names_skills_by_dollar() {
        let skill = |n: &str| Skill { name: n.into(), path: format!("/s/{n}/SKILL.md"), description: String::new() };
        let skills = [skill("review"), skill("rev"), skill("deploy")];
        let named = |t: &str| named_skills(t, &skills).into_iter().map(|s| s.name.as_str()).collect::<Vec<_>>();
        assert_eq!(named("use $review now"), ["review"]);
        assert_eq!(named("$rev, then $deploy and $deploy"), ["rev", "deploy"]);
        assert!(named("$reviews $deploy-it review").is_empty());
    }

    #[test]
    fn codex_limit_errors_say_when_they_reset() {
        use chrono::TimeZone as _;
        let now = chrono::Local.with_ymd_and_hms(2026, 11, 22, 14, 0, 0).unwrap();
        let ms = |y, mo, d, h, mi| chrono::Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp_millis() as u64;
        let plus = "You\u{2019}ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 3:05 PM.";
        // The text drops seconds: the end of the minute it names.
        assert_eq!(codex_limit_reset(plus, now), Some(ms(2026, 11, 22, 15, 6)));
        assert_eq!(codex_limit_reset("Try again at Nov 23rd, 2026 12:30 AM.", now), Some(ms(2026, 11, 23, 0, 31)));
        assert_eq!(codex_limit_reset("Try again at Dec 1st, 2026 11:00 PM.", now), Some(ms(2026, 12, 1, 23, 1)));
        for never in [
            "You've hit your usage limit. Try again later.",
            "Try again at Feb 30th, 2027 3:05 PM.",
            "Try again at 13:05 PM.",
            "Try again at 9:15 AM.",
        ] {
            assert_eq!(codex_limit_reset(never, now), None, "{never}");
        }
    }

    fn ask(id: &str) -> Entry {
        Entry::Ask(Ask {
            request_id: id.into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            input: Value::Null,
            suggestions: Value::Null,
            answer: None,
            agent: None,
        })
    }

    #[test]
    fn an_answer_goes_to_the_latest_request_of_its_id() {
        let mut t = Transcript { entries: vec![ask("r"), ask("r")], ..Default::default() };
        t.set_answer("r", Answer::Allow);
        assert!(matches!(&t.entries[..], [Entry::Ask(Ask { answer: None, .. }), Entry::Ask(Ask { answer: Some(Answer::Allow), .. })]));
    }
}
