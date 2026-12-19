//! Where each agent keeps its conversations, and reading them: the table
//! the sidebar preview and the handoff read through. Claude's entries are
//! its `~/.claude/projects/…/<id>.jsonl` files, Codex's its rollouts (see
//! [`crate::codex::rollout`]); other agents have none yet.

use std::io;
use std::path::{Path, PathBuf};

use crate::Recent;

/// Whether agent `agent` saves its conversations where Tern reads them
/// (see [`transcript_path`]); OpenCode's are in a database Tern doesn't.
pub fn saves_transcripts(agent: &str) -> bool {
    matches!(agent, tern_agent::CLAUDE | tern_agent::CODEX)
}

/// Where `agent` saved conversation `session` started in `cwd`, under its
/// config folder `config`, if it did.
pub fn transcript_path(agent: &str, config: &Path, cwd: &Path, session: &str) -> Option<PathBuf> {
    match agent {
        tern_agent::CLAUDE => crate::claude::launch::transcript_path(config, cwd, session),
        tern_agent::CODEX => crate::codex::rollout::rollout_path(config, session),
        _ => None,
    }
}

/// A conversation an agent saved, as a list of them shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub id: String,
    /// What it is called (see the agent's own reading), else its first prompt.
    pub title: String,
    /// When it last changed.
    pub modified: std::time::SystemTime,
}

/// The most conversations [`saved`] reads, newest first.
pub const SAVED_MAX: usize = 200;

/// The conversations `agent` saved under its config folder `config` that
/// were started in `cwd`, newest first; none for an agent Tern can't list.
pub fn saved(agent: &str, config: &Path, cwd: &Path) -> Vec<Saved> {
    match agent {
        tern_agent::CLAUDE => crate::claude::launch::saved_sessions(config, cwd),
        tern_agent::CODEX => {
            let source = crate::history::Source { agent: agent.to_owned(), config: config.to_owned() };
            let scan = crate::history::scan(&[source], SAVED_MAX, Some(cwd));
            // Only those started in `cwd` itself go on in it.
            let here = scan.sessions.into_iter().filter(|s| s.cwd.as_deref() == Some(cwd));
            here.map(|s| Saved { id: s.id, title: s.title, modified: s.updated }).collect()
        },
        _ => Vec::new(),
    }
}

/// Whether [`saved`] can list `agent`'s conversations.
pub fn lists_saved(agent: &str) -> bool {
    agent == tern_agent::CLAUDE || agent == tern_agent::CODEX
}

/// What `agent`'s conversation saved at `path` is doing now (see
/// [`crate::recent`]); nothing for an agent Tern can't read yet.
pub fn read_recent(agent: &str, path: &Path, cwd: Option<&Path>) -> io::Result<Recent> {
    match agent {
        tern_agent::CLAUDE => crate::recent::read_recent(path, cwd),
        tern_agent::CODEX => crate::codex::rollout::read_recent(path, cwd),
        tern_agent::OPENCODE => crate::opencode::preview::read_recent(path, cwd),
        _ => Ok(Recent::default()),
    }
}

/// The text of the last answer in `agent`'s conversation saved at `path`.
pub fn last_text(agent: &str, path: &Path) -> Option<String> {
    match agent {
        tern_agent::CLAUDE => tern_bridge::context::last_transcript_text(path),
        tern_agent::CODEX => crate::codex::rollout::last_text(path),
        tern_agent::OPENCODE => crate::opencode::preview::last_text(path),
        _ => None,
    }
}

/// How full `agent`'s conversation saved at `path` is, for an agent that
/// tells only there (Claude's status line tells it, see
/// [`tern_bridge::statusline`]).
pub fn context_reading(agent: &str, path: &Path) -> Option<tern_bridge::context::Reading> {
    match agent {
        tern_agent::CODEX => crate::codex::rollout::context_reading(path),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn claude_transcript_path_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects").join("-a-b");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("x.jsonl"), "").unwrap();
        let cwd = Path::new("/a/b");
        assert_eq!(transcript_path("claude", dir.path(), cwd, "x"), crate::claude::launch::transcript_path(dir.path(), cwd, "x"));
        assert_eq!(transcript_path("claude", dir.path(), cwd, "x"), Some(folder.join("x.jsonl")));
    }

    #[test]
    fn claudes_saved_conversations_newest_first_with_their_titles() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects").join("-a-b");
        std::fs::create_dir_all(&folder).unwrap();
        let user = |text: &str| format!(r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#);
        let old = [
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"meta"}}"#.to_owned(),
            user("<command-name>/clear</command-name>"),
            user("Fix the build"),
        ];
        std::fs::write(folder.join("old.jsonl"), old.join("\n")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let titled = [
            user("Add a test"),
            r#"{"type":"ai-title","aiTitle":"Testing"}"#.to_owned(),
            r#"{"type":"custom-title","customTitle":"Mine"}"#.to_owned(),
        ];
        std::fs::write(folder.join("new.jsonl"), titled.join("\n")).unwrap();
        // Nothing the user said: not listed.
        std::fs::write(folder.join("empty.jsonl"), r#"{"type":"mode","mode":"default"}"#).unwrap();
        let got: Vec<(String, String)> = saved("claude", dir.path(), Path::new("/a/b")).into_iter().map(|s| (s.id, s.title)).collect();
        assert_eq!(got, [("new".to_owned(), "Mine".to_owned()), ("old".to_owned(), "Fix the build".to_owned())]);
        assert!(saved("gemini", dir.path(), Path::new("/a/b")).is_empty());
    }

    #[test]
    fn codex_reads_its_rollouts() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/11/05");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join("rollout-x-ID.jsonl");
        std::fs::write(&path, include_str!("codex/fixtures/rollout.jsonl")).unwrap();
        assert_eq!(transcript_path("codex", home.path(), Path::new("/a"), "ID"), Some(path.clone()));
        assert_eq!(last_text("codex", &path).as_deref(), Some("Done."));
        assert_eq!(read_recent("codex", &path, None).unwrap().text.as_deref(), Some("Done."));
        assert_eq!(context_reading("codex", &path).map(|r| r.size), Some(258_400));
        assert!(context_reading("claude", &path).is_none());
    }

    #[test]
    fn opencode_reads_its_preview() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("preview.json");
        std::fs::write(&path, "{\"text\":\"Done.\"}\n").unwrap();
        assert_eq!(read_recent("opencode", &path, None).unwrap().text.as_deref(), Some("Done."));
        assert_eq!(last_text("opencode", &path).as_deref(), Some("Done."));
    }

    #[test]
    fn other_agents_have_no_transcript_yet() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects").join("-a-b");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("x.jsonl"), r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#).unwrap();
        let path = folder.join("x.jsonl");
        assert_eq!(transcript_path("gemini", dir.path(), Path::new("/a/b"), "x"), None);
        assert_eq!(read_recent("gemini", &path, None).unwrap(), crate::Recent::default());
        assert_eq!(last_text("gemini", &path), None);
        assert_eq!(last_text("claude", &path).as_deref(), Some("hi"));
    }
}
