//! An agent's conversation shown as a chat instead of a terminal.
//!
//! The chat model ([`Transcript`] and its entries) is neutral: it is what a
//! chat draws, whatever agent runs. Each agent with a headless protocol has
//! a [`ChatDriver`] ([`chat_driver`] is the table) that folds the lines the
//! agent writes into the transcript and makes the lines the chat writes
//! back: the user's messages and answers. Tern's daemon runs the process
//! (`tern_mux::chat`), so a chat goes on while Tern is closed.
//!
//! Claude Code is the first driver ([`claude`]): the CLI run headless
//! (`--input-format stream-json --output-format stream-json`), with the
//! same tools, settings, hooks, MCP servers and login as in a terminal. The
//! same folding reads a saved conversation (`~/.claude/projects/…/<id>.jsonl`)
//! back, so a resumed chat shows its history.
//!
//! Nothing here draws: [`summary`] words tool calls and groups of them the
//! way a timeline shows them, for any front end.

pub mod attached;
pub mod carry;
pub mod citations;
pub mod claude;
pub mod codex;
pub mod control;
mod driver;
pub mod history;
mod model;
pub mod opencode;
pub mod prompt;
pub mod pull_requests;
mod recent;
pub mod search;
pub mod sessions;
pub mod summary;
pub mod tasks;
pub mod term_output;
pub mod timeline;
pub mod tool_view;

pub use claude::{Launch, new_session_id, read_record, wire};
pub use control::{Control, ControlReply, McpServer, McpStatus, Settings, Usage, UsageLimit};
pub use driver::{ChatCaps, ChatDriver, ChatFollow, Fork, Said, Start, chat_driver, chat_follower, kept_written, replay};
pub use model::{
    AgentState, Answer, Ask, BackgroundTask, DiskFile, Elicit, ElicitAnswer, Entry, FastState, Field, FieldKind, Goal, LimitHit, Model,
    PermissionMode, Skill, Subagent, Tool, Transcript, TurnEnd, UserImage, codex_limit_reset, goal_time, is_agent_task, limit_line,
    named_skills, now_ms,
};
pub use recent::{Recent, recent};
