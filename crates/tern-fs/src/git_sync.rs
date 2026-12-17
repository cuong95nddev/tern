//! Where a checkout's branch stands against its remote, and the one thing to
//! do next about it (commit, push, pull, a pull request), as T3 Code's quick
//! git action picks it. Reading never talks to the network but for
//! [`fetch`]; [`push`] and [`pull`] are commands the user asked for.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::git::git;

/// A checkout's branch and its remote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sync {
    /// None: a detached HEAD.
    pub branch: Option<String>,
    /// The remote it goes to; None when the repository has none.
    pub remote: Option<String>,
    /// It is on the remote, so `ahead` and `behind` count from there. False
    /// for a new branch, and for one that only follows its base
    /// (`git worktree add -b x … origin/main` does that).
    pub published: bool,
    /// Commits to push (from the default branch while not published).
    pub ahead: usize,
    /// Commits to pull, as of the last fetch.
    pub behind: usize,
    /// It is the remote's default branch.
    pub is_default: bool,
    /// Commits a pull request would hold.
    pub ahead_of_default: usize,
    /// The host's page that opens a pull request for it, for the hosts known.
    pub new_pr: Option<String>,
}

/// A branch's pull request, as far as known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Pr {
    /// Not looked up yet.
    #[default]
    Unknown,
    /// None open, or nothing here can tell.
    None,
    /// This one is open.
    Open(String),
}

/// What to do next with a checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Commit,
    /// `confirm`: it is the default branch, ask first.
    Push {
        confirm: bool,
    },
    Pull,
    CreatePr(String),
    ViewPr(String),
    /// Nothing to do, or nothing that can be done from here: why.
    Hint(&'static str),
}

/// The next step for a checkout (T3 Code's `resolveQuickAction`, one step at
/// a time). `changed`: it has uncommitted changes.
pub fn next_step(s: &Sync, changed: bool, pr: &Pr) -> Step {
    if s.branch.is_none() {
        return Step::Hint("Detached HEAD: check out a branch");
    }
    if changed {
        return Step::Commit;
    }
    if s.remote.is_none() {
        return Step::Hint("No remote to push to");
    }
    match (s.ahead, s.behind) {
        (1.., 1..) => return Step::Hint("Diverged: rebase or merge first"),
        (0, 1..) => return Step::Pull,
        (1.., 0) => return Step::Push { confirm: s.is_default },
        (0, 0) => {},
    }
    if !s.published {
        return Step::Hint("No commits to push");
    }
    match pr {
        _ if s.is_default => {},
        Pr::Open(url) => return Step::ViewPr(url.clone()),
        Pr::Unknown if s.ahead_of_default > 0 => return Step::Hint("Looking for a pull request…"),
        Pr::None if s.ahead_of_default > 0 => {
            if let Some(url) = &s.new_pr {
                return Step::CreatePr(url.clone());
            }
        },
        _ => {},
    }
    Step::Hint("Up to date")
}

/// What git prints for `args` in `dir`, trimmed; None when it fails or says nothing.
fn ask(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git(dir).args(args).stderr(Stdio::null()).output().ok().filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn count(dir: &Path, range: &[&str]) -> usize {
    ask(dir, &[&["rev-list", "--count"], range, &["--"]].concat()).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// A branch's remote: its name, and the branch's own name there when it
/// follows that (not only its base).
struct Home {
    remote: String,
    own: bool,
}

fn home(dir: &Path, branch: &str) -> Option<Home> {
    let head = format!("refs/heads/{branch}");
    let follows = ask(dir, &["for-each-ref", "--format=%(upstream:remotename) %(upstream:remoteref)", &head]).unwrap_or_default();
    if let Some((remote, there)) = follows.split_once(' ')
        && remote != "."
        && there == head
    {
        return Some(Home { remote: remote.to_owned(), own: true });
    }
    let remotes = ask(dir, &["remote"])?;
    let remote = remotes.lines().find(|r| *r == "origin").or_else(|| remotes.lines().next())?;
    Some(Home { remote: remote.to_owned(), own: false })
}

/// Where the checkout at `dir` stands. Local: as of the last fetch.
pub fn read(dir: &Path) -> Sync {
    let Some(branch) = crate::worktree::branch_of(dir) else { return Sync::default() };
    let head = format!("refs/heads/{branch}");
    let Some(home) = home(dir, &branch) else { return Sync { branch: Some(branch), ..Default::default() } };
    let remote = home.remote;
    let has = |r: &str| ask(dir, &["rev-parse", "--verify", "--quiet", "--end-of-options", r]).is_some();
    let there = format!("refs/remotes/{remote}/{branch}");
    let published = has(&there);
    let prefix = format!("refs/remotes/{remote}/");
    let default = ask(dir, &["symbolic-ref", "--quiet", &format!("{prefix}HEAD")]).and_then(|r| r.strip_prefix(&prefix).map(str::to_owned));
    let is_default = match &default {
        Some(d) => *d == branch,
        None => branch == "main" || branch == "master",
    };
    // What the branch is measured from: the default branch as the remote has it, else as it is here.
    let names = default.map_or_else(|| vec!["main".to_owned(), "master".to_owned()], |d| vec![d]);
    let base = names.iter().map(|n| format!("{prefix}{n}")).chain(names.iter().map(|n| format!("refs/heads/{n}"))).find(|r| has(r));
    let ahead_of_default = match &base {
        _ if is_default => 0,
        Some(base) => count(dir, &[&head, &format!("^{base}")]),
        None => count(dir, &[&head]),
    };
    let (ahead, behind) = if published {
        (count(dir, &[&head, &format!("^{there}")]), count(dir, &[&there, &format!("^{head}")]))
    } else if is_default {
        (count(dir, &[&head]), 0)
    } else {
        (ahead_of_default, 0)
    };
    let new_pr = ask(dir, &["remote", "get-url", &remote]).and_then(|url| new_pr_url(&url, &branch));
    Sync { branch: Some(branch), remote: Some(remote), published, ahead, behind, is_default, ahead_of_default, new_pr }
}

/// The page that opens a pull request for `branch` of the repository whose
/// remote is `url`; None for a host not known.
fn new_pr_url(url: &str, branch: &str) -> Option<String> {
    let (host, path) = match url.split_once("://") {
        Some(("https" | "http" | "ssh" | "git", rest)) => {
            let (host, path) = rest.split_once('/')?;
            let host = host.rsplit('@').next()?;
            // A port of ssh's isn't the web's; none of the hosts here use one.
            (host.split(':').next()?, path)
        },
        Some(_) => return None,
        None => {
            let (host, path) = url.split_once(':')?;
            (host.rsplit('@').next()?, path)
        },
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let plain = |s: &str, more: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
    if !plain(host, "-.") || !plain(path, "-._~/") {
        return None;
    }
    // An ssh alias for a second account (`github.com-work`).
    let host = if host.starts_with("github.com-") { "github.com" } else { host };
    let branch = encode(branch);
    if host.contains("github") {
        Some(format!("https://{host}/{path}/compare/{branch}?expand=1"))
    } else if host.contains("gitlab") {
        Some(format!("https://{host}/{path}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}"))
    } else if host == "bitbucket.org" {
        Some(format!("https://{host}/{path}/pull-requests/new?source={branch}"))
    } else {
        None
    }
}

/// `s` for a URL, its slashes kept.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Whether the repository's own config sets anything that could make a
/// fetch run a program or go elsewhere. The user's global config is theirs.
/// Fails closed.
fn fetch_runs_commands(dir: &Path) -> bool {
    const KEYS: &str = r"^(core\.(sshcommand|gitproxy|askpass|hookspath|alternaterefscommand)|ssh\..*|credential\..*|protocol\..*|http\..*|url\..*|fetch\..*|submodule\..*|remote\..*\.(uploadpack|vcs|proxy))$";
    let Ok(out) = git(dir).args(["config", "--show-scope", "--get-regexp", KEYS]).output() else { return true };
    if !out.status.success() {
        return out.status.code() != Some(1);
    }
    // "command": what `git` itself sets; "unknown": the file that comes with Apple's git.
    let theirs = |l: &str| !matches!(l.split('\t').next(), Some("global" | "system" | "command" | "unknown"));
    String::from_utf8_lossy(&out.stdout).lines().any(theirs)
}

/// Ask the remote what is new, so `behind` is true. Nobody asked for this
/// one (a card opened), so a repository whose own config names programs for
/// it is left alone, its hooks don't run, and it ends within `limit`.
/// Whether it was done.
pub fn fetch(dir: &Path, remote: &str, limit: Duration) -> bool {
    if fetch_runs_commands(dir) {
        return false;
    }
    let mut cmd = plain(dir, None);
    cmd.args(["-c", if cfg!(windows) { "core.hooksPath=NUL" } else { "core.hooksPath=/dev/null" }])
        .args(["-c", "core.fsmonitor=false"])
        .args(["fetch", "--quiet", "--no-tags", "--no-recurse-submodules", "--no-auto-maintenance", "--no-write-fetch-head", "--", remote])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().is_ok_and(|mut child| wait(&mut child, limit))
}

/// Wait for `child` to end, `limit` at most, then kill it: whether it ended
/// well. For one that prints less than a pipe holds.
pub fn wait(child: &mut Child, limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            },
        }
    }
}

/// Git as the user's terminal runs it, with `path` as its `PATH` (an app
/// lacks the shell's, which hooks need), but for prompts nobody would see.
fn plain(dir: &Path, path: Option<&OsStr>) -> Command {
    let mut c = crate::worktree::git(dir);
    if let Some(path) = path {
        c.env("PATH", path);
    }
    c
}

/// Run `cmd`, its failure as the last lines it printed.
fn run(mut cmd: Command) -> Result<(), String> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("can't run git: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return Err(format!("git failed ({})", out.status));
    }
    Err(lines[lines.len().saturating_sub(8)..].join("\n"))
}

/// Push `branch`, which must still be the one checked out at `dir`, to the
/// branch of its name on its remote, which it follows from then on.
pub fn push(dir: &Path, branch: &str, path: Option<&OsStr>) -> Result<(), String> {
    let home = same_branch(dir, branch)?;
    let mut c = plain(dir, path);
    c.arg("push");
    if !home.own {
        c.arg("--set-upstream");
    }
    c.args(["--", &home.remote]).arg(format!("refs/heads/{branch}:refs/heads/{branch}"));
    run(c)
}

/// Bring `branch`, checked out at `dir`, up to its remote; never a merge.
pub fn pull(dir: &Path, branch: &str, path: Option<&OsStr>) -> Result<(), String> {
    let home = same_branch(dir, branch)?;
    let mut c = plain(dir, path);
    c.args(["pull", "--ff-only", "--", &home.remote]).arg(format!("refs/heads/{branch}"));
    run(c)
}

/// The branches the checkout at `dir` can switch to: its own, then those
/// only a remote has (`origin/x`).
pub fn switchable(dir: &Path) -> Vec<String> {
    let refs = |of: &str| ask(dir, &["for-each-ref", "--sort=-committerdate", "--format=%(refname)", of]).unwrap_or_default();
    let local: Vec<String> = refs("refs/heads").lines().filter_map(|l| l.strip_prefix("refs/heads/")).map(str::to_owned).collect();
    let remote: Vec<String> = refs("refs/remotes")
        .lines()
        .filter_map(|l| l.strip_prefix("refs/remotes/"))
        .filter(|r| r.split_once('/').is_some_and(|(_, b)| b != "HEAD" && !local.iter().any(|l| l == b)))
        .map(str::to_owned)
        .collect();
    local.into_iter().chain(remote).collect()
}

/// Check out `branch`, one of [`switchable`]'s, at `dir`; one only a remote
/// has gets a branch here that follows it. Git refuses what would lose changes.
pub fn switch(dir: &Path, branch: &str, path: Option<&OsStr>) -> Result<(), String> {
    let mut c = plain(dir, path);
    c.arg("switch");
    if !crate::worktree::branch_exists(dir, branch) {
        c.arg("--track");
    }
    c.arg(checked_name(dir, branch)?);
    run(c)
}

/// Make branch `name` from where `dir` is, and check it out.
pub fn new_branch(dir: &Path, name: &str, path: Option<&OsStr>) -> Result<(), String> {
    let mut c = plain(dir, path);
    c.args(["switch", "--create"]).arg(checked_name(dir, name)?);
    run(c)
}

/// `name`, when git takes it as a branch's: never an option, nor `@{-1}`.
fn checked_name<'a>(dir: &Path, name: &'a str) -> Result<&'a str, String> {
    let good = !name.starts_with('-')
        && git(dir).args(["check-ref-format", &format!("refs/heads/{name}")]).output().is_ok_and(|o| o.status.success());
    if good { Ok(name) } else { Err(format!("\"{name}\" is not a good name for a branch")) }
}

fn same_branch(dir: &Path, branch: &str) -> Result<Home, String> {
    if crate::worktree::branch_of(dir).as_deref() != Some(branch) {
        return Err(format!("{branch} is not checked out any more"));
    }
    home(dir, branch).ok_or_else(|| "the repository has no remote".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn commit(dir: &Path, name: &str) {
        fs::write(dir.join(name), name).unwrap();
        git_ok(dir, &["add", "."]);
        git_ok(dir, &["commit", "-q", "-m", name]);
    }

    fn clone(remote: &Path, dir: &Path) {
        git_ok(dir.parent().unwrap(), &["clone", "-q", &remote.to_string_lossy(), &dir.to_string_lossy()]);
        for (k, v) in [("user.email", "t@example.com"), ("user.name", "T"), ("commit.gpgsign", "false")] {
            git_ok(dir, &["config", k, v]);
        }
    }

    /// A bare `remote` with one commit on `main`, and clones `a` and `b`.
    fn repos() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        git_ok(r, &["init", "-q", "--bare", "-b", "main", "remote"]);
        clone(&r.join("remote"), &r.join("a"));
        git_ok(&r.join("a"), &["checkout", "-q", "-B", "main"]);
        commit(&r.join("a"), "one");
        git_ok(&r.join("a"), &["push", "-q", "-u", "origin", "main"]);
        clone(&r.join("remote"), &r.join("b"));
        d
    }

    const LIMIT: Duration = Duration::from_secs(20);

    #[test]
    fn a_default_branch_is_pushed_and_pulled() {
        let d = repos();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let s = read(&b);
        assert_eq!((s.branch.as_deref(), s.published, s.is_default, s.ahead, s.behind), (Some("main"), true, true, 0, 0));
        assert_eq!(next_step(&s, false, &Pr::Unknown), Step::Hint("Up to date"));
        assert_eq!(next_step(&s, true, &Pr::Unknown), Step::Commit);

        commit(&a, "two");
        assert_eq!(next_step(&read(&a), false, &Pr::Unknown), Step::Push { confirm: true });
        push(&a, "main", None).unwrap();
        assert_eq!(read(&a).ahead, 0);

        // Not known before a fetch.
        assert_eq!(read(&b).behind, 0);
        assert!(fetch(&b, "origin", LIMIT));
        assert_eq!(next_step(&read(&b), false, &Pr::Unknown), Step::Pull);
        pull(&b, "main", None).unwrap();
        assert_eq!(read(&b).behind, 0);
        assert!(b.join("two").exists());
    }

    #[test]
    fn a_new_branch_goes_to_its_own_name() {
        let d = repos();
        let a = d.path().join("a");
        // As `git worktree add -b` from a remote branch: it follows its base.
        git_ok(&a, &["checkout", "-q", "-b", "feat/x", "--track", "origin/main"]);
        let s = read(&a);
        assert!(!s.published && !s.is_default);
        assert_eq!(next_step(&s, false, &Pr::None), Step::Hint("No commits to push"));
        commit(&a, "two");
        assert_eq!(next_step(&read(&a), false, &Pr::None), Step::Push { confirm: false });
        push(&a, "feat/x", None).unwrap();
        let s = read(&a);
        assert_eq!((s.published, s.ahead, s.ahead_of_default), (true, 0, 1));
        let remote = d.path().join("remote");
        assert!(ask(&remote, &["rev-parse", "--verify", "refs/heads/feat/x"]).is_some());
        assert_eq!(count(&remote, &["refs/heads/main"]), 1, "main was not pushed to");
        assert!(home(&a, "feat/x").unwrap().own);
        // Another branch checked out since: nothing is pushed.
        git_ok(&a, &["checkout", "-q", "main"]);
        assert!(push(&a, "feat/x", None).is_err());
    }

    #[test]
    fn switches_and_makes_branches() {
        let d = repos();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        new_branch(&a, "feat/x", None).unwrap();
        commit(&a, "two");
        push(&a, "feat/x", None).unwrap();
        assert!(fetch(&b, "origin", LIMIT));
        // `origin/main` is main's: not offered beside it.
        assert_eq!(switchable(&b), ["main", "origin/feat/x"]);
        switch(&b, "origin/feat/x", None).unwrap();
        assert_eq!(read(&b).branch.as_deref(), Some("feat/x"));
        assert!(read(&b).published);
        switch(&b, "main", None).unwrap();
        assert_eq!(read(&b).branch.as_deref(), Some("main"));
        // Changes it would lose: git says no.
        fs::write(b.join("two"), "mine").unwrap();
        assert!(switch(&b, "feat/x", None).is_err());
        assert!(new_branch(&b, "main", None).is_err());
        for bad in ["-x", "", "a b", "a..b", "--orphan"] {
            assert!(new_branch(&b, bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn diverged_detached_and_without_a_remote() {
        let d = repos();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        commit(&a, "two");
        push(&a, "main", None).unwrap();
        commit(&b, "three");
        assert!(push(&b, "main", None).unwrap_err().contains("rejected"));
        assert!(fetch(&b, "origin", LIMIT));
        assert!(matches!(next_step(&read(&b), false, &Pr::None), Step::Hint(h) if h.starts_with("Diverged")));
        assert!(pull(&b, "main", None).is_err());
        git_ok(&b, &["remote", "remove", "origin"]);
        assert_eq!(next_step(&read(&b), false, &Pr::None), Step::Hint("No remote to push to"));
        git_ok(&b, &["checkout", "-q", "--detach"]);
        assert!(matches!(next_step(&read(&b), true, &Pr::None), Step::Hint(h) if h.starts_with("Detached")));
    }

    #[test]
    fn pull_request_steps() {
        let s = Sync {
            branch: Some("x".into()),
            remote: Some("origin".into()),
            published: true,
            ahead_of_default: 2,
            new_pr: Some("new".into()),
            ..Default::default()
        };
        assert!(matches!(next_step(&s, false, &Pr::Unknown), Step::Hint(_)));
        assert_eq!(next_step(&s, false, &Pr::None), Step::CreatePr("new".into()));
        assert_eq!(next_step(&s, false, &Pr::Open("there".into())), Step::ViewPr("there".into()));
        assert_eq!(next_step(&Sync { ahead: 1, ..s.clone() }, false, &Pr::Open("there".into())), Step::Push { confirm: false });
        assert_eq!(next_step(&Sync { new_pr: None, ..s }, false, &Pr::None), Step::Hint("Up to date"));
    }

    #[test]
    fn new_pull_request_pages() {
        let gh = "https://github.com/o/r/compare/feat/x%23?expand=1";
        for url in ["git@github.com:o/r.git", "https://me@github.com/o/r", "ssh://git@github.com:22/o/r.git", "git@github.com-work:o/r.git"]
        {
            assert_eq!(new_pr_url(url, "feat/x#").as_deref(), Some(gh), "{url}");
        }
        assert_eq!(
            new_pr_url("git@gitlab.com:g/s/r.git", "x").as_deref(),
            Some("https://gitlab.com/g/s/r/-/merge_requests/new?merge_request%5Bsource_branch%5D=x")
        );
        for url in ["/srv/github/r.git", "file:///github/r", "git@example.com:o/r.git", "https://github.com/o/r?x=/"] {
            assert_eq!(new_pr_url(url, "x"), None, "{url}");
        }
    }

    #[test]
    fn a_fetch_nobody_asked_for_runs_nothing_of_the_repos() {
        let d = repos();
        let b = d.path().join("b");
        git_ok(&b, &["config", "core.sshCommand", "touch pwned"]);
        assert!(!fetch(&b, "origin", LIMIT));
        git_ok(&b, &["config", "--unset", "core.sshCommand"]);
        assert!(fetch(&b, "origin", LIMIT));
    }
}
