//! How a chat talks to its agent: one driver per agent's headless protocol,
//! folding what the agent writes into the neutral [`Transcript`] and making
//! the lines the chat writes back. [`chat_driver`] is the table.

use std::io;
use std::path::Path;

use serde_json::Value;

use crate::claude::{ClaudeDriver, ClaudeFollow};
use crate::codex::app_server::{CodexDriver, CodexFollow};
use crate::model::{Answer, Ask, Elicit, ElicitAnswer, PermissionMode, Transcript};
use crate::opencode::acp::{OpenCodeDriver, OpenCodeFollow};

/// What a driver's agent can do in a chat; the chat shows a control only
/// when its agent has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChatCaps {
    /// Its permission mode can be switched.
    pub permission_modes: bool,
    /// Its model can be switched.
    pub models: bool,
    /// MCP servers can ask the user for input through it.
    pub elicitation: bool,
    /// User messages can carry images.
    pub images: bool,
    /// A running turn can be stopped.
    pub interrupt: bool,
    /// A message sent while a turn runs goes into it; else it must wait.
    pub steer: bool,
    /// The conversation can go back to before one of the user's messages.
    pub rewind: bool,
}

/// How a chat's agent starts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Start<'a> {
    /// The conversation: resumed with `resume`, else started under this id.
    pub session: &'a str,
    pub resume: bool,
    pub model: Option<&'a str>,
    pub mode: Option<PermissionMode>,
    /// It starts as a copy of another conversation (a rewind).
    pub fork: Option<&'a Fork>,
}

/// A conversation that starts as a copy of another one, up to an entry of it:
/// what a rewind leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fork {
    /// The conversation copied.
    pub from: String,
    /// The last entry kept (the id the agent saved it under); none: nothing
    /// is kept, the conversation starts anew.
    pub through: Option<String>,
}

/// One agent's chat protocol.
pub trait ChatDriver: Send {
    /// The agent's registry id.
    fn agent(&self) -> &'static str;

    fn caps(&self) -> ChatCaps;

    /// The shell line the daemon runs: `user_args` as the user typed them,
    /// then how `start` says it starts, each argument quoted with `quote`
    /// for the shell that runs it.
    fn command(&self, user_args: &str, start: &Start, quote: fn(&str) -> String) -> String;

    /// The lines written before anything the user sends, in conversation
    /// `session`: resumed with `resume`, else it may get another id. It runs
    /// in folder `cwd`.
    fn start_lines(&mut self, session: &str, resume: bool, cwd: &Path) -> Vec<String>;

    /// [`Self::start_lines`] for a conversation that starts as `fork`, for
    /// an agent that copies one itself once it runs; `None`: the agent's
    /// command does ([`Start::fork`]).
    fn fork_lines(&mut self, _fork: &Fork, _cwd: &Path) -> Option<Vec<String>> {
        None
    }

    /// Fold one line the agent wrote into `t`; a reply line the chat must
    /// write back, if any.
    fn fold_line(&mut self, t: &mut Transcript, line: &str) -> Option<String>;

    /// A user message in conversation `session`: `images` (media type,
    /// bytes) then `text`. Gives its id and the line; an empty line has
    /// nothing to write yet, it goes in by [`Self::fold_line`]'s reply.
    fn user_line(&mut self, session: &str, text: &str, images: &[(&str, &[u8])]) -> (String, String);

    /// The user's message sent into the running turn (a steer), as the
    /// agent's own CLI sends what is typed while it works: its id and the
    /// lines to write. `running` are the tool calls of the turn still
    /// running (their ids). [`Self::user_line`] unless the agent does more.
    fn steer_lines(&mut self, session: &str, text: &str, images: &[(&str, &[u8])], _running: &[String]) -> (String, Vec<String>) {
        let (id, line) = self.user_line(session, text, images);
        (id, vec![line])
    }

    /// Enter sends into the running turn, as the agent's own CLI does with
    /// what is typed while it works; else Enter queues it for the turn's end.
    fn steers_on_enter(&self) -> bool {
        false
    }

    /// The line that goes on in a fresh conversation in place of `session`,
    /// in folder `cwd`.
    fn clear_line(&mut self, session: &str, cwd: &Path) -> String;

    /// `session` is a saved conversation, without a file of Tern's to tell:
    /// an agent that keeps them where Tern doesn't read.
    fn resumes(&self, _session: &str) -> bool {
        false
    }

    /// Where a rewind to before user message `prompt` (its id) of the
    /// conversation saved at `saved` cuts: the last entry kept, `Some(None)`
    /// when nothing is; `None` when it can't be found.
    fn rewind_point(&self, _saved: &Path, _prompt: &str) -> Option<Option<String>> {
        None
    }

    /// The line that asks the running agent `control` (its answer comes to
    /// [`crate::Transcript::replies`]); `None` when it can't be asked.
    fn control_line(&mut self, _control: &crate::Control) -> Option<String> {
        None
    }

    /// Where a fork of the conversation saved at `saved` from its latest
    /// response cuts (see [`Fork::through`]), and when that entry was saved
    /// (ms since the Unix epoch); `None` when it can't fork yet.
    fn fork_point(&self, _saved: &Path) -> Option<(String, Option<u64>)> {
        None
    }

    fn answer_line(&self, ask: &Ask, answer: &Answer) -> Option<String>;

    fn elicit_line(&self, e: &Elicit, answer: &ElicitAnswer) -> Option<String>;

    fn interrupt_line(&self) -> Option<String>;

    fn mode_line(&self, mode: PermissionMode) -> Option<String>;

    fn model_line(&self, model: &str) -> Option<String>;

    /// Run at effort level `effort` (a model's [`crate::Model::efforts`]) from now on.
    fn effort_line(&self, _effort: &str) -> Option<String> {
        None
    }

    /// Run in the fast mode, or not, from now on (a model's [`crate::Model::fast`]).
    fn fast_line(&self, _on: bool) -> Option<String> {
        None
    }

    /// Turn Ultracode on or off from now on (see [`crate::Settings::ultracode`]).
    fn ultracode_line(&self, _on: bool) -> Option<String> {
        None
    }

    /// The model and effort the user picked: for an agent told them with
    /// each message, rather than by [`Self::model_line`].
    fn choose(&mut self, _model: Option<&str>, _effort: Option<&str>) {}

    /// The permission mode the user picked: for an agent told it with each
    /// message, rather than by [`Self::mode_line`].
    fn choose_mode(&mut self, _mode: PermissionMode) {}

    /// The fast mode the user turned on or off: for an agent told it with
    /// each message, rather than by [`Self::fast_line`].
    fn choose_fast(&mut self, _on: bool) {}

    /// The permission modes the user picks from (Bypass for Claude only when
    /// it started in it).
    fn modes(&self) -> Vec<PermissionMode> {
        PermissionMode::ALL.to_vec()
    }

    /// The shell line that runs the agent only to ask what it offers, and
    /// the lines to write to it: folding its answers fills
    /// [`Transcript::models`]. `None` when it doesn't say.
    fn probe(&mut self, _quote: fn(&str) -> String) -> Option<(String, Vec<String>)> {
        None
    }

    /// Forget what was folded so far: the transcript it folded into starts over.
    fn reset(&mut self);

    /// `by` entries were put before those it folded (an earlier agent's
    /// part of the chat, see [`crate::carry`]): the entries it points at moved.
    fn shift(&mut self, _by: usize) {}

    /// Replace `t` with the conversation saved at `path`, up to the lines
    /// saved at or after `before` (ms since the Unix epoch), with `extra`
    /// lines (ms, frame) the agent doesn't save, each where its time puts it.
    fn load(&mut self, t: &mut Transcript, path: &Path, before: Option<u64>, extra: Vec<(u64, Value)>) -> io::Result<()>;

    /// The agent's process ended: nothing streams or waits any more.
    fn ended(&mut self, t: &mut Transcript, why: Option<String>);
}

/// What a chat line, read from the agent or written to it, says.
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    TurnStarted,
    TurnEnded,
    /// The turn that ended did so by itself: neither stopped nor failed.
    Done,
    /// The conversation is now this one.
    Session(String),
    /// A request waits for the user, by id.
    Ask(String),
    /// The request with this id doesn't wait any more.
    Settled(String),
    /// An MCP form came, by id: its lines are recorded.
    Form(String),
    /// A line that settles the form with this id, if there is one.
    FormSettled(String),
    /// How full the context window is.
    Reading(tern_bridge::context::Reading),
    /// The line is a piece of a message that comes whole once its turn ends.
    Streamed,
    /// What a notification about the conversation is titled.
    Title(String),
    /// The line, one written to the agent, is part of the conversation and
    /// comes back from nowhere else: it is kept for replay.
    Keep,
    /// The turn this line ends finished, on this text: for an agent with no
    /// hooks to say so (see [`ChatFollow::hookless`]).
    LastText(String),
}

/// How the daemon follows a chat without reading the conversation: one per
/// agent's protocol, as [`ChatDriver`] is for the UI.
pub trait ChatFollow: Send {
    /// What `line`, one the agent wrote, says.
    fn follow(&mut self, line: &Value, out: &mut Vec<Said>);

    /// What `line`, one written to the agent, says: an agent whose answers
    /// look like the ones written to it tells them apart here.
    fn wrote(&mut self, line: &Value, out: &mut Vec<Said>) {
        self.follow(line, out);
    }

    /// What `line`, one the agent wrote, tells the user while no UI is
    /// connected; `agent` names it.
    fn notice(&self, line: &Value, agent: &str) -> Option<String>;

    /// Its chats run with no hooks: the daemon's guard goes by what this
    /// follower says.
    fn hookless(&self) -> bool {
        false
    }
}

/// Fold `lines`, what the daemon kept of a chat, into `t`. Gives the replies
/// they call for that were never written: no UI was there to, and nothing
/// later in `lines` answers them.
pub fn replay(driver: &mut dyn ChatDriver, t: &mut Transcript, lines: &[String]) -> Vec<String> {
    // The request a line answers: by its id, or Claude's `request_id`.
    fn answers(line: &str) -> Option<Value> {
        let v: Value = serde_json::from_str(line).ok()?;
        if v.get("method").is_some() {
            return None;
        }
        v.get("id").or_else(|| v.pointer("/response/request_id")).cloned()
    }
    let mut replies: Vec<String> = Vec::new();
    for line in lines {
        if let Some(id) = answers(line) {
            replies.retain(|r| answers(r).as_ref() != Some(&id));
        }
        replies.extend(driver.fold_line(t, line));
    }
    replies
}

/// Whether `line`, written to agent `agent`'s chat, is one the daemon keeps
/// for replay: an answer, or a line that comes back from nowhere else
/// ([`Said::Settled`], [`Said::Keep`]).
pub fn kept_written(agent: &str, line: &str) -> bool {
    let (Some(mut follow), Ok(v)) = (chat_follower(agent), serde_json::from_str::<Value>(line)) else { return false };
    let mut said = Vec::new();
    follow.wrote(&v, &mut said);
    said.iter().any(|s| matches!(s, Said::Keep | Said::Settled(_)))
}

/// The chat follower of agent `agent`, if it has a chat.
pub fn chat_follower(agent: &str) -> Option<Box<dyn ChatFollow>> {
    match agent {
        tern_agent::CLAUDE => Some(Box::<ClaudeFollow>::default()),
        tern_agent::CODEX => Some(Box::<CodexFollow>::default()),
        tern_agent::OPENCODE => Some(Box::<OpenCodeFollow>::default()),
        _ => None,
    }
}

/// The chat driver of agent `agent`, if it has one.
pub fn chat_driver(agent: &str) -> Option<Box<dyn ChatDriver>> {
    match agent {
        tern_agent::CLAUDE => Some(Box::new(ClaudeDriver::default())),
        tern_agent::CODEX => Some(Box::new(CodexDriver::default())),
        tern_agent::OPENCODE => Some(Box::new(OpenCodeDriver::default())),
        _ => None,
    }
}

#[cfg(test)]
mod replay_tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::model::Entry;

    fn opencode_ask(id: u64) -> String {
        let call = json!({"toolCallId": "c", "kind": "edit", "title": "", "rawInput": {}});
        json!({"id": id, "method": "session/request_permission", "params": {"sessionId": "s", "toolCall": call}}).to_string()
    }

    fn opencode() -> (Box<dyn ChatDriver>, Transcript) {
        let mut d = chat_driver(tern_agent::OPENCODE).unwrap();
        d.start_lines("new", false, Path::new("/w"));
        (d, Transcript::default())
    }

    #[test]
    fn an_ask_rejected_with_no_one_there_is_answered_at_last() {
        let (mut d, mut t) = opencode();
        let replies = replay(d.as_mut(), &mut t, &[opencode_ask(3)]);
        let reply: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!((&reply["id"], &reply["result"]["outcome"]["optionId"]), (&json!(3), &json!("reject")));
    }

    #[test]
    fn a_reply_already_kept_isnt_written_again() {
        let (mut d, mut t) = opencode();
        let answer = json!({"id": 3, "result": {"outcome": {"outcome": "selected", "optionId": "reject"}}}).to_string();
        assert_eq!(replay(d.as_mut(), &mut t, &[opencode_ask(3), answer]), Vec::<String>::new());
    }

    #[test]
    fn an_opencode_part_kept_as_it_went_shows_again() {
        let (mut live, mut t) = opencode();
        let start = live.start_lines("new", false, Path::new("/w"));
        let opened = json!({"id": "open", "result": {"sessionId": "s"}}).to_string();
        live.fold_line(&mut t, &opened);
        let (_, prompt) = live.user_line("s", "hi", &[]);
        let update = |u: Value| json!({"method": "session/update", "params": {"sessionId": "s", "update": u}}).to_string();
        let chunk = update(json!({"sessionUpdate": "agent_message_chunk", "messageId": "m", "content": {"type": "text", "text": "hello"}}));
        let answer = json!({"id": 3, "result": {"outcome": {"outcome": "selected", "optionId": "once"}}}).to_string();
        // As the chat sees them: what it writes and what it reads, in turn.
        let mut seen: Vec<(bool, String)> = start.into_iter().map(|l| (true, l)).collect();
        seen.push((false, opened));
        seen.extend([(true, prompt), (false, opencode_ask(3)), (true, answer), (false, chunk)]);
        seen.push((false, json!({"id": "p", "result": {"stopReason": "end_turn"}}).to_string()));
        let kept: Vec<String> =
            seen.into_iter().filter(|(wrote, l)| !wrote || kept_written(tern_agent::OPENCODE, l)).map(|(_, l)| l).collect();
        assert_eq!(kept.len(), 6, "the prompt and the answer, not the start: {kept:?}");
        let (mut fresh, mut again) = (chat_driver(tern_agent::OPENCODE).unwrap(), Transcript::default());
        assert_eq!(replay(fresh.as_mut(), &mut again, &kept), Vec::<String>::new());
        let user = again.entries.iter().any(|e| matches!(e, Entry::User { text, .. } if text == "hi"));
        let text = again.entries.iter().any(|e| matches!(e, Entry::Text { text, .. } if text == "hello"));
        assert!(user && text, "{:?}", again.entries);
    }

    #[test]
    fn a_codex_change_declined_with_no_one_there_is_answered_at_last() {
        let mut d = chat_driver(tern_agent::CODEX).unwrap();
        let mut t = Transcript::default();
        let ask = json!({"id": 5, "method": "item/fileChange/requestApproval", "params": {"itemId": "i"}}).to_string();
        let replies = replay(d.as_mut(), &mut t, &[ask]);
        assert_eq!(serde_json::from_str::<Value>(&replies[0]).unwrap()["result"]["decision"], "decline");
    }

    #[test]
    fn a_claude_reply_kept_is_known_by_its_request() {
        // Besides the replies, Claude is asked its window's size, unknown yet.
        fn replies(lines: &[String]) -> Vec<String> {
            let mut d = chat_driver(tern_agent::CLAUDE).unwrap();
            let all = replay(d.as_mut(), &mut Transcript::default(), lines);
            all.into_iter().filter(|l| !l.contains("get_context_usage")).collect()
        }
        let ask = json!({"type": "control_request", "request_id": "r", "request": {"subtype": "strange"}}).to_string();
        assert_eq!(replies(std::slice::from_ref(&ask)).len(), 1);
        let answer = json!({"type": "control_response", "response": {"subtype": "error", "request_id": "r"}}).to_string();
        assert_eq!(replies(&[ask, answer]), Vec::<String>::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_has_a_chat_driver() {
        let d = chat_driver("codex").unwrap();
        assert_eq!(d.agent(), "codex");
        assert_eq!(
            d.caps(),
            ChatCaps { permission_modes: true, models: true, elicitation: true, images: true, interrupt: true, steer: true, rewind: true }
        );
    }

    #[test]
    fn an_agent_without_a_chat_has_no_driver() {
        assert!(chat_driver("gemini").is_none());
        assert!(chat_follower("gemini").is_none());
    }

    #[test]
    fn claude_driver_caps_are_all_on() {
        let d = chat_driver("claude").unwrap();
        assert_eq!(d.agent(), "claude");
        assert_eq!(
            d.caps(),
            ChatCaps { permission_modes: true, models: true, elicitation: true, images: true, interrupt: true, steer: true, rewind: true }
        );
    }

    #[test]
    fn a_sent_message_is_not_shown_twice_when_replayed() {
        let mut d = chat_driver("claude").unwrap();
        let mut t = Transcript::default();
        let (uuid, _) = d.user_line("s", "hi", &[]);
        t.push_user("hi", Vec::new(), None);
        let replay = serde_json::json!({"type":"user","uuid":uuid,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}});
        d.fold_line(&mut t, &replay.to_string());
        assert_eq!(t.entries.len(), 1, "{:?}", t.entries);
    }

    #[test]
    fn a_reset_driver_forgets_what_it_sent() {
        let mut d = chat_driver("claude").unwrap();
        let (uuid, _) = d.user_line("s", "hi", &[]);
        d.reset();
        let mut t = Transcript::default();
        let replay = serde_json::json!({"type":"user","uuid":uuid,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}});
        d.fold_line(&mut t, &replay.to_string());
        assert!(matches!(&t.entries[..], [crate::Entry::User { text, .. }] if text == "hi"), "{:?}", t.entries);
    }
}
