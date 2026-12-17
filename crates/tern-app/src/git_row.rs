//! A repository in the details card ([`crate::details_card`]): where its
//! branch stands against its remote, and the next thing to do about it, a
//! click away (T3 Code's quick git action, one step at a time). The steps
//! are `tern_fs::git_sync`'s.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use tern_fs::git_sync::{self, Pr, Step, Sync};

/// A remote asked this lately is not asked again: for an opened card, or
/// the workspace's 30s recheck (a little under, so every tick asks).
const FRESH: Duration = Duration::from_secs(25);
/// How long a remote, or `gh`, may take to answer what nobody waits for.
const LIMIT: Duration = Duration::from_secs(20);

/// What the line runs itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Push,
    Pull,
    /// Check out another branch.
    Switch,
    /// Make a branch and check it out.
    Create,
}

/// The next step in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub icon: &'static str,
    pub label: String,
    pub note: String,
}

/// A step of the line's menu, whichever is next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// None: it can't be done now.
    pub step: Option<Step>,
    pub icon: &'static str,
    pub label: &'static str,
    pub note: String,
}

#[derive(Default)]
pub struct GitRow {
    /// The checkout `sync` and `pr` are of.
    dir: PathBuf,
    /// None until read.
    sync: Option<Sync>,
    pr: Pr,
    /// What runs now, and its branch.
    busy: Option<(Act, String)>,
    /// When each checkout's remote was last asked.
    asked: HashMap<PathBuf, Instant>,
    /// The host was asked of this checkout's pull request, so it is again
    /// when its branch changes.
    follows_pr: bool,
    _look: Option<Task<()>>,
    _act: Option<Task<()>>,
}

/// The shell's `PATH`: hooks and `gh` need it. Slow the first time.
fn path() -> Option<OsString> {
    crate::platform::login_path().map(OsString::from).or_else(|| std::env::var_os("PATH"))
}

/// The open pull request of the branch checked out at `dir`, as GitHub's
/// `gh` tells, when it is installed and signed in.
fn find_pr(dir: &Path) -> Pr {
    let path = path();
    let Some(gh) = crate::agents::find_command("gh", path.as_deref()) else { return Pr::None };
    let mut c = Command::new(gh);
    c.args(["pr", "view", "--json", "state,url"])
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
    let Ok(mut child) = c.spawn() else { return Pr::None };
    if !git_sync::wait(&mut child, LIMIT) {
        return Pr::None;
    }
    let out = child.stdout.take().and_then(|o| std::io::read_to_string(o).ok()).unwrap_or_default();
    read_pr(&out)
}

/// The pull request in `gh pr view`'s answer, when open.
fn read_pr(out: &str) -> Pr {
    let v: serde_json::Value = serde_json::from_str(out).unwrap_or_default();
    match (v["state"].as_str(), v["url"].as_str()) {
        (Some("OPEN"), Some(url)) if url.starts_with("https://") => Pr::Open(url.to_owned()),
        _ => Pr::None,
    }
}

/// Whether a pull request of the branch may be there to look up: it is
/// pushed, holds something, and its host is one `gh` knows.
fn may_have_pr(s: &Sync) -> bool {
    s.published && s.ahead_of_default > 0 && s.new_pr.as_deref().is_some_and(|u| u.contains("/compare/"))
}

fn commits(n: usize) -> String {
    if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") }
}

impl GitRow {
    /// Read checkout `dir` again. `fresh` (the card opened, or something was
    /// pushed) also asks its remote what is new and for its pull request.
    pub fn look(&mut self, dir: PathBuf, fresh: bool, cx: &mut Context<Self>) {
        if self.dir != dir {
            (self.sync, self.pr, self.follows_pr) = (None, Pr::Unknown, false);
            self.dir = dir.clone();
        }
        self.follows_pr |= fresh;
        let fetch = fresh && self.asked.get(&dir).is_none_or(|t| t.elapsed() > FRESH);
        self._look = Some(cx.spawn(async move |this, cx| {
            let read = |dir: PathBuf, cx: &AsyncApp| cx.background_spawn(async move { git_sync::read(&dir) });
            let sync = read(dir.clone(), cx).await;
            let remote = sync.remote.clone();
            let ask_pr = this.update(cx, |this, cx| {
                let ask = fresh && may_have_pr(&sync);
                this.set_sync(sync, cx);
                if fetch {
                    this.asked.insert(dir.clone(), Instant::now());
                }
                ask || this.follows_pr && this.pr == Pr::Unknown
            });
            let Ok(ask_pr) = ask_pr else { return };
            let pr = ask_pr.then(|| {
                let dir = dir.clone();
                cx.background_spawn(async move { find_pr(&dir) })
            });
            let fetched = remote.filter(|_| fetch).map(|remote| {
                let dir = dir.clone();
                cx.background_spawn(async move { git_sync::fetch(&dir, &remote, LIMIT) })
            });
            if let Some(pr) = pr {
                let pr = pr.await;
                let _ = this.update(cx, |this, cx| {
                    this.pr = pr;
                    cx.notify();
                });
            }
            if let Some(fetched) = fetched
                && fetched.await
            {
                let sync = read(dir, cx).await;
                let _ = this.update(cx, |this, cx| this.set_sync(sync, cx));
            }
        }));
    }

    fn set_sync(&mut self, sync: Sync, cx: &mut Context<Self>) {
        if self.sync.as_ref().is_some_and(|s| s.branch != sync.branch) {
            self.pr = Pr::Unknown;
        }
        if !may_have_pr(&sync) {
            self.pr = Pr::None;
        } else if self.sync.as_ref().is_none_or(|s| !may_have_pr(s)) {
            self.pr = Pr::Unknown;
        }
        self.sync = Some(sync);
        cx.notify();
    }

    /// What to do next (`changed`: there are uncommitted changes); None
    /// while it is read, or while something runs.
    pub fn step(&self, changed: bool) -> Option<Step> {
        if self.busy.is_some() {
            return None;
        }
        Some(git_sync::next_step(self.sync.as_ref()?, changed, &self.pr))
    }

    /// The branch read, its remote, and how many commits wait to be pushed.
    pub fn to_push(&self) -> Option<(String, String, usize)> {
        let s = self.sync.as_ref()?;
        Some((s.branch.clone()?, s.remote.clone()?, s.ahead))
    }

    /// The branch read, and how many commits wait to be pushed.
    pub fn branch(&self) -> Option<&str> {
        self.sync.as_ref()?.branch.as_deref()
    }

    pub fn ahead(&self) -> Option<usize> {
        self.sync.as_ref().map(|s| s.ahead)
    }

    pub fn busy(&self) -> bool {
        self.busy.is_some()
    }

    /// The steps one by one, for the line's menu.
    pub fn choices(&self, changed: bool) -> Vec<Choice> {
        let free = self.busy.is_none();
        let s = self.sync.clone().unwrap_or_default();
        let here = free && s.branch.is_some();
        let count = |n: usize| if n > 0 { commits(n) } else { String::new() };
        let mut out = vec![Choice {
            step: (here && changed).then_some(Step::Commit),
            icon: "git-commit-horizontal",
            label: "Commit…",
            note: String::new(),
        }];
        let remote = here && s.remote.is_some();
        if s.behind > 0 {
            let step = (remote && s.ahead == 0).then_some(Step::Pull);
            out.push(Choice { step, icon: "arrow-down", label: "Pull", note: count(s.behind) });
        }
        let push = (remote && s.ahead > 0 && s.behind == 0).then_some(Step::Push { confirm: s.is_default });
        out.push(Choice { step: push, icon: "arrow-up", label: "Push", note: count(s.ahead) });
        let pr = match &self.pr {
            Pr::Open(url) => Some(Step::ViewPr(url.clone())),
            // Its commits must be on the host first.
            Pr::None if s.published && !s.is_default && s.ahead_of_default > 0 => s.new_pr.clone().map(Step::CreatePr),
            _ => None,
        };
        let label = match &pr {
            Some(Step::ViewPr(_)) => "View pull request",
            _ if s.new_pr.as_deref().is_some_and(|u| u.contains("merge_requests")) => "Create merge request",
            _ => "Create pull request",
        };
        out.push(Choice { step: pr.filter(|_| here), icon: "git-pull-request", label, note: String::new() });
        out
    }

    /// The next step in words, or what runs.
    pub fn line(&self, changed: bool) -> Line {
        let (icon, label, note) = match (&self.busy, self.step(changed)) {
            (Some((act, b)), _) => {
                let (icon, doing) = match act {
                    Act::Push => ("arrow-up", "Pushing"),
                    Act::Pull => ("arrow-down", "Pulling"),
                    Act::Switch => ("git-branch", "Switching to"),
                    Act::Create => ("git-branch", "Creating"),
                };
                (icon, format!("{doing} {b}…"), String::new())
            },
            (None, None) => ("git-commit-horizontal", "Reading…".to_owned(), String::new()),
            (None, Some(step)) => {
                let s = self.sync.as_ref();
                match step {
                    Step::Commit => ("git-commit-horizontal", "Commit…".to_owned(), String::new()),
                    Step::Push { .. } => ("arrow-up", "Push".to_owned(), commits(s.map_or(0, |s| s.ahead))),
                    Step::Pull => ("arrow-down", "Pull".to_owned(), commits(s.map_or(0, |s| s.behind))),
                    Step::CreatePr(url) if url.contains("merge_requests") => {
                        ("git-pull-request", "Create merge request".to_owned(), String::new())
                    },
                    Step::CreatePr(_) => ("git-pull-request", "Create pull request".to_owned(), String::new()),
                    Step::ViewPr(_) => ("git-pull-request", "View pull request".to_owned(), String::new()),
                    Step::Hint("Up to date") => ("circle-check", "Up to date".to_owned(), String::new()),
                    Step::Hint(why) => ("git-commit-horizontal", why.to_owned(), String::new()),
                }
            },
        };
        Line { icon, label, note }
    }

    /// Push or pull the branch read; a notification tells how it went.
    pub fn run(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((branch, remote, _)) = self.to_push() {
            self.start(act, branch, remote, window, cx);
        }
    }

    /// Check out `branch` (see [`git_sync::switch`]).
    pub fn switch(&mut self, branch: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.start(Act::Switch, branch.to_owned(), String::new(), window, cx);
    }

    /// Make `branch` from where the checkout is, and check it out.
    pub fn new_branch(&mut self, branch: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.start(Act::Create, branch.to_owned(), String::new(), window, cx);
    }

    /// Do `act`, then read the checkout again.
    fn start(&mut self, act: Act, branch: String, remote: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some((act, branch.clone()));
        cx.notify();
        let dir = self.dir.clone();
        self._act = Some(cx.spawn_in(window, async move |this, cx| {
            let (done, sync) = {
                let (dir, branch) = (dir.clone(), branch.clone());
                cx.background_spawn(async move {
                    let path = path();
                    let done = match act {
                        Act::Push => git_sync::push(&dir, &branch, path.as_deref()),
                        Act::Pull => git_sync::pull(&dir, &branch, path.as_deref()),
                        Act::Switch => git_sync::switch(&dir, &branch, path.as_deref()),
                        Act::Create => git_sync::new_branch(&dir, &branch, path.as_deref()),
                    };
                    // Read before the line is free again: it never offers the same push twice.
                    (done, git_sync::read(&dir))
                })
                .await
            };
            let told = match done {
                Ok(()) => match act {
                    Act::Push => Some(format!("Pushed {branch} to {remote}")),
                    Act::Pull => Some(format!("Pulled {branch} from {remote}")),
                    // The card shows the branch.
                    Act::Switch | Act::Create => None,
                }
                .map(Notification::success),
                Err(e) => {
                    let what = match act {
                        Act::Push => "push",
                        Act::Pull => "pull",
                        Act::Switch => "switch to",
                        Act::Create => "create",
                    };
                    Some(Notification::error(e).title(format!("Could not {what} {branch}")).autohide(false))
                },
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                if this.dir == dir {
                    this.set_sync(sync, cx);
                }
                // The card may show another folder by now.
                let shown = this.dir.clone();
                this.look(shown, true, cx);
                cx.notify();
            });
            if let Some(told) = told {
                let _ = cx.update(|window, cx| window.push_notification(told, cx));
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    // Not `*`: gpui's `test` macro would come along.
    use super::{Act, GitRow, Pr, Sync, read_pr};

    #[test]
    fn reads_ghs_pull_request() {
        assert_eq!(read_pr(r#"{"state":"OPEN","url":"https://github.com/o/r/pull/1"}"#), Pr::Open("https://github.com/o/r/pull/1".into()));
        assert_eq!(read_pr(r#"{"state":"MERGED","url":"https://github.com/o/r/pull/1"}"#), Pr::None);
        assert_eq!(read_pr(r#"{"state":"OPEN","url":"file:///x"}"#), Pr::None);
        assert_eq!(read_pr("no pull requests found"), Pr::None);
    }

    #[test]
    fn words_of_the_line() {
        let sync = Sync { branch: Some("x".into()), remote: Some("origin".into()), published: true, ahead: 1, ..Default::default() };
        let mut row = GitRow { sync: Some(sync), ..Default::default() };
        let words = |row: &GitRow, changed| {
            let l = row.line(changed);
            (l.label, l.note)
        };
        assert_eq!(words(&row, false), ("Push".into(), "1 commit".into()));
        assert_eq!(words(&row, true).0, "Commit…");
        let can = |row: &GitRow, changed| row.choices(changed).iter().map(|c| c.step.is_some()).collect::<Vec<_>>();
        assert_eq!(can(&row, false), [false, true, false]);
        assert_eq!(can(&row, true), [true, true, false]);
        row.busy = Some((Act::Push, "x".into()));
        assert_eq!(can(&row, true), [false, false, false]);
        assert_eq!(words(&row, false).0, "Pushing x…");
        assert_eq!(row.step(false), None);
    }
}
