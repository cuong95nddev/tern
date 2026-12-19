//! Codex's chat: `codex app-server`, JSON-RPC lines on stdin and stdout.
//!
//! [`CodexDriver`] folds what the server says for the UI, [`CodexFollow`] is
//! what the daemon reads of the same lines. Both leave out other threads'
//! notifications: a sub-agent's, or those of the thread a handoff left
//! behind. Its requests they take, unanswered they would hold its turn.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tern_bridge::context::Reading;

use super::rollout::{self, agent_path_title};
use crate::claude::launch;
use crate::driver::{ChatCaps, ChatDriver, ChatFollow, Said, Start};
use crate::model::{
    AgentState, Answer, Ask, Elicit, ElicitAnswer, Entry, Field, Model, PermissionMode, Subagent, Tool, Transcript, TurnEnd,
};

/// The id of the request that opens the conversation.
const OPEN: u64 = 1;
/// The id of the request for its models.
const MODELS: &str = "models";
/// The id of the request for its skills.
const SKILLS: &str = "skills";
/// The ids of the requests reading a conversation's goal (quietly: an old
/// Codex has none) and changing it (the user's: a refusal shows).
const GOAL_READ: &str = "goal-read";
const GOAL: &str = "goal";
/// The id of the clear before a new objective replaces the goal there is
/// (Orca's: it resets the goal's identity and usage).
const GOAL_REPLACE: &str = "goal-replace";
/// Orca's words for a replacement whose clear went through but not its set.
const GOAL_LOST: &str = "Codex cleared the previous goal but could not set the new goal. Set the goal again to continue.";
/// The JSON-RPC error for a method the client doesn't have.
const NO_METHOD: i64 = -32601;
/// How many characters of the first message title a notification.
const TITLE_CHARS: usize = 60;

/// What a resume refused by the thread's writer shows as.
const STILL_OPEN: &str = "This conversation is still open in a terminal: close it there, then send a message here.";

fn str_at<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or_default()
}

/// A JSON-RPC id as requests are kept by: its text.
pub(crate) fn id_text(id: &Value) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}

/// The id `text` (see [`id_text`]) on the wire.
pub(crate) fn wire_id(text: &str) -> Value {
    text.parse::<u64>().map_or_else(|_| json!(text), |n| json!(n))
}

/// `line` tells of a thread other than `thread`. A request of any thread is
/// the user's to answer, and its settling goes with it.
fn elsewhere(line: &Value, thread: Option<&str>) -> bool {
    let settles = line.get("method").and_then(Value::as_str) == Some("serverRequest/resolved");
    let of = line.pointer("/params/threadId").and_then(Value::as_str).filter(|_| line.get("id").is_none() && !settles);
    matches!((of, thread), (Some(of), Some(thread)) if of != thread)
}

/// How full the window is, from a `thread/tokenUsage/updated`.
fn reading(line: &Value) -> Option<Reading> {
    let usage = line.pointer("/params/tokenUsage")?;
    let total = usage.pointer("/last/totalTokens")?.as_u64()?;
    let size = usage.get("modelContextWindow")?.as_u64().filter(|s| *s > 0)?;
    Some(Reading { percent: rollout::context_percent(total, size), size })
}

/// The words of a `userMessage` item.
fn user_text(item: &Value) -> String {
    let parts = item.get("content").and_then(Value::as_array).into_iter().flatten();
    parts.filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n")
}

/// The line a `commandExecution` ran, without the shell around it:
/// `/bin/zsh -lc 'ls -a'` is `ls -a`.
fn command_line(item: &Value) -> String {
    let command = str_at(item, "/command");
    let line = command.split_once(" -lc ").map_or(command, |(_, line)| line);
    line.strip_prefix('\'').and_then(|l| l.strip_suffix('\'')).unwrap_or(line).to_owned()
}

/// The tools a started item shows as: a change to each file, or one call.
fn item_tools(item: &Value) -> Vec<Tool> {
    let id = str_at(item, "/id");
    let tool = |name: &str, input: Value| Tool { id: id.to_owned(), ..Tool::new(name.to_owned(), input) };
    match str_at(item, "/type") {
        "commandExecution" => vec![tool("Bash", json!({ "command": command_line(item) }))],
        "fileChange" => {
            let changes = item.get("changes").and_then(Value::as_array).into_iter().flatten();
            changes
                .enumerate()
                .map(|(i, c)| {
                    let (path, diff) = (str_at(c, "/path"), str_at(c, "/diff"));
                    let added = str_at(c, "/kind/type") == "add";
                    let mut t = tool(if added { "Write" } else { "Edit" }, json!({ "file_path": path }));
                    t.id = format!("{id}:{i}");
                    if added {
                        t.input["content"] = json!(diff);
                    } else {
                        t.patch = Some(diff.to_owned());
                    }
                    t
                })
                .collect()
        },
        "mcpToolCall" => {
            let name = format!("mcp__{}__{}", str_at(item, "/server"), str_at(item, "/tool"));
            vec![tool(&name, item.get("arguments").cloned().unwrap_or_else(|| json!({})))]
        },
        "webSearch" => vec![tool("WebSearch", json!({ "query": str_at(item, "/query") }))],
        _ => Vec::new(),
    }
}

/// What a finished item's tools show as their result, and whether it failed.
fn item_result(item: &Value) -> (String, bool) {
    let failed = !matches!(str_at(item, "/status"), "" | "completed");
    match str_at(item, "/type") {
        "commandExecution" => {
            let code = item.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
            (str_at(item, "/aggregatedOutput").to_owned(), failed || code != 0)
        },
        "mcpToolCall" => {
            let result = item.get("result").filter(|r| !r.is_null()).map(Value::to_string);
            (result.unwrap_or_else(|| str_at(item, "/error/message").to_owned()), failed)
        },
        _ => (String::new(), failed),
    }
}

/// The line that opens conversation `thread`.
fn resume_line(thread: &str) -> String {
    json!({ "id": OPEN, "method": "thread/resume", "params": { "threadId": thread } }).to_string()
}

fn request(id: &str, method: &str, params: Value) -> String {
    json!({ "id": id, "method": method, "params": params }).to_string()
}

/// `codex app-server`.
#[derive(Debug, Default)]
pub struct CodexDriver {
    /// The conversation, once the server said.
    thread: Option<String>,
    /// The running turn.
    turn: Option<String>,
    /// The conversation was asked for and isn't open yet.
    opening: bool,
    /// The conversation to resume, until it has opened: a refused resume is
    /// asked again with the next message.
    resuming: Option<String>,
    /// What the user sent meanwhile, and the id each was sent under.
    queued: Vec<(String, Vec<String>, String)>,
    /// Messages sent that the server is yet to echo: already shown.
    sent: Vec<String>,
    /// The entries of the running turn's items, by item id.
    items: HashMap<String, Vec<usize>>,
    /// The tools of other threads' running items, by item id: shown once one
    /// asks for approval, for the user to see what they are allowing.
    others: HashMap<String, Vec<Tool>>,
    /// What the user picked, said with each turn.
    model: Option<String>,
    effort: Option<String>,
    /// The permission mode the user picked, said with each turn as Orca does
    /// (`codexStructuredPermissionPolicy`); the last turn's was planning.
    mode: Option<PermissionMode>,
    planned: bool,
    /// The model the thread runs, as the server said: a plan's
    /// `collaborationMode` names one.
    thread_model: Option<String>,
    /// The sub-agents this thread started: the call that started each, by
    /// its thread; and the fold of each one's thread, as Orca reads Codex's
    /// helpers (`subAgentActivity`, `collabAgentToolCall` spawns).
    subthreads: HashMap<String, String>,
    children: HashMap<String, CodexDriver>,
    /// The account's usage windows, as `account/rateLimits/updated` last
    /// told them: what a usage-limit error says when it resets by.
    windows: [Option<UsageWindow>; 2],
    /// The fast tier the user turned on or off, said with each turn; and
    /// the id of each model's fast tier, as `model/list` names it.
    fast: Option<bool>,
    fast_tiers: HashMap<String, String>,
    /// The folder it runs in; and the skills it has there, which a message
    /// naming `$skill` sends as such.
    cwd: PathBuf,
    skills: Vec<crate::Skill>,
    /// The turn each message the user sent began, by its id: where a rewind
    /// or a fork cuts (the turns saved show by their own ids). And the
    /// messages a `turn/start` asked for, by its request, until it answers.
    turn_of: HashMap<String, String>,
    starting: HashMap<String, Vec<String>>,
    /// The goal the user set starts its work: the chat stays busy.
    goal_starts: bool,
    /// The conversation has a goal: a new objective clears it first.
    has_goal: bool,
    /// The objective that replaces the goal once it is cleared; and that
    /// the clear went through, until it is set.
    goal_next: Option<String>,
    goal_cleared: bool,
}

/// A usage window Codex reports (`primary`: 5 hours, `secondary`: a week).
#[derive(Debug, Default, Clone, PartialEq)]
struct UsageWindow {
    used: Option<f64>,
    /// When it resets, in seconds since the Unix epoch.
    resets_at: Option<f64>,
}

/// Within this many percent of a window, it may be the one spent.
const NEARLY_SPENT_PERCENT: f64 = 90.0;

/// The kind of a Codex error (`codexErrorInfo`): a string, or an object of
/// one key, by its version.
fn error_kind(error: &Value) -> &str {
    match error.get("codexErrorInfo") {
        Some(Value::String(s)) => s,
        Some(Value::Object(o)) => o.keys().next().map_or("", String::as_str),
        _ => "",
    }
}

/// The usage limit an error of Codex's (`{message, codexErrorInfo,
/// additionalDetails}`) says was hit, with when it resets: by the spent
/// windows the last report named, else by its words (Orca's
/// `CodexUsageLimits.failure`).
fn usage_limit(error: &Value, windows: &[Option<UsageWindow>; 2], now_ms: u64) -> Option<crate::LimitHit> {
    if error_kind(error) != "usageLimitExceeded" {
        return None;
    }
    let message = str_at(error, "/message");
    let more = str_at(error, "/additionalDetails");
    let text = [message, if more != message { more } else { "" }].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n");
    // A window whose reset is past is no longer what blocks.
    let live: Vec<&UsageWindow> = windows
        .iter()
        .flatten()
        .filter(|w| w.used.is_some() && w.resets_at.is_none_or(|r| r <= 0.0 || r * 1000.0 > now_ms as f64))
        .collect();
    let fullest = live.iter().filter_map(|w| w.used).fold(-1.0, f64::max);
    let threshold = if fullest >= 100.0 {
        100.0
    } else if fullest >= NEARLY_SPENT_PERCENT {
        fullest
    } else {
        f64::INFINITY
    };
    let spent: Vec<&&UsageWindow> = live.iter().filter(|w| w.used.is_some_and(|u| u >= threshold)).collect();
    let said = crate::codex_limit_reset(&text, chrono::Local::now());
    let resets: Vec<u64> = spent.iter().filter_map(|w| w.resets_at.filter(|r| *r > 0.0)).map(|r| (r * 1000.0) as u64).collect();
    let resets_at = match spent.len() {
        0 => said,
        n if resets.len() == n => resets.into_iter().max(),
        1 => said,
        _ => None,
    };
    Some(crate::LimitHit { resets_at, text })
}

/// The fast tier `m` (a `model/list` row) offers: `serviceTiers` of
/// `{id, name}`, or older catalogs' bare `additionalSpeedTiers` (Orca's
/// `readCodexServiceTiers` + `isFastServiceTier`).
fn fast_tier(m: &Value) -> Option<String> {
    let fast = |s: &str| s.eq_ignore_ascii_case("fast");
    let modern = m.get("serviceTiers").and_then(Value::as_array).filter(|t| !t.is_empty());
    match modern {
        Some(tiers) => tiers.iter().find(|t| fast(str_at(t, "/id")) || fast(str_at(t, "/name"))).map(|t| str_at(t, "/id").to_owned()),
        None => m.get("additionalSpeedTiers")?.as_array()?.iter().filter_map(Value::as_str).find(|t| fast(t)).map(str::to_owned),
    }
    .filter(|id| !id.is_empty())
}

/// The models a `model/list` answer names.
fn models(result: &Value) -> Vec<Model> {
    let all = result.get("data").and_then(Value::as_array).into_iter().flatten();
    all.filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true) && !str_at(m, "/model").is_empty())
        .map(|m| Model {
            value: str_at(m, "/model").to_owned(),
            name: str_at(m, "/displayName").to_owned(),
            description: str_at(m, "/description").to_owned(),
            efforts: m
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|e| str_at(e, "/reasoningEffort").to_owned())
                .filter(|e| !e.is_empty())
                .collect(),
            default_effort: Some(str_at(m, "/defaultReasoningEffort").to_owned()).filter(|e| !e.is_empty()),
            resolved: str_at(m, "/model").to_owned(),
            is_default: m.get("isDefault").and_then(Value::as_bool) == Some(true),
            fast: fast_tier(m).is_some(),
        })
        .collect()
}

/// The commands of Codex's the chat runs through the app server.
const CODEX_COMMANDS: [(&str, &str); 3] = [
    ("compact", "Compact the conversation"),
    ("review", "Review the current changes"),
    ("goal", "Set a goal Codex works toward until it is done"),
];

/// What Codex is told for permission mode `mode`: its approval policy and
/// sandbox, as Orca's chats say them. Codex has no mode that only edits:
/// Default asks before it writes (a read-only sandbox), Accept Edits writes
/// in the workspace and asks for the rest, Bypass is full access.
fn codex_policy(mode: PermissionMode) -> (&'static str, &'static str) {
    match mode {
        PermissionMode::Bypass => ("never", "dangerFullAccess"),
        PermissionMode::AcceptEdits | PermissionMode::Auto => ("on-request", "workspaceWrite"),
        PermissionMode::Default | PermissionMode::Plan => ("on-request", "readOnly"),
    }
}

/// The lines before any other.
fn hello_lines() -> Vec<String> {
    let hello =
        json!({ "id": 0, "method": "initialize", "params": { "clientInfo": { "name": "tern", "version": env!("CARGO_PKG_VERSION") } } });
    vec![hello.to_string(), json!({ "method": "initialized" }).to_string()]
}

/// The question for its models.
fn models_line() -> String {
    request(MODELS, "model/list", json!({}))
}

/// A `ThreadGoal` as the chat keeps it; none for `null`.
fn goal(v: &Value) -> Option<crate::Goal> {
    let objective = v.get("objective")?.as_str()?.to_owned();
    let secs = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some(crate::Goal {
        objective,
        status: str_at(v, "/status").to_owned(),
        used_s: secs("timeUsedSeconds"),
        updated_ms: secs("updatedAt") * 1000,
    })
}

/// Ask for the skills of folder `cwd` (Orca's `requestCodexSkillReport`).
fn skills_line(cwd: &Path, reload: bool) -> String {
    let mut params = json!({ "cwds": [cwd.to_string_lossy()] });
    if reload {
        params["forceReload"] = json!(true);
    }
    request(SKILLS, "skills/list", params)
}

/// The skills a `skills/list` answer names for folder `cwd` (its entry,
/// else the first), enabled ones only (Orca's `codexSkillRows`).
fn skills(result: &Value, cwd: &Path) -> Vec<crate::Skill> {
    let entries = result.get("data").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let cwd = cwd.to_string_lossy();
    let entry = entries.iter().find(|e| str_at(e, "/cwd") == cwd).or(entries.first());
    let all = entry.and_then(|e| e.get("skills")).and_then(Value::as_array).into_iter().flatten();
    all.filter(|s| s.get("enabled").and_then(Value::as_bool) != Some(false))
        .filter_map(|s| {
            let (name, path) = (str_at(s, "/name"), str_at(s, "/path"));
            let description = [str_at(s, "/interface/shortDescription"), str_at(s, "/shortDescription"), str_at(s, "/description")]
                .into_iter()
                .find(|d| !d.is_empty())
                .unwrap_or_default();
            (!name.is_empty() && !path.is_empty()).then(|| crate::Skill {
                name: name.to_owned(),
                path: path.to_owned(),
                description: description.to_owned(),
            })
        })
        .collect()
}

impl CodexDriver {
    /// What `text` (with `images`, as data URLs) goes in as: it steers a
    /// running turn, or starts one with the model, effort and permission
    /// mode picked.
    fn turn_line(&mut self, thread: &str, text: &str, images: &[String]) -> (String, String) {
        let id = crate::new_session_id();
        let method = if self.turn.is_some() { "turn/steer" } else { "turn/start" };
        let mut input = vec![json!({ "type": "text", "text": text })];
        input.extend(images.iter().map(|url| json!({ "type": "image", "url": url })));
        input.extend(
            crate::named_skills(text, &self.skills).into_iter().map(|s| json!({ "type": "skill", "name": s.name, "path": s.path })),
        );
        let mut params = json!({ "threadId": thread, "input": input });
        if self.turn.is_none() {
            if let Some(model) = &self.model {
                params["model"] = json!(model);
            }
            if let Some(effort) = &self.effort {
                params["effort"] = json!(effort);
            }
            // A model with no fast tier runs at the standard one (Orca's
            // `codexTurnRequestOptions`).
            if let Some(on) = self.fast {
                let model = self.model.as_ref().or(self.thread_model.as_ref());
                let tier = model.and_then(|m| self.fast_tiers.get(m)).filter(|_| on);
                params["serviceTier"] = json!(tier.map_or("default", String::as_str));
            }
            if let Some(mode) = self.mode {
                let (approval, sandbox) = codex_policy(mode);
                params["approvalPolicy"] = json!(approval);
                params["sandboxPolicy"] = json!({ "type": sandbox });
                // Plan mode is Codex's collaboration mode; once left, the
                // next turn says so.
                let plan = mode == PermissionMode::Plan;
                if let Some(model) = self.model.clone().or(self.thread_model.clone()).filter(|_| plan || self.planned) {
                    params["collaborationMode"] = json!({
                        "mode": if plan { "plan" } else { "default" },
                        "settings": { "model": model, "reasoning_effort": self.effort, "developer_instructions": null },
                    });
                    self.planned = plan;
                }
            }
        }
        // A message steered into a running turn began none: no rewind
        // goes to just before it.
        if method == "turn/start" {
            self.starting.insert(id.clone(), vec![id.clone()]);
        }
        (id.clone(), request(&id, method, params))
    }

    fn item_started(&mut self, t: &mut Transcript, item: &Value) {
        let id = str_at(item, "/id");
        if self.items.contains_key(id) {
            return;
        }
        if self.sub_agent_item(t, item, false) {
            return;
        }
        let tools = item_tools(item);
        if tools.is_empty() {
            return;
        }
        let first = t.entries.len();
        t.entries.extend(tools.into_iter().map(Entry::Tool));
        self.items.insert(id.to_owned(), (first..t.entries.len()).collect());
    }

    /// An item that tells of a sub-agent: one starting (`subAgentActivity`
    /// `started`, a `spawnAgent` call) is its card's call, one ending settles
    /// it. Other calls on sub-agents (wait, send input) show nothing: the
    /// cards tell how they stand. True when `item` is such an item.
    fn sub_agent_item(&mut self, t: &mut Transcript, item: &Value, done: bool) -> bool {
        let id = str_at(item, "/id");
        match str_at(item, "/type") {
            "subAgentActivity" => {
                let thread = str_at(item, "/agentThreadId");
                if thread.is_empty() {
                    return true;
                }
                match str_at(item, "/kind") {
                    "started" if !self.subthreads.contains_key(thread) => {
                        let title = agent_path_title(str_at(item, "/agentPath")).unwrap_or_else(|| "Sub-agent".to_owned());
                        self.new_sub_agent(t, id, thread, &title, "", item);
                    },
                    "completed" | "failed" | "interrupted" | "closed" => {
                        let state = match str_at(item, "/kind") {
                            "failed" => AgentState::Failed,
                            "interrupted" | "closed" => AgentState::Stopped,
                            _ => AgentState::Completed,
                        };
                        if let Some(a) = self.subthreads.get(thread).and_then(|tool| t.agents.iter_mut().find(|a| a.tool_id == *tool)) {
                            a.settle(state, Some(crate::now_ms()));
                        }
                    },
                    _ => {},
                }
                true
            },
            "collabAgentToolCall" => {
                if str_at(item, "/tool") == "spawnAgent" {
                    let prompt = str_at(item, "/prompt");
                    let receivers = item.get("receiverThreadIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
                    let title = prompt.lines().next().map(|l| l.chars().take(80).collect::<String>()).unwrap_or_default();
                    let title = if title.trim().is_empty() { "Sub-agent".to_owned() } else { title };
                    for thread in receivers.collect::<Vec<_>>() {
                        if !self.subthreads.contains_key(thread) {
                            self.new_sub_agent(t, id, thread, &title, prompt, item);
                        }
                    }
                    if done && str_at(item, "/status") == "failed" {
                        for a in t.agents.iter_mut().filter(|a| a.tool_id == id) {
                            a.settle(AgentState::Failed, Some(crate::now_ms()));
                        }
                    }
                }
                true
            },
            _ => false,
        }
    }

    /// Note sub-agent `thread`, started by item `id`: its card's call, and
    /// its own conversation.
    fn new_sub_agent(&mut self, t: &mut Transcript, id: &str, thread: &str, title: &str, prompt: &str, item: &Value) {
        self.subthreads.insert(thread.to_owned(), id.to_owned());
        self.children.insert(thread.to_owned(), CodexDriver { thread: Some(thread.to_owned()), ..Self::default() });
        if t.tool(id).is_none() {
            let call = Tool { id: id.to_owned(), ..Tool::new("Agent".to_owned(), json!({ "description": title, "prompt": prompt })) };
            t.entries.push(Entry::Tool(call));
        }
        let model = Some(str_at(item, "/model").to_owned()).filter(|m| !m.is_empty());
        t.agents.push(Subagent {
            tool_id: id.to_owned(),
            task_id: Some(thread.to_owned()),
            title: title.to_owned(),
            prompt: prompt.to_owned(),
            model,
            started: Some(crate::now_ms()),
            transcript: Transcript { busy: true, ..Default::default() },
            ..Default::default()
        });
    }

    /// Follow the sub-agents a saved conversation shows, and theirs: a line
    /// of theirs after it resumes goes in their conversation.
    fn know_agents(&mut self, agents: &[Subagent]) {
        for a in agents {
            let Some(thread) = a.task_id.clone() else { continue };
            let mut child = CodexDriver { thread: Some(thread.clone()), ..Self::default() };
            child.know_agents(&a.transcript.agents);
            self.subthreads.insert(thread.clone(), a.tool_id.clone());
            self.children.insert(thread, child);
        }
    }

    /// Fold a line of sub-agent `thread` into its conversation, at any
    /// depth; false when no sub-agent of this thread's has it.
    fn sub_agent_line(&mut self, t: &mut Transcript, thread: &str, v: &Value) -> bool {
        if let Some(tool) = self.subthreads.get(thread).cloned() {
            let (Some(child), Some(a)) = (self.children.get_mut(thread), t.agents.iter_mut().find(|a| a.tool_id == tool)) else {
                return false;
            };
            child.fold_line_value(&mut a.transcript, v);
            let method = v.get("method").and_then(Value::as_str).unwrap_or_default();
            match method {
                "turn/started" => {
                    if a.state.live() {
                        a.transcript.busy = true;
                    }
                },
                "thread/tokenUsage/updated" => {
                    a.tokens = v.pointer("/params/tokenUsage/total/totalTokens").and_then(Value::as_u64).or(a.tokens);
                },
                "item/started" => {
                    if let Some(tools) = Some(item_tools(&v["params"]["item"])).filter(|t| !t.is_empty()) {
                        a.tool_uses = Some(a.tool_uses.unwrap_or(0) + 1);
                        let (verb, target) = crate::summary::line(&tools[0], None);
                        a.progress = Some([verb, target].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "));
                    }
                },
                "item/completed" if str_at(v, "/params/item/type") == "agentMessage" => {
                    let text = str_at(v, "/params/item/text").trim();
                    if !text.is_empty() {
                        a.result = Some(text.to_owned());
                    }
                },
                "turn/completed" => {
                    let state = match str_at(v, "/params/turn/status") {
                        "failed" => AgentState::Failed,
                        "interrupted" => AgentState::Stopped,
                        _ => AgentState::Completed,
                    };
                    a.ms = v.pointer("/params/turn/durationMs").and_then(Value::as_u64).or(a.ms);
                    a.settle(state, Some(crate::now_ms()));
                },
                _ => {},
            }
            return true;
        }
        for (th, child) in &mut self.children {
            let Some(tool) = self.subthreads.get(th) else { continue };
            if let Some(a) = t.agents.iter_mut().find(|a| a.tool_id == *tool)
                && child.sub_agent_line(&mut a.transcript, thread, v)
            {
                return true;
            }
        }
        false
    }

    /// A sub-agent's request: by the thread it asks for, the sub-agent asking.
    fn asking_agent(&self, params: &Value) -> Option<String> {
        let thread = params.get("threadId").and_then(Value::as_str)?;
        (Some(thread) != self.thread.as_deref()).then(|| thread.to_owned())
    }

    /// [`ChatDriver::fold_line`] for a line read already.
    fn fold_line_value(&mut self, t: &mut Transcript, v: &Value) -> Option<String> {
        if elsewhere(v, self.thread.as_deref()) {
            let thread = str_at(v, "/params/threadId").to_owned();
            self.sub_agent_line(t, &thread, v);
            // Its requests still need what it is doing.
            self.other_thread(t, v);
            t.version += 1;
            return None;
        }
        let reply = match (v.get("method").and_then(Value::as_str), v.get("id")) {
            (Some(method), Some(_)) => self.server_request(t, v, method),
            // Its skills changed on disk: ask again.
            (Some("skills/changed"), None) => Some(skills_line(&self.cwd, true)),
            (Some(method), None) => {
                self.notification(t, v, method);
                None
            },
            (None, _) => self.response(t, v),
        };
        t.version += 1;
        reply
    }

    /// A line of another thread: only what its requests will need is kept.
    fn other_thread(&mut self, t: &mut Transcript, v: &Value) {
        let item = &v["params"]["item"];
        let id = str_at(item, "/id");
        match v.get("method").and_then(Value::as_str) {
            Some("item/started") => {
                let tools = item_tools(item);
                if !tools.is_empty() {
                    self.others.insert(id.to_owned(), tools);
                }
            },
            Some("item/completed") if self.others.remove(id).is_none() && self.items.contains_key(id) => self.item_completed(t, item),
            _ => {},
        }
    }

    /// Show the tools of another thread's item, now that it asks.
    fn show_other(&mut self, t: &mut Transcript, item: &str) {
        if let Some(tools) = self.others.remove(item) {
            let first = t.entries.len();
            t.entries.extend(tools.into_iter().map(Entry::Tool));
            self.items.insert(item.to_owned(), (first..t.entries.len()).collect());
        }
    }

    fn item_completed(&mut self, t: &mut Transcript, item: &Value) {
        let id = str_at(item, "/id");
        if self.sub_agent_item(t, item, true) {
            return;
        }
        match str_at(item, "/type") {
            "agentMessage" => {
                let text = str_at(item, "/text").to_owned();
                match self.items.remove(id).and_then(|ix| ix.first().copied()).and_then(|i| t.entries.get_mut(i)) {
                    Some(Entry::Text { text: shown, streaming, .. }) => (*shown, *streaming) = (text, false),
                    _ => t.entries.push(Entry::Text { text, streaming: false, at: Some(crate::now_ms()) }),
                }
            },
            "userMessage" => {
                let text = user_text(item);
                match self.sent.iter().position(|s| *s == text) {
                    Some(i) => drop(self.sent.remove(i)),
                    None => t.entries.push(Entry::User { text, images: Vec::new(), at: Some(crate::now_ms()), id: None }),
                }
            },
            "contextCompaction" => t.entries.push(Entry::Notice { text: "Conversation compacted".into(), error: false }),
            // The plan a turn in plan mode proposes: a document, shown as
            // its reply (Orca's `plan-document`).
            "plan" => {
                let text = str_at(item, "/text").to_owned();
                if !text.trim().is_empty() {
                    t.entries.push(Entry::Text { text, streaming: false, at: Some(crate::now_ms()) });
                }
            },
            _ => {
                self.item_started(t, item);
                let (result, error) = item_result(item);
                for i in self.items.remove(id).into_iter().flatten() {
                    if let Some(Entry::Tool(tool)) = t.entries.get_mut(i) {
                        (tool.result, tool.error) = (Some(result.clone()), error);
                    }
                }
            },
        }
    }

    fn delta(&mut self, t: &mut Transcript, params: &Value) {
        let (id, piece) = (str_at(params, "/itemId"), str_at(params, "/delta"));
        match self.items.get(id).and_then(|ix| ix.first()).and_then(|&i| t.entries.get_mut(i)) {
            Some(Entry::Text { text, .. }) => text.push_str(piece),
            _ => {
                t.entries.push(Entry::Text { text: piece.to_owned(), streaming: true, at: Some(crate::now_ms()) });
                self.items.insert(id.to_owned(), vec![t.entries.len() - 1]);
            },
        }
    }

    fn turn_completed(&mut self, t: &mut Transcript, turn: &Value) {
        let status = str_at(turn, "/status");
        // An item the turn left behind, as an interrupted command is.
        for i in std::mem::take(&mut self.items).into_values().flatten() {
            if let Some(Entry::Tool(tool)) = t.entries.get_mut(i)
                && tool.result.is_none()
            {
                (tool.result, tool.error) = (Some(String::new()), true);
            }
        }
        t.settle();
        let error = (status == "failed").then(|| str_at(turn, "/error/message").to_owned());
        if status == "failed"
            && let Some(hit) = usage_limit(&turn["error"], &self.windows, crate::now_ms())
        {
            t.limit = Some(hit);
        }
        let ms = turn.get("durationMs").and_then(Value::as_u64).unwrap_or(0);
        t.entries.push(Entry::TurnEnd(TurnEnd { ms, interrupted: status == "interrupted", error }));
        t.busy = false;
        self.turn = None;
    }

    fn notification(&mut self, t: &mut Transcript, v: &Value, method: &str) {
        let params = &v["params"];
        match method {
            "turn/started" => {
                t.busy = true;
                self.turn = Some(str_at(params, "/turn/id").to_owned());
            },
            "turn/completed" => self.turn_completed(t, &params["turn"]),
            "item/started" => self.item_started(t, &params["item"]),
            "item/completed" => self.item_completed(t, &params["item"]),
            "item/agentMessage/delta" => self.delta(t, params),
            // What a running command prints, as it prints it.
            "item/commandExecution/outputDelta" => {
                let (id, piece) = (str_at(params, "/itemId"), str_at(params, "/delta"));
                if let Some(Entry::Tool(tool)) = self.items.get(id).and_then(|ix| ix.first()).and_then(|&i| t.entries.get_mut(i)) {
                    tool.push_output(piece.as_bytes());
                }
            },
            "thread/tokenUsage/updated" => t.context = reading(v).or(t.context),
            "serverRequest/resolved" => {
                let id = params.get("requestId").map(id_text).unwrap_or_default();
                // Unanswered here: the server took it back.
                if t.waiting() {
                    t.set_answer(&id, Answer::Withdrawn);
                }
            },
            "error" if params.get("willRetry").and_then(Value::as_bool) != Some(true) => {
                if let Some(hit) = usage_limit(&params["error"], &self.windows, crate::now_ms()) {
                    t.limit = Some(hit);
                }
                t.entries.push(Entry::Notice { text: str_at(params, "/error/message").to_owned(), error: true });
            },
            // The account's usage (Orca's `CodexUsageLimits.observe`): only
            // Codex's own limit, not another a plan has.
            "account/rateLimits/updated" => {
                let update = &params["rateLimits"];
                if update.get("limitId").is_none_or(|id| id.is_null() || id == "codex") {
                    for (n, key) in ["primary", "secondary"].into_iter().enumerate() {
                        match update.get(key) {
                            Some(Value::Null) => self.windows[n] = None,
                            Some(w @ Value::Object(_)) => {
                                let had = self.windows[n].get_or_insert_default();
                                if let Some(u) = w.get("usedPercent") {
                                    had.used = u.as_f64();
                                }
                                if let Some(r) = w.get("resetsAt") {
                                    had.resets_at = r.as_f64();
                                }
                            },
                            _ => {},
                        }
                    }
                }
            },
            "account/updated" => self.windows = Default::default(),
            "thread/goal/updated" => t.goal = goal(&params["goal"]),
            "thread/goal/cleared" => t.goal = None,
            _ => {},
        }
    }

    /// A request of the server's: what to write back, when it isn't the user's to answer.
    fn server_request(&mut self, t: &mut Transcript, v: &Value, method: &str) -> Option<String> {
        let (id, params) = (id_text(&v["id"]), &v["params"]);
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let item = str_at(params, "/itemId");
                let agent = self.asking_agent(params).filter(|th| t.agent_by_task(th).is_some());
                // A sub-agent's work shows in its own conversation.
                let theirs = agent.as_ref().and_then(|_| self.others.get(item)).and_then(|tools| tools.first()).cloned();
                if agent.is_none() {
                    self.show_other(t, item);
                }
                let tool = self.items.get(item).and_then(|ix| ix.first()).and_then(|&i| t.entries.get(i)).cloned();
                let tool = theirs.map(Entry::Tool).or(tool);
                let (name, input) = match tool {
                    Some(Entry::Tool(tool)) => (tool.name.clone(), tool.input.clone()),
                    _ if method.contains("commandExecution") => ("Bash".to_owned(), json!({ "command": str_at(params, "/command") })),
                    // Nothing says what would change: not for the user to allow blind.
                    _ => {
                        t.entries.push(Entry::Notice { text: "Declined a file change that came without its details".into(), error: true });
                        return Some(json!({ "id": v["id"], "result": { "decision": "decline" } }).to_string());
                    },
                };
                let ask = Ask {
                    request_id: id,
                    tool_name: name,
                    tool_use_id: Some(item.to_owned()),
                    input,
                    suggestions: Value::Null,
                    answer: None,
                    agent,
                };
                t.entries.push(Entry::Ask(ask));
                None
            },
            "mcpServer/elicitation/request" => {
                let schema = params.get("requestedSchema");
                let required: Vec<&str> = schema
                    .and_then(|s| s.get("required"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let props = schema.and_then(|s| s.get("properties")).and_then(Value::as_object);
                let fields = props.into_iter().flatten().map(|(n, p)| Field::parse(n, p, required.contains(&n.as_str()))).collect();
                let url = (str_at(params, "/mode") == "url").then(|| str_at(params, "/url").to_owned()).filter(|u| !u.is_empty());
                let (server, message) = (str_at(params, "/serverName").to_owned(), str_at(params, "/message").to_owned());
                t.entries.push(Entry::Elicit(Elicit { request_id: id, server, message, url, fields, answer: None }));
                None
            },
            other => {
                t.entries.push(Entry::Notice { text: format!("A request this chat can't answer: “{other}”"), error: false });
                Some(
                    json!({ "id": v["id"], "error": { "code": NO_METHOD, "message": format!("unsupported request {other}") } }).to_string(),
                )
            },
        }
    }

    /// An answer: to a request of ours, or one of the user's, replayed.
    fn response(&mut self, t: &mut Transcript, v: &Value) -> Option<String> {
        if v.get("id").and_then(Value::as_str) == Some(GOAL_REPLACE) {
            if let Some(error) = v.get("error") {
                t.entries.push(Entry::Notice { text: str_at(error, "/message").to_owned(), error: true });
                if self.turn.is_none() {
                    t.busy = false;
                }
                (self.goal_next, self.goal_starts) = (None, false);
                return None;
            }
            t.goal = None;
            // Only for the clear this driver asked (not one replayed).
            let objective = self.goal_next.take()?;
            self.goal_cleared = true;
            let params = json!({ "threadId": self.thread.clone()?, "origin": "user", "objective": objective, "status": "active" });
            return Some(request(GOAL, "thread/goal/set", params));
        }
        if let Some(which @ (GOAL_READ | GOAL)) = v.get("id").and_then(Value::as_str) {
            let cleared = which == GOAL && std::mem::take(&mut self.goal_cleared);
            match (v.get("result"), v.get("error")) {
                (Some(result), _) => {
                    if let Some(g) = result.get("goal") {
                        t.goal = goal(g);
                    } else if result.get("cleared").and_then(Value::as_bool) == Some(true) {
                        t.goal = None;
                    }
                },
                (_, Some(error)) if which == GOAL => {
                    let text = if cleared { GOAL_LOST.to_owned() } else { str_at(error, "/message").to_owned() };
                    t.entries.push(Entry::Notice { text, error: true });
                },
                _ => {},
            }
            // A `/goal` that only read it started no work.
            if which == GOAL && self.turn.is_none() && !self.goal_starts {
                t.busy = false;
            }
            self.goal_starts = false;
            return None;
        }
        if v.get("id").and_then(Value::as_str) == Some(SKILLS) {
            // A Codex too old to list them has none to name.
            if let Some(result) = v.get("result") {
                self.skills = skills(result, &self.cwd);
                t.skills = self.skills.clone();
            }
            return None;
        }
        if v.get("id").and_then(Value::as_str) == Some(MODELS) {
            // A Codex too old to say has none to pick.
            if let Some(result) = v.get("result") {
                t.models = models(result);
                let rows = result.get("data").and_then(Value::as_array).into_iter().flatten();
                self.fast_tiers = rows.filter_map(|m| Some((str_at(m, "/model").to_owned(), fast_tier(m)?))).collect();
            }
            return None;
        }
        if let Some(error) = v.get("error") {
            let opening = std::mem::take(&mut self.opening);
            let message = str_at(error, "/message");
            let refused = opening && message.contains("active writer");
            t.entries.push(Entry::Notice { text: if refused { STILL_OPEN.to_owned() } else { message.to_owned() }, error: true });
            t.busy = false;
            return None;
        }
        let result = v.get("result")?;
        if let Some(thread) = result.pointer("/thread/id").and_then(Value::as_str) {
            // A later one is the fresh conversation a handoff goes on in.
            if self.thread.as_deref().is_some_and(|old| old != thread) {
                t.handoff = Some(None);
                t.context = None;
            }
            if let Some(model) = result.get("model").and_then(Value::as_str) {
                t.model = Some(model.to_owned());
                self.thread_model = Some(model.to_owned());
            }
            self.thread = Some(thread.to_owned());
            t.session_id = Some(thread.to_owned());
            // What the slash menu offers of Codex's own (Orca's list, those
            // the app server runs).
            if t.commands.is_empty() {
                t.commands = CODEX_COMMANDS.iter().map(|(n, d)| ((*n).to_owned(), (*d).to_owned())).collect();
            }
            if t.skills.is_empty() {
                t.skills = self.skills.clone();
            }
            self.opening = false;
            self.resuming = None;
            let queued = std::mem::take(&mut self.queued);
            let text = queued.iter().map(|(t, ..)| t.as_str()).collect::<Vec<_>>().join("\n\n");
            let ids: Vec<String> = queued.iter().map(|(.., id)| id.clone()).collect();
            let images: Vec<String> = queued.into_iter().flat_map(|(_, i, _)| i).collect();
            if text.is_empty() && images.is_empty() {
                return None;
            }
            let (id, line) = self.turn_line(thread, &text, &images);
            // The messages that waited all went into this turn.
            if let Some(started) = self.starting.get_mut(&id) {
                *started = ids;
            }
            return Some(line);
        }
        // The turn a message began.
        if let Some(turn) = result.pointer("/turn/id").and_then(Value::as_str)
            && let Some(messages) = self.starting.remove(&id_text(&v["id"]))
        {
            for m in messages {
                self.turn_of.insert(m, turn.to_owned());
            }
            return None;
        }
        let id = id_text(&v["id"]);
        match (str_at(result, "/decision"), str_at(result, "/action")) {
            ("accept", _) => t.set_answer(&id, Answer::Allow),
            ("acceptForSession", _) => t.set_answer(&id, Answer::AllowSession),
            ("decline", _) => t.set_answer(&id, Answer::Deny),
            (_, "accept") => t.set_elicit_answer(&id, ElicitAnswer::Accept(result.get("content").cloned().unwrap_or(Value::Null))),
            (_, "decline") => t.set_elicit_answer(&id, ElicitAnswer::Decline),
            _ => {},
        }
        None
    }
}

impl ChatDriver for CodexDriver {
    fn agent(&self) -> &'static str {
        tern_agent::CODEX
    }

    fn caps(&self) -> ChatCaps {
        ChatCaps { permission_modes: true, models: true, elicitation: true, images: true, interrupt: true, steer: true, rewind: true }
    }

    /// The turn before the one message `prompt` began, as the conversation
    /// saved at `saved` orders them.
    fn rewind_point(&self, saved: &Path, prompt: &str) -> Option<Option<String>> {
        let turn = self.turn_of.get(prompt).map_or(prompt, String::as_str);
        let turns = rollout::user_turns(&std::fs::read_to_string(saved).ok()?);
        let at = turns.iter().position(|(t, _)| t == turn)?;
        Some(at.checked_sub(1).map(|i| turns[i].0.clone()))
    }

    /// Through its latest turn: the whole of it.
    fn fork_point(&self, saved: &Path) -> Option<(String, Option<u64>)> {
        let turns = rollout::user_turns(&std::fs::read_to_string(saved).ok()?);
        turns.last().map(|(t, _)| (t.clone(), None))
    }

    /// `thread/fork` of the conversation through its turn `through` (none
    /// kept: a fresh one), in place of opening one.
    fn fork_lines(&mut self, fork: &crate::Fork, cwd: &Path) -> Option<Vec<String>> {
        self.opening = true;
        self.cwd = cwd.to_owned();
        let open = match &fork.through {
            Some(turn) => json!({ "id": OPEN, "method": "thread/fork", "params": { "threadId": fork.from, "lastTurnId": turn, "excludeTurns": true } })
                .to_string(),
            None => json!({ "id": OPEN, "method": "thread/start", "params": {} }).to_string(),
        };
        let mut lines = hello_lines();
        lines.extend([open, models_line(), skills_line(cwd, false)]);
        Some(lines)
    }

    fn command(&self, user_args: &str, _: &Start, quote: fn(&str) -> String) -> String {
        // Its descriptor's command and args: a user file may change them.
        let registry = tern_agent::registry();
        let mut line = registry.get(tern_agent::CODEX).map_or_else(|| tern_agent::CODEX.to_owned(), |d| launch::start(d, quote));
        if !user_args.is_empty() {
            line.push(' ');
            line.push_str(user_args);
        }
        line.push_str(" {tern-settings} app-server");
        line
    }

    fn start_lines(&mut self, session: &str, resume: bool, cwd: &Path) -> Vec<String> {
        self.opening = true;
        self.cwd = cwd.to_owned();
        let open = if resume {
            self.resuming = Some(session.to_owned());
            resume_line(session)
        } else {
            // It runs in the chat's folder.
            json!({ "id": OPEN, "method": "thread/start", "params": {} }).to_string()
        };
        let mut lines = hello_lines();
        lines.extend([open, models_line(), skills_line(cwd, false)]);
        // The goal a resumed conversation has.
        if resume {
            lines.push(request(GOAL_READ, "thread/goal/get", json!({ "threadId": session })));
        }
        lines
    }

    fn fold_line(&mut self, t: &mut Transcript, line: &str) -> Option<String> {
        let v: Value = serde_json::from_str(line).ok()?;
        let reply = self.fold_line_value(t, &v);
        self.has_goal = t.goal.is_some();
        reply
    }

    /// Stop a sub-agent: interrupt its thread's turn.
    fn control_line(&mut self, control: &crate::Control) -> Option<String> {
        let thread = self.thread.clone();
        match control {
            crate::Control::GoalClear => {
                self.goal_starts = false;
                return Some(request(GOAL, "thread/goal/clear", json!({ "threadId": thread?, "origin": "user" })));
            },
            crate::Control::GoalStatus { status } => {
                self.goal_starts = status == "active";
                return Some(request(GOAL, "thread/goal/set", json!({ "threadId": thread?, "origin": "user", "status": status })));
            },
            _ => {},
        }
        let crate::Control::StopTask { task_id } = control else { return None };
        fn find<'a>(d: &'a CodexDriver, thread: &str) -> Option<&'a CodexDriver> {
            d.children.get(thread).or_else(|| d.children.values().find_map(|c| find(c, thread)))
        }
        let child = find(self, task_id)?;
        let turn = child.turn.as_ref()?;
        Some(request(&crate::new_session_id(), "turn/interrupt", json!({ "threadId": task_id, "turnId": turn })))
    }

    fn user_line(&mut self, session: &str, text: &str, images: &[(&str, &[u8])]) -> (String, String) {
        use base64::Engine as _;
        self.sent.push(text.to_owned());
        let images: Vec<String> = images
            .iter()
            .map(|(mime, bytes)| format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
            .collect();
        if self.opening || self.resuming.is_some() {
            let id = crate::new_session_id();
            self.queued.push((text.to_owned(), images, id.clone()));
            let line = self.resuming.as_deref().filter(|_| !self.opening).map(resume_line).unwrap_or_default();
            self.opening = true;
            return (id, line);
        }
        let thread = self.thread.clone().unwrap_or_else(|| session.to_owned());
        // The commands Codex runs itself, which a turn's text would not.
        if images.is_empty() && self.turn.is_none() {
            let id = crate::new_session_id();
            match text.trim() {
                "/compact" => {
                    self.sent.pop();
                    return (id.clone(), request(&id, "thread/compact/start", json!({ "threadId": thread })));
                },
                // Codex's `/goal`: an objective sets the goal, which starts
                // the work toward it; alone, it reads the goal back.
                line if line == "/goal" || line.starts_with("/goal ") => {
                    self.sent.pop();
                    let objective = line["/goal".len()..].trim();
                    if objective.is_empty() {
                        self.goal_starts = false;
                        return (id, request(GOAL, "thread/goal/get", json!({ "threadId": thread })));
                    }
                    self.goal_starts = true;
                    // Orca's: a goal there is is cleared first, which resets
                    // its identity and usage; the set follows its answer.
                    if self.has_goal {
                        self.goal_next = Some(objective.to_owned());
                        return (id, request(GOAL_REPLACE, "thread/goal/clear", json!({ "threadId": thread, "origin": "user" })));
                    }
                    let params = json!({ "threadId": thread, "origin": "user", "objective": objective, "status": "active" });
                    return (id, request(GOAL, "thread/goal/set", params));
                },
                "/review" => {
                    self.sent.pop();
                    let params = json!({ "threadId": thread, "target": { "type": "uncommittedChanges" }, "delivery": "inline" });
                    return (id.clone(), request(&id, "review/start", params));
                },
                _ => {},
            }
        }
        self.turn_line(&thread, text, &images)
    }

    fn choose_mode(&mut self, mode: PermissionMode) {
        self.mode = Some(mode);
    }

    fn choose_fast(&mut self, on: bool) {
        self.fast = Some(on);
    }

    fn modes(&self) -> Vec<PermissionMode> {
        vec![PermissionMode::Default, PermissionMode::AcceptEdits, PermissionMode::Plan, PermissionMode::Bypass]
    }

    fn clear_line(&mut self, _: &str, _: &Path) -> String {
        request(&crate::new_session_id(), "thread/start", json!({ "sessionStartSource": "clear" }))
    }

    fn answer_line(&self, ask: &Ask, answer: &Answer) -> Option<String> {
        let decision = match answer {
            Answer::Allow => "accept",
            Answer::AllowSession => "acceptForSession",
            Answer::Deny | Answer::DenyWith(_) => "decline",
            Answer::Answered(_) | Answer::Withdrawn => return None,
        };
        Some(json!({ "id": wire_id(&ask.request_id), "result": { "decision": decision } }).to_string())
    }

    fn elicit_line(&self, e: &Elicit, answer: &ElicitAnswer) -> Option<String> {
        let result = match answer {
            ElicitAnswer::Accept(content) => json!({ "action": "accept", "content": content }),
            ElicitAnswer::Decline | ElicitAnswer::Withdrawn => json!({ "action": "decline" }),
        };
        Some(json!({ "id": wire_id(&e.request_id), "result": result }).to_string())
    }

    fn interrupt_line(&self) -> Option<String> {
        let (thread, turn) = (self.thread.as_ref()?, self.turn.as_ref()?);
        Some(request(&crate::new_session_id(), "turn/interrupt", json!({ "threadId": thread, "turnId": turn })))
    }

    fn mode_line(&self, _: PermissionMode) -> Option<String> {
        None
    }

    fn model_line(&self, _: &str) -> Option<String> {
        None
    }

    fn choose(&mut self, model: Option<&str>, effort: Option<&str>) {
        (self.model, self.effort) = (model.map(str::to_owned), effort.map(str::to_owned));
    }

    fn probe(&mut self, quote: fn(&str) -> String) -> Option<(String, Vec<String>)> {
        let registry = tern_agent::registry();
        let start = registry.get(tern_agent::CODEX).map_or_else(|| tern_agent::CODEX.to_owned(), |d| launch::start(d, quote));
        let mut lines = hello_lines();
        lines.push(models_line());
        Some((format!("{start} app-server"), lines))
    }

    fn shift(&mut self, by: usize) {
        self.items.values_mut().flatten().for_each(|i| *i += by);
    }

    fn reset(&mut self) {
        // What the user picked outlives the conversation.
        *self = Self { model: self.model.take(), effort: self.effort.take(), ..Self::default() };
    }

    fn load(&mut self, t: &mut Transcript, path: &Path, before: Option<u64>, _: Vec<(u64, Value)>) -> io::Result<()> {
        let text = std::fs::read_to_string(path)?;
        // `<home>/sessions/YYYY/MM/DD/<file>`: its sub-agents' are there too.
        let home = path.ancestors().nth(5).map_or_else(rollout::codex_home, Path::to_path_buf);
        let agents = rollout::sub_agents(&text, before, &home);
        self.know_agents(&agents);
        *t = Transcript { entries: rollout::history(&text, before), context: rollout::context_reading(path), agents, ..Default::default() };
        Ok(())
    }

    fn ended(&mut self, t: &mut Transcript, why: Option<String>) {
        self.turn = None;
        t.ended(why);
    }
}

/// What the daemon reads of a Codex chat.
#[derive(Debug, Default)]
pub struct CodexFollow {
    thread: Option<String>,
}

impl ChatFollow for CodexFollow {
    fn follow(&mut self, v: &Value, out: &mut Vec<Said>) {
        if elsewhere(v, self.thread.as_deref()) {
            return;
        }
        let Some(method) = v.get("method").and_then(Value::as_str) else {
            if v.get("error").is_some() {
                // The questions for its models, skills and goal are no turn.
                if !matches!(v.get("id").and_then(Value::as_str), Some(MODELS | SKILLS | GOAL_READ | GOAL)) {
                    out.push(Said::TurnEnded);
                }
            } else if let Some(thread) = v.pointer("/result/thread/id").and_then(Value::as_str) {
                self.thread = Some(thread.to_owned());
                out.push(Said::Session(thread.to_owned()));
            }
            return;
        };
        match method {
            "turn/started" => out.push(Said::TurnStarted),
            "turn/completed" => out.push(Said::TurnEnded),
            "thread/tokenUsage/updated" => out.extend(reading(v).map(Said::Reading)),
            "serverRequest/resolved" => out.push(Said::Settled(v.pointer("/params/requestId").map(id_text).unwrap_or_default())),
            "item/completed" if str_at(v, "/params/item/type") == "userMessage" => {
                let text = user_text(&v["params"]["item"]);
                let line = text.lines().next().unwrap_or_default().trim();
                if !line.is_empty() {
                    out.push(Said::Title(line.chars().take(TITLE_CHARS).collect()));
                }
            },
            m if m.ends_with("Delta") || m.ends_with("/delta") => out.push(Said::Streamed),
            m if v.get("id").is_some() && (m.ends_with("/requestApproval") || m == "mcpServer/elicitation/request") => {
                out.push(Said::Ask(id_text(&v["id"])));
            },
            _ => {},
        }
    }

    fn wrote(&mut self, v: &Value, out: &mut Vec<Said>) {
        match v.get("method").and_then(Value::as_str) {
            Some("turn/start") => out.push(Said::TurnStarted),
            None if v.get("result").is_some() || v.get("error").is_some() => {
                out.push(Said::Settled(v.get("id").map(id_text).unwrap_or_default()));
            },
            _ => {},
        }
    }

    fn notice(&self, v: &Value, agent: &str) -> Option<String> {
        match v.get("method")?.as_str()? {
            "item/commandExecution/requestApproval" => Some(format!("{agent} asks to run a command")),
            "item/fileChange/requestApproval" => Some(format!("{agent} asks to change files")),
            "mcpServer/elicitation/request" => Some(format!("{} asks for your input", str_at(v, "/params/serverName"))),
            "turn/completed" => match str_at(v, "/params/turn/status") {
                "interrupted" => None,
                "completed" => Some(format!("{agent} finished")),
                _ => Some(format!("{agent} stopped with an error")),
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn a_turn_says_the_mode_images_and_plan_as_orca_does() {
        let mut d = CodexDriver { thread: Some("th".into()), thread_model: Some("gpt-5".into()), ..Default::default() };
        d.choose_mode(PermissionMode::Plan);
        let (_, line) = d.user_line("th", "plan it", &[("image/png", b"png")]);
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["method"], "turn/start");
        let p = &v["params"];
        assert_eq!((&p["approvalPolicy"], &p["sandboxPolicy"]["type"]), (&json!("on-request"), &json!("readOnly")));
        assert_eq!((&p["collaborationMode"]["mode"], &p["collaborationMode"]["settings"]["model"]), (&json!("plan"), &json!("gpt-5")));
        assert_eq!((&p["input"][1]["type"], &p["input"][1]["url"]), (&json!("image"), &json!("data:image/png;base64,cG5n")));
        // Out of plan mode: the next turn says so once, then not again.
        d.choose_mode(PermissionMode::Bypass);
        let v: Value = serde_json::from_str(&d.user_line("th", "go", &[]).1).unwrap();
        assert_eq!((&v["params"]["approvalPolicy"], &v["params"]["sandboxPolicy"]["type"]), (&json!("never"), &json!("dangerFullAccess")));
        assert_eq!(v["params"]["collaborationMode"]["mode"], "default");
        let v: Value = serde_json::from_str(&d.user_line("th", "more", &[]).1).unwrap();
        assert!(v["params"].get("collaborationMode").is_none());
        // Codex's own commands go to the app server, not into a turn.
        let v: Value = serde_json::from_str(&d.user_line("th", "/compact", &[]).1).unwrap();
        assert_eq!(v["method"], "thread/compact/start");
    }
    use crate::driver::{ChatDriver, ChatFollow, Said};
    use crate::model::{Answer, Entry, Transcript};

    const THREAD: &str = "01a1aaef-8567-79c1-bb1a-67c648ca8aff";
    const SECOND_TURN: &str = "01a1aaef-a8f8-7dd3-9e8d-37b785833b90";

    /// Codex 0.177's own lines: a turn that runs one sub-agent (see `fixtures/subagent.jsonl`).
    #[test]
    fn a_sub_agent_works_in_its_own_conversation() {
        let mut d = CodexDriver::default();
        let mut t = Transcript::default();
        d.start_lines("", false, Path::new("/"));
        for line in include_str!("fixtures/subagent.jsonl").lines() {
            d.fold_line(&mut t, line);
        }
        let bash = |t: &Transcript| t.entries.iter().filter(|e| matches!(e, Entry::Tool(c) if c.name == "Bash")).count();
        // Its card in the conversation, its work in its own.
        assert_eq!(t.agents.len(), 1, "{:#?}", t.entries);
        let a = &t.agents[0];
        assert_eq!(a.title, "Run Shell Commands");
        assert_eq!(a.task_id.as_deref(), Some("01a28361-e9a3-77b3-b720-bfb8e899740d"));
        assert_eq!(a.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(a.state, AgentState::Completed);
        assert!(a.result.as_deref().is_some_and(|r| r.contains("1 a.txt")), "{:?}", a.result);
        assert!(a.tokens.is_some());
        assert_eq!(bash(&a.transcript), 1);
        assert!(matches!(a.transcript.entries.last(), Some(Entry::TurnEnd(_))));
        assert!(t.entries.iter().any(|e| matches!(e, Entry::Tool(c) if c.name == "Agent" && c.id == a.tool_id)));
        // The parent's own command stays its own.
        assert_eq!(bash(&t), 1);
        assert_eq!(agent_path_title("/root/fix_the_tests").as_deref(), Some("Fix The Tests"));
    }

    #[test]
    fn a_resumed_chat_shows_its_sub_agents_and_follows_them() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/12/17");
        std::fs::create_dir_all(&day).unwrap();
        let parent = day.join("rollout-2026-12-17T16-42-24-01a28361-9da7-74b0-a1ab-1c2d6b86b1d9.jsonl");
        std::fs::write(&parent, include_str!("fixtures/sub_parent.jsonl")).unwrap();
        std::fs::write(
            day.join("rollout-2026-12-17T16-42-41-01a28361-e9a3-77b3-b720-bfb8e899740d.jsonl"),
            include_str!("fixtures/sub_child.jsonl"),
        )
        .unwrap();
        let mut d = CodexDriver::default();
        let mut t = Transcript::default();
        d.load(&mut t, &parent, None, Vec::new()).unwrap();
        assert_eq!(t.agents.len(), 1);
        assert_eq!(t.agents[0].transcript.entries.iter().filter(|e| matches!(e, Entry::Tool(_))).count(), 1);
        // Asked more after it resumes, its work goes in its own conversation.
        d.start_lines("01a28361-9da7-74b0-a1ab-1c2d6b86b1d9", true, Path::new("/"));
        d.fold_line(&mut t, &json!({ "id": OPEN, "result": { "thread": { "id": "01a28361-9da7-74b0-a1ab-1c2d6b86b1d9" } } }).to_string());
        let main_bash = |t: &Transcript| t.entries.iter().filter(|e| matches!(e, Entry::Tool(c) if c.name == "Bash")).count();
        let before = main_bash(&t);
        let more = json!({ "method": "item/started", "params": { "threadId": "01a28361-e9a3-77b3-b720-bfb8e899740d",
            "item": { "type": "commandExecution", "id": "x", "command": "pwd" } } });
        d.fold_line(&mut t, &more.to_string());
        assert_eq!(t.agents[0].transcript.entries.iter().filter(|e| matches!(e, Entry::Tool(_))).count(), 2);
        assert_eq!(main_bash(&t), before);
    }

    #[test]
    fn a_sub_agent_is_stopped_by_interrupting_its_turn() {
        let mut d = CodexDriver::default();
        let mut t = Transcript::default();
        d.start_lines("", false, Path::new("/"));
        let lines: Vec<&str> = include_str!("fixtures/subagent.jsonl").lines().collect();
        let upto = lines.iter().position(|l| l.contains("\"commandExecution\"") && l.contains("e9a3-77b3")).unwrap();
        for line in &lines[..=upto] {
            d.fold_line(&mut t, line);
        }
        assert_eq!(t.agents[0].state, AgentState::Running);
        assert!(t.agents[0].progress.is_some());
        let thread = t.agents[0].task_id.clone().unwrap();
        let stop: Value = serde_json::from_str(&d.control_line(&crate::Control::StopTask { task_id: thread.clone() }).unwrap()).unwrap();
        assert_eq!((&stop["method"], &stop["params"]["threadId"]), (&json!("turn/interrupt"), &json!(thread)));
    }

    /// A rewind cuts after the turn before the one its message began, by
    /// the turn ids Codex saved (or the one a message sent here began), and
    /// the agent goes on in `thread/fork` of it.
    #[test]
    fn a_rewind_forks_through_the_turn_before() {
        let dir = tempfile::tempdir().unwrap();
        let saved = dir.path().join("rollout.jsonl");
        let user = |turn: &str, text: &str| {
            json!({"timestamp": "2026-12-18T08:00:00.000Z", "type": "event_msg", "payload": {"type": "item_completed", "thread_id": "th", "turn_id": turn,
                "item": {"type": "UserMessage", "id": format!("u-{turn}"), "content": [{"type": "text", "text": text}]}}})
            .to_string()
        };
        std::fs::write(&saved, [user("t1", "one"), user("t2", "two"), user("t2", "steered"), user("t3", "three")].join("\n")).unwrap();
        // Its history knows each message by its turn.
        let shown = rollout::history(&std::fs::read_to_string(&saved).unwrap(), None);
        assert!(matches!(&shown[0], Entry::User { id: Some(id), .. } if id == "t1"));
        let mut d = CodexDriver { thread: Some("th".into()), ..Default::default() };
        assert_eq!(d.rewind_point(&saved, "t1"), Some(None));
        assert_eq!(d.rewind_point(&saved, "t3"), Some(Some("t2".into())));
        assert_eq!(d.rewind_point(&saved, "nope"), None);
        assert_eq!(d.fork_point(&saved), Some(("t3".into(), None)));
        // A message sent here: the turn its `turn/start` began.
        let (id, _) = d.user_line("th", "four", &[]);
        let mut t = Transcript::default();
        d.fold_line(&mut t, &json!({"id": id, "result": {"turn": {"id": "t3"}}}).to_string());
        assert_eq!(d.rewind_point(&saved, &id), Some(Some("t2".into())));
        let lines = d.fork_lines(&crate::Fork { from: "th".into(), through: Some("t2".into()) }, Path::new("/w")).unwrap();
        let fork: Value =
            lines.iter().find_map(|l| serde_json::from_str::<Value>(l).ok().filter(|v| v["method"] == "thread/fork")).unwrap();
        assert_eq!((&fork["params"]["threadId"], &fork["params"]["lastTurnId"]), (&json!("th"), &json!("t2")));
        let fresh = d.fork_lines(&crate::Fork { from: "th".into(), through: None }, Path::new("/w")).unwrap();
        assert!(fresh.iter().any(|l| l.contains("thread/start")));
    }

    /// `/goal` sets the conversation's goal; its news keeps the banner's
    /// state; Pause, Resume and Clear change it (Orca's).
    #[test]
    fn a_goal_is_set_read_and_changed() {
        let (mut d, mut t) = (CodexDriver { thread: Some("th".into()), ..Default::default() }, Transcript::default());
        let (_, line) = d.user_line("th", "/goal make the tests pass", &[]);
        let set: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(set["method"], "thread/goal/set");
        assert_eq!((&set["params"]["objective"], &set["params"]["status"]), (&json!("make the tests pass"), &json!("active")));
        let g = json!({"threadId": "th", "objective": "make the tests pass", "status": "active", "createdAt": 1, "updatedAt": 100, "timeUsedSeconds": 65, "tokensUsed": 0});
        t.busy = true;
        d.fold_line(&mut t, &json!({"id": GOAL, "result": {"goal": g}}).to_string());
        // It starts work: still busy.
        assert!(t.busy);
        let goal = t.goal.clone().unwrap();
        assert_eq!((goal.label(true), goal.label(false), goal.used_s), (Some("Pursuing goal"), Some("Goal set"), 65));
        assert_eq!(crate::goal_time(goal.elapsed_s(100_000 + 10_000, Some(50_000))), "1m 15s");
        let paused = json!({"method": "thread/goal/updated", "params": {"threadId": "th", "goal": {"objective": "x", "status": "paused", "updatedAt": 2, "timeUsedSeconds": 3700}}});
        d.fold_line(&mut t, &paused.to_string());
        assert_eq!(t.goal.as_ref().map(|g| (g.label(false), crate::goal_time(g.used_s))), Some((Some("Paused goal"), "1h 1m".into())));
        let resume: Value =
            serde_json::from_str(&d.control_line(&crate::Control::GoalStatus { status: "active".into() }).unwrap()).unwrap();
        assert_eq!((&resume["method"], &resume["params"]["status"]), (&json!("thread/goal/set"), &json!("active")));
        let clear: Value = serde_json::from_str(&d.control_line(&crate::Control::GoalClear).unwrap()).unwrap();
        assert_eq!(clear["method"], "thread/goal/clear");
        d.fold_line(&mut t, &json!({"method": "thread/goal/cleared", "params": {"threadId": "th"}}).to_string());
        assert!(t.goal.is_none());
        // `/goal` alone reads it: no work starts.
        t.busy = true;
        let (_, line) = d.user_line("th", "/goal", &[]);
        assert!(line.contains("thread/goal/get"));
        d.fold_line(&mut t, &json!({"id": GOAL, "result": {"goal": null}}).to_string());
        assert!(!t.busy && t.goal.is_none());
    }

    /// Orca's replacement: a new objective over a goal clears it first, and
    /// is set once the clear is answered; a set that fails then says so.
    #[test]
    fn a_new_objective_clears_the_goal_before_it() {
        let (mut d, mut t) = (CodexDriver { thread: Some("th".into()), ..Default::default() }, Transcript::default());
        let g = json!({"objective": "old", "status": "active", "updatedAt": 1, "timeUsedSeconds": 9});
        d.fold_line(&mut t, &json!({"method": "thread/goal/updated", "params": {"threadId": "th", "goal": g}}).to_string());
        let (_, line) = d.user_line("th", "/goal new one", &[]);
        let clear: Value = serde_json::from_str(&line).unwrap();
        assert_eq!((&clear["method"], &clear["id"]), (&json!("thread/goal/clear"), &json!(GOAL_REPLACE)));
        let set = d.fold_line(&mut t, &json!({"id": GOAL_REPLACE, "result": {"cleared": true}}).to_string()).unwrap();
        let set: Value = serde_json::from_str(&set).unwrap();
        assert_eq!((&set["method"], &set["params"]["objective"]), (&json!("thread/goal/set"), &json!("new one")));
        assert!(t.goal.is_none());
        d.fold_line(&mut t, &json!({"id": GOAL, "error": {"message": "internal"}}).to_string());
        assert!(matches!(t.entries.last(), Some(Entry::Notice { text, .. }) if text == GOAL_LOST));
        // Replayed, the clear's answer asks for nothing again.
        let mut fresh = CodexDriver { thread: Some("th".into()), ..Default::default() };
        assert_eq!(fresh.fold_line(&mut t, &json!({"id": GOAL_REPLACE, "result": {"cleared": true}}).to_string()), None);
        // With no goal, the objective is set at once.
        let (_, line) = fresh.user_line("th", "/goal another", &[]);
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["method"], "thread/goal/set");
    }

    /// Its skills come from `skills/list` for the chat's folder; a message
    /// naming `$skill` sends the skill too (Orca's).
    #[test]
    fn a_message_naming_a_skill_sends_it() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        let start = d.start_lines("", false, Path::new("/w"));
        let ask: Value = serde_json::from_str(start.iter().find(|l| l.contains("skills/list")).unwrap()).unwrap();
        assert_eq!(ask["params"]["cwds"], json!(["/w"]));
        let list = json!({"id": SKILLS, "result": {"data": [
            {"cwd": "/other", "skills": [{"name": "nope", "path": "/n/SKILL.md"}]},
            {"cwd": "/w", "skills": [
                {"name": "review", "path": "/s/review/SKILL.md", "description": "Long", "interface": {"shortDescription": "Review it"}},
                {"name": "off", "path": "/s/off/SKILL.md", "enabled": false}]}]}});
        d.fold_line(&mut t, &list.to_string());
        assert_eq!(t.skills.iter().map(|s| (s.name.as_str(), s.description.as_str())).collect::<Vec<_>>(), [("review", "Review it")]);
        let line: Value = serde_json::from_str(&d.turn_line("th", "run $review please", &[]).1).unwrap();
        assert_eq!(line["params"]["input"][1], json!({"type": "skill", "name": "review", "path": "/s/review/SKILL.md"}));
        // Changed on disk: asked again.
        let again = d.fold_line(&mut t, &json!({"method": "skills/changed", "params": {}}).to_string()).unwrap();
        assert!(again.contains("forceReload"));
    }

    /// Fast mode is the model's fast service tier, said with each turn; off,
    /// or for a model with none, the standard one (Orca's).
    #[test]
    fn fast_mode_is_the_models_fast_tier() {
        let list = json!({"id": MODELS, "result": {"data": [
            {"model": "gpt-5.5", "displayName": "GPT-5.5", "serviceTiers": [{"id": "priority", "name": "Fast"}]},
            {"model": "old", "displayName": "Old", "serviceTiers": [], "additionalSpeedTiers": ["fast"]},
            {"model": "slow", "displayName": "Slow"}]}});
        let (mut d, mut t) = (CodexDriver { thread: Some("th".into()), ..Default::default() }, Transcript::default());
        d.fold_line(&mut t, &list.to_string());
        assert_eq!(t.models.iter().map(|m| m.fast).collect::<Vec<_>>(), [true, true, false]);
        let tier =
            |d: &mut CodexDriver| serde_json::from_str::<Value>(&d.turn_line("th", "hi", &[]).1).unwrap()["params"]["serviceTier"].clone();
        // Not asked: the thread's own.
        assert_eq!(tier(&mut d), Value::Null);
        d.choose_fast(true);
        d.choose(Some("gpt-5.5"), None);
        assert_eq!(tier(&mut d), json!("priority"));
        d.choose(Some("old"), None);
        assert_eq!(tier(&mut d), json!("fast"));
        d.choose(Some("slow"), None);
        assert_eq!(tier(&mut d), json!("default"));
        d.choose(Some("gpt-5.5"), None);
        d.choose_fast(false);
        assert_eq!(tier(&mut d), json!("default"));
    }

    /// A usage-limit error shows the limit card, resetting when the spent
    /// window the account's last report named does (Orca's).
    #[test]
    fn a_usage_limit_resets_by_the_spent_window() {
        let (mut d, mut t) = (CodexDriver { thread: Some("th".into()), ..Default::default() }, Transcript::default());
        let reset = (crate::now_ms() / 1000 + 3600) as f64;
        let report = json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {"limitId": "codex",
            "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": reset},
            "secondary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": reset + 86400.0}}}});
        d.fold_line(&mut t, &report.to_string());
        // Another limit a plan has says nothing of Codex's.
        let other = json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {"limitId": "premium", "primary": null}}});
        d.fold_line(&mut t, &other.to_string());
        let error = json!({"method": "error", "params": {"threadId": "th", "willRetry": false,
            "error": {"message": "You\u{2019}ve hit your usage limit. Try again at 3:05 PM.", "codexErrorInfo": "usageLimitExceeded"}}});
        d.fold_line(&mut t, &error.to_string());
        let hit = t.limit.clone().expect("the limit");
        assert_eq!(hit.resets_at, Some(reset as u64 * 1000));
        assert!(hit.text.contains("usage limit"));
        // Another failure is no limit.
        t.limit = None;
        let slow = json!({"method": "error", "params": {"threadId": "th", "willRetry": false,
            "error": {"message": "Slow down", "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}}}});
        d.fold_line(&mut t, &slow.to_string());
        assert!(t.limit.is_none());
        // A failed turn says it too.
        let failed = json!({"method": "turn/completed", "params": {"threadId": "th", "turn": {"id": "x", "status": "failed",
            "error": {"message": "You\u{2019}ve hit your usage limit.", "codexErrorInfo": "usageLimitExceeded"}}}});
        d.fold_line(&mut t, &failed.to_string());
        assert_eq!(t.limit.map(|l| l.resets_at), Some(Some(reset as u64 * 1000)));
    }

    /// The recording: `{"c": line}` the client wrote, `{"s": line}` the server did.
    fn recording() -> Vec<(bool, Value)> {
        include_str!("fixtures/app_server.jsonl")
            .lines()
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                match (v.get("c"), v.get("s")) {
                    (Some(c), _) => (true, c.clone()),
                    (_, Some(s)) => (false, s.clone()),
                    _ => panic!("{l}"),
                }
            })
            .collect()
    }

    /// The server's lines, up to the `n`th `turn/completed` (all with 0).
    fn server_lines(turns: usize) -> Vec<String> {
        let mut seen = 0;
        let mut lines = Vec::new();
        for (client, v) in recording() {
            if client {
                continue;
            }
            lines.push(v.to_string());
            seen += usize::from(v["method"] == "turn/completed");
            if turns > 0 && seen == turns {
                break;
            }
        }
        lines
    }

    fn fed(turns: usize) -> (CodexDriver, Transcript) {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        for line in server_lines(turns) {
            d.fold_line(&mut t, &line);
        }
        (d, t)
    }

    fn tools(t: &Transcript) -> Vec<&crate::Tool> {
        t.entries.iter().filter_map(|e| if let Entry::Tool(t) = e { Some(t) } else { None }).collect()
    }

    #[test]
    fn a_new_codex_chat_learns_its_thread() {
        let (d, t) = fed(1);
        assert_eq!(t.session_id.as_deref(), Some(THREAD));
        assert_eq!(d.thread.as_deref(), Some(THREAD));
    }

    #[test]
    fn a_message_during_a_turn_steers_it() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        let lines = server_lines(1);
        let started = lines.iter().position(|l| l.contains("turn/started")).unwrap();
        for line in &lines[..=started] {
            d.fold_line(&mut t, line);
        }
        let (_, line) = d.user_line(THREAD, "also this", &[]);
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["method"], "turn/steer");
    }

    #[test]
    fn a_picked_model_goes_with_each_turn() {
        let (mut d, mut t) = fed(1);
        let answer = json!({"id": MODELS, "result": {"data": [
            {"model": "gpt-6-luna", "displayName": "GPT-6-Luna", "description": "Fast", "hidden": false, "defaultReasoningEffort": "medium",
             "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "medium"}]},
            {"model": "secret", "displayName": "Secret", "hidden": true}]}});
        d.fold_line(&mut t, &answer.to_string());
        assert_eq!(t.models.len(), 1);
        assert_eq!((t.models[0].efforts.len(), t.models[0].default_effort.as_deref()), (2, Some("medium")));
        // One too old to say is no failed turn.
        let entries = t.entries.len();
        let refused = json!({"id": MODELS, "error": {"code": -32601, "message": "unknown method"}});
        d.fold_line(&mut t, &refused.to_string());
        assert_eq!((t.entries.len(), t.models.len()), (entries, 1));
        let mut out = Vec::new();
        CodexFollow::default().follow(&refused, &mut out);
        assert_eq!(out, []);
        d.choose(Some("gpt-6-luna"), Some("low"));
        let line: Value = serde_json::from_str(&d.user_line(THREAD, "hi", &[]).1).unwrap();
        assert_eq!((&line["params"]["model"], &line["params"]["effort"]), (&json!("gpt-6-luna"), &json!("low")));
    }

    #[test]
    fn a_line_of_another_thread_is_left_out() {
        let (mut d, mut t) = fed(1);
        let turn = json!({"method": "turn/started", "params": {"threadId": "sub", "turn": {"id": "x"}}}).to_string();
        d.fold_line(&mut t, &turn);
        assert!(!t.busy);
        let mut f = CodexFollow::default();
        let mut out = Vec::new();
        f.follow(&json!({"id": 1, "result": {"thread": {"id": "main"}}}), &mut out);
        out.clear();
        f.follow(&serde_json::from_str(&turn).unwrap(), &mut out);
        assert_eq!(out, []);
    }

    #[test]
    fn a_new_chat_starts_a_thread_and_an_old_one_resumes_it() {
        let mut d = CodexDriver::default();
        let start: Vec<Value> = d.start_lines("x", false, Path::new("/w")).iter().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(start[0]["method"], "initialize");
        assert_eq!(start[1]["method"], "initialized");
        assert_eq!(start[2]["method"], "thread/start");
        let mut d = CodexDriver::default();
        let resume: Value = serde_json::from_str(&d.start_lines("old", true, Path::new("/w"))[2]).unwrap();
        assert_eq!((&resume["method"], &resume["params"]["threadId"]), (&json!("thread/resume"), &json!("old")));
    }

    #[test]
    fn a_message_sent_before_the_thread_opens_goes_in_once_it_has() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        d.start_lines("x", false, Path::new("/w"));
        let (_, line) = d.user_line("x", "hi", &[]);
        assert_eq!(line, "", "nothing to write yet");
        let lines = server_lines(1);
        let opened = lines.iter().find(|l| l.contains("\"thread\"")).unwrap();
        let reply: Value = serde_json::from_str(&d.fold_line(&mut t, opened).unwrap()).unwrap();
        assert_eq!(reply["method"], "turn/start");
        assert_eq!(reply["params"]["threadId"], THREAD);
        assert_eq!(reply["params"]["input"][0]["text"], "hi");
    }

    #[test]
    fn codex_text_streams_then_settles() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        let lines = server_lines(1);
        let first = lines.iter().position(|l| l.contains("item/agentMessage/delta")).unwrap();
        for line in &lines[..=first] {
            d.fold_line(&mut t, line);
        }
        assert!(matches!(t.entries.last(), Some(Entry::Text { streaming: true, .. })), "{:?}", t.entries.last());
        for line in &lines[first + 1..] {
            d.fold_line(&mut t, line);
        }
        let texts: Vec<_> = t
            .entries
            .iter()
            .filter_map(|e| if let Entry::Text { text, streaming, .. } = e { Some((text.as_str(), *streaming)) } else { None })
            .collect();
        assert_eq!(texts.last(), Some(&("Done.", false)));
        assert!(texts.iter().all(|(_, streaming)| !streaming));
    }

    #[test]
    fn codex_command_is_a_tool_with_its_output() {
        let (_, t) = fed(1);
        let tools = tools(&t);
        assert_eq!((tools[0].name.as_str(), &tools[0].input["command"]), ("Bash", &json!("ls")));
        assert_eq!(tools[0].result.as_deref(), Some("a.txt\n"));
        assert!(!tools[0].error);
    }

    #[test]
    fn codex_file_change_is_a_tool_per_file() {
        let (_, t) = fed(1);
        let tools = tools(&t);
        assert_eq!((tools[1].name.as_str(), &tools[1].input["file_path"]), ("Write", &json!("/w/b.txt")));
        assert!(tools[1].done());
    }

    #[test]
    fn codex_approval_is_an_ask_and_answers_by_id() {
        let rec = recording();
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        for (client, v) in &rec {
            if !client {
                d.fold_line(&mut t, &v.to_string());
            }
            if v["method"] == "item/fileChange/requestApproval" {
                break;
            }
        }
        let Some(Entry::Ask(ask)) = t.entries.last().cloned() else { panic!("{:?}", t.entries.last()) };
        assert_eq!((ask.request_id.as_str(), ask.tool_name.as_str()), ("0", "Write"));
        assert_eq!(ask.input["file_path"], "/w/b.txt");
        let recorded = rec.iter().find(|(client, v)| *client && v.get("result").is_some()).unwrap();
        let line: Value = serde_json::from_str(&d.answer_line(&ask, &Answer::Allow).unwrap()).unwrap();
        assert_eq!(line, recorded.1);
        let session: Value = serde_json::from_str(&d.answer_line(&ask, &Answer::AllowSession).unwrap()).unwrap();
        assert_eq!(session["result"]["decision"], "acceptForSession");
        let deny: Value = serde_json::from_str(&d.answer_line(&ask, &Answer::Deny).unwrap()).unwrap();
        assert_eq!(deny["result"]["decision"], "decline");
    }

    #[test]
    fn an_answer_replayed_settles_its_ask() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        for (client, v) in recording() {
            if v["id"] == json!(0) && client && v.get("result").is_some() {
                d.fold_line(&mut t, &v.to_string());
                break;
            }
            if !client {
                d.fold_line(&mut t, &v.to_string());
            }
        }
        assert!(matches!(t.entries.last(), Some(Entry::Ask(a)) if a.answer == Some(Answer::Allow)), "{:?}", t.entries.last());
    }

    #[test]
    fn a_turn_ends_with_how_it_ended() {
        let (_, t) = fed(2);
        let ends: Vec<_> =
            t.entries.iter().filter_map(|e| if let Entry::TurnEnd(e) = e { Some((e.ms, e.interrupted)) } else { None }).collect();
        assert_eq!(ends, [(9038, false), (3828, true)]);
        assert!(!t.busy);
    }

    #[test]
    fn an_interrupted_command_doesnt_run_on() {
        let (_, t) = fed(2);
        assert!(tools(&t).iter().all(|t| t.done()), "{:?}", tools(&t));
    }

    #[test]
    fn codex_interrupt_names_the_running_turn() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        assert_eq!(d.interrupt_line(), None);
        let lines = server_lines(2);
        let second = lines.iter().position(|l| l.contains("turn/started") && l.contains(SECOND_TURN)).unwrap();
        for line in &lines[..=second] {
            d.fold_line(&mut t, line);
        }
        assert!(t.busy);
        let v: Value = serde_json::from_str(&d.interrupt_line().unwrap()).unwrap();
        assert_eq!(v["method"], "turn/interrupt");
        assert_eq!(v["params"], json!({"threadId": THREAD, "turnId": SECOND_TURN}));
    }

    #[test]
    fn codex_context_reading_from_token_usage() {
        let (_, t) = fed(1);
        let reading = t.context.unwrap();
        assert_eq!(reading.size, 258_400);
        assert!(reading.percent > 0. && reading.percent < 100.);
    }

    #[test]
    fn resume_refused_is_a_notice() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        d.start_lines(THREAD, true, Path::new("/w"));
        t.busy = true;
        let refused = server_lines(0).pop().unwrap();
        assert!(refused.contains("-32600"), "{refused}");
        assert_eq!(d.fold_line(&mut t, &refused), None);
        assert!(matches!(t.entries.last(), Some(Entry::Notice { text, error: true }) if text.contains("still open")), "{:?}", t.entries);
        assert!(!t.busy);
    }

    #[test]
    fn a_message_after_a_refused_resume_resumes_first() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        d.start_lines(THREAD, true, Path::new("/w"));
        d.fold_line(&mut t, &server_lines(0).pop().unwrap());
        let (_, line) = d.user_line(THREAD, "hi", &[]);
        let again: Value = serde_json::from_str(&line).unwrap();
        assert_eq!((&again["method"], &again["params"]["threadId"]), (&json!("thread/resume"), &json!(THREAD)));
        let opened = json!({"id": 1, "result": {"thread": {"id": THREAD}}}).to_string();
        let reply: Value = serde_json::from_str(&d.fold_line(&mut t, &opened).unwrap()).unwrap();
        assert_eq!((&reply["method"], &reply["params"]["input"][0]["text"]), (&json!("turn/start"), &json!("hi")));
    }

    #[test]
    fn a_running_command_streams_its_output() {
        let (mut d, mut t) = fed(1);
        let started = json!({"method": "item/started", "params": {"threadId": THREAD, "item": {"id": "c1", "type": "commandExecution", "command": "/bin/zsh -lc 'cargo build'"}}});
        d.fold_line(&mut t, &started.to_string());
        for piece in ["\u{1b}[32mCompiling\u{1b}[0m a\n", "Compiling b\n"] {
            let delta =
                json!({"method": "item/commandExecution/outputDelta", "params": {"threadId": THREAD, "itemId": "c1", "delta": piece}});
            d.fold_line(&mut t, &delta.to_string());
        }
        let tool = tools(&t).into_iter().find(|t| t.id == "c1").unwrap();
        assert_eq!(String::from_utf8_lossy(&tool.stream), "\u{1b}[32mCompiling\u{1b}[0m a\nCompiling b\n");
        assert_eq!(tool.streamed, tool.stream.len() as u64);
        assert!(!tool.done());
    }

    #[test]
    fn a_request_of_another_thread_is_still_asked() {
        let (mut d, mut t) = fed(1);
        let line = json!({"id": 9, "method": "item/commandExecution/requestApproval",
            "params": {"threadId": "sub", "itemId": "i", "command": "ls"}});
        d.fold_line(&mut t, &line.to_string());
        assert!(matches!(t.entries.last(), Some(Entry::Ask(a)) if a.request_id == "9"), "{:?}", t.entries.last());
        let (mut f, mut out) = (CodexFollow::default(), Vec::new());
        f.follow(&json!({"id": 1, "result": {"thread": {"id": "main"}}}), &mut out);
        out.clear();
        f.follow(&line, &mut out);
        assert_eq!(out, [Said::Ask("9".into())]);
    }

    fn sub_change(id: &str) -> Value {
        json!({"id": id, "type": "fileChange", "changes": [
            {"path": "/w/a.txt", "kind": {"type": "update"}, "diff": "-a\n+b\n"},
            {"path": "/w/b.txt", "kind": {"type": "add"}, "diff": "new\n"},
        ]})
    }

    #[test]
    fn a_change_another_thread_asks_for_shows_every_file() {
        let (mut d, mut t) = fed(1);
        let started = json!({"method": "item/started", "params": {"threadId": "sub", "item": sub_change("c")}});
        d.fold_line(&mut t, &started.to_string());
        assert!(tools(&t).iter().all(|tool| !tool.id.starts_with("c:")), "not shown until it asks");
        let ask = json!({"id": 9, "method": "item/fileChange/requestApproval", "params": {"threadId": "sub", "itemId": "c"}});
        assert_eq!(d.fold_line(&mut t, &ask.to_string()), None);
        let files: Vec<_> = tools(&t).iter().filter(|x| x.id.starts_with("c:")).map(|x| x.input["file_path"].clone()).collect();
        assert_eq!(files, [json!("/w/a.txt"), json!("/w/b.txt")]);
        assert!(matches!(t.entries.last(), Some(Entry::Ask(a)) if a.input["file_path"] == "/w/a.txt"), "{:?}", t.entries.last());
        let done = json!({"method": "item/completed", "params": {"threadId": "sub", "item": sub_change("c")}});
        d.fold_line(&mut t, &done.to_string());
        assert!(tools(&t).iter().filter(|x| x.id.starts_with("c:")).all(|x| x.result.is_some() && !x.error));
    }

    #[test]
    fn a_change_nothing_is_known_of_is_declined_not_asked() {
        let (mut d, mut t) = fed(1);
        let ask = json!({"id": 9, "method": "item/fileChange/requestApproval", "params": {"threadId": "sub", "itemId": "gone"}});
        let reply: Value = serde_json::from_str(&d.fold_line(&mut t, &ask.to_string()).expect("a reply")).unwrap();
        assert_eq!(reply, json!({"id": 9, "result": {"decision": "decline"}}));
        assert!(!t.entries.iter().any(|e| matches!(e, Entry::Ask(a) if a.request_id == "9")));
        assert!(matches!(t.entries.last(), Some(Entry::Notice { .. })), "{:?}", t.entries.last());
    }

    #[test]
    fn a_request_another_thread_takes_back_is_settled() {
        let (mut d, mut t) = fed(1);
        let ask = json!({"id": 9, "method": "item/commandExecution/requestApproval",
            "params": {"threadId": "sub", "itemId": "i", "command": "ls"}});
        d.fold_line(&mut t, &ask.to_string());
        let resolved = json!({"method": "serverRequest/resolved", "params": {"threadId": "sub", "requestId": 9}});
        d.fold_line(&mut t, &resolved.to_string());
        assert!(matches!(t.entries.last(), Some(Entry::Ask(a)) if a.answer == Some(Answer::Withdrawn)), "{:?}", t.entries.last());
        let (mut f, mut out) = (CodexFollow::default(), Vec::new());
        f.follow(&json!({"id": 1, "result": {"thread": {"id": "main"}}}), &mut out);
        out.clear();
        f.follow(&resolved, &mut out);
        assert_eq!(out, [Said::Settled("9".into())]);
    }

    #[test]
    fn a_message_the_user_sent_is_not_shown_twice() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        let text = "Run ls. Then create b.txt containing hi with apply_patch. Then say Done.";
        d.user_line(THREAD, text, &[]);
        t.push_user(text, Vec::new(), None);
        for line in server_lines(1) {
            d.fold_line(&mut t, &line);
        }
        assert_eq!(t.entries.iter().filter(|e| matches!(e, Entry::User { .. })).count(), 1);
    }

    #[test]
    fn a_message_someone_else_sent_is_shown() {
        let (_, t) = fed(1);
        assert!(matches!(&t.entries[0], Entry::User { text, .. } if text.starts_with("Run ls.")), "{:?}", t.entries[0]);
    }

    #[test]
    fn a_request_it_cant_answer_is_refused() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        let line = json!({"id": 7, "method": "item/tool/call", "params": {}}).to_string();
        let reply: Value = serde_json::from_str(&d.fold_line(&mut t, &line).unwrap()).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["error"]["code"], -32601);
    }

    #[test]
    fn an_mcp_form_is_an_elicit_and_answers_by_id() {
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        let line = json!({"id": 3, "method": "mcpServer/elicitation/request", "params": {
            "threadId": "t", "serverName": "deploy", "mode": "form", "message": "Which?",
            "requestedSchema": {"type": "object", "properties": {"env": {"type": "string"}}, "required": ["env"]},
        }});
        assert_eq!(d.fold_line(&mut t, &line.to_string()), None);
        let Some(Entry::Elicit(e)) = t.entries.last().cloned() else { panic!("{:?}", t.entries) };
        assert_eq!((e.server.as_str(), e.message.as_str(), e.fields.len()), ("deploy", "Which?", 1));
        let answer = crate::ElicitAnswer::Accept(json!({"env": "prod"}));
        let v: Value = serde_json::from_str(&d.elicit_line(&e, &answer).unwrap()).unwrap();
        assert_eq!(v, json!({"id": 3, "result": {"action": "accept", "content": {"env": "prod"}}}));
    }

    #[test]
    fn a_fresh_thread_tells_the_chat_it_was_cleared() {
        let (mut d, mut t) = fed(1);
        t.handoff = None;
        let line = json!({"id": "x", "result": {"thread": {"id": "fresh"}}});
        d.fold_line(&mut t, &line.to_string());
        assert_eq!(t.session_id.as_deref(), Some("fresh"));
        assert_eq!(t.handoff, Some(None));
    }

    #[test]
    fn load_shows_what_the_rollout_saved_with_its_turns_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.jsonl");
        std::fs::write(&path, include_str!("fixtures/rollout.jsonl")).unwrap();
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        d.load(&mut t, &path, None, Vec::new()).unwrap();
        assert!(t.entries.iter().any(|e| matches!(e, Entry::Text { text, .. } if text == "Done.")), "{:?}", t.entries);
        assert!(matches!(t.entries.last(), Some(Entry::TurnEnd(_))), "{:?}", t.entries.last());
    }

    #[test]
    fn load_stops_at_lines_saved_after_the_program_started() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.jsonl");
        std::fs::write(&path, include_str!("fixtures/rollout.jsonl")).unwrap();
        let (mut d, mut t) = (CodexDriver::default(), Transcript::default());
        d.load(&mut t, &path, Some(0), Vec::new()).unwrap();
        assert!(t.entries.is_empty(), "{:?}", t.entries);
    }

    fn said(lines: &[(bool, Value)]) -> Vec<Said> {
        let (mut f, mut out) = (CodexFollow::default(), Vec::new());
        for (client, v) in lines {
            if *client {
                f.wrote(v, &mut out);
            } else {
                f.follow(v, &mut out);
            }
        }
        out
    }

    #[test]
    fn codex_follower_says_turns_asks_and_session() {
        let out = said(&recording());
        let wanted: Vec<_> = out.iter().filter(|s| !matches!(s, Said::Reading(_) | Said::Streamed | Said::Title(_))).collect();
        assert_eq!(
            wanted,
            [
                &Said::Session(THREAD.into()),
                &Said::TurnStarted,
                &Said::TurnStarted,
                &Said::Ask("0".into()),
                &Said::Settled("0".into()),
                &Said::Settled("0".into()),
                &Said::TurnEnded,
                &Said::TurnStarted,
                &Said::TurnStarted,
                &Said::TurnEnded,
                &Said::TurnEnded,
            ]
        );
        assert!(out.iter().any(|s| matches!(s, Said::Reading(r) if r.size == 258_400)));
        assert!(out.contains(&Said::Streamed));
    }

    #[test]
    fn a_servers_answer_doesnt_settle_an_ask_of_its_number() {
        let lines = [
            (false, json!({"id": 5, "method": "item/fileChange/requestApproval", "params": {}})),
            (false, json!({"id": 5, "result": {"turn": {"id": "t"}}})),
        ];
        assert_eq!(said(&lines), [Said::Ask("5".into())]);
    }

    #[test]
    fn a_turn_the_server_refused_ends() {
        assert_eq!(said(&[(false, json!({"id": 2, "error": {"code": -32600, "message": "no"}}))]), [Said::TurnEnded]);
    }

    #[test]
    fn the_first_user_message_titles_the_chat() {
        assert!(
            said(&recording()).contains(&Said::Title(
                "Run ls. Then create b.txt containing hi with apply_patch. Then say Done.".chars().take(60).collect()
            ))
        );
    }

    #[test]
    fn notifications_say_what_codex_waits_for() {
        let f = CodexFollow::default();
        let ask = |m: &str| f.notice(&json!({"id": 1, "method": m, "params": {"serverName": "deploy"}}), "Codex");
        assert_eq!(ask("item/commandExecution/requestApproval").as_deref(), Some("Codex asks to run a command"));
        assert_eq!(ask("item/fileChange/requestApproval").as_deref(), Some("Codex asks to change files"));
        assert_eq!(ask("mcpServer/elicitation/request").as_deref(), Some("deploy asks for your input"));
        let ended = |s: &str| f.notice(&json!({"method": "turn/completed", "params": {"turn": {"status": s}}}), "Codex");
        assert_eq!(ended("completed").as_deref(), Some("Codex finished"));
        assert_eq!(ended("interrupted"), None);
        assert_eq!(ended("failed").as_deref(), Some("Codex stopped with an error"));
    }

    #[test]
    fn a_written_error_settles_like_an_answer() {
        // The reply to a request this chat can't answer, kept so it isn't sent again.
        let (mut f, mut out) = (CodexFollow::default(), Vec::new());
        f.wrote(&json!({"id": 4, "error": {"code": -32601, "message": "x"}}), &mut out);
        assert_eq!(out, [Said::Settled("4".into())]);
    }
}
