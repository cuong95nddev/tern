//! Root worktrees: one worktree across the repositories of a folder that is
//! no repository itself (a "root", `~/ws/proj` holding `backend`,
//! `frontend`, ...). `ROOT/.worktrees/NAME` mirrors the root: each chosen
//! repository is a linked worktree of it at the same place, all on one
//! branch, and the root's other entries are symbolic links to them, so an
//! agent works there as it does in the root.
//!
//! Repositories not chosen are left out, never linked (an agent there must
//! not reach their main checkouts), and a plain folder holding a repository
//! is a real folder in the mirror. As for [`worktree`], nothing keeps a list:
//! the disk and git say what a root worktree is and holds.

use std::path::{Path, PathBuf};

use crate::git::SKIP_DIRS;
use crate::worktree::{self, DIR};

/// Above this many repositories, which to put in a root worktree is to be
/// said (`--repos`): all of a big folder is rarely what a task needs.
pub const MAX_DEFAULT_REPOS: usize = 8;

/// A root worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootWorktree {
    /// The root it mirrors.
    pub root: PathBuf,
    /// Its folder, `ROOT/.worktrees/NAME`.
    pub path: PathBuf,
    /// Its repositories, relative to it (and to the root), each with the
    /// branch its worktree has checked out.
    pub repos: Vec<(PathBuf, Option<String>)>,
}

impl RootWorktree {
    /// Its name, its folder's.
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Its branch: its first repository's (all are made on one).
    pub fn branch(&self) -> Option<&str> {
        self.repos.first().and_then(|(_, b)| b.as_deref())
    }
}

/// `p` with its links resolved. On Windows as git writes paths (`C:\…`),
/// not in the `\\?\` form `std::fs::canonicalize` gives, which no path git
/// reports would equal.
fn real(p: &Path) -> PathBuf {
    dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// A folder entry worth looking into for repositories: a real folder (no
/// link), no dot-folder, no build or dependency folder.
fn searched(e: &std::fs::DirEntry) -> bool {
    let name = e.file_name();
    let name = name.to_string_lossy();
    !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_ref()) && e.file_type().is_ok_and(|t| t.is_dir())
}

fn sorted_dir(dir: &Path) -> Vec<std::fs::DirEntry> {
    let mut all: Vec<_> = std::fs::read_dir(dir).map(|rd| rd.flatten().collect()).unwrap_or_default();
    all.sort_by_key(|e| e.file_name());
    all
}

/// The repositories of `root`, relative to it, sorted: its folders that are
/// a repository's main checkout (a `.git` folder; not a linked worktree nor
/// a submodule, whose `.git` is a file), and those one level down in its
/// plain folders.
pub fn repos_of(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in sorted_dir(root).iter().filter(|e| searched(e)) {
        let p = e.path();
        if p.join(".git").is_dir() {
            out.push(PathBuf::from(e.file_name()));
        } else if !p.join(".git").exists() {
            for f in sorted_dir(&p).iter().filter(|f| searched(f)) {
                if f.path().join(".git").is_dir() {
                    out.push(Path::new(&e.file_name()).join(f.file_name()));
                }
            }
        }
    }
    out
}

/// Whether `dir` is a root: in no git checkout, with repositories below it;
/// never the home folder nor the file system's root.
pub fn is_root(dir: &Path) -> bool {
    let dir = real(dir);
    let home = std::env::var_os("HOME").map(|h| real(Path::new(&h)));
    dir.parent().is_some() && home.as_deref() != Some(dir.as_path()) && crate::git::repo_for(&dir).is_none() && !repos_of(&dir).is_empty()
}

/// The linked worktrees in mirror `dir` of repositories of `root`, at the
/// same places, with their branches.
fn mirrored_repos(root: &Path, dir: &Path) -> Vec<(PathBuf, Option<String>)> {
    let is_of = |rel: &Path| -> Option<Option<String>> {
        let (main, branch) = worktree::linked(&dir.join(rel))?;
        (real(&main) == real(&root.join(rel))).then_some(branch)
    };
    let mut out = vec![];
    for e in sorted_dir(dir).iter().filter(|e| searched(e)) {
        let rel = PathBuf::from(e.file_name());
        if e.path().join(".git").is_file() {
            out.extend(is_of(&rel).map(|b| (rel, b)));
        } else if !e.path().join(".git").exists() {
            for f in sorted_dir(&e.path()).iter().filter(|f| searched(f)) {
                let rel = rel.join(f.file_name());
                if f.path().join(".git").is_file() {
                    out.extend(is_of(&rel).map(|b| (rel, b)));
                }
            }
        }
    }
    out
}

/// The root worktree `dir` is, if it is one: `ROOT/.worktrees/NAME` of a
/// root, holding a linked worktree of at least one of the root's
/// repositories at its place.
pub fn of(dir: &Path) -> Option<RootWorktree> {
    let path = real(dir);
    let parent = path.parent()?;
    if parent.file_name()? != DIR {
        return None;
    }
    let root = parent.parent()?.to_path_buf();
    if !is_root(&root) {
        return None;
    }
    let repos = mirrored_repos(&root, &path);
    (!repos.is_empty()).then_some(RootWorktree { root, path, repos })
}

/// The root a caller in `cwd` works in, and the root worktree it is in,
/// if any: none when `cwd` is in a git checkout (its repository's
/// worktrees are its own).
pub fn find_root(cwd: &Path) -> Option<(PathBuf, Option<RootWorktree>)> {
    let cwd = real(cwd);
    if crate::git::repo_for(&cwd).is_some() {
        return None;
    }
    if let Some(rw) = cwd.ancestors().find_map(of) {
        return Some((rw.root.clone(), Some(rw)));
    }
    is_root(&cwd).then_some((cwd, None))
}

/// When `dir` is a worktree, Tern's or not: what it is a worktree of (a
/// repository's main checkout, or a root for a root worktree) and the
/// branch it has checked out.
pub fn owner(dir: &Path) -> Option<(PathBuf, Option<String>)> {
    worktree::linked(dir).or_else(|| of(dir).map(|rw| (rw.root.clone(), rw.branch().map(str::to_owned))))
}

/// The worktree Tern made below `root` that `path` is in, if any: a
/// `.worktrees/NAME` of `root` (a root worktree) or of a repository below
/// it, the innermost one. None for a path outside `root`.
pub fn containing(root: &Path, path: &Path) -> Option<PathBuf> {
    let (root, rel) = match path.strip_prefix(root) {
        Ok(rel) => (root.to_path_buf(), rel.to_path_buf()),
        // One of them reached through a link (`/tmp`, `/var` on macOS).
        Err(_) => {
            let root = real(root);
            let rel = real(path).strip_prefix(&root).ok()?.to_path_buf();
            (root, rel)
        },
    };
    let parts: Vec<_> = rel.components().collect();
    let mut dir = root;
    let mut found = None;
    for (i, c) in parts.iter().enumerate() {
        dir.push(c);
        if c.as_os_str() == DIR
            && let Some(name) = parts.get(i + 1)
        {
            let w = dir.join(name);
            if owner(&w).is_some() {
                found = Some(w);
            }
        }
    }
    found
}

/// Where under folder `root` a path an agent works at (its working folder,
/// a file it wrote) is, as far as worktrees go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// In this worktree Tern made below `root` ([`containing`]).
    Worktree(PathBuf),
    /// In a checkout of `root`'s own (a repository's main one), below
    /// `root`: not in a worktree.
    Checkout,
    /// Nowhere telling: `root` itself (where an agent starts), a file of a
    /// root's outside its repositories, or outside `root`.
    Neither,
}

/// Where `path` is below `root` ([`Place`]).
pub fn place(root: &Path, path: &Path) -> Place {
    if let Some(w) = containing(root, path) {
        return Place::Worktree(w);
    }
    let (root, path) = if path.starts_with(root) { (root.to_path_buf(), path.to_path_buf()) } else { (real(root), real(path)) };
    if path == root || !path.starts_with(&root) {
        return Place::Neither;
    }
    if crate::git::repo_for(&path).is_some() { Place::Checkout } else { Place::Neither }
}

/// A worktree Tern made below a folder ([`below`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Below {
    /// Its folder.
    pub path: PathBuf,
    /// The branch it has checked out (None: detached).
    pub branch: Option<String>,
    /// For a worktree of a repository below the folder (not the folder's
    /// own, nor a root worktree): that repository, relative to the folder.
    pub repo: Option<PathBuf>,
}

/// Every worktree Tern made below folder `root`: its root worktrees, or
/// its own (a repository's `.worktrees`), then those of the repositories
/// below it, each by name.
pub fn below(root: &Path) -> Vec<Below> {
    let root = real(root);
    let mut out: Vec<Below> =
        list(&root).into_iter().map(|rw| Below { branch: rw.branch().map(str::to_owned), path: rw.path, repo: None }).collect();
    let repos: Vec<(PathBuf, Option<PathBuf>)> = if crate::git::repo_for(&root).is_some_and(|top| top == root) {
        vec![(root.clone(), None)]
    } else {
        repos_of(&root).into_iter().map(|rel| (root.join(&rel), Some(rel))).collect()
    };
    for (repo, rel) in repos {
        let dir = repo.join(DIR);
        if !dir.is_dir() {
            continue;
        }
        let mut own: Vec<Below> = worktree::list(&repo)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| w.path.parent() == Some(dir.as_path()))
            .map(|w| Below { path: w.path, branch: w.branch, repo: rel.clone() })
            .collect();
        own.sort_by(|a, b| a.path.cmp(&b.path));
        out.extend(own);
    }
    out
}

/// The root worktrees of `root`, by name.
pub fn list(root: &Path) -> Vec<RootWorktree> {
    sorted_dir(&root.join(DIR)).iter().filter_map(|e| of(&e.path())).collect()
}

/// What a run made, to undo when a later step fails.
#[derive(Default)]
struct Made {
    /// Worktrees: their repository, their folder, and whether the run made
    /// their branch.
    worktrees: Vec<(PathBuf, PathBuf, bool)>,
}

impl Made {
    fn undo(&self, branch: &str) {
        for (repo, path, new_branch) in self.worktrees.iter().rev() {
            if let Err(e) = worktree::remove(repo, path, true) {
                log::warn!("root worktree: can't remove {}: {e}", path.display());
            }
            if *new_branch && let Err(e) = worktree::delete_branch(repo, branch) {
                log::warn!("root worktree: can't delete branch {branch} of {}: {e}", repo.display());
            }
        }
    }
}

/// Make worktrees of `repos` of `root` in mirror `dir` on `branch`
/// (made from `base`, default each one's HEAD, where it isn't there),
/// noting each in `made`.
fn make_worktrees(root: &Path, dir: &Path, repos: &[PathBuf], branch: &str, base: Option<&str>, made: &mut Made) -> Result<(), String> {
    for rel in repos {
        let repo = root.join(rel);
        let new_branch = !worktree::branch_exists(&repo, branch);
        worktree::create(&repo, &dir.join(rel), branch, base).map_err(|e| format!("{}: {e}", rel.display()))?;
        made.worktrees.push((repo, dir.join(rel), new_branch));
    }
    Ok(())
}

/// Mirror the entries of `root/rel` in `dir/rel`: a link to each, but
/// none to a repository (left out unless its worktree is there), and a real
/// folder, mirrored the same way, for a plain folder holding one.
fn mirror(root: &Path, dir: &Path, rel: &Path, all_repos: &[PathBuf]) -> Result<(), String> {
    for e in sorted_dir(&root.join(rel)) {
        let name = e.file_name();
        if rel.as_os_str().is_empty() && name == DIR {
            continue;
        }
        let rel = rel.join(&name);
        let dst = dir.join(&rel);
        if all_repos.contains(&rel) || std::fs::symlink_metadata(&dst).is_ok() && !dst.is_dir() {
            continue;
        }
        if all_repos.iter().any(|r| r.starts_with(&rel)) {
            std::fs::create_dir_all(&dst).map_err(|e| format!("can't make {}: {e}", dst.display()))?;
            mirror(root, dir, &rel, all_repos)?;
            continue;
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        link(&root.join(&rel), &dst)?;
    }
    Ok(())
}

/// Link `dst` to `src`. On Windows, where a link may need rights the user
/// lacks, a file is copied and a folder left out.
fn link(src: &Path, dst: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst).map_err(|e| format!("can't link {}: {e}", dst.display()))
    }
    #[cfg(not(unix))]
    {
        if src.is_file() { std::fs::copy(src, dst).map(|_| ()).map_err(|e| format!("can't copy {}: {e}", dst.display())) } else { Ok(()) }
    }
}

/// Make root worktree `name` of `root` with `repos` (some of
/// [`repos_of`]) on `branch`, made from `base` (default each
/// repository's HEAD) where it isn't there. All or nothing: a step that
/// fails undoes the others.
pub fn create(root: &Path, name: &str, repos: &[PathBuf], branch: &str, base: Option<&str>) -> Result<RootWorktree, String> {
    let root = real(root);
    if !is_root(&root) {
        return Err(format!("{} is no folder of repositories", root.display()));
    }
    let all = repos_of(&root);
    if repos.is_empty() {
        return Err("a root worktree needs at least one repository".into());
    }
    if let Some(bad) = repos.iter().find(|r| !all.contains(r)) {
        return Err(format!("{} is no repository of {}", bad.display(), root.display()));
    }
    if let Some(base) = base
        && let Some(bad) = repos.iter().find(|r| !worktree::resolves(&root.join(r), base))
    {
        return Err(format!("{base} is no commit of {}", bad.display()));
    }
    let dir = root.join(DIR).join(name);
    if dir.exists() {
        return Err(format!("{} is there already", dir.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let mut made = Made::default();
    let done = make_worktrees(&root, &dir, repos, branch, base, &mut made).and_then(|()| mirror(&root, &dir, Path::new(""), &all));
    if let Err(e) = done {
        made.undo(branch);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            log::warn!("root worktree: can't remove {}: {e}", dir.display());
        }
        return Err(e);
    }
    of(&dir).ok_or_else(|| format!("{} was made but is not read back as a root worktree", dir.display()))
}

/// Add `repos` of its root to root worktree `rw`, on its branch, made
/// from each one's HEAD. A repository that has that branch already is
/// refused (it would check out other work); all or nothing.
pub fn add(rw: &RootWorktree, repos: &[PathBuf]) -> Result<RootWorktree, String> {
    let branch = rw.branch().ok_or_else(|| format!("{} has no branch checked out", rw.path.display()))?.to_owned();
    let all = repos_of(&rw.root);
    for rel in repos {
        if !all.contains(rel) {
            return Err(format!("{} is no repository of {}", rel.display(), rw.root.display()));
        }
        if rw.repos.iter().any(|(r, _)| r == rel) {
            return Err(format!("{} is in {} already", rel.display(), rw.name()));
        }
        if worktree::branch_exists(&rw.root.join(rel), &branch) {
            return Err(format!("{} has a branch {branch} already, which may hold other work: remove or rename it first", rel.display()));
        }
    }
    let mut made = Made::default();
    if let Err(e) = make_worktrees(&rw.root, &rw.path, repos, &branch, None, &mut made) {
        made.undo(&branch);
        return Err(e);
    }
    of(&rw.path).ok_or_else(|| format!("{} is no root worktree any more", rw.path.display()))
}

/// Walk mirror `rw`: `each` gets what is neither a link, nor one of its
/// repositories' worktrees, nor a folder on the way to a repository of its
/// root (which is walked in).
fn walk_own(rw: &RootWorktree, rel: &Path, all: &[PathBuf], each: &mut dyn FnMut(&Path)) {
    for e in sorted_dir(&rw.path.join(rel)) {
        let rel = rel.join(e.file_name());
        let is_link = e.file_type().is_ok_and(|t| t.is_symlink());
        if is_link || rw.repos.iter().any(|(r, _)| *r == rel) {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) && all.iter().any(|r| r.starts_with(&rel) && *r != rel) {
            walk_own(rw, &rel, all, each);
            continue;
        }
        each(&rel);
    }
}

/// Files and folders of root worktree `rw`'s own, outside its
/// repositories and not links to its root's: what an agent wrote there,
/// which removing it loses.
pub fn own_files(rw: &RootWorktree) -> Vec<PathBuf> {
    let all = repos_of(&rw.root);
    let mut out = vec![];
    walk_own(rw, Path::new(""), &all, &mut |rel| out.push(rel.to_path_buf()));
    out
}

/// Remove root worktree `rw`'s folder once its repositories' worktrees are
/// gone: its links (as links, never what they lead to) and folders; with
/// files of its own, only when `force` (they are lost).
pub fn remove_folder(rw: &RootWorktree, force: bool) -> Result<(), String> {
    if let Some((rel, _)) = rw.repos.iter().find(|(r, _)| rw.path.join(r).join(".git").exists()) {
        return Err(format!("its worktree {} is still there", rel.display()));
    }
    let own = own_files(rw);
    if !own.is_empty() && !force {
        let names: Vec<String> = own.iter().map(|p| p.display().to_string()).collect();
        return Err(format!("{} has files of its own: {}", rw.path.display(), names.join(", ")));
    }
    // `remove_dir_all` removes links as links.
    std::fs::remove_dir_all(&rw.path).map_err(|e| format!("can't remove {}: {e}", rw.path.display()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn repo_at(r: &Path) {
        fs::create_dir_all(r).unwrap();
        git_ok(r, &["init", "-q", "-b", "main"]);
        git_ok(r, &["config", "user.email", "t@example.com"]);
        git_ok(r, &["config", "user.name", "T"]);
        git_ok(r, &["config", "commit.gpgsign", "false"]);
        fs::write(r.join("a.txt"), "a").unwrap();
        git_ok(r, &["add", "."]);
        git_ok(r, &["commit", "-q", "-m", "one"]);
    }

    /// A root holding `a`, `b`, `services/api`, `services/web`, a file and
    /// a plain folder.
    fn root() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let r = real(d.path()).join("proj");
        for rel in ["a", "b", "services/api", "services/web"] {
            repo_at(&r.join(rel));
        }
        fs::write(r.join("notes.txt"), "n").unwrap();
        fs::write(r.join("services/README"), "r").unwrap();
        fs::create_dir_all(r.join("docs")).unwrap();
        fs::create_dir_all(r.join("node_modules/x/.git")).unwrap();
        (d, r)
    }

    #[test]
    fn finds_a_roots_repositories() {
        let (_d, r) = root();
        let rels: Vec<PathBuf> = ["a", "b", "services/api", "services/web"].iter().map(PathBuf::from).collect();
        assert_eq!(repos_of(&r), rels);
        assert!(is_root(&r));
        assert!(!is_root(&r.join("a")), "a repository is no root");
        assert!(!is_root(&r.join("docs")), "no repository below it");
        assert_eq!(find_root(&r.join("a")), None, "in a checkout: its own worktrees");
        assert_eq!(find_root(&r), Some((r.clone(), None)));
    }

    #[test]
    fn makes_a_mirror_of_the_chosen_repositories_only() {
        let (_d, r) = root();
        let chosen = [PathBuf::from("a"), PathBuf::from("services/api")];
        let rw = create(&r, "x", &chosen, "tern/x", None).unwrap();
        let w = r.join(".worktrees/x");
        assert_eq!(rw.path, w);
        assert_eq!(rw.name(), "x");
        assert_eq!(rw.branch(), Some("tern/x"));
        assert_eq!(rw.repos.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(), chosen);
        assert_eq!(worktree::linked(&w.join("a")).unwrap().1.as_deref(), Some("tern/x"));
        // The root's other entries are links; repositories not chosen are
        // nowhere, a folder holding repositories is real.
        assert!(fs::symlink_metadata(w.join("notes.txt")).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(w.join("docs")).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(w.join("services")).unwrap().file_type().is_dir());
        assert!(fs::symlink_metadata(w.join("services/README")).unwrap().file_type().is_symlink());
        assert!(!w.join("b").exists() && !w.join("services/web").exists());
        assert!(!w.join(DIR).exists(), "the worktrees folder is not mirrored");
        // Read back from the disk, from inside too.
        assert_eq!(of(&w), Some(rw.clone()));
        assert_eq!(find_root(&w), Some((r.clone(), Some(rw.clone()))));
        assert_eq!(find_root(&w.join("services")), Some((r.clone(), Some(rw.clone()))));
        assert_eq!(find_root(&w.join("a")), None, "in a repository's worktree: per repository");
        assert_eq!(list(&r), vec![rw.clone()]);
        assert!(create(&r, "x", &chosen, "tern/x", None).unwrap_err().contains("there already"));
        // Where an agent works, from a path it is in.
        assert_eq!(containing(&r, &w.join("services/api/src")), Some(w.clone()));
        assert_eq!(containing(&r, &w), Some(w.clone()));
        assert_eq!(containing(&r, &r.join("a")), None, "the root's own checkout");
        assert_eq!(containing(&r, &r.join(".worktrees/nothing/a")), None, "no worktree there");
        assert_eq!(containing(&r.join("a"), &w.join("a")), None, "outside the folder");
        // A worktree of a repository below the folder.
        let y = r.join("b").join(DIR).join("y");
        worktree::create(&r.join("b"), &y, "tern/y", None).unwrap();
        assert_eq!(containing(&r, &y.join("a.txt")), Some(y.clone()));
        assert_eq!(containing(&r.join("b"), &y), Some(y.clone()));
        // Telling places, and places that tell nothing.
        assert_eq!(place(&r, &w.join("a/a.txt")), Place::Worktree(w.clone()));
        assert_eq!(place(&r, &r.join("a/a.txt")), Place::Checkout);
        assert_eq!(place(&r, &r), Place::Neither, "where an agent starts");
        assert_eq!(place(&r, &r.join("notes.txt")), Place::Neither, "the root's own file");
        assert_eq!(place(&r.join("a"), &r.join("b/a.txt")), Place::Neither, "outside the folder");
        assert_eq!(place(&r.join("b"), &r.join("b")), Place::Neither);
        assert_eq!(place(&r.join("b"), &r.join("b/a.txt")), Place::Checkout);
        // All of them, the root's first.
        let all = below(&r);
        assert_eq!(
            all.iter().map(|b| (b.path.clone(), b.repo.clone())).collect::<Vec<_>>(),
            vec![(w.clone(), None), (y.clone(), Some(PathBuf::from("b")))]
        );
        assert_eq!(all[1].branch.as_deref(), Some("tern/y"));
        assert_eq!(below(&r.join("b")).iter().map(|b| b.path.clone()).collect::<Vec<_>>(), vec![y.clone()]);

        // Nothing of its own yet; a file written at its top level is.
        assert!(own_files(&rw).is_empty());
        fs::write(w.join("todo.md"), "t").unwrap();
        fs::write(w.join("services/new.txt"), "t").unwrap();
        assert_eq!(own_files(&rw), vec![PathBuf::from("services/new.txt"), PathBuf::from("todo.md")]);

        // A repository added later; one with the branch already is refused.
        let rw = add(&rw, &[PathBuf::from("b")]).unwrap();
        assert_eq!(rw.repos.len(), 3);
        assert!(add(&rw, &[PathBuf::from("b")]).unwrap_err().contains("already"));
        git_ok(&r.join("services/web"), &["branch", "tern/x"]);
        assert!(add(&rw, &[PathBuf::from("services/web")]).unwrap_err().contains("has a branch"));

        // Removed: its worktrees first, then its folder (own files: force).
        assert!(remove_folder(&rw, false).unwrap_err().contains("still there"));
        for (rel, _) in &rw.repos {
            worktree::remove(&r.join(rel), &w.join(rel), false).unwrap();
        }
        assert!(remove_folder(&rw, false).unwrap_err().contains("files of its own"));
        remove_folder(&rw, true).unwrap();
        assert!(!w.exists());
        assert_eq!(fs::read_to_string(r.join("notes.txt")).unwrap(), "n", "links removed, not what they lead to");
        assert!(r.join("docs").is_dir());
    }

    #[test]
    fn a_failure_leaves_nothing() {
        let (_d, r) = root();
        // `only-a` is a commit of a, not of b.
        git_ok(&r.join("a"), &["tag", "only-a"]);
        let both = [PathBuf::from("a"), PathBuf::from("b")];
        assert!(create(&r, "y", &both, "tern/y", Some("only-a")).unwrap_err().contains("no commit of b"));
        // b fails once a's worktree is made: a's is undone, branch and all.
        fs::create_dir_all(r.join(".worktrees")).unwrap();
        git_ok(&r.join("b"), &["checkout", "-q", "-b", "tern/y"]);
        let err = create(&r, "y", &both, "tern/y", None).unwrap_err();
        assert!(err.starts_with("b:"), "{err}");
        assert!(!r.join(".worktrees/y").exists());
        assert!(!worktree::branch_exists(&r.join("a"), "tern/y"));
        assert_eq!(worktree::list(&r.join("a")).unwrap().len(), 1);
        assert!(create(&r, "z", &[PathBuf::from("nope")], "tern/z", None).unwrap_err().contains("no repository"));
    }
}
