//! Claude Code's chat driver: the CLI run headless with stream-json on
//! stdin and stdout.

pub(crate) mod fold;
mod follow;
pub mod launch;
pub mod task_tail;

use std::io;
use std::path::Path;

use serde_json::Value;

pub use fold::{ClaudeFold, read_record};
pub use follow::ClaudeFollow;
pub use launch::{Launch, claude_line, new_session_id, transcript_path, wire};

use crate::driver::{ChatCaps, ChatDriver, Start};
use crate::model::{Answer, Ask, Elicit, ElicitAnswer, PermissionMode, Transcript};

/// Claude Code headless: its frames folded by [`ClaudeFold`], its input
/// written by [`wire`].
#[derive(Debug, Default)]
pub struct ClaudeDriver {
    fold: ClaudeFold,
    /// Claude was asked how big the context window is (see
    /// [`crate::Control::ContextUsage`]), for the fold folding now.
    size_asked: bool,
}

impl ChatDriver for ClaudeDriver {
    fn agent(&self) -> &'static str {
        tern_agent::CLAUDE
    }

    fn caps(&self) -> ChatCaps {
        ChatCaps { permission_modes: true, models: true, elicitation: true, images: true, interrupt: true, steer: true, rewind: true }
    }

    fn command(&self, user_args: &str, s: &Start, quote: fn(&str) -> String) -> String {
        let launch = Launch {
            session: s.session.to_owned(),
            resume: s.resume,
            model: s.model.map(str::to_owned),
            mode: s.mode,
            fork: s.fork.cloned(),
        };
        // Its descriptor's command and args: a user file may change them.
        let registry = tern_agent::registry();
        let start = registry.get(tern_agent::CLAUDE).map_or_else(|| tern_agent::CLAUDE.to_owned(), |d| launch::start(d, quote));
        claude_line(&start, user_args, &launch.args(), quote)
    }

    fn rewind_point(&self, saved: &Path, prompt: &str) -> Option<Option<String>> {
        launch::rewind_point(&std::fs::read_to_string(saved).ok()?, prompt)
    }

    fn control_line(&mut self, control: &crate::Control) -> Option<String> {
        let (id, line) = wire::control_request(control)?;
        self.fold.controls.insert(id, control.clone());
        Some(line)
    }

    fn fork_point(&self, saved: &Path) -> Option<(String, Option<u64>)> {
        launch::fork_point(&std::fs::read_to_string(saved).ok()?)
    }

    fn start_lines(&mut self, _: &str, _: bool, _: &Path) -> Vec<String> {
        vec![wire::initialize()]
    }

    fn fold_line(&mut self, t: &mut Transcript, line: &str) -> Option<String> {
        if let Some(answer) = self.fold.apply_line(t, line) {
            return Some(answer.to_string());
        }
        // A saved conversation never names the window's size, a live one
        // only as its turn ends: ask Claude now, as it runs, else the
        // context line stays away all through a long turn.
        if self.size_asked || self.fold.meter.knows_size() {
            return None;
        }
        self.size_asked = true;
        self.control_line(&crate::Control::ContextUsage)
    }

    fn user_line(&mut self, session: &str, text: &str, images: &[(&str, &[u8])]) -> (String, String) {
        let (uuid, line) = wire::user(session, text, images);
        // Its replay is the message already shown.
        self.fold.sent.insert(uuid.clone());
        (uuid, line)
    }

    /// As Claude Code does with what is typed while it works: the commands
    /// and subagents running in the foreground move to the background (they
    /// go on, the turn doesn't wait for them), so the message, queued as
    /// ever, goes into the turn as soon as the calls moved away end: Claude
    /// answers it, and goes on as their ends come in. No `priority: now`:
    /// that ends the running step as a Stop does (an `aborted_streaming`
    /// result), which the CLI never shows.
    fn steer_lines(&mut self, session: &str, text: &str, images: &[(&str, &[u8])], running: &[String]) -> (String, Vec<String>) {
        let mut lines: Vec<String> = running.iter().map(|id| wire::background_task(id)).collect();
        let (uuid, line) = wire::user(session, text, images);
        self.fold.sent.insert(uuid.clone());
        lines.push(line);
        (uuid, lines)
    }

    fn steers_on_enter(&self) -> bool {
        true
    }

    fn clear_line(&mut self, session: &str, _: &Path) -> String {
        self.user_line(session, "/clear", &[]).1
    }

    fn answer_line(&self, ask: &Ask, answer: &Answer) -> Option<String> {
        Some(wire::answer(ask, answer))
    }

    fn elicit_line(&self, e: &Elicit, answer: &ElicitAnswer) -> Option<String> {
        Some(wire::elicit(e, answer))
    }

    fn interrupt_line(&self) -> Option<String> {
        Some(wire::interrupt())
    }

    fn mode_line(&self, mode: PermissionMode) -> Option<String> {
        Some(wire::set_permission_mode(mode))
    }

    fn model_line(&self, model: &str) -> Option<String> {
        Some(wire::set_model(model))
    }

    fn effort_line(&self, effort: &str) -> Option<String> {
        Some(wire::set_effort(effort))
    }

    fn fast_line(&self, on: bool) -> Option<String> {
        Some(wire::set_fast(on))
    }

    fn ultracode_line(&self, on: bool) -> Option<String> {
        Some(wire::set_ultracode(on))
    }

    fn probe(&mut self, quote: fn(&str) -> String) -> Option<(String, Vec<String>)> {
        let registry = tern_agent::registry();
        let mut line = registry.get(tern_agent::CLAUDE).map_or_else(|| tern_agent::CLAUDE.to_owned(), |d| launch::start(d, quote));
        // Only asked: no hooks, no MCP servers, nothing saved.
        let args = ["--output-format", "stream-json", "--input-format", "stream-json", "--verbose", "--strict-mcp-config"];
        for a in args.into_iter().chain(["--no-session-persistence", "--settings", r#"{"disableAllHooks":true}"#]) {
            line.push(' ');
            line.push_str(&quote(a));
        }
        let settings = self.control_line(&crate::Control::Settings)?;
        Some((line, vec![wire::initialize(), settings]))
    }

    fn reset(&mut self) {
        self.fold = ClaudeFold::default();
        self.size_asked = false;
    }

    fn shift(&mut self, by: usize) {
        self.fold.shift(by);
    }

    fn load(&mut self, t: &mut Transcript, path: &Path, before: Option<u64>, extra: Vec<(u64, Value)>) -> io::Result<()> {
        let mut fold = ClaudeFold::default();
        *t = fold.load(path, before, extra)?;
        self.fold = fold;
        self.size_asked = false;
        Ok(())
    }

    fn ended(&mut self, t: &mut Transcript, why: Option<String>) {
        self.fold.settle(t);
        t.ended(why);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Entry;

    /// An earlier agent's part put before what it folded (an agent switch
    /// read back): a call's result still finds its call.
    #[test]
    fn a_result_finds_its_call_after_entries_are_put_before() {
        let mut d = ClaudeDriver::default();
        let mut t = Transcript::default();
        d.fold_line(
            &mut t,
            r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
        );
        let before = vec![Entry::Notice { text: "Switched from Codex to Claude".into(), error: false }; 2];
        t.entries.splice(0..0, before);
        d.shift(2);
        d.fold_line(
            &mut t,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a.txt"}]}}"#,
        );
        let Some(Entry::Tool(tool)) = t.entries.get(2) else { panic!("{:?}", t.entries) };
        assert_eq!(tool.result.as_deref(), Some("a.txt"));
        assert_eq!(t.entries.len(), 3, "{:?}", t.entries);
    }

    /// Until Claude names the window's size, the chat asks it once, as soon
    /// as it runs; its answer is no reply for the chat.
    #[test]
    fn it_asks_the_window_size_once_while_unknown() {
        let mut d = ClaudeDriver::default();
        let mut t = Transcript::default();
        let ask = d.fold_line(&mut t, r#"{"type":"system","subtype":"status"}"#).expect("an ask");
        let ask: Value = serde_json::from_str(&ask).unwrap();
        assert_eq!(ask.pointer("/request/subtype").and_then(Value::as_str), Some("get_context_usage"));
        assert_eq!(d.fold_line(&mut t, r#"{"type":"system","subtype":"status"}"#), None);
        let id = ask["request_id"].as_str().unwrap();
        let assistant = r#"{"type":"assistant","message":{"id":"m","model":"m","content":[],"usage":{"input_tokens":2500}}}"#;
        d.fold_line(&mut t, assistant);
        let answer = serde_json::json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": {"totalTokens": 2500, "rawMaxTokens": 10000}}});
        assert_eq!(d.fold_line(&mut t, &answer.to_string()), None);
        assert_eq!(t.context.map(|r| r.size), Some(10000));
        assert!(t.replies.is_empty());
        // A fresh fold knows nothing of it: it asks again.
        d.reset();
        assert!(d.fold_line(&mut t, r#"{"type":"system","subtype":"status"}"#).is_some());
    }
}
