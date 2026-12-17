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

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tern_chat::summary;
use tern_chat::term_output::Screen;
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
    /// What the page was sent of each entry, and of the rest.
    sent: Vec<String>,
    sent_state: Value,
    /// Its view began (`viewing`): lines before it are the replay's.
    ready: bool,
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
            sent: Vec::new(),
            sent_state: Value::Null,
            ready: false,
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

    /// The line that sends `text` as the user's message, shown at once.
    pub fn say(&mut self, text: &str) -> String {
        let session = self.t.session_id.clone().unwrap_or_else(|| self.session.clone());
        let (id, line) = self.driver.user_line(&session, text, &[]);
        self.t.push_user(text, Vec::new(), Some(id));
        line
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
        let state = json!({
            "busy": self.t.busy,
            "waiting": self.t.waiting(),
            "model": self.t.model,
            "mode": self.t.permission_mode,
            "title": self.t.title,
        });
        if from == now.len() && now.len() == self.sent.len() && state == self.sent_state {
            return None;
        }
        let entries: Vec<Value> = now[from..].iter().map(|e| serde_json::from_str(e).unwrap_or_default()).collect();
        self.sent = now;
        self.sent_state = state.clone();
        let mut m = json!({ "t": "chat-entries", "id": self.id.to_string(), "from": from, "entries": entries });
        if let (Some(m), Value::Object(s)) = (m.as_object_mut(), state) {
            m.extend(s);
        }
        Some(m)
    }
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
        Hooks { saved_path: |_, _, _, _| None, record_path: |_| None }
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

    #[test]
    fn a_message_shows_at_once() {
        let mut v = view();
        v.viewing(0, &[], None, &hooks());
        let line = v.say("hello");
        assert!(line.contains("hello"));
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
