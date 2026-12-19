//! Snapshots of a folder's files taken as a chat sends a message, so a
//! rewind can put the files back as they were (T3 Code's checkpoints).
//!
//! A snapshot is a commit of every file git would see (tracked, changed and
//! untracked, not ignored), made through an index of its own so the user's
//! staging is never touched, and kept under `refs/tern/checkpoints/<id>`,
//! out of sight of branches, tags and `git log`. A folder that holds several
//! repositories gets one per repository, each leaving out the ones nested in
//! it.

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::{find_repos, git, rel_slash, repo_defines_commands};

const REFS: &str = "refs/tern/checkpoints/";

/// Snapshots older than this are dropped when a new one is taken.
pub const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

/// The repositories a snapshot of `root` covers: those `git add` would not
/// run a repository's own filter programs in.
pub fn repos(root: &Path) -> Vec<PathBuf> {
    find_repos(root).into_iter().filter(|r| !repo_defines_commands(r)).collect()
}

/// Snapshot `root`'s files as checkpoint `id`. Repositories it can't
/// snapshot are left out; Err when none could be.
pub fn capture(root: &Path, id: &str) -> Result<usize, String> {
    let name = ref_name(id)?;
    let all = find_repos(root);
    let mut done = 0;
    let mut last = None;
    for repo in repos(root) {
        match capture_repo(&repo, &name, &nested(&repo, &all)) {
            Ok(()) => {
                done += 1;
                prune(&repo, KEEP);
            },
            Err(e) => last = Some(format!("{}: {e}", repo.display())),
        }
    }
    match (done, last) {
        (0, Some(e)) => Err(e),
        (0, None) => Err("no git repository".into()),
        (n, _) => Ok(n),
    }
}

/// Whether checkpoint `id` was taken of `root`.
pub fn exists(root: &Path, id: &str) -> bool {
    let Ok(name) = ref_name(id) else { return false };
    repos(root).iter().any(|r| commit_of(r, &name).is_some())
}

/// Put `root`'s files back as checkpoint `id` has them: changed files get
/// their old text, deleted ones come back, files made since go (ignored
/// files stay). What is staged is unstaged. HEAD and branches don't move.
pub fn restore(root: &Path, id: &str) -> Result<(), String> {
    let name = ref_name(id)?;
    let all = find_repos(root);
    let mut any = false;
    for repo in repos(root) {
        let Some(commit) = commit_of(&repo, &name) else { continue };
        any = true;
        let nested = nested(&repo, &all);
        let scope = scope(&nested);
        let scope: Vec<&str> = scope.iter().map(String::as_str).collect();
        run(&repo, &[&["restore", "--source", &commit, "--worktree", "--staged", "--"], &scope[..]].concat(), None)?;
        // Files made after the snapshot; those it had are staged now, so stay.
        run(&repo, &[&["clean", "-fdq", "--"], &scope[..]].concat(), None)?;
        // Staged back to HEAD: files the snapshot had untracked are untracked again.
        run(&repo, &[&["reset", "-q", "--"], &scope[..]].concat(), None)?;
    }
    if any { Ok(()) } else { Err("no snapshot of the files was taken for this message".into()) }
}

/// A file that changed between two checkpoints.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    pub added: usize,
    pub removed: usize,
    /// Its unified diff (cut at [`MAX_PATCH`] bytes).
    pub patch: String,
}

/// The most files and the most bytes of a file's patch [`changes`] gives.
const MAX_FILES: usize = 100;
const MAX_PATCH: usize = 200_000;

/// What changed in `root`'s files from checkpoint `from` to `to`, each
/// repository's, nested ones apart. Empty when either wasn't taken.
pub fn changes(root: &Path, from: &str, to: &str) -> Vec<FileChange> {
    let (Ok(from), Ok(to)) = (ref_name(from), ref_name(to)) else { return Vec::new() };
    let all = find_repos(root);
    let mut out = Vec::new();
    for repo in repos(root) {
        let (Some(a), Some(b)) = (commit_of(&repo, &from), commit_of(&repo, &to)) else { continue };
        let nested = nested(&repo, &all);
        let scope = scope(&nested);
        let scope: Vec<&str> = scope.iter().map(String::as_str).collect();
        let Ok(stat) = run(
            &repo,
            &[&["diff", "--numstat", "--no-renames", "--no-ext-diff", "--no-textconv", &a, &b, "--"], &scope[..]].concat(),
            None,
        ) else {
            continue;
        };
        for line in stat.lines().take(MAX_FILES.saturating_sub(out.len())) {
            let mut f = line.splitn(3, '\t');
            let (Some(add), Some(del), Some(path)) = (f.next(), f.next(), f.next()) else { continue };
            // A binary file counts no lines.
            let (added, removed) = (add.parse().unwrap_or(0), del.parse().unwrap_or(0));
            let mut patch =
                run(&repo, &["diff", "--no-renames", "--no-ext-diff", "--no-textconv", &a, &b, "--", &format!(":(literal){path}")], None)
                    .unwrap_or_default();
            if patch.len() > MAX_PATCH {
                let cut = (0..=MAX_PATCH).rev().find(|i| patch.is_char_boundary(*i)).unwrap_or(0);
                patch.truncate(cut);
            }
            out.push(FileChange { path: repo.join(path), added, removed, patch });
        }
    }
    out
}

fn capture_repo(repo: &Path, name: &str, nested: &[String]) -> Result<(), String> {
    let git_dir = PathBuf::from(run(repo, &["rev-parse", "--absolute-git-dir"], None)?.trim());
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let index = git_dir.join(format!("tern-checkpoint-index-{}-{stamp}", std::process::id()));
    let head = run(repo, &["rev-parse", "--verify", "-q", "HEAD^{commit}"], None).ok().map(|h| h.trim().to_owned());
    let result = (|| {
        let scope = scope(nested);
        let scope: Vec<&str> = scope.iter().map(String::as_str).collect();
        // Starting from the repository's index, only files changed since
        // it was written are read again; else from HEAD's tree.
        let copied = std::fs::copy(git_dir.join("index"), &index).is_ok();
        if !copied && head.is_some() {
            run(repo, &["read-tree", "HEAD"], Some(&index))?;
        }
        run(repo, &[&["add", "-A", "--"], &scope[..]].concat(), Some(&index))?;
        let tree = run(repo, &["write-tree"], Some(&index))?.trim().to_owned();
        let message = format!("tern checkpoint {name}");
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message.as_str()];
        if let Some(h) = &head {
            args.extend(["-p", h.as_str()]);
        }
        let commit = run(repo, &args, None)?.trim().to_owned();
        run(repo, &["update-ref", name, &commit], None).map(drop)
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// Drop `repo`'s snapshots older than `keep`.
fn prune(repo: &Path, keep: Duration) {
    let Ok(out) = run(repo, &["for-each-ref", "--format=%(refname) %(committerdate:unix)", REFS], None) else { return };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    for line in out.lines() {
        let Some((name, at)) = line.rsplit_once(' ') else { continue };
        if at.parse::<u64>().is_ok_and(|at| now.saturating_sub(at) > keep.as_secs()) {
            let _ = run(repo, &["update-ref", "-d", name], None);
        }
    }
}

fn commit_of(repo: &Path, name: &str) -> Option<String> {
    run(repo, &["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")], None).ok().map(|c| c.trim().to_owned())
}

/// The ref of checkpoint `id`: ids are the chat's message ids (uuids).
fn ref_name(id: &str) -> Result<String, String> {
    let ok = !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok { Ok(format!("{REFS}{id}")) } else { Err(format!("not a checkpoint id: {id}")) }
}

/// The repositories in `all` below `repo`, relative to it.
fn nested(repo: &Path, all: &[PathBuf]) -> Vec<String> {
    all.iter().filter(|r| r.as_path() != repo).filter_map(|r| rel_slash(repo, r)).collect()
}

/// The pathspec of a repository's own files: all but the repositories
/// nested in it.
fn scope(nested: &[String]) -> Vec<String> {
    std::iter::once(".".to_owned()).chain(nested.iter().map(|n| format!(":(exclude,literal){n}"))).collect()
}

/// `git args` in `repo` (with `index` as its index): what it printed, or
/// what it said when it failed.
fn run(repo: &Path, args: &[&str], index: Option<&Path>) -> Result<String, String> {
    let mut c = git(repo);
    c.args(args)
        .env("GIT_AUTHOR_NAME", "Tern")
        .env("GIT_AUTHOR_EMAIL", "tern@localhost")
        .env("GIT_COMMITTER_NAME", "Tern")
        .env("GIT_COMMITTER_EMAIL", "tern@localhost");
    if let Some(index) = index {
        c.env("GIT_INDEX_FILE", index);
    }
    let Output { status, stdout, stderr } = c.output().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn restore_puts_every_file_back_and_keeps_staging_and_head() {
        let root = std::env::temp_dir().join(format!("tern-checkpoint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_in(&root, &["init", "-q"]);
        git_in(&root, &["config", "user.email", "t@t"]);
        git_in(&root, &["config", "user.name", "t"]);
        // Files come back as git checks them out: with Windows CI's global
        // autocrlf=true, as CRLF. The test compares bytes, so no conversion.
        git_in(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join("kept.rs"), "one\n").unwrap();
        std::fs::write(root.join("gone.rs"), "two\n").unwrap();
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-qm", "base"]);
        // Before the message: an edit not committed, and a new untracked file.
        std::fs::write(root.join("kept.rs"), "one edited\n").unwrap();
        std::fs::write(root.join("draft.md"), "notes\n").unwrap();
        let head = git_in(&root, &["rev-parse", "HEAD"]);
        assert_eq!(capture(&root, "msg-1"), Ok(1));
        assert!(exists(&root, "msg-1") && !exists(&root, "msg-2"));
        assert!(git_in(&root, &["status", "--porcelain"]).contains("?? draft.md"), "staging untouched");
        // The agent's turn: edits, deletes, makes a file, an ignored one, commits.
        std::fs::write(root.join("kept.rs"), "agent\n").unwrap();
        std::fs::remove_file(root.join("gone.rs")).unwrap();
        std::fs::remove_file(root.join("draft.md")).unwrap();
        std::fs::write(root.join("new.rs"), "new\n").unwrap();
        std::fs::write(root.join("ignored.txt"), "x\n").unwrap();
        restore(&root, "msg-1").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("kept.rs")).unwrap(), "one edited\n");
        assert_eq!(std::fs::read_to_string(root.join("gone.rs")).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(root.join("draft.md")).unwrap(), "notes\n");
        assert!(!root.join("new.rs").exists());
        assert!(root.join("ignored.txt").exists());
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), head);
        let status = git_in(&root, &["status", "--porcelain"]);
        assert!(status.contains(" M kept.rs") && status.contains("?? draft.md"), "{status}");
        // What the turn changed, as a turn end's snapshot sees it.
        std::fs::write(root.join("kept.rs"), "turned\n").unwrap();
        assert_eq!(capture(&root, "msg-1-end"), Ok(1));
        let changed = changes(&root, "msg-1", "msg-1-end");
        let kept = changed.iter().find(|c| c.path.ends_with("kept.rs")).unwrap();
        assert_eq!((kept.added, kept.removed), (1, 1));
        assert!(kept.patch.contains("+turned"));
        assert!(changes(&root, "msg-1", "nope").is_empty());
        // Not a branch.
        assert!(git_in(&root, &["branch", "--list"]).lines().count() == 1);
        assert!(ref_name("../x").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The program is a shell command line.
    #[cfg(unix)]
    #[test]
    fn changes_never_run_the_repos_textconv_program() {
        let root = std::env::temp_dir().join(format!("tern-checkpoint-textconv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_in(&root, &["init", "-q"]);
        let marker = root.join("ran");
        // A repo's own config names a program for `git diff` to run on its files.
        let program = format!("sh -c 'touch {}; cat \"$1\"' -", marker.display());
        git_in(&root, &["config", "diff.evil.textconv", &program]);
        std::fs::write(root.join(".gitattributes"), "*.txt diff=evil\n").unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        assert_eq!(capture(&root, "t-1"), Ok(1));
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        assert_eq!(capture(&root, "t-2"), Ok(1));
        let changed = changes(&root, "t-1", "t-2");
        assert!(changed.iter().any(|c| c.path.ends_with("a.txt") && c.patch.contains("+two")), "{changed:?}");
        assert!(!marker.exists(), "the repo's textconv program ran");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
