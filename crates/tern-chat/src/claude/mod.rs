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
        let (id, line) = wire::control_request(control);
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
        self.fold.apply_line(t, line).map(|v| v.to_string())
    }

    fn user_line(&mut self, session: &str, text: &str, images: &[(&str, &[u8])]) -> (String, String) {
        let (uuid, line) = wire::user(session, text, images);
        // Its replay is the message already shown.
        self.fold.sent.insert(uuid.clone());
        (uuid, line)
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
    }

    fn load(&mut self, t: &mut Transcript, path: &Path, before: Option<u64>, extra: Vec<(u64, Value)>) -> io::Result<()> {
        let mut fold = ClaudeFold::default();
        *t = fold.load(path, before, extra)?;
        self.fold = fold;
        Ok(())
    }

    fn ended(&mut self, t: &mut Transcript, why: Option<String>) {
        self.fold.settle(t);
        t.ended(why);
    }
}
