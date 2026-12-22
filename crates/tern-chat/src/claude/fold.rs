//! Folding Claude Code's stream-json frames (and its saved `.jsonl`) into
//! a chat's [`Transcript`].

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};

use crate::model::*;

/// What folding Claude's frames keeps beside the transcript.
#[derive(Debug, Default)]
pub struct ClaudeFold {
    /// How full the context window is, from the frames' usage.
    pub(crate) meter: tern_bridge::context::Meter,
    /// The streamed message's blocks: block index to entry.
    blocks: HashMap<u64, usize>,
    /// The entries streamed for each message, and how many of them its
    /// whole `assistant` frames (one per block) have settled.
    streamed: HashMap<String, (Vec<usize>, usize)>,
    /// The message streaming now.
    stream_msg: Option<String>,
    /// Tool calls by id.
    tools: HashMap<String, usize>,
    /// Permission requests by request id.
    asks: HashMap<String, usize>,
    /// The ids of the messages sent from here, so their replays aren't shown twice.
    pub(crate) sent: HashSet<String>,
    /// The chat's questions to Claude waiting for their answer, by request id.
    pub(crate) controls: HashMap<String, crate::Control>,
    /// The rate limit's last status (`allowed`, `allowed_warning`,
    /// `rejected`), to tell only a change.
    rate_limit: Option<String>,
    /// When the frame folding in was written: its own time, else now.
    at: Option<u64>,
    /// The frame's own id (`uuid`), if it has one.
    uuid: Option<String>,
    /// It folds a subagent's own conversation: its frames all name the call
    /// that started it, and its saved lines are a "sidechain".
    child: bool,
    /// The folds of the subagents' conversations, by the call that started each.
    children: HashMap<String, ClaudeFold>,
    /// The commands running in the background, by task id: their news is told.
    background_commands: HashSet<String>,
}

impl ClaudeFold {
    /// Fold `v` into `t`; the reply a control request needs when the chat
    /// doesn't answer it itself.
    pub fn apply(&mut self, t: &mut Transcript, v: &Value) -> Option<Value> {
        Folder { t, f: self }.apply(v)
    }

    /// [`Self::apply`] for one line Claude wrote.
    pub fn apply_line(&mut self, t: &mut Transcript, line: &str) -> Option<Value> {
        Folder { t, f: self }.apply_line(line)
    }

    /// `by` entries were put before those it folded: what it points at moved.
    pub(crate) fn shift(&mut self, by: usize) {
        self.blocks.values_mut().for_each(|i| *i += by);
        self.streamed.values_mut().flat_map(|(ixs, _)| ixs.iter_mut()).for_each(|i| *i += by);
        self.tools.values_mut().for_each(|i| *i += by);
        self.asks.values_mut().for_each(|i| *i += by);
    }

    /// Nothing streams any more.
    pub fn settle(&mut self, t: &mut Transcript) {
        Folder { t, f: self }.settle();
    }

    /// A saved conversation, read from its `.jsonl` (see
    /// [`crate::transcript_path`]), up to the lines saved at or after
    /// `before` (ms since the Unix epoch: those of a program still running,
    /// which it replays), with `extra` lines (ms since the Unix epoch,
    /// frame) Claude doesn't save, e.g. MCP forms (see [`read_record`]),
    /// each where its time puts it.
    pub fn load(&mut self, path: &Path, before: Option<u64>, mut extra: Vec<(u64, Value)>) -> std::io::Result<Transcript> {
        let text = std::fs::read_to_string(path)?;
        let mut t = Transcript { title: super::launch::given_title(&text), ..Default::default() };
        let mut f = Folder { t: &mut t, f: self };
        extra.retain(|(ms, _)| before.is_none_or(|b| *ms < b));
        extra.sort_by_key(|(ms, _)| *ms);
        let mut extra = extra.into_iter().peekable();
        // The saved lines have no `result`: each turn ends where the next
        // user message starts, after as long as its lines' timestamps span.
        let mut turn: Option<(u64, u64)> = None;
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let at = v.get("timestamp").and_then(Value::as_str).and_then(timestamp_ms);
            if let (Some(before), Some(at)) = (before, at)
                && at >= before
            {
                break;
            }
            if let Some(at) = at {
                while let Some((_, v)) = extra.next_if(|(ms, _)| *ms <= at) {
                    f.apply(&v);
                }
            }
            // What came in while a turn ran (a message the user sent then, a
            // background task's end) is saved as a queued command: the user
            // message it was, live. It goes on with the turn.
            let queued = queued_message(&v);
            let v = queued.unwrap_or(v);
            // The rest are Claude's own records (titles, file snapshots,
            // requests made), not the conversation.
            if !matches!(v.get("type").and_then(Value::as_str), Some("user" | "assistant" | "system")) {
                continue;
            }
            let users = f.t.entries.iter().filter(|e| matches!(e, Entry::User { .. })).count();
            let len = f.t.entries.len();
            f.apply(&v);
            let started = !queued_in_turn(&v) && f.t.entries.iter().filter(|e| matches!(e, Entry::User { .. })).count() > users;
            if started {
                if let Some((from, to)) = turn.take() {
                    f.t.entries.insert(len, Entry::TurnEnd(TurnEnd { ms: to.saturating_sub(from), interrupted: false, error: None }));
                    f.reindex();
                }
                turn = at.map(|a| (a, a));
            } else if let (Some((_, to)), Some(a)) = (turn.as_mut(), at) {
                *to = a;
            }
        }
        for (_, v) in extra {
            f.apply(&v);
        }
        if let Some((from, to)) = turn {
            f.t.entries.push(Entry::TurnEnd(TurnEnd { ms: to.saturating_sub(from), interrupted: false, error: None }));
        }
        f.settle();
        // Each subagent's conversation is saved apart, by its task id.
        let dir = path.with_extension("").join("subagents");
        load_agents(&dir, &mut t, &mut self.children, before);
        Ok(t)
    }
}

/// The user message a saved `queued_command` attachment `v` was, as the
/// live stream replays it.
fn queued_message(v: &Value) -> Option<Value> {
    let a = v.get("attachment").filter(|_| v.get("type").and_then(Value::as_str) == Some("attachment"))?;
    if a.get("type").and_then(Value::as_str) != Some("queued_command") {
        return None;
    }
    let content = a.get("prompt").filter(|p| p.is_string() || p.is_array())?.clone();
    let mut m = serde_json::json!({ "type": "user", "message": { "role": "user", "content": content }, "queued": true });
    for k in ["timestamp", "uuid"] {
        if let Some(x) = v.get(k) {
            m[k] = x.clone();
        }
    }
    Some(m)
}

fn queued_in_turn(v: &Value) -> bool {
    v.get("queued").and_then(Value::as_bool) == Some(true)
}

/// Read the saved conversations of `t`'s subagents (and theirs) from `dir`,
/// as `agent-<task id>.jsonl` with what it was in `agent-<task id>.meta.json`.
fn load_agents(dir: &Path, t: &mut Transcript, folds: &mut HashMap<String, ClaudeFold>, before: Option<u64>) {
    for a in &mut t.agents {
        let Some(id) = a.task_id.clone() else { continue };
        if let Ok(meta) = std::fs::read_to_string(dir.join(format!("agent-{id}.meta.json")))
            && let Ok(meta) = serde_json::from_str::<Value>(&meta)
        {
            let s = |k: &str| meta.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            a.kind = a.kind.take().or_else(|| s("agentType"));
            a.model = a.model.take().or_else(|| s("model"));
            if a.title.is_empty() {
                a.title = s("description").unwrap_or_default();
            }
        }
        if !a.transcript.entries.iter().any(|e| !matches!(e, Entry::TurnEnd(_)))
            && let Ok(text) = std::fs::read_to_string(dir.join(format!("agent-{id}.jsonl")))
        {
            // Its end goes after what it did.
            a.transcript.entries.clear();
            let fold = folds.entry(a.tool_id.clone()).or_insert_with(|| ClaudeFold { child: true, ..Default::default() });
            let mut f = Folder { t: &mut a.transcript, f: fold };
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                if !matches!(v.get("type").and_then(Value::as_str), Some("user" | "assistant" | "system")) {
                    continue;
                }
                if let (Some(before), Some(at)) = (before, v.get("timestamp").and_then(Value::as_str).and_then(timestamp_ms))
                    && at >= before
                {
                    break;
                }
                f.frame(&v);
            }
            f.settle();
        }
        a.transcript.busy = a.state.live();
        if !a.state.live() && !a.transcript.entries.iter().any(|e| matches!(e, Entry::TurnEnd(_))) {
            let state = a.state;
            a.state = AgentState::Running;
            a.settle(state, None);
        }
        load_agents(dir, &mut a.transcript, folds, before);
    }
}

/// A transcript and the fold's state, while a frame folds in.
struct Folder<'a> {
    t: &'a mut Transcript,
    f: &'a mut ClaudeFold,
}

impl Folder<'_> {
    /// The conversation was cleared: what it showed goes.
    fn clear(&mut self) {
        self.t.entries.clear();
        self.t.history = 0;
        self.t.handoff = Some(None);
        self.t.title = None;
        self.t.suggestion = None;
        self.t.cleared = true;
        self.t.version += 1;
        self.f.blocks.clear();
        self.f.streamed.clear();
        self.f.stream_msg = None;
        self.f.tools.clear();
        self.f.asks.clear();
        self.t.agents.clear();
        self.t.background.clear();
        self.f.children.clear();
    }

    /// Find tools and requests again after entries moved.
    fn reindex(&mut self) {
        self.f.tools.clear();
        self.f.asks.clear();
        for (i, e) in self.t.entries.iter().enumerate() {
            match e {
                Entry::Tool(t) => {
                    self.f.tools.insert(t.id.clone(), i);
                },
                Entry::Ask(a) => {
                    self.f.asks.insert(a.request_id.clone(), i);
                },
                Entry::Elicit(e) => {
                    self.f.asks.insert(e.request_id.clone(), i);
                },
                _ => {},
            }
        }
    }

    /// Fold in one frame. Returns the reply a control request needs when
    /// the chat doesn't answer it itself (one it doesn't handle).
    pub(crate) fn apply(&mut self, v: &Value) -> Option<Value> {
        // A long command's heartbeat (every 30 s): its `parent_tool_use_id`
        // names the command's own call, not a subagent's. It tells nothing
        // the call's line doesn't.
        if v.get("type").and_then(Value::as_str) == Some("tool_progress") {
            return None;
        }
        // A subagent's own messages go to its conversation.
        if let Some(parent) = v.get("parent_tool_use_id").and_then(Value::as_str) {
            if !self.f.child {
                self.subagent_frame(parent, v);
                return None;
            }
        } else if v.get("isSidechain").and_then(Value::as_bool) == Some(true) && !self.f.child {
            // An older CLI saved them in the conversation's own file, with
            // nothing to tell which call they belong to.
            return None;
        }
        self.frame(v)
    }

    /// A frame of subagent `parent` (the call that started it): folded
    /// into its own conversation.
    fn subagent_frame(&mut self, parent: &str, v: &Value) {
        self.t.version += 1;
        let at = frame_ms(v).unwrap_or_else(crate::now_ms);
        if self.t.agent(parent).is_none() {
            self.new_agent(parent, at);
        }
        let Some(agent) = self.t.agent_mut(parent) else { return };
        if v.get("type").and_then(Value::as_str) == Some("assistant")
            && let Some(model) = v.pointer("/message/model").and_then(Value::as_str).filter(|m| !m.is_empty() && *m != "<synthetic>")
        {
            agent.model = Some(model.to_owned());
        }
        let fold = self.f.children.entry(parent.to_owned()).or_insert_with(|| ClaudeFold { child: true, ..Default::default() });
        Folder { t: &mut agent.transcript, f: fold }.frame(v);
        agent.transcript.busy = agent.state.live();
    }

    /// Note the subagent call `tool_id` started, in the conversation that
    /// holds the call (this one, or a subagent's), as the call tells it.
    fn new_agent(&mut self, tool_id: &str, at: u64) {
        let holder = match self.t.holder_of_mut(tool_id) {
            Some(h) => h,
            None => &mut *self.t,
        };
        let input = holder.tool(tool_id).map(|t| t.input.clone()).unwrap_or(Value::Null);
        let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        // A forked slash command's agent has no call: its frames name it.
        let title = s("description").unwrap_or_else(|| match tool_id.strip_prefix("forked-command-") {
            Some(name) => format!("/{name}"),
            None => "Subagent".to_owned(),
        });
        holder.agents.push(Subagent {
            tool_id: tool_id.to_owned(),
            title,
            kind: s("subagent_type"),
            prompt: s("prompt").unwrap_or_default(),
            model: s("model").filter(|m| m != "inherit"),
            background: input.get("run_in_background").and_then(Value::as_bool) == Some(true),
            started: Some(at),
            transcript: Transcript { busy: true, ..Default::default() },
            ..Default::default()
        });
    }

    /// A task's news (`task_started`, `task_progress`, `task_updated`,
    /// `task_notification`): a subagent's goes to its card, a background
    /// command's ending is told; none is a line of its own.
    fn task(&mut self, subtype: &str, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let at = frame_ms(v).unwrap_or_else(crate::now_ms);
        let task_id = s("task_id").unwrap_or_default().to_owned();
        let tool_id = s("tool_use_id").map(str::to_owned);
        let kind = s("task_type");
        // An older CLI gives no task type, only the subagent's.
        let agentish = kind.map_or_else(|| s("subagent_type").is_some(), crate::is_agent_task);
        let known = |t: &Transcript| t.agent_by_task(&task_id).map(|a| a.tool_id.clone());
        let agent_tool = match known(self.t) {
            Some(id) => Some(id),
            None if subtype == "task_started" && agentish => match tool_id.clone() {
                Some(id) => {
                    if self.t.agent(&id).is_none() {
                        self.new_agent(&id, at);
                    }
                    Some(id)
                },
                None => None,
            },
            None => tool_id.clone().filter(|id| self.t.agent(id).is_some()),
        };
        let Some(agent_tool) = agent_tool else {
            // A command's.
            match subtype {
                "task_started" => {
                    let quiet = ["ambient", "skip_transcript"].iter().any(|k| v.get(*k).and_then(Value::as_bool) == Some(true));
                    if tool_id.is_none() && !quiet {
                        // A task of its own, no call's: told.
                        if let Some(d) = s("description") {
                            self.t.entries.push(Entry::Notice { text: d.to_owned(), error: false });
                        }
                    } else if v.get("is_backgrounded").and_then(Value::as_bool) == Some(true) {
                        self.f.background_commands.insert(task_id);
                    } else {
                        self.task_started(v);
                    }
                },
                // One of the agent's own that ran on in the background: its end is news.
                "task_notification" if self.f.background_commands.remove(&task_id) => {
                    if tool_id.as_deref().is_some_and(|id| self.t.tool(id).is_some())
                        && let Some(summary) = s("summary")
                    {
                        let error = matches!(s("status"), Some("failed"));
                        self.t.entries.push(Entry::Notice { text: summary.to_owned(), error });
                    }
                },
                _ => {},
            }
            return;
        };
        let Some(agent) = self.t.agent_mut(&agent_tool) else { return };
        let usage = v.get("usage");
        let n = |k: &str| usage.and_then(|u| u.get(k)).and_then(Value::as_u64);
        agent.tokens = n("total_tokens").or(agent.tokens);
        agent.tool_uses = n("tool_uses").or(agent.tool_uses);
        match subtype {
            "task_started" => {
                agent.task_id = Some(task_id).filter(|t| !t.is_empty()).or(agent.task_id.take());
                if let Some(d) = s("description") {
                    agent.title = d.to_owned();
                }
                agent.kind = s("subagent_type").map(str::to_owned).or(agent.kind.take());
                if let Some(p) = s("prompt") {
                    agent.prompt = p.to_owned();
                }
                agent.background = v.get("is_backgrounded").and_then(Value::as_bool).unwrap_or(agent.background);
                agent.started = agent.started.or(Some(at));
            },
            "task_progress" => {
                if agent.state.live() {
                    agent.progress = s("description").or_else(|| s("summary")).map(str::to_owned).or(agent.progress.take());
                }
            },
            "task_updated" => {
                let patch = v.get("patch");
                let status = patch.and_then(|p| p.get("status")).and_then(Value::as_str).and_then(AgentState::parse);
                let end = patch.and_then(|p| p.get("end_time")).and_then(Value::as_u64);
                if let Some(state) = status.filter(|s| !s.live()) {
                    agent.settle(state, end.or(Some(at)));
                }
            },
            "task_notification" => {
                let state = s("status").and_then(AgentState::parse).unwrap_or(AgentState::Completed);
                agent.ms = n("duration_ms").or(agent.ms);
                // A summary that only says its name again (a stop's) is no report.
                if agent.result.is_none()
                    && let Some(summary) = s("summary").filter(|s| *s != agent.title && s.strip_prefix('/') != Some(&agent.title))
                {
                    agent.result = Some(summary.to_owned());
                }
                let news = agent.background;
                agent.settle(state, Some(at));
                // A background subagent's end is news in the conversation
                // that started it, as Claude wakes to it.
                if news {
                    let holder = match self.t.holder_of_mut(&agent_tool) {
                        Some(h) => h,
                        None => &mut *self.t,
                    };
                    if !holder.entries.iter().any(|e| matches!(e, Entry::AgentNews { tool_id, .. } if *tool_id == agent_tool)) {
                        holder.entries.push(Entry::AgentNews { tool_id: agent_tool, state, at: Some(at) });
                        holder.version += 1;
                    }
                }
            },
            _ => {},
        }
    }

    /// Fold in a frame of this conversation.
    fn frame(&mut self, v: &Value) -> Option<Value> {
        self.t.version += 1;
        self.f.at = Some(frame_ms(v).unwrap_or_else(crate::now_ms));
        self.f.uuid = v.get("uuid").and_then(Value::as_str).map(str::to_owned);
        self.f.meter.read(v);
        self.t.context = self.f.meter.reading();
        let Some(kind) = v.get("type").and_then(Value::as_str) else {
            self.raw("A message without a type".into(), v);
            return None;
        };
        match kind {
            "system" => self.system(v),
            "stream_event" => self.stream(v.get("event")?),
            "assistant" => self.assistant(v),
            "user" => self.user(v),
            "result" => self.result(v),
            "control_request" => return self.control_request(v),
            "control_response" => self.control_response(v.get("response")?),
            "control_cancel_request" => {
                let id = v.get("request_id").and_then(Value::as_str)?;
                self.t.set_answer(id, Answer::Withdrawn);
            },
            "rate_limit_event" => self.rate_limit(v),
            // Its guess at the user's next message, a moment after a turn:
            // too late once another one runs.
            "prompt_suggestion" => {
                let text = v.get("suggestion").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
                self.t.suggestion = text.filter(|_| !self.t.busy).map(str::to_owned);
            },
            "auth_status" => {
                let lines: Vec<&str> = v.get("output").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                let error = v.get("error").and_then(Value::as_str).filter(|e| !e.is_empty());
                let text = error.map(str::to_owned).unwrap_or_else(|| lines.join("\n"));
                if !text.trim().is_empty() {
                    self.t.entries.push(Entry::Notice { text, error: error.is_some() });
                }
            },
            // How queued messages stand, and a running tool's heartbeat: the
            // chat shows the turn working its own way.
            "command_lifecycle" | "keep_alive" | "tool_progress" => {},
            // `/clear`: a fresh conversation (its `init` follows), shown
            // empty as in Claude's own screen.
            "conversation_reset" => self.clear(),
            other => self.raw(format!("A message of type “{other}”"), v),
        }
        None
    }

    /// [`Self::apply`] for one line Claude wrote: a line that isn't JSON is
    /// shown as it is (lines in a row go together).
    pub(crate) fn apply_line(&mut self, line: &str) -> Option<Value> {
        if line.trim().is_empty() {
            return None;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            // It answers: a turn runs, also one the chat didn't start (the
            // daemon's handoff, a background task's news).
            let sub = v.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
            if !sub && matches!(v.get("type").and_then(Value::as_str), Some("assistant" | "stream_event")) {
                self.t.busy = true;
                self.t.suggestion = None;
            }
            return self.apply(&v);
        }
        self.t.version += 1;
        match self.t.entries.last_mut() {
            Some(Entry::Raw { title, body }) if title == NOT_JSON => {
                body.push('\n');
                body.push_str(line);
            },
            _ => self.t.entries.push(Entry::Raw { title: NOT_JSON.into(), body: line.to_owned() }),
        }
        None
    }

    /// A rate limit near or reached: told once each time it changes.
    fn rate_limit(&mut self, v: &Value) {
        let info = v.get("rate_limit_info");
        let status = info.and_then(|i| i.get("status")).and_then(Value::as_str).unwrap_or("allowed").to_owned();
        if self.f.rate_limit.as_deref() == Some(status.as_str()) {
            return;
        }
        let first = self.f.rate_limit.replace(status.clone()).is_none();
        let kind = info.and_then(|i| i.get("rateLimitType")).and_then(Value::as_str).unwrap_or("usage").replace('_', " ");
        let text = match status.as_str() {
            "allowed" if first => return,
            "allowed" => format!("The {kind} limit is clear again"),
            "allowed_warning" => match info.and_then(|i| i.get("utilization")).and_then(Value::as_f64) {
                Some(u) => format!("Near the {kind} limit ({:.0}% used)", if u <= 1.0 { u * 100.0 } else { u }),
                None => format!("Near the {kind} limit"),
            },
            "rejected" => format!("The {kind} limit is reached"),
            other => format!("Rate limit: {other} ({kind})"),
        };
        match status.as_str() {
            "allowed" => self.t.limit = None,
            "rejected" => {
                let resets_at = info.and_then(|i| i.get("resetsAt")).and_then(Value::as_u64).map(|s| s * 1000);
                self.t.limit = Some(crate::LimitHit { resets_at, text: text.clone() });
            },
            _ => {},
        }
        self.t.entries.push(Entry::Notice { error: status == "rejected", text });
    }

    /// Show `v` as it came, called `title`.
    fn raw(&mut self, title: String, v: &Value) {
        self.t.entries.push(raw_entry(title, v));
    }

    /// A command of a tool call runs as a task: its output file holds what
    /// it prints (see [`super::task_tail`]). One sent to the background goes
    /// on past its call, and older Claude Code builds say nothing of it.
    fn task_started(&mut self, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
        if s("task_type") != "local_bash" || v.get("is_backgrounded").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let (id, session, task) = (s("tool_use_id"), s("session_id"), s("task_id"));
        if session.is_empty() || task.is_empty() {
            return;
        }
        if let Some(Entry::Tool(tool)) = self.t.entries.iter_mut().rev().find(|e| matches!(e, Entry::Tool(t) if t.id == id)) {
            tool.task = Some((session.to_owned(), task.to_owned()));
        }
    }

    fn system(&mut self, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match v.get("subtype").and_then(Value::as_str) {
            Some("init") => {
                self.t.session_id = s("session_id").or(self.t.session_id.take());
                self.t.model = s("model");
                self.t.permission_mode = s("permissionMode");
                self.t.fast = fast_state(v).or(self.t.fast.take());
            },
            Some("compact_boundary") => {
                let how = v.pointer("/compact_metadata/trigger").and_then(Value::as_str);
                let before = v.pointer("/compact_metadata/pre_tokens").and_then(Value::as_u64);
                let text = match (how, before) {
                    (Some(how), Some(n)) => format!("Context compacted ({how}, from {}k tokens)", n / 1000),
                    (Some(how), None) => format!("Context compacted ({how})"),
                    _ => "Context compacted".to_owned(),
                };
                self.t.entries.push(Entry::Notice { text, error: false });
            },
            Some("commands_changed") => {
                if let Some(Value::Array(commands)) = v.get("commands") {
                    self.t.commands = command_list(commands);
                }
            },
            Some("hook_response") => {
                if v.get("outcome").and_then(Value::as_str).is_some_and(|o| o != "success") {
                    let name = v.get("hook_name").and_then(Value::as_str).unwrap_or("A hook");
                    let out = ["stderr", "stdout", "output"]
                        .iter()
                        .filter_map(|k| v.get(*k).and_then(Value::as_str))
                        .find(|t| !t.trim().is_empty());
                    let text = match out {
                        Some(out) => format!("{name} failed: {}", out.trim()),
                        None => format!("{name} failed"),
                    };
                    self.t.entries.push(Entry::Notice { text, error: true });
                }
            },
            Some("stop_hook_summary") => {
                for e in v.get("hookErrors").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    self.t.entries.push(Entry::Notice { text: format!("Stop hook: {e}"), error: false });
                }
            },
            Some("api_retry") => {
                let n = |k: &str| v.get(k).and_then(Value::as_u64).map_or("?".to_owned(), |n| n.to_string());
                let why = v.get("error").map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned)).unwrap_or_default();
                let text = format!("Retrying after an API error (attempt {} of {}) {why}", n("attempt"), n("max_retries"));
                self.t.entries.push(Entry::Notice { text: text.trim().to_owned(), error: false });
            },
            Some("api_error") => {
                let why = v.get("error").map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned)).unwrap_or_default();
                self.t.entries.push(Entry::Notice { text: format!("API error: {why}"), error: true });
            },
            Some("permission_denied") => {
                let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("A tool");
                let text = v
                    .get("message")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("{tool} was denied"), |m| format!("{tool} was denied: {m}"));
                self.t.entries.push(Entry::Notice { text, error: true });
            },
            Some("memory_saved") => {
                let paths: Vec<&str> =
                    v.get("writtenPaths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                self.t.entries.push(Entry::Notice { text: format!("Saved to memory: {}", paths.join(", ")), error: false });
            },
            // Progress the chat shows its own way (working, hooks and tasks
            // running, thinking), and the saved files' bookkeeping.
            Some(
                "status"
                | "hook_started"
                | "hook_progress"
                | "turn_duration"
                | "thinking_tokens"
                | "session_state_changed"
                | "files_persisted"
                | "elicitation_complete"
                // The name the chat gave it.
                | "session_title_changed",
            ) => {},
            // Work a tool call runs: a subagent, a command.
            Some(subtype @ ("task_started" | "task_progress" | "task_updated" | "task_notification")) => self.task(subtype, v),
            Some("background_tasks_changed") => {
                let tasks = v.get("tasks").and_then(Value::as_array).into_iter().flatten();
                self.t.background = tasks
                    .filter(|t| t.get("ambient").and_then(Value::as_bool) != Some(true))
                    .filter_map(|t| {
                        let s = |k: &str| t.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
                        let task_id = s("task_id");
                        (!task_id.is_empty()).then(|| BackgroundTask {
                            task_id,
                            kind: s("task_type"),
                            description: s("description"),
                            started: t.get("start_time").and_then(Value::as_u64),
                        })
                    })
                    .collect();
            },
            subtype => match ["content", "text", "summary", "description"]
                .iter()
                .find_map(|k| v.get(*k).and_then(Value::as_str))
                .map(strip_command_tags)
            {
                // A slash command that printed nothing.
                Some(text) if text.is_empty() && subtype == Some("local_command") => {},
                Some(text) if !text.is_empty() => {
                    let error = v.get("level").and_then(Value::as_str) == Some("error");
                    self.t.entries.push(Entry::Notice { text, error });
                },
                _ => self.raw(format!("A system message “{}”", subtype.unwrap_or("?")), v),
            },
        }
    }

    fn stream(&mut self, ev: &Value) {
        let index = ev.get("index").and_then(Value::as_u64);
        match ev.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.f.stream_msg = ev.pointer("/message/id").and_then(Value::as_str).map(str::to_owned);
                self.f.blocks.clear();
            },
            Some("content_block_start") => {
                let (Some(index), Some(block)) = (index, ev.get("content_block")) else { return };
                let ix = self.push(new_entry(block, true, self.f.at));
                self.f.blocks.insert(index, ix);
                if let Some(msg) = &self.f.stream_msg {
                    self.f.streamed.entry(msg.clone()).or_default().0.push(ix);
                }
            },
            Some("content_block_delta") => {
                let (Some(&ix), Some(delta)) = (index.and_then(|i| self.f.blocks.get(&i)), ev.get("delta")) else { return };
                let piece = |k: &str| delta.get(k).and_then(Value::as_str).unwrap_or_default();
                match (self.t.entries.get_mut(ix), delta.get("type").and_then(Value::as_str)) {
                    (Some(Entry::Text { text, .. }), Some("text_delta")) => text.push_str(piece("text")),
                    (Some(Entry::Thinking { text, .. }), Some("thinking_delta")) => text.push_str(piece("thinking")),
                    (Some(Entry::Tool(t)), Some("input_json_delta")) => t.partial.push_str(piece("partial_json")),
                    _ => {},
                }
            },
            Some("content_block_stop") => {
                let Some(&ix) = index.and_then(|i| self.f.blocks.get(&i)) else { return };
                match self.t.entries.get_mut(ix) {
                    Some(Entry::Text { streaming, .. } | Entry::Thinking { streaming, .. }) => *streaming = false,
                    Some(Entry::Tool(t)) => {
                        if let Ok(input) = serde_json::from_str(&t.partial) {
                            t.input = input;
                        }
                    },
                    _ => {},
                }
            },
            // The whole message follows as an `assistant` frame.
            Some("message_delta" | "message_stop" | "ping") => {},
            Some("error") => {
                let text = ev.pointer("/error/message").and_then(Value::as_str).unwrap_or("The response stopped with an error");
                self.t.entries.push(Entry::Notice { text: text.to_owned(), error: true });
            },
            other => self.raw(format!("A stream event “{}”", other.unwrap_or("?")), ev),
        }
    }

    fn assistant(&mut self, v: &Value) {
        let msg = v.pointer("/message/id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else { return };
        for block in blocks {
            let whole = new_entry(block, false, self.f.at);
            // The entry its stream made, if it streamed.
            let streamed = self.f.streamed.get_mut(&msg).and_then(|(ixs, used)| {
                let ix = ixs.get(*used).copied()?;
                *used += 1;
                Some(ix)
            });
            match streamed {
                Some(ix) => {
                    if let (Some(Entry::Tool(t)), Entry::Tool(w)) = (self.t.entries.get_mut(ix), &whole) {
                        t.input = w.input.clone();
                    } else if let Some(e) = self.t.entries.get_mut(ix) {
                        *e = whole;
                    }
                },
                None => {
                    self.push(whole);
                },
            }
        }
    }

    /// Subagent call `tool_id` answered: with its `report` when it ended,
    /// or that it runs on in the background (`meta` tells which).
    fn agent_result(&mut self, tool_id: &str, report: Option<String>, error: bool, meta: Option<&Value>) {
        let at = self.f.at.unwrap_or_else(crate::now_ms);
        if self.t.agent(tool_id).is_none() {
            self.new_agent(tool_id, at);
        }
        let Some(a) = self.t.agent_mut(tool_id) else { return };
        let m = |k: &str| meta.and_then(|m| m.get(k));
        let s = |k: &str| m(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        let n = |k: &str| m(k).and_then(Value::as_u64);
        a.task_id = a.task_id.take().or_else(|| s("agentId"));
        a.kind = a.kind.take().or_else(|| s("agentType"));
        a.model = s("resolvedModel").or(a.model.take());
        a.tokens = n("totalTokens").or(a.tokens);
        a.tool_uses = n("totalToolUseCount").or(a.tool_uses);
        if m("isAsync").and_then(Value::as_bool) == Some(true) || s("status").as_deref() == Some("async_launched") {
            a.background = true;
            return;
        }
        a.ms = n("totalDurationMs").or(a.ms);
        if report.is_some() {
            a.result = report;
        }
        let state = match s("status").as_deref().and_then(AgentState::parse) {
            _ if error => AgentState::Failed,
            Some(state) if !state.live() => state,
            _ => AgentState::Completed,
        };
        a.settle(state, Some(at));
    }

    fn user(&mut self, v: &Value) {
        let uuid = v.get("uuid").and_then(Value::as_str).unwrap_or_default();
        if self.f.sent.contains(uuid) || v.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        // The CLI's own words as the user, live (a skill's text, a hook's
        // feedback): what a saved line calls `isMeta`.
        let synthetic = v.get("isSynthetic").and_then(Value::as_bool) == Some(true);
        // What the tool reported besides its text: `tool_use_result` in the
        // stream, `toolUseResult` in the saved lines.
        let meta = v.get("tool_use_result").or_else(|| v.get("toolUseResult"));
        match v.pointer("/message/content") {
            Some(Value::String(text)) => self.user_text(text, Vec::new(), synthetic),
            Some(Value::Array(blocks)) => {
                let mut text = String::new();
                let mut images = Vec::new();
                // Parts it can't show go after the message they came with.
                let mut extra = Vec::new();
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("tool_result") => {
                            let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or_default();
                            let error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            let out = result_text(b.get("content"));
                            match self.f.tools.get(id).and_then(|&i| self.t.entries.get_mut(i)) {
                                Some(Entry::Tool(t)) if crate::summary::is_agent_tool(&t.name) => {
                                    let report = agent_report(&out, meta);
                                    t.result = Some(report.clone().unwrap_or_else(|| "Running in the background".to_owned()));
                                    t.error = error;
                                    self.agent_result(id, report, error, meta);
                                },
                                Some(Entry::Tool(t)) => {
                                    t.result = Some(out);
                                    t.error = error;
                                    t.patch = meta.and_then(crate::summary::result_patch);
                                    t.images = result_images(b.get("content"));
                                },
                                _ => extra.push(raw_entry("The result of a tool call not shown here".into(), b)),
                            }
                        },
                        Some("text") => {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(b.get("text").and_then(Value::as_str).unwrap_or_default());
                        },
                        Some("image") => match UserImage::from_block(b) {
                            Some(image) => images.push(image),
                            None => extra.push(raw_entry("An image this chat can't draw".into(), b)),
                        },
                        other => extra.push(raw_entry(format!("Content of type “{}”", other.unwrap_or("?")), b)),
                    }
                }
                if !text.is_empty() || !images.is_empty() {
                    self.user_text(&text, images, synthetic);
                }
                self.t.entries.extend(extra);
            },
            Some(other) => self.raw("A user message of another shape".into(), other),
            None => {},
        }
    }

    /// A user message from the CLI: a replay of one typed elsewhere, a saved
    /// one, or a line the CLI writes as the user (an interruption).
    /// `synthetic`: nobody typed it, so it never shows as a message.
    fn user_text(&mut self, text: &str, images: Vec<UserImage>, synthetic: bool) {
        self.t.suggestion = None;
        let t = text.trim();
        if t.starts_with("[Request interrupted") {
            self.t.entries.push(Entry::Notice { text: "Interrupted".into(), error: false });
            return;
        }
        // Notes the CLI writes for the model, not for the user.
        if ["<system-reminder", "<local-command-caveat", "Caveat:"].iter().any(|p| t.starts_with(p)) {
            return;
        }
        // A slash command the user ran, or a shell command (`!`): what was typed.
        if let Some(name) = tag(t, "command-name") {
            let args = tag(t, "command-args").unwrap_or_default();
            let typed = if args.is_empty() { name.to_owned() } else { format!("{name} {args}") };
            self.t.entries.push(Entry::User { text: typed, images, at: self.f.at, id: self.f.uuid.clone() });
            return;
        }
        if let Some(cmd) = tag(t, "bash-input") {
            self.t.entries.push(Entry::User { text: format!("! {cmd}"), images, at: self.f.at, id: self.f.uuid.clone() });
            return;
        }
        // What a command printed.
        if t.starts_with("<local-command-") || t.starts_with("<bash-") {
            let error = t.starts_with("<local-command-stderr") || t.starts_with("<bash-stderr");
            let out = strip_command_tags(t);
            if !out.is_empty() {
                self.t.entries.push(Entry::Notice { text: out, error });
            }
            return;
        }
        // A background subagent's news: by its card.
        if t.starts_with("<task-notification")
            && let Some(tool_id) =
                tag(t, "tool-use-id").filter(|id| self.t.tool(id).is_some_and(|c| crate::summary::is_agent_tool(&c.name)))
        {
            let tool_id = tool_id.to_owned();
            let state = tag(t, "status").and_then(AgentState::parse).unwrap_or(AgentState::Completed);
            let at = self.f.at;
            if self.t.agent(&tool_id).is_none() {
                self.new_agent(&tool_id, at.unwrap_or_else(crate::now_ms));
            }
            if let Some(a) = self.t.agent_mut(&tool_id) {
                a.background = true;
                if a.result.is_none() {
                    a.result = tag(t, "result").or_else(|| tag(t, "summary")).map(str::to_owned);
                }
                if a.task_id.is_none() {
                    a.task_id = tag(t, "task-id").map(str::to_owned);
                }
                a.settle(state, at);
            }
            // Live, its `task_notification` told it already.
            if !self.t.entries.iter().any(|e| matches!(e, Entry::AgentNews { tool_id: id, .. } if *id == tool_id)) {
                self.t.entries.push(Entry::AgentNews { tool_id, state, at });
            }
            return;
        }
        // A background task's news, as its summary.
        if t.starts_with("<task-notification") {
            let text = tag(t, "summary").map_or_else(|| t.to_owned(), str::to_owned);
            self.t.entries.push(Entry::Notice { text, error: false });
            return;
        }
        if synthetic {
            return;
        }
        // A message after an agent switch shows as typed (see `crate::carry`).
        let text = crate::carry::without_context(text);
        self.t.entries.push(Entry::User { text: text.to_owned(), images, at: self.f.at, id: self.f.uuid.clone() });
    }

    fn result(&mut self, v: &Value) {
        let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or_default();
        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let reason = v.get("terminal_reason").and_then(Value::as_str);
        let errors: Vec<&str> = v.get("errors").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        // A stopped turn: the CLI says it was aborted (older ones only
        // that it ended during execution, with no errors).
        let interrupted = match reason {
            Some(r) => r.starts_with("aborted"),
            None => subtype == "error_during_execution" && errors.is_empty(),
        };
        let error = (!interrupted && (is_error || subtype != "success")).then(|| {
            let said = v.get("result").and_then(Value::as_str).filter(|r| !r.trim().is_empty());
            match (said, errors.is_empty()) {
                (Some(r), _) => r.to_owned(),
                (None, false) => errors.join("\n"),
                (None, true) => match subtype {
                    "error_max_turns" => "Stopped: the turn limit was reached".to_owned(),
                    "error_max_budget_usd" => "Stopped: the budget was reached".to_owned(),
                    _ => match reason {
                        Some(r) => format!("The turn ended with an error ({subtype}, {r})"),
                        None => format!("The turn ended with an error ({subtype})"),
                    },
                },
            }
        });
        // A turn the usage limit stopped: its line may say when it resets.
        if let Some(said) = error.as_deref()
            && let Some(resets_at) = crate::limit_line(said, chrono::Local::now())
        {
            let had = self.t.limit.take().and_then(|l| l.resets_at);
            self.t.limit = Some(crate::LimitHit { resets_at: resets_at.or(had), text: said.trim().to_owned() });
        }
        if let Some(path) = v.get("result").and_then(Value::as_str).and_then(tern_bridge::context::handoff_path) {
            self.t.handoff = Some(Some(path));
        }
        self.t.fast = fast_state(v).or(self.t.fast.take());
        let ms = v.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
        // The turn's end says it was stopped.
        if interrupted && matches!(self.t.entries.last(), Some(Entry::Notice { text, .. }) if text == "Interrupted") {
            self.t.entries.pop();
        }
        self.settle();
        self.t.entries.push(Entry::TurnEnd(TurnEnd { ms, interrupted, error }));
        self.t.busy = false;
    }

    /// Claude's answer to a request of the chat's (`initialize`), or a
    /// chat's answer to one of Claude's (replayed).
    fn control_response(&mut self, r: &Value) {
        let id = r.get("request_id").and_then(Value::as_str).unwrap_or_default();
        let body = r.get("response");
        if let Some(control) = self.f.controls.remove(id) {
            // The meter took in its answer (see `frame`); a CLI without it
            // names the size as the turn ends.
            if control == crate::Control::ContextUsage {
                return;
            }
            let reply = control_reply(control, r);
            self.t.replies.push(reply);
            self.t.version += 1;
            return;
        }
        if let Some(Value::Array(commands)) = body.and_then(|b| b.get("commands")) {
            let s = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
            self.t.commands = command_list(commands);
            if let Some(Value::Array(models)) = body.and_then(|b| b.get("models")) {
                self.t.models = models
                    .iter()
                    .map(|m| Model {
                        value: s(m, "value"),
                        name: s(m, "displayName"),
                        description: s(m, "description"),
                        efforts: m
                            .get("supportedEffortLevels")
                            .and_then(Value::as_array)
                            .filter(|_| m.get("supportsEffort").and_then(Value::as_bool) != Some(false))
                            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                            .unwrap_or_default(),
                        default_effort: None,
                        resolved: s(m, "resolvedModel"),
                        is_default: s(m, "value") == "default",
                        fast: m.get("supportsFastMode").and_then(Value::as_bool) == Some(true),
                    })
                    .filter(|m| !m.value.is_empty())
                    .collect();
            }
            if let Some(mode) = body.and_then(|b| b.get("current_permission_mode")).and_then(Value::as_str) {
                self.t.permission_mode = Some(mode.to_owned());
            }
            return;
        }
        // A replayed answer to a form.
        if let Some(Entry::Elicit(e)) = self.f.asks.get(id).and_then(|&i| self.t.entries.get(i))
            && e.answer.is_none()
        {
            let answer = match body.and_then(|b| b.get("action")).and_then(Value::as_str) {
                Some("accept") => ElicitAnswer::Accept(body.and_then(|b| b.get("content")).cloned().unwrap_or(Value::Null)),
                _ => ElicitAnswer::Decline,
            };
            self.t.set_elicit_answer(id, answer);
            return;
        }
        let s = |k: &str| body.and_then(|b| b.get(k));
        let answer = match s("behavior").and_then(Value::as_str) {
            Some("allow") if s("updatedPermissions").and_then(Value::as_array).is_some_and(|p| !p.is_empty()) => Answer::AllowSession,
            Some("allow") => Answer::Allow,
            Some("deny") => match s("message").and_then(Value::as_str).and_then(super::launch::denial_words) {
                Some(words) => Answer::DenyWith(words),
                None => Answer::Deny,
            },
            _ => return,
        };
        if matches!(self.f.asks.get(id).and_then(|&i| self.t.entries.get(i)), Some(Entry::Ask(a)) if a.answer.is_none()) {
            self.t.set_answer(id, answer);
        }
    }

    fn control_request(&mut self, v: &Value) -> Option<Value> {
        let id = v.get("request_id").and_then(Value::as_str)?.to_owned();
        let req = v.get("request")?;
        match req.get("subtype").and_then(Value::as_str) {
            Some("can_use_tool") => {
                let s = |k: &str| req.get(k).and_then(Value::as_str).map(str::to_owned);
                let ask = Ask {
                    request_id: id.clone(),
                    tool_name: s("tool_name").unwrap_or_default(),
                    tool_use_id: s("tool_use_id"),
                    input: req.get("input").cloned().unwrap_or_else(|| json!({})),
                    suggestions: req.get("permission_suggestions").cloned().unwrap_or(Value::Null),
                    answer: None,
                    agent: s("agent_id"),
                };
                let ix = self.push(Entry::Ask(ask));
                self.f.asks.insert(id, ix);
                None
            },
            // An MCP server asks the user for input.
            Some("elicitation") => {
                let s = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
                let schema = req.get("requested_schema");
                let required: Vec<&str> = schema
                    .and_then(|s| s.get("required"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let fields = schema
                    .and_then(|s| s.get("properties"))
                    .and_then(Value::as_object)
                    .map(|props| props.iter().map(|(name, p)| Field::parse(name, p, required.contains(&name.as_str()))).collect())
                    .unwrap_or_default();
                let url = (s("mode") == "url").then(|| s("url")).filter(|u| !u.is_empty());
                let e = Elicit { request_id: id.clone(), server: s("mcp_server_name"), message: s("message"), url, fields, answer: None };
                let ix = self.push(Entry::Elicit(e));
                self.f.asks.insert(id, ix);
                None
            },
            other => {
                self.raw(format!("A request this chat can't answer: “{}”", other.unwrap_or("?")), req);
                Some(json!({
                "type": "control_response",
                "response": { "subtype": "error", "request_id": id, "error": format!("unsupported request {}", other.unwrap_or("?")) },
                }))
            },
        }
    }

    fn push(&mut self, e: Entry) -> usize {
        if let Entry::Tool(t) = &e {
            self.f.tools.insert(t.id.clone(), self.t.entries.len());
        }
        self.t.entries.push(e);
        self.t.entries.len() - 1
    }

    /// Nothing streams any more (see [`Transcript::settle`]).
    pub(crate) fn settle(&mut self) {
        self.t.settle();
        self.f.blocks.clear();
        self.f.stream_msg = None;
    }
}

/// The entry a content block starts.
fn new_entry(block: &Value, streaming: bool, at: Option<u64>) -> Entry {
    let s = |k: &str| block.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    match block.get("type").and_then(Value::as_str).unwrap_or_default() {
        "text" => Entry::Text { text: with_citations(s("text"), block), streaming, at },
        "thinking" => Entry::Thinking { text: s("thinking"), streaming },
        "tool_use" => Entry::Tool(Tool { id: s("id"), ..Tool::new(s("name"), block.get("input").cloned().unwrap_or_else(|| json!({}))) }),
        "redacted_thinking" => raw_entry("Thinking, redacted".into(), block),
        other => raw_entry(format!("Content of type “{other}”"), block),
    }
}

/// The lines a chat's record holds (`{"ms": …, "line": …}` each, as the
/// daemon writes them): for [`ClaudeFold::load`]. None when there is
/// no record.
pub fn read_record(path: &Path) -> Vec<(u64, Value)> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| Some((v.get("ms")?.as_u64()?, v.get("line")?.clone())))
        .collect()
}

/// The title of the lines Claude wrote that aren't JSON.
const NOT_JSON: &str = "Output that isn't JSON";

fn raw_entry(title: String, v: &Value) -> Entry {
    Entry::Raw { title, body: serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()) }
}

/// `text` with the sources it cites (a text block's `citations`) after it.
fn with_citations(text: String, block: &Value) -> String {
    let Some(Value::Array(cites)) = block.get("citations") else { return text };
    let mut seen = HashSet::new();
    let sources: Vec<String> = cites
        .iter()
        .filter_map(|c| {
            let url = c.get("url").and_then(Value::as_str);
            let title = c.get("title").and_then(Value::as_str).or(url).or_else(|| c.get("document_title").and_then(Value::as_str))?;
            seen.insert((title, url)).then(|| match url {
                Some(url) => format!("- [{title}]({url})"),
                None => format!("- {title}"),
            })
        })
        .collect();
    if sources.is_empty() { text } else { format!("{text}\n\nSources:\n{}", sources.join("\n")) }
}

/// The slash commands of an `initialize` answer or a `commands_changed`.
fn command_list(commands: &[Value]) -> Vec<(String, String)> {
    let s = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    commands.iter().map(|c| (s(c, "name"), s(c, "description"))).filter(|c| !c.0.is_empty()).collect()
}

/// The text inside `<name>…</name>` in `text`, trimmed.
/// A subagent's report, from its call's result `out` and what came with it
/// (`meta`): the report's own text, without the words Claude Code wraps it
/// in for the agent. None while it runs on in the background.
fn agent_report(out: &str, meta: Option<&Value>) -> Option<String> {
    if meta.and_then(|m| m.get("isAsync")).and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get("status")).and_then(Value::as_str) == Some("async_launched")
        || out.trim_start().starts_with("Async agent launched")
    {
        return None;
    }
    let own: Vec<&str> = meta
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    if !own.is_empty() {
        return Some(own.join("\n").trim().to_owned());
    }
    Some(handback_text(out))
}

/// A subagent's report as the agent reads it, as T3 Code cleans it: the
/// tools-used note, the hand-back frame (its lines indented by two), and
/// the usage and `agentId:` lines at its end go.
pub(crate) fn handback_text(out: &str) -> String {
    let mut text = out.to_owned();
    if let (Some(a), Some(b)) = (text.find("<tools-used-before-summary>"), text.find("</tools-used-before-summary>"))
        && a < b
    {
        text.replace_range(a..b + "</tools-used-before-summary>".len(), "");
    }
    if let Some(at) = text.rfind("[Subagent hand-back]") {
        let rest = &text[at..];
        let body = match rest.find("The report follows:") {
            Some(f) => &rest[f + "The report follows:".len()..],
            None => rest.split_once('\n').map_or("", |(_, b)| b),
        };
        text = body.lines().map(|l| l.strip_prefix("  ").unwrap_or(l)).collect::<Vec<_>>().join("\n");
    }
    if let Some(at) = text.rfind("<usage>") {
        text.truncate(at);
    }
    let mut lines: Vec<&str> = text.trim_end().lines().collect();
    while lines.last().is_some_and(|l| l.trim_start().starts_with("agentId:") || l.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n").trim().to_owned()
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&format!("</{name}>"))? + start;
    Some(text[start..end].trim())
}

/// `text` without the CLI's command output tags (`<local-command-stdout>`,
/// `<bash-stderr>`, ...), trimmed.
fn strip_command_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let name = after.trim_start_matches(['<', '/']);
        let is_tag = ["local-command-", "bash-"].iter().any(|p| name.starts_with(p));
        match after.find('>') {
            Some(j) if is_tag => rest = &after[j + 1..],
            _ => {
                out.push('<');
                rest = &after[1..];
            },
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// The images in a tool result's content.
fn result_images(content: Option<&Value>) -> Vec<UserImage> {
    match content {
        Some(Value::Array(parts)) => {
            parts.iter().filter(|p| p.get("type").and_then(Value::as_str) == Some("image")).filter_map(UserImage::from_block).collect()
        },
        _ => Vec::new(),
    }
}

/// A tool result's text: its content's text blocks (or string).
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => p.get("text").and_then(Value::as_str).map(str::to_owned),
                Some("image") => Some("[image]".to_owned()),
                Some("tool_reference") => Some(format!("[tool {}]", p.get("tool_name").and_then(Value::as_str).unwrap_or("?"))),
                _ => Some(serde_json::to_string_pretty(p).unwrap_or_else(|_| p.to_string())),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Milliseconds since 1970 of an RFC 3339 UTC time (`2026-10-30T07:49:25.177Z`).
/// When frame `v` was written (ms since the Unix epoch): its `timestamp`
/// (saved lines, whole messages) or `written_at`.
fn frame_ms(v: &Value) -> Option<u64> {
    ["timestamp", "written_at"].iter().find_map(|k| match v.get(*k)? {
        Value::String(s) => timestamp_ms(s),
        Value::Number(n) => n.as_u64(),
        _ => None,
    })
}

pub(crate) fn timestamp_ms(s: &str) -> Option<u64> {
    let (date, time) = s.strip_suffix('Z')?.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (h, min, sec) = (t.next()??, t.next()??, t.next()??);
    let ms: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(((days * 24 + h) * 60 + min) * 60_000 + sec * 1000 + ms).ok()
}

/// What Claude's `control_response` `r` says to the chat's `control`.
fn control_reply(control: crate::Control, r: &Value) -> crate::ControlReply {
    use crate::{Control, ControlReply};
    if r.get("subtype").and_then(Value::as_str) != Some("success") {
        let error = r.get("error").and_then(Value::as_str).unwrap_or("Claude couldn't do it").to_owned();
        return ControlReply::Failed { control, error };
    }
    let body = r.get("response").unwrap_or(&Value::Null);
    match control {
        Control::McpStatus => {
            ControlReply::Mcp(body.get("mcpServers").and_then(Value::as_array).into_iter().flatten().map(mcp_server).collect())
        },
        Control::McpToggle { server, .. } | Control::McpReconnect { server } | Control::McpCallback { server, .. } => {
            ControlReply::McpDone { server }
        },
        Control::McpSignIn { server } => ControlReply::McpSignIn {
            server,
            url: body.get("authUrl").and_then(Value::as_str).map(str::to_owned),
            callback: body.get("callbackExpected").and_then(Value::as_bool) == Some(true),
        },
        Control::Usage => ControlReply::Usage(usage(body)),
        Control::Rename { title } => ControlReply::Title(Some(title)),
        Control::StopTask { task_id } => ControlReply::Stopping { task_id },
        Control::GoalClear | Control::GoalStatus { .. } => ControlReply::Failed { control, error: "Claude has no goals".into() },
        Control::Settings => {
            let is = |k: &str| body.pointer("/applied").and_then(|a| a.get(k)).and_then(Value::as_bool) == Some(true);
            // The level it runs at, as Orca reads it: the one saved in the
            // settings may not be applied. Only a CLI too old to say what is
            // applied leaves the saved one to go by.
            let effort = body.pointer("/applied/effort").or_else(|| body.pointer("/effective/effortLevel"));
            ControlReply::Settings(crate::Settings {
                effort: effort.and_then(Value::as_str).map(str::to_owned),
                ultracode: is("ultracode"),
                ultracode_available: is("ultracodeAvailable"),
            })
        },
        Control::ContextUsage => unreachable!("the meter reads its answer"),
        Control::Title { .. } | Control::TitleFor { .. } => {
            let title = body.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
            ControlReply::Title(title.map(str::to_owned))
        },
    }
}

/// What frame `v` says of the fast mode. Only a turn asked to be fast says
/// why it can't: otherwise it is off since nobody asked.
fn fast_state(v: &Value) -> Option<crate::FastState> {
    let state = v.get("fast_mode_state").and_then(Value::as_str)?;
    let blocked = match v.get("fast_mode_disabled_reason").and_then(Value::as_str) {
        None | Some("sdk_opt_in_required") => None,
        Some("preference") => Some("Fast mode has been disabled by your organization".to_owned()),
        Some("free") => Some("Fast mode requires a paid subscription".to_owned()),
        Some("extra_usage_disabled") => Some("Fast mode requires usage credits".to_owned()),
        Some("network_error") => Some("Fast mode is unavailable: the network could not be reached".to_owned()),
        Some(other) => Some(format!("Fast mode is unavailable ({})", other.replace('_', " "))),
    };
    Some(crate::FastState { on: state == "on", blocked })
}

/// One server of Claude's `mcp_status` answer.
fn mcp_server(v: &Value) -> crate::McpServer {
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let url_host = || {
        let url = v.pointer("/config/url")?.as_str()?;
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        rest.split(['/', '?', '#']).next().map(str::to_owned)
    };
    crate::McpServer {
        name: s("name").unwrap_or_default(),
        status: crate::McpStatus::parse(&s("status").unwrap_or_default()),
        source: s("source").or_else(|| s("scope")).unwrap_or_default(),
        host: s("urlHost").or_else(url_host),
        error: s("error"),
        tools: v
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .map(str::to_owned)
            .collect(),
    }
}

/// Claude's `get_usage` answer: its `limits`, else the older `rate_limits`.
fn usage(v: &Value) -> crate::Usage {
    let num = |v: Option<&Value>| v.and_then(Value::as_f64);
    let mut limits: Vec<crate::UsageLimit> = v
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|l| {
            let scope = l.pointer("/scope/model/display_name").and_then(Value::as_str);
            let label = match (l.get("kind").and_then(Value::as_str).unwrap_or_default(), scope) {
                ("session", _) => "Session".to_owned(),
                ("weekly_all", _) => "Weekly".to_owned(),
                (_, Some(model)) => format!("Weekly · {model}"),
                (kind, None) => kind.replace('_', " "),
            };
            crate::UsageLimit {
                label,
                percent: num(l.get("percent_precise")).or_else(|| num(l.get("percent"))).unwrap_or(0.),
                resets_at: l.get("resets_at").and_then(Value::as_str).and_then(iso_ms),
                severity: l.get("severity").and_then(Value::as_str).unwrap_or("normal").to_owned(),
            }
        })
        .collect();
    if limits.is_empty() {
        for (key, label) in [("five_hour", "Session"), ("seven_day", "Weekly")] {
            if let Some(l) = v.get("rate_limits").and_then(|r| r.get(key)).filter(|l| l.is_object()) {
                limits.push(crate::UsageLimit {
                    label: label.to_owned(),
                    percent: num(l.get("utilization_precise")).or_else(|| num(l.get("utilization"))).unwrap_or(0.),
                    resets_at: l.get("resets_at").and_then(Value::as_str).and_then(iso_ms),
                    severity: "normal".to_owned(),
                });
            }
        }
    }
    let session = v.get("session");
    let int = |k: &str| session.and_then(|s| s.get(k)).and_then(Value::as_u64).unwrap_or(0);
    crate::Usage {
        plan: v.get("subscription_type").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        limits,
        cost_usd: num(session.and_then(|s| s.get("total_cost_usd"))).unwrap_or(0.),
        lines_added: int("total_lines_added"),
        lines_removed: int("total_lines_removed"),
        api_ms: int("total_api_duration_ms"),
    }
}

/// An ISO 8601 time with an offset (`…T12:00:00.018+00:00`, `…Z`) in ms
/// since the Unix epoch.
fn iso_ms(s: &str) -> Option<u64> {
    if s.ends_with('Z') {
        return timestamp_ms(s);
    }
    let (at, sign, off) = s.rfind(['+', '-']).filter(|&i| i > 10).map(|i| (&s[..i], &s[i..i + 1], &s[i + 1..]))?;
    let (h, m) = off.split_once(':').unwrap_or((off, "0"));
    let off_ms = (h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?) * 60_000;
    let utc = timestamp_ms(&format!("{at}Z"))? as i64;
    u64::try_from(if sign == "+" { utc - off_ms } else { utc + off_ms }).ok()
}

/// A `control_response` answering request `id` with `response`.
pub(crate) fn success(id: &str, response: Value) -> Value {
    json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } })
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;

    /// A transcript with Claude's fold beside it, read as the transcript.
    #[derive(Default)]
    struct Transcript {
        t: crate::model::Transcript,
        fold: ClaudeFold,
    }

    impl Transcript {
        fn apply(&mut self, v: &Value) -> Option<Value> {
            self.fold.apply(&mut self.t, v)
        }

        fn apply_line(&mut self, line: &str) -> Option<Value> {
            self.fold.apply_line(&mut self.t, line)
        }

        fn load_with(path: &Path, before: Option<u64>, extra: Vec<(u64, Value)>) -> std::io::Result<Self> {
            let mut fold = ClaudeFold::default();
            Ok(Self { t: fold.load(path, before, extra)?, fold })
        }

        fn load_before(path: &Path, before: Option<u64>) -> std::io::Result<Self> {
            Self::load_with(path, before, Vec::new())
        }

        fn load(path: &Path) -> std::io::Result<Self> {
            Self::load_with(path, None, Vec::new())
        }

        /// As the driver's `user_line` then the chat's `push_user`.
        fn push_user(&mut self, text: &str, images: Vec<UserImage>, uuid: &str) {
            self.fold.sent.insert(uuid.to_owned());
            self.t.push_user(text, images, Some(uuid.to_owned()));
        }
    }

    impl std::ops::Deref for Transcript {
        type Target = crate::model::Transcript;
        fn deref(&self) -> &Self::Target {
            &self.t
        }
    }

    impl std::ops::DerefMut for Transcript {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.t
        }
    }

    fn feed(t: &mut Transcript, frames: &[Value]) {
        for f in frames {
            t.apply(f);
        }
    }

    #[test]
    fn a_block_it_doesnt_know_shows_as_it_came_without_doubling_the_reply() {
        let mut t = Transcript::default();
        feed(
            &mut t,
            &[
                json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"m1"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"x"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}}),
                json!({"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hi"}}}),
                json!({"type":"assistant","message":{"id":"m1","content":[{"type":"redacted_thinking","data":"x"},{"type":"text","text":"Hi"}]}}),
                json!({"type":"some_future_frame","anything":1}),
            ],
        );
        let [Entry::Raw { title, body }, Entry::Text { text, streaming: false, .. }, Entry::Raw { title: frame, .. }] = &t.entries[..]
        else {
            panic!("{:?}", t.entries)
        };
        assert_eq!((title.as_str(), text.as_str()), ("Thinking, redacted", "Hi"));
        assert!(body.contains("redacted_thinking"));
        assert!(frame.contains("some_future_frame"));
    }

    #[test]
    fn what_came_in_while_a_turn_ran_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let ts = |s: u32| format!("2026-12-17T15:00:{s:02}.000Z");
        let queued = |s: u32, prompt: Value| json!({"type":"attachment","timestamp":ts(s),"attachment":{"type":"queued_command","prompt":prompt,"commandMode":"prompt"}});
        let lines = [
            json!({"type":"user","timestamp":ts(0),"message":{"role":"user","content":"look into it"}}),
            json!({"type":"assistant","timestamp":ts(1),"message":{"id":"m1","content":[{"type":"tool_use","id":"a1","name":"Agent","input":{"description":"Research","prompt":"p","run_in_background":true}}]}}),
            json!({"type":"user","timestamp":ts(2),"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a1","content":[{"type":"text","text":"Async agent launched successfully."}]}]}}),
            json!({"type":"assistant","timestamp":ts(3),"message":{"id":"m2","content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"sleep 60"}}]}}),
            // Both came while the command ran, saved as queued commands.
            queued(4, json!("and this too")),
            queued(
                5,
                json!(
                    "<task-notification>\n<task-id>k1</task-id>\n<tool-use-id>a1</tool-use-id>\n<status>completed</status>\n<summary>Agent \"Research\" finished</summary>\n<result>Found it.</result>\n</task-notification>"
                ),
            ),
            json!({"type":"user","timestamp":ts(6),"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"b1","content":"ok"}]}}),
        ];
        std::fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let t = Transcript::load(&path).unwrap();
        let [a] = &t.agents[..] else { panic!("{:?}", t.agents) };
        assert_eq!((a.state, a.result.as_deref()), (AgentState::Completed, Some("Found it.")));
        let users: Vec<&str> =
            t.entries.iter().filter_map(|e| if let Entry::User { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert_eq!(users, ["look into it", "and this too"]);
        // One turn: the message sent while it ran doesn't end it.
        assert_eq!(t.entries.iter().filter(|e| matches!(e, Entry::TurnEnd(_))).count(), 1, "{:?}", t.entries);
    }

    #[test]
    fn a_long_commands_heartbeat_is_no_subagent() {
        let mut t = Transcript::default();
        feed(
            &mut t,
            &[
                json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"sleep 40"}}]}}),
                // As Claude Code 2.x sends it, 30 s into a foreground command.
                json!({"type":"tool_progress","tool_use_id":"tu1-heartbeat-0","tool_name":"Bash","parent_tool_use_id":"tu1","elapsed_time_seconds":30,"heartbeat":true,"description":"Sleep 40 seconds"}),
            ],
        );
        assert!(t.agents.is_empty(), "{:?}", t.agents);
        let [Entry::Tool(_)] = &t.entries[..] else { panic!("{:?}", t.entries) };
    }

    #[test]
    fn a_task_a_tool_call_runs_is_told_by_its_line() {
        let mut t = Transcript::default();
        feed(
            &mut t,
            &[
                json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"sleep 8"}}]}}),
                json!({"type":"system","subtype":"task_started","task_id":"k1","tool_use_id":"tu1","description":"Wait 8 seconds"}),
                json!({"type":"system","subtype":"task_notification","task_id":"k1","tool_use_id":"tu1","status":"completed","summary":"Wait 8 seconds"}),
                json!({"type":"system","subtype":"task_started","task_id":"k2","description":"A task of its own"}),
            ],
        );
        let [Entry::Tool(_), Entry::Notice { text, .. }] = &t.entries[..] else { panic!("{:?}", t.entries) };
        assert_eq!(text, "A task of its own");
    }

    #[test]
    fn a_command_run_as_a_task_keeps_where_its_output_goes() {
        let mut t = Transcript::default();
        let call = |id: &str| json!({"type":"assistant","message":{"id":format!("m{id}"),"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":"ls"}}]}});
        feed(
            &mut t,
            &[
                call("tu1"),
                json!({"type":"system","subtype":"task_started","task_id":"k1","tool_use_id":"tu1","task_type":"local_bash","session_id":"s1"}),
                call("tu2"),
                json!({"type":"system","subtype":"task_started","task_id":"k2","tool_use_id":"tu2","task_type":"local_bash","session_id":"s1","is_backgrounded":true}),
            ],
        );
        let tasks: Vec<_> = t.entries.iter().filter_map(|e| if let Entry::Tool(t) = e { Some(t.task.clone()) } else { None }).collect();
        assert_eq!(tasks, [Some(("s1".into(), "k1".into())), None]);
    }

    #[test]
    fn bookkeeping_is_skipped_and_the_rest_is_told() {
        let mut t = Transcript::default();
        feed(
            &mut t,
            &[
                json!({"type":"command_lifecycle","state":"queued"}),
                json!({"type":"rate_limit_event","rate_limit_info":{}}),
                json!({"type":"system","subtype":"status","status":"requesting"}),
                json!({"type":"system","subtype":"hook_started","hook_name":"SessionStart"}),
                json!({"type":"system","subtype":"hook_response","hook_name":"Stop","outcome":"success","stdout":"{}"}),
                json!({"type":"system","subtype":"session_title_changed","title":"A name"}),
                json!({"type":"system","subtype":"commands_changed","commands":[{"name":"review","description":"Review"}]}),
                json!({"type":"stream_event","event":{"type":"ping"}}),
            ],
        );
        assert!(t.entries.is_empty(), "{:?}", t.entries);
        assert_eq!(t.commands, [("review".to_owned(), "Review".to_owned())]);
        feed(
            &mut t,
            &[
                json!({"type":"system","subtype":"hook_response","hook_name":"Stop","outcome":"error","stderr":"boom\n"}),
                json!({"type":"system","subtype":"informational","content":"Safeguards stopped the response","level":"notice"}),
                json!({"type":"system","subtype":"local_command","content":"<local-command-stdout></local-command-stdout>"}),
                json!({"type":"system","subtype":"brand_new","detail":1}),
                json!({"type":"stream_event","event":{"type":"error","error":{"message":"Overloaded"}}}),
            ],
        );
        let shown: Vec<String> = t
            .entries
            .iter()
            .map(|e| match e {
                Entry::Notice { text, error } => format!("{text} {error}"),
                Entry::Raw { title, .. } => title.clone(),
                e => format!("{e:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            ["Stop failed: boom true", "Safeguards stopped the response false", "A system message “brand_new”", "Overloaded true"]
        );
    }

    #[test]
    fn what_the_cli_reports_is_told_once_and_heartbeats_are_not() {
        let mut t = Transcript::default();
        let limit = |status: &str| json!({"type":"rate_limit_event","rate_limit_info":{"status":status,"rateLimitType":"five_hour","utilization":0.91}});
        feed(
            &mut t,
            &[
                limit("allowed"),
                json!({"type":"tool_progress","tool_use_id":"t1","elapsed_time_seconds":3}),
                json!({"type":"system","subtype":"thinking_tokens","estimated_tokens":50}),
                json!({"type":"system","subtype":"task_progress","description":"step"}),
                limit("allowed_warning"),
                limit("allowed_warning"),
                limit("rejected"),
                limit("allowed"),
                json!({"type":"system","subtype":"notification","text":"Update available","key":"k"}),
                json!({"type":"system","subtype":"api_retry","attempt":2,"max_retries":10,"error":"overloaded"}),
                json!({"type":"system","subtype":"stop_hook_summary","hookErrors":["write a handoff"],"hookCount":1}),
                json!({"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":154000}}),
            ],
        );
        let shown: Vec<String> = t
            .entries
            .iter()
            .map(|e| match e {
                Entry::Notice { text, error } => format!("{text} {error}"),
                e => format!("{e:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            [
                "Near the five hour limit (91% used) false",
                "The five hour limit is reached true",
                "The five hour limit is clear again false",
                "Update available false",
                "Retrying after an API error (attempt 2 of 10) overloaded false",
                "Stop hook: write a handoff false",
                "Context compacted (auto, from 154k tokens) false",
            ]
        );
    }

    #[test]
    fn a_turn_ends_stopped_or_failed_as_the_cli_says() {
        let end = |v: Value| {
            let mut t = Transcript::default();
            t.apply(&v);
            let Some(Entry::TurnEnd(e)) = t.entries.last().cloned() else { panic!("{:?}", t.entries) };
            (e.interrupted, e.error)
        };
        let stopped = json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming"});
        assert_eq!(end(stopped), (true, None));
        let failed = json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"model_error","errors":["API Error: 500"]});
        assert_eq!(end(failed), (false, Some("API Error: 500".into())));
        let turns = json!({"type":"result","subtype":"error_max_turns","is_error":true,"terminal_reason":"max_turns"});
        assert_eq!(end(turns), (false, Some("Stopped: the turn limit was reached".into())));
        // An older CLI: no reason, no errors.
        assert_eq!(end(json!({"type":"result","subtype":"error_during_execution","is_error":true})), (true, None));
    }

    #[test]
    fn a_turn_ending_with_a_handoff_line_names_it() {
        let mut t = Transcript::default();
        t.apply(&json!({"type":"result","subtype":"success","result":"Nothing to hand off"}));
        assert_eq!(t.handoff.take(), None);
        t.apply(&json!({"type":"result","subtype":"success","result":"Done.
Handoff: `docs/h.md`"}));
        assert_eq!(t.handoff.take(), Some(Some("docs/h.md".to_owned())));
    }

    #[test]
    fn the_chats_questions_get_their_answers() {
        use crate::{Control, ControlReply, McpStatus};
        let mut t = Transcript::default();
        let ask = |t: &mut Transcript, id: &str, c: Control| {
            t.fold.controls.insert(id.to_owned(), c);
        };
        ask(&mut t, "m", Control::McpStatus);
        ask(&mut t, "u", Control::Usage);
        ask(&mut t, "x", Control::McpToggle { server: "a".into(), enabled: false });
        ask(&mut t, "s", Control::McpSignIn { server: "b".into() });
        ask(&mut t, "t", Control::Title { about: "c".into() });
        ask(&mut t, "n", Control::Title { about: "c".into() });
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"m","response":{"mcpServers":[
            {"name":"plugin:p:docs","status":"needs-auth","config":{"type":"http","url":"https://mcp.example.com/mcp?x=1"},"source":"plugin"},
            {"name":"chrome","status":"connected","scope":"user","tools":[{"name":"click"},{"name":"fill"}]},
            {"name":"bad","status":"failed","error":"spawn ENOENT","source":"project"}]}}}));
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"u","response":{
            "subscription_type":"max",
            "session":{"total_cost_usd":0.25,"total_lines_added":3,"total_lines_removed":1,"total_api_duration_ms":900},
            "limits":[
                {"kind":"session","percent":28,"percent_precise":27.4,"severity":"normal","resets_at":"2026-12-16T12:00:00.018124+00:00"},
                {"kind":"weekly_scoped","percent":0,"severity":"normal","resets_at":"2026-12-18T02:00:00+02:00","scope":{"model":{"display_name":"Fable"}}}]}}}));
        t.apply(&json!({"type":"control_response","response":{"subtype":"error","request_id":"x","error":"No such server"}}));
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"s","response":{"authUrl":"https://auth","callbackExpected":true}}}));
        let r = &t.replies;
        assert_eq!(r.len(), 4, "{r:?}");
        let ControlReply::Mcp(servers) = &r[0] else { panic!("{r:?}") };
        assert_eq!(
            (servers[0].display_name(), servers[0].status, servers[0].host.as_deref()),
            ("docs", McpStatus::NeedsAuth, Some("mcp.example.com"))
        );
        assert_eq!((servers[1].source_label(), servers[1].status_line()), ("User".to_owned(), "2 tools".to_owned()));
        assert_eq!(servers[2].status_line(), "spawn ENOENT");
        let ControlReply::Usage(u) = &r[1] else { panic!("{r:?}") };
        assert_eq!((u.plan.as_deref(), u.cost_usd, u.lines_added), (Some("max"), 0.25, 3));
        assert_eq!((u.limits[0].label.as_str(), u.limits[0].percent), ("Session", 27.4));
        assert_eq!(u.limits[0].resets_at, Some(1_797_422_400_018));
        assert_eq!((u.limits[1].label.as_str(), u.limits[1].resets_at), ("Weekly · Fable", Some(1_797_552_000_000)));
        assert!(matches!(&r[2], ControlReply::Failed { error, .. } if error == "No such server"));
        assert_eq!(r[3], ControlReply::McpSignIn { server: "b".into(), url: Some("https://auth".into()), callback: true });
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"t","response":{"title":"A name"}}}));
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"n","response":{"title":null}}}));
        assert!(t.replies.ends_with(&[ControlReply::Title(Some("A name".into())), ControlReply::Title(None)]));
        // Nothing of them shows in the conversation.
        assert!(t.entries.is_empty(), "{:?}", t.entries);
    }

    #[test]
    fn a_turn_the_chat_did_not_start_is_one_too() {
        let mut t = Transcript::default();
        let mut line = |v: Value| {
            t.apply_line(&v.to_string());
            t.busy
        };
        // A command's echo and a subagent's words are no turn of its own.
        assert!(!line(json!({"type":"user","message":{"role":"user","content":"Continue the work from the handoff."}})));
        assert!(!line(json!({"type":"assistant","parent_tool_use_id":"t","message":{"id":"s","content":[{"type":"text","text":"x"}]}})));
        assert!(line(json!({"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"ok"}]}})));
        assert!(!line(json!({"type":"result","subtype":"success","is_error":false,"duration_ms":1,"result":"ok"})));
    }

    #[test]
    fn a_suggested_prompt_stands_until_the_next_turn() {
        let said = |text: &str| json!({"type":"prompt_suggestion","suggestion":text,"uuid":"s","session_id":"x"});
        let end = json!({"type":"result","subtype":"success","duration_ms":1});
        let mut t = Transcript::default();
        t.push_user("hi", vec![], "u1");
        t.apply(&end);
        let shown = t.entries.len();
        t.apply(&said("  write the tests\n"));
        assert_eq!(t.suggestion.as_deref(), Some("write the tests"));
        assert_eq!(t.entries.len(), shown, "it is no message");
        t.apply(&said("  "));
        assert_eq!(t.suggestion, None);

        // Sent meanwhile: one that comes late is for a turn gone by.
        t.apply(&said("write the tests"));
        t.push_user("go on", vec![], "u2");
        assert_eq!(t.suggestion, None);
        t.apply(&said("late"));
        assert_eq!(t.suggestion, None);

        // A turn the chat didn't start, a message replayed, a cleared chat.
        let answer = r#"{"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"news"}]}}"#;
        let replayed = r#"{"type":"user","uuid":"u3","message":{"content":[{"type":"text","text":"typed elsewhere"}]}}"#;
        for next in [answer, replayed, r#"{"type":"conversation_reset"}"#] {
            t.apply(&end);
            t.apply(&said("write the tests"));
            assert!(t.suggestion.is_some(), "{next}");
            t.apply_line(next);
            assert_eq!(t.suggestion, None, "{next}");
        }
    }

    #[test]
    fn a_cleared_conversation_starts_over_empty() {
        let mut t = Transcript::default();
        t.push_user("hi", Vec::new(), "u1");
        t.apply(&json!({"type":"assistant","message":{"id":"m","model":"m","content":[{"type":"text","text":"hello"}],"usage":{"input_tokens":10}}}));
        t.apply(&json!({"type":"result","subtype":"success","modelUsage":{"m":{"contextWindow":100}}}));
        assert_eq!(t.context.map(|r| r.percent), Some(10.));
        assert!(!t.entries.is_empty());
        t.push_user("/clear", Vec::new(), "u2");
        t.apply(&json!({"type":"conversation_reset"}));
        assert!(t.entries.is_empty(), "{:?}", t.entries);
        assert!(t.cleared);
        assert_eq!(t.context, None);
        assert_eq!(t.handoff.take(), Some(None));
        // The fresh conversation's lines show from the top.
        t.apply(&json!({"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"new"}]}}));
        assert!(matches!(&t.entries[..], [Entry::Text { .. }]), "{:?}", t.entries);
    }

    #[test]
    fn a_tool_result_keeps_its_images() {
        let mut t = Transcript::default();
        let data = STANDARD.encode([9u8, 9]);
        feed(
            &mut t,
            &[
                json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/a.png"}}]}}),
                json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[
                    {"type":"image","source":{"type":"base64","media_type":"image/png","data":data}}]}]}}),
            ],
        );
        let Entry::Tool(tool) = &t.entries[0] else { panic!() };
        assert_eq!((tool.result.as_deref(), tool.images.len()), (Some("[image]"), 1));
    }

    #[test]
    fn commands_and_their_output_show() {
        let mut t = Transcript::default();
        let user = |c: &str| json!({"type":"user","message":{"role":"user","content":c}});
        feed(
            &mut t,
            &[
                user("<command-name>/usage</command-name>\n<command-message>usage</command-message>\n<command-args></command-args>"),
                user("<local-command-stdout>22% used</local-command-stdout>"),
                user("<bash-input>ls</bash-input>"),
                user("<bash-stdout>a.txt</bash-stdout><bash-stderr></bash-stderr>"),
                user("<local-command-caveat>Caveat: the messages below…</local-command-caveat>"),
                user("<task-notification>\n<task-id>1</task-id>\n<summary>Build finished</summary>\n</task-notification>"),
            ],
        );
        let shown: Vec<String> = t
            .entries
            .iter()
            .map(|e| match e {
                Entry::User { text, .. } => format!("user {text}"),
                Entry::Notice { text, .. } => format!("notice {text}"),
                e => format!("{e:?}"),
            })
            .collect();
        assert_eq!(shown, ["user /usage", "notice 22% used", "user ! ls", "notice a.txt", "notice Build finished"]);
    }

    #[test]
    fn lines_that_arent_json_show_together() {
        let mut t = Transcript::default();
        t.apply_line("warning: something");
        t.apply_line("  more");
        t.apply_line("");
        t.apply_line(r#"{"type":"system","subtype":"compact_boundary"}"#);
        t.apply_line("again");
        let [Entry::Raw { body, .. }, Entry::Notice { .. }, Entry::Raw { body: again, .. }] = &t.entries[..] else {
            panic!("{:?}", t.entries)
        };
        assert_eq!((body.as_str(), again.as_str()), ("warning: something\n  more", "again"));
    }

    #[test]
    fn an_elicitation_waits_for_the_form() {
        let mut t = Transcript::default();
        let reply = t.apply(&json!({"type":"control_request","request_id":"e1","request":{
            "subtype":"elicitation","mcp_server_name":"deploy","message":"Where to?","mode":"form",
            "requested_schema":{"type":"object","required":["env"],"properties":{
                "env":{"type":"string","title":"Environment","enum":["dev","prod"],"enumNames":["Development","Production"]},
                "count":{"type":"integer","default":1},
                "force":{"type":"boolean","description":"Skip checks"},
                "tags":{"type":"array","items":{"anyOf":[{"const":"a","title":"A"},{"const":"b","title":"B"}]}},
                "note":{"type":"string"}}}}}));
        assert!(reply.is_none(), "it waits for the user");
        assert!(t.waiting());
        let Entry::Elicit(e) = &t.entries[0] else { panic!("{:?}", t.entries) };
        let kinds: Vec<(&str, &str, bool, &FieldKind)> =
            e.fields.iter().map(|f| (f.name.as_str(), f.title.as_str(), f.required, &f.kind)).collect();
        let choice =
            |o: &[(&str, &str)], many| FieldKind::Choice { options: o.iter().map(|(v, l)| (json!(v), (*l).to_owned())).collect(), many };
        assert_eq!(
            kinds,
            [
                // As the server ordered them.
                ("env", "Environment", true, &choice(&[("dev", "Development"), ("prod", "Production")], false)),
                ("count", "count", false, &FieldKind::Number { integer: true }),
                ("force", "force", false, &FieldKind::Bool),
                ("tags", "tags", false, &choice(&[("a", "A"), ("b", "B")], true)),
                ("note", "note", false, &FieldKind::Text),
            ]
        );
        let line = crate::wire::elicit(e, &ElicitAnswer::Accept(json!({"env":"dev"})));
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v.pointer("/response/request_id"), Some(&json!("e1")));
        assert_eq!(v.pointer("/response/response"), Some(&json!({"action":"accept","content":{"env":"dev"}})));
        // Its answer replayed settles it; so does Claude taking it back.
        t.apply(&v);
        assert!(!t.waiting());
        t.apply(&json!({"type":"control_request","request_id":"e2","request":{"subtype":"elicitation","mode":"url","url":"https://x","message":"Log in"}}));
        assert!(matches!(t.entries.last(), Some(Entry::Elicit(Elicit { url: Some(u), .. })) if u == "https://x"));
        t.apply(&json!({"type":"control_cancel_request","request_id":"e2"}));
        assert!(matches!(t.entries.last(), Some(Entry::Elicit(Elicit { answer: Some(ElicitAnswer::Withdrawn), .. }))));
    }

    #[test]
    fn a_request_it_cant_answer_is_refused_and_shown() {
        let mut t = Transcript::default();
        let reply = t.apply(&json!({"type":"control_request","request_id":"r1","request":{"subtype":"brand_new"}})).unwrap();
        assert_eq!(reply.pointer("/response/subtype"), Some(&json!("error")));
        assert!(matches!(&t.entries[..], [Entry::Raw { title, .. }] if title.contains("brand_new")));
    }

    #[test]
    fn a_form_kept_by_the_daemon_shows_where_it_happened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let lines = [
            json!({"type":"user","timestamp":"2026-10-30T10:00:00.000Z","message":{"role":"user","content":"deploy"}}),
            json!({"type":"assistant","timestamp":"2026-10-30T10:00:05.000Z","message":{"id":"m","content":[{"type":"text","text":"Deployed."}]}}),
        ];
        std::fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let at = timestamp_ms("2026-10-30T10:00:02.000Z").unwrap();
        let record = dir.path().join("record.jsonl");
        let kept = [
            json!({"ms": at, "line": {"type":"control_request","request_id":"e1","request":{"subtype":"elicitation","mcp_server_name":"deploy","message":"Where?"}}}),
            json!({"ms": at + 1, "line": {"type":"control_response","response":{"subtype":"success","request_id":"e1","response":{"action":"decline"}}}}),
        ];
        std::fs::write(&record, kept.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let t = Transcript::load_with(&path, None, read_record(&record)).unwrap();
        assert!(
            matches!(
                &t.entries[..],
                [
                    Entry::User { .. },
                    Entry::Elicit(Elicit { answer: Some(ElicitAnswer::Decline), .. }),
                    Entry::Text { .. },
                    Entry::TurnEnd(_)
                ]
            ),
            "{:?}",
            t.entries
        );
        // Kept after `before`: the running program replays it instead.
        let t = Transcript::load_with(&path, Some(at), read_record(&record)).unwrap();
        assert!(!t.entries.iter().any(|e| matches!(e, Entry::Elicit(_))));
    }

    #[test]
    fn a_saved_file_shows_only_its_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let lines = [
            json!({"type":"ai-title","title":"x"}),
            json!({"type":"file-history-snapshot","snapshot":{}}),
            json!({"type":"user","timestamp":"2026-10-30T10:00:00.000Z","message":{"role":"user","content":"hi"}}),
            json!({"type":"system","subtype":"turn_duration","durationMs":5}),
            json!({"type":"system","subtype":"away_summary","content":"You were fixing the build"}),
        ];
        std::fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let t = Transcript::load(&path).unwrap();
        assert!(
            matches!(&t.entries[..], [Entry::User { .. }, Entry::Notice { text, .. }, Entry::TurnEnd(_)] if text == "You were fixing the build"),
            "{:?}",
            t.entries
        );
    }

    #[test]
    fn a_saved_message_keeps_its_images() {
        let mut t = Transcript::default();
        let data = STANDARD.encode([1u8, 2, 3]);
        t.apply(&json!({"type":"user","message":{"role":"user","content":[
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":data}},
            {"type":"image","source":{"type":"url","url":"https://x"}},
            {"type":"text","text":"what is this"},
        ]}}));
        let [Entry::User { text, images, .. }, Entry::Raw { title, .. }] = &t.entries[..] else { panic!("{:?}", t.entries) };
        assert_eq!(text, "what is this");
        // Images it can draw: a base64 one; a link shows as it came, after.
        assert_eq!(images.len(), 1);
        assert_eq!(title, "An image this chat can't draw");
        assert_eq!((images[0].media_type.as_str(), &*images[0].bytes), ("image/png", &[1u8, 2, 3][..]));
    }

    #[test]
    fn streams_then_settles_a_reply() {
        let mut t = Transcript::default();
        t.push_user("hi", Vec::new(), "u1");
        feed(
            &mut t,
            &[
                json!({"type":"system","subtype":"init","session_id":"s1","model":"m","permissionMode":"default"}),
                json!({"type":"user","uuid":"u1","isReplay":true,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}}),
                json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"msg1"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}),
                json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}}),
            ],
        );
        assert!(matches!(&t.entries[1], Entry::Text { text, streaming: true, at: Some(_) } if text == "Hel"), "{:?}", t.entries[1]);
        feed(
            &mut t,
            &[
                json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_stop","index":0}}),
                json!({"type":"assistant","message":{"id":"msg1","content":[{"type":"text","text":"Hello"}]}}),
                json!({"type":"result","subtype":"success","is_error":false,"duration_ms":1200,"result":"Hello"}),
            ],
        );
        assert_eq!(t.session_id.as_deref(), Some("s1"));
        assert_eq!(t.entries.len(), 3, "the replay isn't shown twice: {:?}", t.entries);
        assert!(matches!(&t.entries[1], Entry::Text { text, streaming: false, .. } if text == "Hello"), "{:?}", t.entries[1]);
        assert_eq!(t.entries[2], Entry::TurnEnd(TurnEnd { ms: 1200, interrupted: false, error: None }));
        assert!(!t.busy);
    }

    #[test]
    fn a_tool_call_gets_its_input_and_result() {
        let mut t = Transcript::default();
        feed(
            &mut t,
            &[
                json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"m"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"Bash","input":{}}}}),
                json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"ls\"}"}}}),
                json!({"type":"stream_event","event":{"type":"content_block_stop","index":0}}),
            ],
        );
        let Entry::Tool(tool) = &t.entries[0] else { panic!() };
        assert_eq!(tool.input, json!({"command":"ls"}));
        assert!(!tool.done());
        feed(
            &mut t,
            &[
                json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}),
                json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a.txt","is_error":false}]}}),
            ],
        );
        assert_eq!(t.entries.len(), 1);
        let Entry::Tool(tool) = &t.entries[0] else { panic!() };
        assert_eq!(tool.result.as_deref(), Some("a.txt"));
    }

    /// Claude streams a loaded skill's text as the user, marked `isSynthetic`.
    #[test]
    fn a_skills_text_is_no_message_but_a_tasks_news_still_shows() {
        let mut t = Transcript::default();
        let said = |text: &str| json!({"type":"user","uuid":"s","isSynthetic":true,"message":{"role":"user","content":[{"type":"text","text":text}]}});
        t.apply(&said("Base directory for this skill: /x\n\n# Skill"));
        assert!(t.entries.is_empty(), "{:?}", t.entries);
        t.apply(&said("<task-notification><summary>Build done</summary></task-notification>"));
        assert!(matches!(&t.entries[..], [Entry::Notice { text, .. }] if text == "Build done"), "{:?}", t.entries);
    }

    #[test]
    fn unstreamed_messages_are_added_whole() {
        let mut t = Transcript::default();
        feed(
            &mut t,
            &[
                json!({"type":"user","message":{"role":"user","content":"Read a.txt"}}),
                json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/a.txt"}}]}}),
                json!({"type":"user","message":{"role":"user","content":[{"tool_use_id":"t1","type":"tool_result","content":"1\thello"}]}}),
                json!({"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"hello"}]}}),
                json!({"type":"user","isMeta":true,"message":{"role":"user","content":"meta"}}),
                json!({"type":"user","message":{"role":"user","content":"<command-name>/clear</command-name>"}}),
                json!({"type":"assistant","parent_tool_use_id":"t9","message":{"id":"m3","content":[{"type":"text","text":"subagent"}]}}),
            ],
        );
        assert_eq!(t.entries.len(), 4, "{:?}", t.entries);
        assert!(matches!(&t.entries[0], Entry::User { text, .. } if text == "Read a.txt"));
        assert!(matches!(&t.entries[3], Entry::User { text, .. } if text == "/clear"));
        assert!(matches!(&t.entries[1], Entry::Tool(tool) if tool.done()));
    }

    #[test]
    fn permission_requests_wait_for_an_answer() {
        let mut t = Transcript::default();
        let reply = t.apply(&json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch x"},"tool_use_id":"t1","permission_suggestions":[{"type":"setMode","mode":"acceptEdits"}]}}));
        assert!(reply.is_none());
        assert_eq!(t.open_asks().count(), 1);
        t.set_answer("r1", Answer::Allow);
        assert_eq!(t.open_asks().count(), 0);
        // One the chat can't handle gets an error reply.
        let reply = t.apply(&json!({"type":"control_request","request_id":"r2","request":{"subtype":"hook_callback"}})).unwrap();
        assert_eq!(reply["response"]["subtype"], "error");
        assert_eq!(reply["response"]["request_id"], "r2");
    }

    #[test]
    fn an_interrupted_turn_withdraws_its_requests() {
        let mut t = Transcript::default();
        t.apply(&json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{}}}));
        t.apply(&json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}));
        t.apply(&json!({"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":5}));
        assert!(!t.entries.iter().any(|e| matches!(e, Entry::Notice { .. })), "{:?}", t.entries);
        assert_eq!(t.open_asks().count(), 0);
        assert!(matches!(t.entries.last(), Some(Entry::TurnEnd(TurnEnd { interrupted: true, error: None, .. }))));
    }

    #[test]
    fn a_replayed_answer_settles_its_request() {
        let mut t = Transcript::default();
        t.apply(&json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}));
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"r1","response":{"behavior":"deny"}}}));
        assert_eq!(t.open_asks().count(), 0);
    }

    #[test]
    fn a_replayed_answer_keeps_what_the_user_said_and_for_how_long() {
        let mut t = Transcript::default();
        for id in ["r1", "r2"] {
            t.apply(&json!({"type":"control_request","request_id":id,"request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":id,"permission_suggestions":[{"type":"addRules"}]}}));
        }
        let asks: Vec<Ask> = t.open_asks().cloned().collect();
        let given = [Answer::DenyWith("use y instead".into()), Answer::AllowSession];
        for (ask, answer) in asks.iter().zip(&given) {
            t.apply(&serde_json::from_str(&crate::claude::wire::answer(ask, answer)).unwrap());
        }
        let answers: Vec<Answer> = t
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Ask(a) => a.answer.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(answers, given);
    }

    #[test]
    fn reads_what_initialize_answers() {
        let mut t = Transcript::default();
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"i","response":{
            "commands":[{"name":"compact","description":"Compact the conversation"}],
            "models":[{"value":"opus","displayName":"Opus","description":"Most capable","supportsEffort":true,"supportedEffortLevels":["low","high"]}],
            "current_permission_mode":"auto"}}}));
        assert_eq!(t.commands, [("compact".to_owned(), "Compact the conversation".to_owned())]);
        assert_eq!(t.models[0].value, "opus");
        assert_eq!(t.models[0].efforts, ["low", "high"]);
        assert_eq!(t.permission_mode.as_deref(), Some("auto"));
        assert!(!t.models[0].fast);
        t.apply(&json!({"type":"control_response","response":{"subtype":"success","request_id":"i","response":{
            "commands":[],
            "models":[{"value":"claude-opus-5","resolvedModel":"claude-opus-5","displayName":"Opus 5","supportsFastMode":true}]}}}));
        let m = &t.models[0];
        assert_eq!((m.resolved.as_str(), m.fast, m.efforts.len()), ("claude-opus-5", true, 0));
    }

    #[test]
    fn says_what_it_runs_at_and_why_not_fast() {
        use crate::{Control, ControlReply, FastState, Settings};
        let mut t = Transcript::default();
        let mut fold = ClaudeFold::default();
        fold.controls.insert("s".into(), Control::Settings);
        let mut t2 = Transcript::default();
        fold.apply_line(
            &mut t2,
            &json!({"type":"control_response","response":{"subtype":"success","request_id":"s","response":{
                "applied":{"effort":"medium","ultracode":false,"ultracodeAvailable":true}}}})
            .to_string(),
        );
        assert_eq!(
            t2.replies,
            [ControlReply::Settings(Settings { effort: Some("medium".into()), ultracode: false, ultracode_available: true })]
        );
        // The level it runs at, not the one saved; that one only when an old
        // CLI doesn't say what it applies. None: the model has no levels.
        for (applied, level) in
            [(json!({"effort":"medium"}), Some("medium")), (json!({"effort":null}), None), (json!({"ultracode":false}), Some("high"))]
        {
            fold.controls.insert("s2".into(), Control::Settings);
            let mut t3 = Transcript::default();
            fold.apply_line(
                &mut t3,
                &json!({"type":"control_response","response":{"subtype":"success","request_id":"s2","response":{
                    "effective":{"effortLevel":"high"},"applied":applied}}})
                .to_string(),
            );
            assert!(matches!(&t3.replies[..], [ControlReply::Settings(s)] if s.effort.as_deref() == level));
        }
        t.apply(&json!({"type":"system","subtype":"init","session_id":"s","model":"m","fast_mode_state":"on"}));
        assert_eq!(t.fast, Some(FastState { on: true, blocked: None }));
        t.apply(&json!({"type":"result","subtype":"success","fast_mode_state":"off","fast_mode_disabled_reason":"preference"}));
        assert!(t.fast.as_ref().is_some_and(|f| !f.on && f.blocked.as_deref().is_some_and(|b| b.contains("organization"))));
        // Nobody asked for it.
        t.apply(&json!({"type":"result","subtype":"success","fast_mode_state":"off","fast_mode_disabled_reason":"sdk_opt_in_required"}));
        assert_eq!(t.fast, Some(FastState { on: false, blocked: None }));
    }

    #[test]
    fn reads_ask_user_question() {
        let ask = Ask {
            request_id: "r".into(),
            tool_name: "AskUserQuestion".into(),
            tool_use_id: None,
            input: json!({"questions":[{"question":"Which?","header":"Pick","options":[{"label":"A"},{"label":"B"}],"multiSelect":false}]}),
            suggestions: Value::Null,
            answer: None,
            agent: None,
        };
        assert_eq!(ask.questions(), vec![("Which?".into(), "Pick".into(), vec!["A".into(), "B".into()], false)]);
    }

    /// Claude Code's own frames: a subagent and one in the background, each
    /// running Bash (see `fixtures/subagents.jsonl`).
    fn subagents_played() -> Transcript {
        let mut t = Transcript::default();
        for line in include_str!("fixtures/subagents.jsonl").lines() {
            t.apply_line(line);
        }
        t
    }

    #[test]
    fn a_subagent_works_in_its_own_conversation() {
        let t = subagents_played();
        // No task's news, nor the subagents' own work, is a line of the conversation.
        assert!(!t.entries.iter().any(|e| matches!(e, Entry::Notice { .. } | Entry::Raw { .. })), "{:#?}", t.entries);
        let bash = |t: &crate::model::Transcript| t.entries.iter().filter(|e| matches!(e, Entry::Tool(c) if c.name == "Bash")).count();
        assert_eq!(bash(&t), 0);
        assert_eq!(t.agents.len(), 2);
        let list = &t.agents[0];
        assert_eq!(list.title, "List files");
        assert_eq!(list.kind.as_deref(), Some("general-purpose"));
        assert_eq!(list.task_id.as_deref(), Some("a426a6e0561d5ffaa"));
        assert_eq!(list.state, AgentState::Completed);
        assert!(!list.background);
        assert_eq!(list.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(list.tool_uses, Some(2));
        assert_eq!(list.ms, Some(4306));
        // Its report, without the words wrapped round it for the agent.
        let report = list.result.as_deref().unwrap();
        assert!(report.starts_with("The `ls` output"), "{report}");
        assert!(!report.contains("hand-back") && !report.contains("agentId"), "{report}");
        // Its own conversation: its prompt, its two commands and their output, its reply, its end.
        let own = &list.transcript;
        assert!(matches!(&own.entries[0], Entry::User { text, .. } if text.starts_with("Run the Bash command ls")), "{:#?}", own.entries);
        assert_eq!(bash(own), 2);
        assert!(own.entries.iter().any(|e| matches!(e, Entry::Tool(c) if c.result.as_deref() == Some("done"))));
        assert!(matches!(own.entries.last(), Some(Entry::TurnEnd(_))));
        assert!(!own.busy);
        // The one in the background: its call answers at once, its end is news.
        let count = &t.agents[1];
        assert_eq!(count.title, "Count lines");
        assert!(count.background);
        assert_eq!(count.state, AgentState::Completed);
        assert!(count.result.as_deref().is_some_and(|r| r.contains("1** line")), "{:?}", count.result);
        let call = t.tool(&count.tool_id).unwrap();
        assert!(!call.result.as_deref().unwrap_or_default().contains("internal metadata"), "{:?}", call.result);
        assert!(
            t.entries
                .iter()
                .any(|e| matches!(e, Entry::AgentNews { tool_id, state: AgentState::Completed, .. } if *tool_id == count.tool_id))
        );
        // Nothing runs in the background any more.
        assert!(t.background.is_empty());
    }

    #[test]
    fn a_subagent_shows_what_it_does_as_it_runs() {
        let mut t = Transcript::default();
        let lines: Vec<&str> = include_str!("fixtures/subagents.jsonl").lines().collect();
        // Up to its second command's progress.
        let upto = lines.iter().position(|l| l.contains("Running Print done")).unwrap();
        for line in &lines[..=upto] {
            t.apply_line(line);
        }
        let list = &t.agents[0];
        assert_eq!(list.state, AgentState::Running);
        assert_eq!(list.progress.as_deref(), Some("Running Print done"));
        assert_eq!(list.tool_uses, Some(2));
        assert!(list.transcript.busy);
        assert_eq!(t.background.len(), 1);
        assert!(t.background[0].is_agent());
        // A request from it says whose it is.
        t.apply(&json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"x","agent_id":"a426a6e0561d5ffaa"}}));
        let ask = t.open_asks().next().unwrap();
        assert_eq!(ask.agent.as_deref(), Some("a426a6e0561d5ffaa"));
        assert_eq!(t.agent_state(&t.agents[0]), AgentState::Waiting);
    }

    #[test]
    fn a_task_of_a_subagents_command_is_no_line() {
        let mut t = Transcript::default();
        t.apply(&json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"ag","name":"Agent","input":{"description":"Tests","prompt":"run"}}]}}));
        t.apply(&json!({"type":"assistant","parent_tool_use_id":"ag","message":{"id":"c","content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"cargo test","description":"Run the tests"}}]}}));
        for subtype in ["task_started", "task_notification"] {
            t.apply(&json!({"type":"system","subtype":subtype,"task_id":"k","tool_use_id":"b1","task_type":"local_bash","description":"Run the tests","status":"completed","summary":"Run the tests"}));
        }
        assert!(!t.entries.iter().any(|e| matches!(e, Entry::Notice { .. })), "{:#?}", t.entries);
        assert_eq!(t.agents[0].title, "Tests");
    }

    #[test]
    fn a_hand_back_reads_as_its_report() {
        let out = "  <tools-used-before-summary>Bash</tools-used-before-summary>\n  \n[Subagent hand-back] The text below is the final report. The report follows:\n  Line one\n    indented\nagentId: abc (use SendMessage with to: 'abc')\n<usage>subagent_tokens: 5\ntool_uses: 1</usage>";
        assert_eq!(handback_text(out), "Line one\n  indented");
        assert_eq!(handback_text("plain report"), "plain report");
    }

    #[test]
    fn loads_a_subagents_saved_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let lines = [
            json!({"type":"user","timestamp":"2026-10-30T07:49:25.000Z","message":{"role":"user","content":"look"}}),
            json!({"type":"assistant","timestamp":"2026-10-30T07:49:26.000Z","message":{"id":"m","content":[{"type":"tool_use","id":"ag","name":"Agent","input":{"description":"Look around","prompt":"ls","subagent_type":"Explore"}}]}}),
            json!({"type":"user","timestamp":"2026-10-30T07:49:30.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"ag","content":[{"type":"text","text":"[Subagent hand-back] x The report follows:\n  Found it"}]}]},"toolUseResult":{"status":"completed","agentId":"t1","content":[{"type":"text","text":"Found it"}],"totalDurationMs":4000,"totalTokens":1200}}),
        ];
        std::fs::write(&path, lines.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        let sub = dir.path().join("s").join("subagents");
        std::fs::create_dir_all(&sub).unwrap();
        let own = [
            json!({"type":"user","isSidechain":true,"agentId":"t1","timestamp":"2026-10-30T07:49:26.100Z","message":{"role":"user","content":"ls"}}),
            json!({"type":"assistant","isSidechain":true,"agentId":"t1","timestamp":"2026-10-30T07:49:27.000Z","message":{"id":"c","model":"claude-haiku-5-5","content":[{"type":"text","text":"Found it"}]}}),
        ];
        std::fs::write(sub.join("agent-t1.jsonl"), own.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        std::fs::write(sub.join("agent-t1.meta.json"), r#"{"agentType":"Explore","model":"claude-haiku-5-5"}"#).unwrap();
        let t = Transcript::load(&path).unwrap();
        let a = &t.agents[0];
        assert_eq!((a.title.as_str(), a.state, a.ms, a.tokens), ("Look around", AgentState::Completed, Some(4000), Some(1200)));
        assert_eq!(a.result.as_deref(), Some("Found it"));
        assert_eq!(a.model.as_deref(), Some("claude-haiku-5-5"));
        assert!(
            matches!(&a.transcript.entries[..], [Entry::User { .. }, Entry::Text { .. }, Entry::TurnEnd(_)]),
            "{:#?}",
            a.transcript.entries
        );
    }

    #[test]
    fn loads_a_saved_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let lines = [
            json!({"type":"user","timestamp":"2026-10-30T07:49:25.000Z","message":{"role":"user","content":"hi"}}),
            json!({"type":"assistant","timestamp":"2026-10-30T07:49:27.500Z","message":{"id":"m","content":[{"type":"text","text":"hello"}]}}),
            json!({"type":"user","timestamp":"2026-10-30T07:50:00.000Z","message":{"role":"user","content":"again"}}),
            json!({"type":"assistant","timestamp":"2026-10-30T07:50:01.000Z","message":{"id":"m2","content":[{"type":"text","text":"ok"}]}}),
        ];
        std::fs::write(&path, lines.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        // A program started at the second message replays it: left out.
        let early = Transcript::load_before(&path, Some(1_793_346_600_000)).unwrap();
        assert_eq!(early.entries.len(), 3, "{:?}", early.entries);
        let t = Transcript::load(&path).unwrap();
        let end = |ms| Entry::TurnEnd(TurnEnd { ms, interrupted: false, error: None });
        assert_eq!(t.entries.len(), 6, "{:?}", t.entries);
        assert_eq!(t.entries[2], end(2500));
        assert_eq!(t.entries[5], end(1000));
        assert!(!t.busy);
        assert_eq!(t.title, None);
        // Its name: Claude's, unless the user gave one.
        let named = |more: &[Value]| {
            let all = lines.iter().chain(more).map(|l| l.to_string() + "\n").collect::<String>();
            std::fs::write(&path, all).unwrap();
            Transcript::load_before(&path, Some(1_793_346_600_000)).unwrap().title.clone()
        };
        let (old, new) = (json!({"type":"ai-title","aiTitle":"Old"}), json!({"type":"ai-title","aiTitle":"New"}));
        assert_eq!(named(&[old.clone(), new.clone()]).as_deref(), Some("New"));
        assert_eq!(named(&[json!({"type":"custom-title","customTitle":"Mine"}), new]).as_deref(), Some("Mine"));
        // Each message keeps the time its line was saved at.
        assert!(matches!(&t.entries[0], Entry::User { at: Some(1_793_346_565_000), .. }), "{:?}", t.entries[0]);
        assert!(matches!(&t.entries[1], Entry::Text { at: Some(1_793_346_567_500), .. }), "{:?}", t.entries[1]);
    }

    #[test]
    fn reads_timestamps() {
        assert_eq!(timestamp_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(timestamp_ms("2026-10-30T07:49:25.177Z"), Some(1_793_346_565_177));
        assert_eq!(timestamp_ms("nope"), None);
    }
}
