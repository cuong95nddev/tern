//! A chat shown in the page as a chat: the daemon's lines folded by the
//! agent's own chat driver (as the desktop's chat tab folds them) into a
//! transcript, sent to the page as plain entries. Each change sends the
//! entries from the first one that changed: a streaming reply is its last
//! entry, so only that one goes.
//!
//! The page views a chat beside the desktop's tab: what it sends (a
//! message, an answer) goes to the agent, which the tab sees as it would
//! its own. The replies the fold calls for unasked (a request no one
//! answered) are the tab's to write, never the page's.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tern_chat::prompt::{self, FormItem, FormPicks, Question};
use tern_chat::summary;
use tern_chat::term_output::Screen;
use tern_chat::timeline::{self, Bar, Open, Row, Var, Vars};
use tern_chat::{Answer, Ask, ChatDriver, Elicit, ElicitAnswer, Entry, FieldKind, Tool, Transcript, TurnEnd};
use tern_mux::proto::{ChatExit, ChatInfo};

use crate::Hooks;

/// The most of a tool's output, a patch or a result sent, in characters.
const MAX_TEXT: usize = 6000;
/// The lines of a command or change a tool row shows opened.
const DETAIL_LINES: usize = 40;

pub struct ChatView {
    pub id: u64,
    driver: Box<dyn ChatDriver>,
    t: Transcript,
    agent: String,
    account: String,
    session: String,
    cwd: PathBuf,
    /// What the page opened (a run, a folded turn), as the chat tab keeps it.
    open: HashSet<Open>,
    /// What the page was sent of each entry, of each row (by [`row_key`]),
    /// and of the rest.
    sent: Vec<String>,
    sent_rows: Vec<String>,
    sent_state: Value,
    /// The question card's state, for the request `prompt_for` (each starts afresh).
    q: Question,
    prompt_for: Option<String>,
    /// What was picked and typed on the forms, by entry (and field).
    forms: HashMap<usize, FormPicks>,
    form_texts: HashMap<(usize, usize), String>,
    /// Its view began (`viewing`): lines before it are the replay's.
    ready: bool,
    /// The subagent whose conversation the page shows in the conversation's
    /// place (by the call that started it), and what was opened in the
    /// conversation meanwhile, as the chat tab keeps them.
    agent_view: Option<String>,
    main_open: HashSet<Open>,
    /// The background work is listed over the message box; the tasks told to stop.
    background_open: bool,
    stopping: HashSet<String>,
}

impl ChatView {
    /// A view of the chat `info` lists; `None` for an agent Tern can't chat with.
    pub fn new(info: &ChatInfo) -> Option<Self> {
        let agent = info.agent_id().to_string();
        let driver = tern_chat::chat_driver(&agent)?;
        Some(ChatView {
            id: info.id,
            driver,
            t: Transcript::default(),
            agent,
            account: info.account.clone(),
            session: info.session.clone(),
            cwd: info.cwd.clone(),
            open: HashSet::new(),
            sent: Vec::new(),
            sent_rows: Vec::new(),
            sent_state: Value::Null,
            q: Question::default(),
            prompt_for: None,
            forms: HashMap::new(),
            form_texts: HashMap::new(),
            ready: false,
            agent_view: None,
            main_open: HashSet::new(),
            background_open: false,
            stopping: HashSet::new(),
        })
    }

    /// The view began: the conversation the agent saved before its program
    /// started (`started`), then what it said since. What the page shows
    /// first, whole.
    pub fn viewing(&mut self, started: u64, lines: &[String], exited: Option<&ChatExit>, hooks: &Hooks) -> Value {
        self.driver.reset();
        let mut t = Transcript::default();
        let record = (hooks.record_path)(&self.session).map(|p| tern_chat::read_record(&p)).unwrap_or_default();
        if let Some(path) = (hooks.saved_path)(&self.agent, &self.account, &self.cwd, &self.session)
            && let Err(e) = self.driver.load(&mut t, &path, Some(started), record)
        {
            log::info!("chat: read {}: {e}", path.display());
            t = Transcript::default();
        }
        self.t = t;
        // Unanswered requests are the desktop tab's to answer unasked.
        let _ = tern_chat::replay(self.driver.as_mut(), &mut self.t, lines);
        self.t.resume_busy(exited.is_none());
        if let Some(exit) = exited {
            self.end(exit);
        }
        self.ready = true;
        self.sent.clear();
        self.sent_rows.clear();
        self.sent_state = Value::Null;
        let mut m = self.changes().unwrap_or_else(|| json!({ "from": 0, "entries": [] }));
        m["t"] = "chat".into();
        m["agent"] = self.agent.clone().into();
        m["cwd"] = self.cwd.to_string_lossy().into_owned().into();
        m
    }

    /// The agent wrote `line`; what changed, for the page.
    pub fn line(&mut self, line: &str) -> Option<Value> {
        if !self.ready {
            return None;
        }
        let _ = self.driver.fold_line(&mut self.t, line);
        self.changes()
    }

    /// Its program ended.
    pub fn exited(&mut self, exit: &ChatExit) -> Option<Value> {
        if !self.ready {
            return None;
        }
        self.end(exit);
        self.changes()
    }

    fn end(&mut self, exit: &ChatExit) {
        let why = match (exit.code, exit.stderr.trim()) {
            (Some(0), _) => None,
            (_, "") => Some("The agent ended.".to_owned()),
            (_, err) => Some(format!("The agent ended: {err}")),
        };
        self.driver.ended(&mut self.t, why);
    }

    /// The lines that send `text` as the user's message, shown at once:
    /// into the running turn, as the agent's CLI does, when it takes that.
    pub fn say(&mut self, text: &str) -> Vec<String> {
        let session = self.t.session_id.clone().unwrap_or_else(|| self.session.clone());
        let (id, lines) = if self.t.busy && self.driver.steers_on_enter() {
            let running = self.t.running_calls();
            self.driver.steer_lines(&session, text, &[], &running)
        } else {
            let (id, line) = self.driver.user_line(&session, text, &[]);
            (id, vec![line])
        };
        self.t.push_user(text, Vec::new(), Some(id));
        lines
    }

    /// The line that answers request `request_id`: `choice` is `allow`,
    /// `session` (allow for the session), `deny` (with `text`, what to do
    /// instead) or `answers` (`AskUserQuestion`'s, by question).
    pub fn answer(&mut self, request_id: &str, choice: &str, text: Option<String>, answers: Option<Value>) -> Option<String> {
        let ask = self.t.open_asks().find(|a| a.request_id == request_id)?.clone();
        let answer = match (choice, text.filter(|t| !t.trim().is_empty())) {
            ("allow", _) => Answer::Allow,
            ("session", _) => Answer::AllowSession,
            ("deny", Some(t)) => Answer::DenyWith(t),
            ("deny", None) => Answer::Deny,
            ("answers", _) => Answer::Answered(answers.filter(|a| a.as_object().is_some_and(|o| !o.is_empty()))?),
            _ => return None,
        };
        let line = self.driver.answer_line(&ask, &answer)?;
        self.t.set_answer(request_id, answer);
        Some(line)
    }

    /// The line that answers form `request_id`: its values, or none to decline.
    pub fn elicit(&mut self, request_id: &str, values: Option<Value>) -> Option<String> {
        let e = self.t.entries.iter().rev().find_map(|e| match e {
            Entry::Elicit(e) if e.request_id == request_id && e.answer.is_none() => Some(e.clone()),
            _ => None,
        })?;
        let answer = match values {
            Some(v @ Value::Object(_)) => ElicitAnswer::Accept(v),
            Some(_) => return None,
            None => ElicitAnswer::Decline,
        };
        let line = self.driver.elicit_line(&e, &answer)?;
        self.t.set_elicit_answer(request_id, answer);
        Some(line)
    }

    /// The page opened or closed what `key` names (see [`Open::key`]).
    pub fn toggle(&mut self, key: &str) {
        // A subagent's card opens its conversation; back goes to the one that started it.
        if key == "Background" {
            self.background_open = !self.background_open;
            return;
        }
        if key == "AgentBack" {
            let parent = self.agent_view.as_deref().and_then(|id| self.t.agent_parent(id)).map(|p| p.tool_id.clone());
            return self.view_agent(parent);
        }
        if let Some(id) = key.strip_prefix("Agent:") {
            return self.view_agent(Some(id.to_owned()));
        }
        let Some(o) = Open::parse(key) else { return };
        if !self.open.remove(&o) {
            self.open.insert(o);
        }
    }

    /// The lines that stop background task `task`, or (`None`) all of them.
    pub fn stop_tasks(&mut self, task: Option<&str>) -> Vec<String> {
        let ids: Vec<String> = match task {
            Some(id) => vec![id.to_owned()],
            None => self.t.background.iter().map(|b| b.task_id.clone()).collect(),
        };
        let mut lines = Vec::new();
        for task_id in ids {
            if self.stopping.contains(&task_id) {
                continue;
            }
            if let Some(line) = self.driver.control_line(&tern_chat::Control::StopTask { task_id: task_id.clone() }) {
                lines.push(line);
                self.stopping.insert(task_id);
            }
        }
        lines
    }

    /// Show subagent `tool_id`'s conversation, or (`None`) the conversation.
    fn view_agent(&mut self, tool_id: Option<String>) {
        let tool_id = tool_id.filter(|id| self.t.agent(id).is_some());
        if tool_id == self.agent_view {
            return;
        }
        match (&self.agent_view, &tool_id) {
            (None, Some(_)) => self.main_open = std::mem::take(&mut self.open),
            (Some(_), None) => self.open = std::mem::take(&mut self.main_open),
            _ => self.open.clear(),
        }
        self.agent_view = tool_id;
    }

    /// The conversation the page shows: the chat's, or a subagent's.
    fn shown(&self) -> &Transcript {
        self.agent_view.as_deref().and_then(|id| self.t.agent(id)).map_or(&self.t, |a| &a.transcript)
    }

    /// The request waiting for the user, by entry: it shows in the message
    /// box's place.
    fn prompt(&self) -> Option<usize> {
        self.t.entries.iter().position(|e| matches!(e, Entry::Ask(a) if a.answer.is_none()))
    }

    /// The open request when it is a question card.
    fn question_ask(&self) -> Option<Ask> {
        match self.t.entries.get(self.prompt()?) {
            Some(Entry::Ask(a)) if a.tool_name == "AskUserQuestion" => Some(a.clone()),
            _ => None,
        }
    }

    /// The page did something on the question card: picked option `n`,
    /// typed words, went to a question, folded it, went on. The line that
    /// answers it, when that was the last step.
    pub fn question(&mut self, act: &QuestionAct) -> Option<String> {
        let ask = self.question_ask()?;
        self.sync_prompt();
        match act {
            QuestionAct::Pick(n) => {
                let label = self.q.option(&ask, *n)?;
                self.q.pick(&ask, &label);
                None
            },
            QuestionAct::Typed(text) => {
                self.q.set_typed(&ask, text);
                None
            },
            QuestionAct::Go(step) => {
                self.q.go(&ask, *step);
                None
            },
            QuestionAct::Fold(fold) => {
                self.q.folded = *fold;
                None
            },
            QuestionAct::Confirm if !self.q.answered(self.q.step) => None,
            QuestionAct::Advance | QuestionAct::Confirm => match self.q.advance(&ask)? {
                Some(answers) => self.answer(&ask.request_id, "answers", None, Some(answers)),
                None => self.answer(&ask.request_id, "deny", None, None),
            },
        }
    }

    /// A new request starts its card afresh.
    fn sync_prompt(&mut self) {
        let id = self.prompt().and_then(|ix| match self.t.entries.get(ix) {
            Some(Entry::Ask(a)) => Some(a.request_id.clone()),
            _ => None,
        });
        if id != self.prompt_for {
            self.prompt_for = id;
            self.q = Question::default();
        }
    }

    /// The page did something on the form of entry `ix`: picked a value
    /// for a field, typed in one, sent it (`Some(true)`) or declined it.
    /// The line that answers it, when it was sent or declined.
    pub fn form(&mut self, ix: usize, pick: Option<(usize, Value)>, text: Option<(usize, String)>, submit: Option<bool>) -> Option<String> {
        let Some(Entry::Elicit(e)) = self.t.entries.get(ix).cloned() else { return None };
        if e.answer.is_some() {
            return None;
        }
        if let Some((fi, value)) = pick {
            prompt::form_pick(&e, self.forms.entry(ix).or_default(), fi, value);
        }
        if let Some((fi, t)) = text {
            self.form_texts.insert((ix, fi), t);
        }
        let accept = submit?;
        let values = if accept {
            if e.url.is_some() {
                json!({})
            } else {
                let picks = self.forms.get(&ix).cloned().unwrap_or_default();
                prompt::form_content(&e, &picks, &|fi| self.form_text(&e, ix, fi)).ok()?
            }
        } else {
            Value::Null
        };
        let line = self.elicit(&e.request_id, accept.then_some(values));
        self.forms.remove(&ix);
        self.form_texts.retain(|k, _| k.0 != ix);
        line
    }

    /// The message box's place: the composer's values, or the open
    /// request's card (`chat.approval`, `chat.question`), as the chat
    /// tab's foot draws them; and what its slots show.
    fn foot(&self) -> Value {
        let busy = self.t.busy;
        let caps = self.driver.caps();
        let model = self.t.model.clone().unwrap_or_default();
        let mut vars = Vars::default()
            .var("empty", self.t.entries.is_empty())
            .var("busy", busy)
            .var("can_stop", caps.interrupt)
            .var("can_model", !model.is_empty())
            .var("model", model)
            .var("plan", self.t.permission_mode.as_deref() == Some("plan"))
            .var("viewing", false);
        let mut slots = Map::new();
        // The work running in the background, over the message box.
        let t = &self.t;
        let mut stopping = self.stopping.clone();
        stopping.retain(|id| t.background.iter().any(|b| b.task_id == *id));
        let background = !t.background.is_empty() && self.agent_view.is_none();
        vars = vars.var("background", background);
        if background {
            vars.0.extend(timeline::background_vars(t, &|id| stopping.contains(id)).0);
            vars = vars.var("background_open", self.background_open);
            let ids: Vec<Value> = t.background.iter().map(|b| json!(b.task_id)).collect();
            slots.insert("background_ids".into(), Value::Array(ids));
            let agents: Vec<Value> = t.background.iter().map(|b| json!(t.agent_by_task(&b.task_id).map(|a| a.tool_id.clone()))).collect();
            slots.insert("background_agents".into(), Value::Array(agents));
        }
        // A subagent's conversation: its header and the note in the box's place.
        if let Some(view) = self.agent_view.as_deref().and_then(|id| timeline::agent_view_vars(&self.t, id, false)) {
            vars.0.extend(view.0);
        }
        match self.prompt().and_then(|ix| match self.t.entries.get(ix) {
            Some(Entry::Ask(a)) => Some((ix, a)),
            _ => None,
        }) {
            Some((_, ask)) if ask.tool_name == "AskUserQuestion" => {
                vars.0.extend(self.q.vars(ask).0);
            },
            Some((ix, ask)) => {
                let edit = Tool::new(ask.tool_name.clone(), ask.input.clone());
                let patch = summary::patch(&edit);
                // Whether the page typed a reply is the page's: it says so.
                vars.0.extend(prompt::approval_vars(ask, &self.cwd, self.open.contains(&Open::Prompt(ix)), false, patch.is_some()).0);
                vars = vars.var("ask_ix", ix as f64);
                if let Some(p) = patch {
                    slots.insert("diff".into(), json!({ "patch": head(&p) }));
                }
                if let Some(plan) = timeline::ask_look(ask, &self.cwd).plan {
                    slots.insert("plan".into(), json!({ "markdown": head(&plan) }));
                }
                vars = vars.var("request_id", ask.request_id.as_str());
            },
            None => {},
        }
        if let Some(a) = self.question_ask() {
            vars = vars.var("request_id", a.request_id.as_str());
        }
        json!({ "vars": vars_json(vars), "slots": slots })
    }

    /// The line that stops the turn.
    pub fn interrupt(&self) -> Option<String> {
        self.t.busy.then(|| self.driver.interrupt_line()).flatten()
    }

    /// What changed since the page was last told; `None` when nothing did.
    /// Shown now: told once.
    pub fn changes(&mut self) -> Option<Value> {
        let cwd = Some(self.cwd.as_path());
        let now: Vec<String> = self.t.entries.iter().map(|e| entry(e, cwd).to_string()).collect();
        let from = now.iter().zip(&self.sent).position(|(a, b)| a != b).unwrap_or(now.len().min(self.sent.len()));
        self.sync_prompt();
        let state = json!({
            "foot": self.foot(),
            "busy": self.t.busy,
            "waiting": self.t.waiting(),
            "model": self.t.model,
            "mode": self.t.permission_mode,
            "title": self.t.title,
        });
        let rows = self.rows();
        let keys: Vec<String> = rows.iter().map(row_key).collect();
        let rows_from = keys.iter().zip(&self.sent_rows).position(|(a, b)| a != b).unwrap_or(keys.len().min(self.sent_rows.len()));
        if from == now.len()
            && now.len() == self.sent.len()
            && rows_from == keys.len()
            && keys.len() == self.sent_rows.len()
            && state == self.sent_state
        {
            return None;
        }
        let entries: Vec<Value> = now[from..].iter().map(|e| serde_json::from_str(e).unwrap_or_default()).collect();
        let shown_rows: Vec<Value> = rows[rows_from..].to_vec();
        self.sent = now;
        self.sent_rows = keys;
        self.sent_state = state.clone();
        let mut m = json!({
            "t": "chat-entries",
            "id": self.id.to_string(),
            "from": from,
            "entries": entries,
            "rows_from": rows_from,
            "rows": shown_rows,
        });
        if let (Some(m), Value::Object(s)) = (m.as_object_mut(), state) {
            m.extend(s);
        }
        Some(m)
    }

    /// The timeline's rows as the page draws them, with the chat tab's
    /// templates (see `tern-app/src/web_look.rs`): each one's template, its
    /// values, the slots' content, and what clicking it opens.
    fn rows(&self) -> Vec<Value> {
        let rows = timeline::build(self.shown(), &self.open);
        let gaps = timeline::row_gaps(&rows);
        let working_ms = self.working_ms();
        let look = timeline::Look { t: self.shown(), open: &self.open, root: &self.cwd, working_ms };
        rows.iter()
            .enumerate()
            .map(|(ix, row)| {
                let key = format!("{row:?}");
                let elicit = match row {
                    Row::Elicit(i) => self.elicit_row(*i),
                    Row::PullRequests(body) => self.prs_row(*body),
                    _ => None,
                };
                let Some((template, vars)) = elicit.or_else(|| look.row(row)) else {
                    // A row the page has no template values for yet: it says so.
                    return json!({ "key": key, "t": Value::Null });
                };
                let mut vars = vars_json(vars);
                vars.insert("gap".into(), json!(gaps.get(ix).copied().unwrap_or(16.)));
                // The first row keeps clear of the top, as the timeline starts.
                vars.insert("top".into(), json!(if ix == 0 { 28. } else { 0. }));
                // The page ticks the "Working for" label on from here.
                if let Row::Bar { bar: Bar::Working, .. } = row {
                    vars.insert("working_ms".into(), json!(working_ms));
                }
                let mut slots = Map::new();
                self.slots(row, &mut vars, &mut slots);
                // A subagent's card opens its conversation.
                let agent = match row {
                    Row::Agent { ix, .. } => match self.shown().entries.get(*ix) {
                        Some(Entry::Tool(c)) => Some(c.id.as_str()),
                        Some(Entry::AgentNews { tool_id, .. }) => Some(tool_id.as_str()),
                        _ => None,
                    }
                    .filter(|id| self.shown().agent(id).is_some()),
                    _ => None,
                };
                json!({ "key": key, "t": template, "vars": vars, "slots": slots, "toggle": look.toggle(row).map(|o| o.key()), "agent": agent })
            })
            .collect()
    }

    /// The words in field `fi` of form `e` (entry `ix`): those typed, else
    /// its default, as the chat tab's text box starts with it.
    fn form_text(&self, e: &Elicit, ix: usize, fi: usize) -> String {
        if let Some(t) = self.form_texts.get(&(ix, fi)) {
            return t.clone();
        }
        e.fields
            .get(fi)
            .and_then(|f| f.default.as_ref())
            .map(|d| d.as_str().map_or_else(|| d.to_string(), str::to_owned))
            .unwrap_or_default()
    }

    /// The pull requests the turn at `body` opened, as the chat tab's
    /// `chat.prs` draws them: by name (the page reads no state of theirs).
    fn prs_row(&self, body: usize) -> Option<(&'static str, Vars)> {
        let prs = tern_chat::pull_requests::turn_prs(self.shown(), timeline::turn_range(self.shown(), body));
        let one = prs.len() == 1;
        let open = self.open.contains(&Open::PullRequests(body));
        let items = prs
            .iter()
            .map(|pr| {
                let name = if one { format!("Opened {}", pr.name()) } else { pr.name() };
                Vars::default().var("icon", "git-pull-request").var("unknown", true).var("name", name).var("url", pr.url.as_str())
            })
            .collect();
        let vars = Vars::default()
            .var("one", one)
            .var("open", open)
            .var("many_open", !one && open)
            .var("heading", format!("Opened {} pull requests", prs.len()))
            .var("entry", body as f64)
            .list("prs", items);
        Some(("chat.prs", vars))
    }

    /// Form `ix` as its row draws it: each text field's words as `value`,
    /// each entry's place among the fields (`field`) and value (`pick`).
    fn elicit_row(&self, ix: usize) -> Option<(&'static str, Vars)> {
        let Some(Entry::Elicit(e)) = self.t.entries.get(ix) else { return None };
        let picks = self.forms.get(&ix).cloned().unwrap_or_default();
        let (name, mut vars, items) = prompt::elicit_vars(e, &picks, &|fi| self.form_text(e, ix, fi));
        for (name, v) in &mut vars.0 {
            if let (&mut "fields", Var::List(list)) = (name, v) {
                for (item, what) in list.iter_mut().zip(&items) {
                    let (field, pick) = match what {
                        FormItem::Input(fi) => (*fi, Value::Null),
                        FormItem::Option(fi, v) => (*fi, v.clone()),
                    };
                    item.0.push(("field", Var::Num(field as f64)));
                    item.0.push(("pick", Var::Text(pick.to_string())));
                }
            }
        }
        Some((name, vars.var("entry", ix as f64)))
    }

    /// What the slots of `row` show, as text for the page to draw (Markdown,
    /// a command's output, a patch), and the values that say they are there.
    fn slots(&self, row: &Row, vars: &mut Map<String, Value>, slots: &mut Map<String, Value>) {
        let entries = &self.t.entries;
        match row {
            // Their own words keep the lines they typed (Orca's remark-breaks).
            Row::User(ix) => {
                if let Some(text) = vars.get("text").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                    slots.insert("markdown".into(), json!({ "markdown": text, "breaks": true }));
                }
                // The chats it attached, by their titles beside it, as the tab shows them.
                if let Some(Entry::User { text, .. }) = entries.get(*ix) {
                    let (_, chats) = tern_chat::attached::strip(text);
                    vars.insert("has_chats".into(), json!(!chats.is_empty()));
                    vars.insert("chats".into(), Value::Array(chats.iter().map(|t| json!({ "title": t })).collect()));
                }
            },
            Row::Text { ix, .. } => {
                if let Some(Entry::Text { text, streaming, .. }) = entries.get(*ix) {
                    // Its Mermaid blocks drawn, in order (None: one that isn't a diagram).
                    let diagrams = crate::mermaid::diagrams(text);
                    slots.insert("markdown".into(), json!({ "markdown": text, "streaming": streaming, "mermaid": diagrams }));
                }
            },
            Row::Receipt(ix) if self.open.contains(&Open::Receipt(*ix)) => {
                if let Some(Entry::Ask(ask)) = entries.get(*ix)
                    && ask.tool_name == "ExitPlanMode"
                {
                    let plan = ask.input.get("plan").and_then(Value::as_str).unwrap_or_default();
                    slots.insert("markdown".into(), json!({ "markdown": head(plan) }));
                }
            },
            Row::Line(ix) if self.open.contains(&Open::Tool(*ix)) => {
                let Some(Entry::Tool(t)) = entries.get(*ix) else { return };
                let edit = summary::category(&t.name) == summary::Category::Edit;
                let patch = if edit { summary::patch(t) } else { None };
                // What it printed: as the terminal shows it while it runs, else its result.
                let output = if t.stream.is_empty() { t.result.clone().unwrap_or_default() } else { Screen::of(&t.stream).spans().0 };
                let shows_output = !output.trim().is_empty() && (patch.is_none() || t.error);
                vars.insert("has_diff".into(), json!(patch.is_some()));
                vars.insert("output".into(), json!(shows_output));
                vars.insert("truncated".into(), json!(false));
                if let Some(p) = patch {
                    slots.insert("diff".into(), json!({ "patch": head(&p) }));
                }
                if shows_output {
                    slots.insert("output".into(), json!({ "text": tail(&output) }));
                }
            },
            Row::Diff(body) => {
                // Each opened file's edits, as patches.
                let files = timeline::turn_files(&self.t, timeline::turn_range(&self.t, *body));
                let Some(Value::Array(items)) = vars.get_mut("files") else { return };
                for (n, item) in items.iter_mut().enumerate() {
                    let Some(f) = files.get(n).filter(|_| self.open.contains(&Open::DiffFile(*body, n))) else { continue };
                    let patches: Vec<Value> = f
                        .edits
                        .iter()
                        .filter_map(|&i| match entries.get(i) {
                            Some(Entry::Tool(t)) => summary::patch(t),
                            _ => None,
                        })
                        .map(|p| json!({ "patch": head(&p) }))
                        .collect();
                    item["patches"] = patches.into();
                }
            },
            _ => {},
        }
    }

    /// How long the running turn has worked: since its message was sent.
    fn working_ms(&self) -> u64 {
        if let Some(a) = self.agent_view.as_deref().and_then(|id| self.t.agent(id)) {
            return a.elapsed(tern_chat::now_ms()).unwrap_or(0);
        }
        if !self.t.busy {
            return 0;
        }
        let sent = self.t.entries.iter().rev().find_map(|e| match e {
            Entry::User { at, .. } => Some(*at),
            _ => None,
        });
        sent.flatten().map_or(0, |at| tern_chat::now_ms().saturating_sub(at))
    }
}

/// What a row is to tell the page whether it changed: a turn's "Working
/// for" bar without its time, which the page ticks on by itself from the
/// time it was sent.
fn row_key(row: &Value) -> String {
    let mut row = row.clone();
    if let Some(vars) = row.get_mut("vars").and_then(Value::as_object_mut)
        && vars.remove("working_ms").is_some()
    {
        vars.remove("label");
    }
    row.to_string()
}

/// What the page did on the question card.
#[derive(Debug, Clone, PartialEq)]
pub enum QuestionAct {
    /// Picked option `n` (from 0) of the question shown.
    Pick(usize),
    Typed(String),
    Go(usize),
    Fold(bool),
    /// On from the question shown (a pick moves on by itself).
    Advance,
    /// On, if the question shown has an answer.
    Confirm,
}

/// Row values as the page reads them: lists as arrays of objects.
fn vars_json(vars: Vars) -> Map<String, Value> {
    vars.0
        .into_iter()
        .map(|(name, v)| {
            let v = match v {
                Var::Bool(b) => json!(b),
                Var::Num(n) => json!(n),
                Var::Text(t) => json!(t),
                Var::List(items) => Value::Array(items.into_iter().map(|v| Value::Object(vars_json(v))).collect()),
            };
            (name.to_owned(), v)
        })
        .collect()
}

/// At most [`MAX_TEXT`] of `s`: its end, for output that grows.
fn tail(s: &str) -> String {
    let n = s.chars().count();
    if n <= MAX_TEXT { s.to_owned() } else { format!("…{}", s.chars().skip(n - MAX_TEXT).collect::<String>()) }
}

fn head(s: &str) -> String {
    if s.chars().count() <= MAX_TEXT { s.to_owned() } else { format!("{}…", s.chars().take(MAX_TEXT).collect::<String>()) }
}

/// One entry as the page draws it.
fn entry(e: &Entry, cwd: Option<&Path>) -> Value {
    match e {
        Entry::User { text, images, at, .. } => json!({ "kind": "user", "text": text, "images": images.len(), "at": at }),
        Entry::Text { text, streaming, at } => json!({ "kind": "text", "text": text, "streaming": streaming, "at": at }),
        Entry::Thinking { text, streaming } => json!({ "kind": "thinking", "text": tail(text), "streaming": streaming }),
        Entry::Tool(tool) => tool_json(tool, cwd),
        Entry::Ask(ask) => ask_json(ask, cwd),
        Entry::Elicit(e) => elicit_json(e),
        Entry::Notice { text, error } => json!({ "kind": "notice", "text": text, "error": error }),
        Entry::TurnEnd(TurnEnd { ms, interrupted, error }) => {
            json!({ "kind": "end", "ms": ms, "took": summary::duration(*ms), "interrupted": interrupted, "error": error })
        },
        Entry::Raw { title, body } => json!({ "kind": "raw", "title": title, "body": head(body) }),
        Entry::AgentNews { tool_id, state, at } => {
            json!({ "kind": "agent_news", "tool_id": tool_id, "state": format!("{state:?}").to_lowercase(), "at": at })
        },
    }
}

fn tool_json(tool: &Tool, cwd: Option<&Path>) -> Value {
    let (verb, target) = summary::line(tool, cwd);
    // A running command's output as the terminal shows it, in plain text.
    let output = (!tool.stream.is_empty()).then(|| tail(&Screen::of(&tool.stream).spans().0));
    let patch = summary::patch(tool).map(|p| head(&p));
    let counts = patch.as_deref().map(summary::patch_counts);
    json!({
        "kind": "tool",
        "id": tool.id,
        "name": tool.name,
        "verb": verb,
        "target": target,
        "category": format!("{:?}", summary::category(&tool.name)).to_lowercase(),
        "running": !tool.done(),
        "error": tool.error,
        "detail": head(&summary::detail(tool, DETAIL_LINES)),
        "patch": patch,
        "added": counts.map(|c| c.0),
        "removed": counts.map(|c| c.1),
        "output": output,
        "images": tool.images.len(),
    })
}

fn answer_word(a: &Answer) -> &'static str {
    match a {
        Answer::Allow => "allowed",
        Answer::AllowSession => "allowed for the session",
        Answer::Deny | Answer::DenyWith(_) => "denied",
        Answer::Answered(_) => "answered",
        Answer::Withdrawn => "withdrawn",
    }
}

fn ask_json(ask: &Ask, cwd: Option<&Path>) -> Value {
    // What it asks to run, as its row will show once it runs.
    let tool = Tool::new(ask.tool_name.clone(), ask.input.clone());
    let (verb, target) = summary::line(&tool, cwd);
    let questions: Vec<Value> = ask
        .questions()
        .into_iter()
        .map(|(text, header, options, multi)| json!({ "text": text, "header": header, "options": options, "multi": multi }))
        .collect();
    let plan = (ask.tool_name == "ExitPlanMode").then(|| ask.input.get("plan").and_then(Value::as_str).map(head)).flatten();
    json!({
        "kind": "ask",
        "request_id": ask.request_id,
        "tool": ask.tool_name,
        "verb": verb,
        "target": target,
        "detail": head(&summary::detail(&tool, DETAIL_LINES)),
        "plan": plan,
        "questions": questions,
        "session": !ask.suggestions.is_null() && ask.suggestions.as_array().is_none_or(|s| !s.is_empty()),
        "answer": ask.answer.as_ref().map(answer_word),
        "answers": match &ask.answer {
            Some(Answer::Answered(v)) => v.clone(),
            Some(Answer::DenyWith(t)) => json!(t),
            _ => Value::Null,
        },
    })
}

fn elicit_json(e: &Elicit) -> Value {
    let fields: Vec<Value> = e
        .fields
        .iter()
        .map(|f| {
            let (kind, options, many) = match &f.kind {
                FieldKind::Text => ("text", Vec::new(), false),
                FieldKind::Number { integer } => (if *integer { "integer" } else { "number" }, Vec::new(), false),
                FieldKind::Bool => ("bool", Vec::new(), false),
                FieldKind::Choice { options, many } => {
                    ("choice", options.iter().map(|(v, label)| json!({ "value": v, "label": label })).collect(), *many)
                },
            };
            json!({
                "name": f.name,
                "title": f.title,
                "description": f.description,
                "kind": kind,
                "options": options,
                "many": many,
                "required": f.required,
                "default": f.default,
            })
        })
        .collect();
    let answer = e.answer.as_ref().map(|a| match a {
        ElicitAnswer::Accept(_) => "sent",
        ElicitAnswer::Decline => "declined",
        ElicitAnswer::Withdrawn => "withdrawn",
    });
    json!({ "kind": "elicit", "request_id": e.request_id, "server": e.server, "message": e.message, "url": e.url, "fields": fields, "answer": answer })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hooks() -> Hooks {
        Hooks { saved_path: |_, _, _, _| None, record_path: |_| None, icon: |_| None }
    }

    fn view() -> ChatView {
        ChatView::new(&ChatInfo { id: 7, cwd: "/w".into(), session: "s".into(), ..Default::default() }).unwrap()
    }

    #[test]
    fn sends_only_what_changed() {
        let mut v = view();
        let first = v.viewing(
            0,
            &[r#"{"type":"user","isReplay":true,"message":{"content":[{"type":"text","text":"fix it"}]}}"#.to_owned()],
            None,
            &hooks(),
        );
        assert_eq!(first["t"], "chat");
        assert_eq!(first["entries"][0]["kind"], "user");
        assert_eq!(first["entries"][0]["text"], "fix it");
        // A line that changes nothing shown sends nothing.
        assert!(v.line(r#"{"type":"system","subtype":"status"}"#).is_none() || v.changes().is_none());
        let line = r#"{"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"Done."}]}}"#;
        let m = v.line(line).expect("the reply");
        assert_eq!(m["from"], 1);
        assert_eq!(m["entries"][0]["kind"], "text");
        assert_eq!(m["entries"][0]["text"], "Done.");
    }

    /// The page ticks a working turn's time on by itself: time going by
    /// sends nothing.
    #[test]
    fn a_working_turn_is_not_sent_again_as_its_time_goes_by() {
        let mut v = view();
        v.viewing(0, &[r#"{"type":"user","message":{"content":[{"type":"text","text":"go"}]}}"#.to_owned()], None, &hooks());
        assert!(v.t.busy);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(v.changes(), None);
    }

    #[test]
    fn rows_come_with_their_templates_and_open_by_key() {
        let mut v = view();
        let lines = [
            r#"{"type":"user","isReplay":true,"message":{"content":[{"type":"text","text":"look"}]}}"#.to_owned(),
            r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/w/a.rs"}}]}}"#.to_owned(),
        ];
        let m = v.viewing(0, &lines, None, &hooks());
        let rows = m["rows"].as_array().unwrap();
        assert_eq!(rows[0]["t"], "chat.user");
        assert_eq!(rows[0]["vars"]["text"], "look");
        let run = rows.iter().find(|r| r["t"] == "chat.run").expect("the run");
        let what = run["toggle"].as_str().unwrap().to_owned();
        assert_eq!(what, "Run:1");
        // Opened, its tool call shows under it, from the row that changed.
        v.toggle(&what);
        let m = v.changes().unwrap();
        let from = m["rows_from"].as_u64().unwrap() as usize;
        assert!(from >= 1);
        assert!(m["rows"].as_array().unwrap().iter().any(|r| r["t"] == "chat.line"));
    }

    #[test]
    fn a_message_shows_at_once() {
        let mut v = view();
        v.viewing(0, &[], None, &hooks());
        let lines = v.say("hello");
        assert!(lines.concat().contains("hello"));
        let m = v.changes().unwrap();
        assert_eq!(m["entries"][0]["text"], "hello");
        assert_eq!(m["busy"], true);
    }

    #[test]
    fn an_answer_is_for_an_open_request() {
        let mut v = view();
        let ask = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#;
        let m = v.viewing(0, &[ask.to_owned()], None, &hooks());
        assert_eq!(m["entries"][0]["kind"], "ask");
        assert_eq!(m["waiting"], true);
        assert!(v.answer("r9", "allow", None, None).is_none());
        let line = v.answer("r1", "allow", None, None).unwrap();
        assert!(line.contains("r1"));
        let m = v.changes().unwrap();
        assert_eq!(m["entries"][0]["answer"], "allowed");
        // Answered: not again.
        assert!(v.answer("r1", "deny", None, None).is_none());
    }
}
