//! What the chat's "Opened tern#12" line shows of a pull request a turn
//! opened (Orca's `NativeChatOpenedPullRequestCard`): its title, state and
//! line counts, read with GitHub's `gh`. An open one is read again every
//! minute while its chat is drawn, less often while reads fail; a merged or
//! closed one isn't. A command that may change it (`git push`,
//! `gh pr merge`, ...) has it read again at once.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How often an open pull request is read again.
const REREAD: Duration = Duration::from_secs(60);
/// The longest a read that keeps failing waits.
const MAX_REREAD: Duration = Duration::from_secs(15 * 60);
/// How long `gh` may take.
const LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Info {
    pub title: String,
    pub state: State,
    pub added: u64,
    pub removed: u64,
}

/// A pull request's last answer, and when to ask again.
#[derive(Debug, Default)]
pub struct Look {
    pub info: Option<Info>,
    /// Asked at least once: a card without an answer shows its name alone,
    /// not a placeholder.
    pub settled: bool,
    pub asking: bool,
    read: Option<Instant>,
    /// Reads in a row that answered nothing.
    failures: u32,
}

impl Look {
    /// When to ask: None, never again; zero, now. `changed`: a command that
    /// may have changed it ran since.
    pub fn wait(&self, now: Instant, changed: bool) -> Option<Duration> {
        let Some(read) = self.read else { return Some(Duration::ZERO) };
        if changed {
            return Some(Duration::ZERO);
        }
        if self.info.as_ref().is_some_and(|i| matches!(i.state, State::Merged | State::Closed)) {
            return None;
        }
        let delay = REREAD.saturating_mul(1 << self.failures.min(8)).min(MAX_REREAD);
        Some(delay.saturating_sub(now.saturating_duration_since(read)))
    }

    /// An answer came; a failed read keeps the last one.
    pub fn got(&mut self, info: Option<Info>, now: Instant) {
        match info {
            Some(info) => {
                self.info = Some(info);
                self.failures = 0;
            },
            None => self.failures += 1,
        }
        (self.settled, self.asking, self.read) = (true, false, Some(now));
    }
}

/// The pull request at `url`, as `gh pr view` tells it from `dir`; None
/// when `gh` isn't there, isn't signed in, or can't see it.
pub fn read(url: &str, dir: &Path) -> Option<Info> {
    let path = crate::platform::login_path().map(std::ffi::OsString::from).or_else(|| std::env::var_os("PATH"));
    let gh = crate::agents::find_command("gh", path.as_deref())?;
    let mut c = Command::new(gh);
    c.args(["pr", "view", url, "--json", "title,state,isDraft,additions,deletions"])
        .current_dir(dir)
        .envs(path.map(|p| ("PATH", p)))
        .envs([("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("GIT_TERMINAL_PROMPT", "0")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = c.spawn().ok()?;
    if !tern_fs::git_sync::wait(&mut child, LIMIT) {
        return None;
    }
    let out = child.stdout.take().and_then(|o| std::io::read_to_string(o).ok())?;
    parse(&out)
}

/// `gh pr view --json title,state,isDraft,additions,deletions`'s answer.
pub fn parse(out: &str) -> Option<Info> {
    let v: serde_json::Value = serde_json::from_str(out).ok()?;
    let state = match (v["state"].as_str()?, v["isDraft"].as_bool().unwrap_or(false)) {
        ("OPEN", true) => State::Draft,
        ("OPEN", false) => State::Open,
        ("MERGED", _) => State::Merged,
        ("CLOSED", _) => State::Closed,
        _ => return None,
    };
    Some(Info {
        title: v["title"].as_str()?.to_owned(),
        state,
        added: v["additions"].as_u64().unwrap_or(0),
        removed: v["deletions"].as_u64().unwrap_or(0),
    })
}

/// The state's icon (a Lucide name) and the template's flag for its color.
pub fn icon(info: Option<&Info>) -> (&'static str, &'static str) {
    match info.map(|i| i.state) {
        Some(State::Open) => ("git-pull-request", "open"),
        Some(State::Draft) => ("git-pull-request-draft", "draft"),
        Some(State::Merged) => ("git-merge", "merged"),
        Some(State::Closed) => ("git-pull-request-closed", "closed"),
        None => ("git-pull-request", "unknown"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_answers_parse() {
        let info = parse(r#"{"additions":12,"deletions":3,"isDraft":false,"state":"OPEN","title":"Add the card"}"#).unwrap();
        assert_eq!(info, Info { title: "Add the card".into(), state: State::Open, added: 12, removed: 3 });
        assert_eq!(parse(r#"{"isDraft":true,"state":"OPEN","title":"x"}"#).unwrap().state, State::Draft);
        assert_eq!(parse(r#"{"isDraft":false,"state":"MERGED","title":"x"}"#).unwrap().state, State::Merged);
        assert_eq!(parse("not json"), None);
        assert_eq!(parse(r#"{"state":"OPEN"}"#), None);
    }

    #[test]
    fn rereads_back_off_and_stop() {
        let now = Instant::now();
        let mut look = Look::default();
        assert_eq!(look.wait(now, false), Some(Duration::ZERO));
        look.got(Some(Info { title: "x".into(), state: State::Open, added: 0, removed: 0 }), now);
        assert_eq!(look.wait(now, false), Some(REREAD));
        assert_eq!(look.wait(now + REREAD, false), Some(Duration::ZERO));
        assert_eq!(look.wait(now, true), Some(Duration::ZERO));
        // A failed read keeps the answer and waits longer.
        look.got(None, now);
        assert!(look.info.is_some());
        assert_eq!(look.wait(now, false), Some(REREAD * 2));
        for _ in 0..10 {
            look.got(None, now);
        }
        assert_eq!(look.wait(now, false), Some(MAX_REREAD));
        look.got(Some(Info { title: "x".into(), state: State::Merged, added: 0, removed: 0 }), now);
        assert_eq!(look.wait(now + MAX_REREAD, false), None);
        assert_eq!(look.wait(now, true), Some(Duration::ZERO));
    }
}
