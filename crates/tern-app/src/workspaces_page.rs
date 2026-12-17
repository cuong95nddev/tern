//! Settings ▸ Workspaces: the folders open in Tern and those opened before,
//! each with its worktrees, to see what each holds (uncommitted changes,
//! commits no remote has, a merged branch, its size) and to clean up:
//! remove a folder from the list (its files stay), delete worktrees. As
//! Orca's "Clean up workspaces": what would be lost is said before, and a
//! branch goes only when merged.
//!
//! Drawn by the `settings.workspaces` and `settings.ws.row` templates.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::*;
use tern_fs::{root_worktree, worktree};

use crate::template::{self, Framed, on_event};
use crate::{main_window, window_state};

/// Past this many files and folders a size stops counting (and shows "+").
const SIZE_CAP: usize = 200_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Open,
    Worktrees,
    Merged,
}

/// What an entry is.
#[derive(Clone)]
enum Kind {
    /// A folder: one of the list (`listed`), or the repository or root a
    /// listed worktree is of. `git`: a checkout; `root`: a folder holding
    /// several repositories.
    Folder { listed: bool, git: bool, root: bool },
    /// A linked worktree of the repository whose main checkout is `main`.
    Worktree { main: PathBuf, wt: worktree::Worktree },
    /// A root worktree, across a root's repositories.
    RootWorktree(root_worktree::RootWorktree),
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    kind: Kind,
    /// Listed under a folder (a worktree).
    sub: bool,
    name: String,
    branch: Option<String>,
    /// Open in Tern, with what runs in it.
    open: bool,
    jobs: Vec<String>,
    /// Uncommitted changes (and, for a root worktree, its own files).
    changes: usize,
    /// Commits no remote has.
    unpushed: usize,
    /// Its branch was worked on and is merged into its repository's.
    merged: bool,
    last_used: Option<SystemTime>,
    /// Bytes, and whether counting stopped at [`SIZE_CAP`].
    size: Option<(u64, bool)>,
}

impl Entry {
    fn new(path: PathBuf, kind: Kind, sub: bool) -> Self {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        Entry {
            path,
            kind,
            sub,
            name,
            branch: None,
            open: false,
            jobs: vec![],
            changes: 0,
            unpushed: 0,
            merged: false,
            last_used: None,
            size: None,
        }
    }

    fn is_worktree(&self) -> bool {
        !matches!(self.kind, Kind::Folder { .. })
    }

    /// What can be done to it from the page: a worktree deleted, a listed
    /// folder taken off the list.
    fn actionable(&self) -> bool {
        match self.kind {
            Kind::Folder { listed, .. } => listed,
            _ => true,
        }
    }

    /// Safe to delete without asking about anything: merged, nothing
    /// uncommitted or unpushed, nothing running.
    fn cleanable(&self) -> bool {
        self.is_worktree() && self.merged && self.changes == 0 && self.unpushed == 0 && self.jobs.is_empty()
    }

    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self.name.to_lowercase().contains(query)
            || self.path.to_string_lossy().to_lowercase().contains(query)
            || self.branch.as_ref().is_some_and(|b| b.to_lowercase().contains(query))
    }
}

fn real(p: &Path) -> PathBuf {
    dunce::canonicalize(p).unwrap_or_else(|_| p.to_owned())
}

/// The folder a listed folder shows under: a worktree's repository (or
/// root), else itself.
fn head_of(f: &Path) -> PathBuf {
    if let Some((main, _)) = worktree::linked(f) {
        return real(&main);
    }
    if let Some(rw) = root_worktree::of(f) {
        return real(&rw.root);
    }
    f.to_owned()
}

/// Every entry, a folder then its worktrees: the folders of `listed`
/// (open ones first, then recent), grouped by repository or root. Runs git:
/// off the UI thread.
fn scan(listed: &[PathBuf], open: &[(PathBuf, Vec<String>)]) -> Vec<Entry> {
    let mut heads: Vec<PathBuf> = vec![];
    for f in listed {
        let head = head_of(f);
        if !heads.contains(&head) {
            heads.push(head);
        }
    }
    let mut out = vec![];
    for head in heads {
        let git = worktree::git_dirs(&head).is_some();
        let root = !git && root_worktree::is_root(&head);
        let mut e = Entry::new(head.clone(), Kind::Folder { listed: listed.contains(&head), git, root }, false);
        if git {
            e.branch = worktree::branch_of(&head);
            e.changes = worktree::changes(&head).map_or(0, |c| c.len());
            e.unpushed = worktree::unpushed(&head);
        }
        e.last_used = worktree::last_used(&head);
        out.push(e);
        if git {
            for w in worktree::list(&head).unwrap_or_default().into_iter().filter(|w| !w.main && !w.prunable) {
                let mut e = Entry::new(real(&w.path), Kind::Worktree { main: head.clone(), wt: w.clone() }, true);
                e.branch = w.branch.clone();
                e.changes = worktree::changes(&w.path).map_or(0, |c| c.len());
                e.unpushed = worktree::unpushed(&w.path);
                e.merged = w.branch.as_ref().is_some_and(|b| worktree::worked_on(&head, b) && worktree::merged(&head, b));
                e.last_used = worktree::last_used(&w.path);
                out.push(e);
            }
        } else if root {
            for rw in root_worktree::list(&head) {
                let mut e = Entry::new(real(&rw.path), Kind::RootWorktree(rw.clone()), true);
                e.branch = rw.branch().map(str::to_owned);
                e.changes = crate::worktrees::root_changes(&rw).map_or(0, |c| c.len());
                e.unpushed = rw.repos.iter().map(|(rel, _)| worktree::unpushed(&rw.path.join(rel))).sum();
                let repo_merged = |(rel, b): &(PathBuf, Option<String>)| {
                    let repo = rw.root.join(rel);
                    b.as_ref().is_some_and(|b| worktree::merged(&repo, b))
                };
                let worked = |(rel, b): &(PathBuf, Option<String>)| b.as_ref().is_some_and(|b| worktree::worked_on(&rw.root.join(rel), b));
                e.merged = rw.repos.iter().all(repo_merged) && rw.repos.iter().any(worked);
                e.last_used = rw.repos.iter().filter_map(|(rel, _)| worktree::last_used(&rw.path.join(rel))).max();
                out.push(e);
            }
        }
    }
    for e in &mut out {
        if let Some((_, jobs)) = open.iter().find(|(p, _)| *p == e.path) {
            e.open = true;
            e.jobs = jobs.clone();
        }
    }
    out
}

/// The bytes of the files below `dir` (links not followed), and whether
/// counting stopped at `cap` entries.
fn dir_size(dir: &Path, cap: usize) -> (u64, bool) {
    let (mut total, mut seen) = (0u64, 0usize);
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > cap {
                return (total, true);
            }
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                todo.push(e.path());
            } else if t.is_file() {
                total += e.metadata().map_or(0, |m| m.len());
            }
        }
    }
    (total, false)
}

fn show_size((bytes, capped): (u64, bool)) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    let n = if u == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[u]) };
    if capped { format!("{n}+") } else { n }
}

/// How long ago `then` was, shortly ("now", "5m ago", "3h ago", "2d ago").
fn ago(then: SystemTime) -> String {
    let s = SystemTime::now().duration_since(then).map_or(0, |d| d.as_secs());
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

pub struct WorkspacesPage {
    entries: Vec<Entry>,
    /// Looked once at least.
    scanned: bool,
    scanning: bool,
    /// Which scan the sizes being counted are of.
    scan_id: u64,
    query: Entity<InputState>,
    filter: Filter,
    selected: HashSet<PathBuf>,
    /// Deleting or removing.
    busy: bool,
    /// What the last clean-up did.
    report: Option<String>,
    _query_sub: Subscription,
}

impl WorkspacesPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search folders and worktrees"));
        let sub = cx.subscribe(&query, |_, _, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                cx.notify();
            }
        });
        let mut page = WorkspacesPage {
            entries: vec![],
            scanned: false,
            scanning: false,
            scan_id: 0,
            query,
            filter: Filter::All,
            selected: HashSet::new(),
            busy: false,
            report: None,
            _query_sub: sub,
        };
        page.rescan(cx);
        page
    }

    /// Look again at every folder and worktree, then count their sizes.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.scan_id += 1;
        let id = self.scan_id;
        let open = main_window::open_roots(cx);
        let mut listed: Vec<PathBuf> = open.iter().map(|(p, _)| p.clone()).collect();
        for f in window_state::recent_folders() {
            let f = real(&f);
            if !listed.contains(&f) {
                listed.push(f);
            }
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let entries = cx.background_spawn(async move { scan(&listed, &open) }).await;
            let paths: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
            let Ok(()) = this.update(cx, |v, cx| {
                v.entries = entries;
                v.scanning = false;
                v.scanned = true;
                v.selected.retain(|p| v.entries.iter().any(|e| &e.path == p && e.actionable()));
                cx.notify();
            }) else {
                return;
            };
            for path in paths {
                let at = path.clone();
                let size = cx.background_spawn(async move { dir_size(&at, SIZE_CAP) }).await;
                let still = this.update(cx, |v, cx| {
                    if v.scan_id != id {
                        return false;
                    }
                    if let Some(e) = v.entries.iter_mut().find(|e| e.path == path) {
                        e.size = Some(size);
                        cx.notify();
                    }
                    true
                });
                if !matches!(still, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// The entries shown (their places in `entries`): those the search and
    /// the filter keep, each worktree under its folder.
    fn visible(&self, cx: &App) -> Vec<usize> {
        let query = self.query.read(cx).value().trim().to_lowercase();
        let keep = |e: &Entry| {
            e.matches(&query)
                && match self.filter {
                    Filter::All => true,
                    Filter::Open => e.open,
                    Filter::Worktrees => e.is_worktree(),
                    Filter::Merged => e.merged,
                }
        };
        let mut out = vec![];
        let mut i = 0;
        while i < self.entries.len() {
            let end = (i + 1..self.entries.len()).find(|&j| !self.entries[j].sub).unwrap_or(self.entries.len());
            let kids: Vec<usize> = (i + 1..end).filter(|&j| keep(&self.entries[j])).collect();
            if keep(&self.entries[i]) || !kids.is_empty() {
                out.push(i);
                out.extend(kids);
            }
            i = end;
        }
        out
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(e) = self.entries.get(ix).filter(|e| e.actionable()) else { return };
        if !self.selected.remove(&e.path) {
            self.selected.insert(e.path.clone());
        }
        cx.notify();
    }

    /// Select the worktrees safe to delete, and ask to delete them.
    fn clean_merged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.entries.iter().filter(|e| e.cleanable()).map(|e| e.path.clone()).collect();
        if paths.is_empty() {
            self.report = Some("No worktree is merged with nothing uncommitted, unpushed or running.".into());
            cx.notify();
            return;
        }
        self.selected = paths.iter().cloned().collect();
        self.apply(paths, window, cx);
    }

    /// Ask, then delete the worktrees and take the folders off the list of
    /// `paths`: their workspaces close first (what runs there ends).
    fn apply(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let picked: Vec<Entry> = self.entries.iter().filter(|e| e.actionable() && paths.contains(&e.path)).cloned().collect();
        if picked.is_empty() {
            return;
        }
        let worktrees = picked.iter().filter(|e| e.is_worktree()).count();
        let folders = picked.len() - worktrees;
        let title = match (worktrees, folders) {
            (0, n) => format!("Remove {} from the list?", plural(n, "folder", "folders")),
            (n, 0) => format!("Delete {}?", plural(n, "worktree", "worktrees")),
            (w, f) => format!("Delete {} and remove {} from the list?", plural(w, "worktree", "worktrees"), plural(f, "folder", "folders")),
        };
        let mut detail: Vec<String> = picked
            .iter()
            .map(|e| {
                let mut notes = vec![];
                if e.changes > 0 {
                    notes.push(format!("{} lost", plural(e.changes, "uncommitted change", "uncommitted changes")));
                }
                if e.unpushed > 0 {
                    notes.push(format!("{} kept on its branch", plural(e.unpushed, "unpushed commit", "unpushed commits")));
                }
                if !e.jobs.is_empty() {
                    notes.push(format!("ends {}", e.jobs.join(", ")));
                }
                let what = if e.is_worktree() { "delete" } else { "remove from list" };
                let notes = if notes.is_empty() { String::new() } else { format!(": {}", notes.join("; ")) };
                format!("• {} ({what}){notes}", e.name)
            })
            .collect();
        detail.push(String::new());
        if worktrees > 0 {
            detail.push("A worktree's folder is deleted; its branch too when merged, else it is kept.".into());
        }
        if folders > 0 {
            detail.push("A folder taken off the list stays on disk.".into());
        }
        let dirty = picked.iter().any(|e| e.is_worktree() && e.changes > 0);
        let yes = if dirty {
            "Force Delete"
        } else if worktrees == 0 {
            "Remove"
        } else {
            "Delete"
        };
        let answer = window.prompt(PromptLevel::Warning, &title, Some(&detail.join("\n")), &[yes, "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let Ok(()) = this.update(cx, |v, cx| {
                v.busy = true;
                v.report = None;
                cx.notify();
            }) else {
                return;
            };
            // Their workspaces close, in every window, outside this page's update.
            cx.update(|cx| {
                for e in &picked {
                    if let Err(err) = main_window::close_folder(&e.path, true, cx) {
                        log::warn!("workspaces: can't close {}: {err}", e.path.display());
                    }
                    window_state::forget_recent(&e.path);
                }
            });
            let gone = picked.clone();
            let results: Vec<Result<String, String>> = cx
                .background_spawn(async move {
                    gone.iter()
                        .filter_map(|e| {
                            let force = e.changes > 0;
                            let done = match &e.kind {
                                Kind::Folder { .. } => return None,
                                Kind::Worktree { main, wt } => crate::worktrees::remove(main, wt, force),
                                Kind::RootWorktree(rw) => crate::worktrees::remove_root(rw, force),
                            };
                            Some(done.map_err(|err| format!("{}: {err}", e.name)))
                        })
                        .collect()
                })
                .await;
            cx.update(main_window::refresh_worktrees);
            let deleted = results.iter().filter(|r| r.is_ok()).count();
            let failed: Vec<String> = results.into_iter().filter_map(Result::err).collect();
            let mut report = vec![];
            if deleted > 0 {
                report.push(format!("Deleted {}.", plural(deleted, "worktree", "worktrees")));
            }
            if folders > 0 {
                report.push(format!("Removed {} from the list.", plural(folders, "folder", "folders")));
            }
            if !failed.is_empty() {
                report.push(format!("Could not delete: {}", failed.join("; ")));
            }
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.report = Some(report.join(" "));
                v.selected.clear();
                v.rescan(cx);
            });
        })
        .detach();
    }

    fn row(&self, ix: usize, first: bool) -> template::Scope {
        let e = &self.entries[ix];
        let (several, not_git) = match e.kind {
            Kind::Folder { git, root, .. } => (root, !git && !root),
            Kind::RootWorktree(_) => (true, false),
            Kind::Worktree { .. } => (false, false),
        };
        let mut detail = vec![crate::dirs::tilde(&e.path)];
        detail.extend(e.branch.clone());
        detail.extend(e.last_used.map(ago));
        detail.extend(e.size.map(show_size));
        let (remove_icon, remove_tip) = if e.is_worktree() { ("trash", "Delete Worktree…") } else { ("minus", "Remove from List…") };
        template::Scope::new(format!("ws-{}", e.path.display()))
            .var("name", e.name.clone())
            .var("icon", if e.is_worktree() { "git-branch" } else { "folder" })
            .var("sub", e.sub)
            .var("first", first)
            .var("selectable", e.actionable())
            .var("on", self.selected.contains(&e.path))
            .var("open", e.open)
            .var("running", !e.jobs.is_empty())
            .var("changes", if e.changes > 0 { format!("{} uncommitted", e.changes) } else { String::new() })
            .var("unpushed", if e.unpushed > 0 { format!("{} unpushed", e.unpushed) } else { String::new() })
            .var("merged", e.merged)
            .var("several", several)
            .var("not_git", not_git)
            .var("detail", detail.join(" · "))
            .var("reveal", if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Show in File Manager" })
            .var("removable", e.actionable() && !self.busy)
            .var("remove_icon", remove_icon)
            .var("remove_tip", remove_tip)
            .at(ix)
    }
}

impl Render for WorkspacesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.visible(cx);
        let rows: Vec<template::Scope> = shown.iter().enumerate().map(|(k, &ix)| self.row(ix, k == 0)).collect();
        let picked: Vec<&Entry> = self.entries.iter().filter(|e| self.selected.contains(&e.path)).collect();
        let worktrees = picked.iter().filter(|e| e.is_worktree()).count();
        let apply_label = match (worktrees, picked.len() - worktrees) {
            (0, _) => "Remove from List…".to_owned(),
            (_, 0) => "Delete…".to_owned(),
            _ => "Delete & Remove…".to_owned(),
        };
        let empty = if !self.scanned {
            "Looking at your folders…"
        } else if self.entries.is_empty() {
            "No folders"
        } else {
            "Nothing matches."
        };
        let scope = template::Scope::new("settings.workspaces")
            .slot("field", Input::new(&self.query).small().cleanable(true))
            .var("f_all", self.filter == Filter::All)
            .var("f_open", self.filter == Filter::Open)
            .var("f_worktrees", self.filter == Filter::Worktrees)
            .var("f_merged", self.filter == Filter::Merged)
            .var("scanning", self.scanning)
            .var("busy", self.busy)
            .var("can_clean", self.entries.iter().any(Entry::cleanable))
            .var("report", self.report.clone().unwrap_or_default())
            .var("has_rows", !rows.is_empty())
            .var("empty", empty)
            .var("selected", !picked.is_empty())
            .var("selected_count", format!("{} selected", picked.len()))
            .var("apply_label", apply_label)
            .numbered("rows", rows);
        let me = cx.entity().downgrade();
        let paths: Vec<PathBuf> = self.entries.iter().map(|e| e.path.clone()).collect();
        let path_at = move |ix: Option<usize>| ix.and_then(|i| paths.get(i)).cloned();
        template::render(
            "settings.workspaces",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("ws_check", Framed::Box(d)) => {
                    let Some(i) = ix else { return d.into_any_element() };
                    d.id(("ws-check", i))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| v.toggle(i, cx)))
                        .into_any_element()
                },
                (f @ ("filter_all" | "filter_open" | "filter_worktrees" | "filter_merged"), Framed::Button(b)) => {
                    let to = match f {
                        "filter_open" => Filter::Open,
                        "filter_worktrees" => Filter::Worktrees,
                        "filter_merged" => Filter::Merged,
                        _ => Filter::All,
                    };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| {
                        v.filter = to;
                        cx.notify();
                    }))
                    .into_any_element()
                },
                ("refresh", Framed::Button(b)) => b.on_click(on_event(&me, |v, _: &ClickEvent, _, cx| v.rescan(cx))).into_any_element(),
                ("clean_merged", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |v, _: &ClickEvent, w, cx| v.clean_merged(w, cx))).into_any_element()
                },
                ("clear", Framed::Button(b)) => b
                    .on_click(on_event(&me, |v, _: &ClickEvent, _, cx| {
                        v.selected.clear();
                        cx.notify();
                    }))
                    .into_any_element(),
                ("apply", Framed::Button(b)) => b
                    .on_click(on_event(&me, |v, _: &ClickEvent, w, cx| {
                        let paths: Vec<PathBuf> = v.selected.iter().cloned().collect();
                        v.apply(paths, w, cx);
                    }))
                    .into_any_element(),
                ("ws_open", Framed::Button(b)) => {
                    let Some(p) = path_at(ix) else { return b.into_any_element() };
                    b.on_click(move |_, _, cx| main_window::open_folder(p.clone(), cx)).into_any_element()
                },
                ("ws_reveal", Framed::Button(b)) => {
                    let Some(p) = path_at(ix) else { return b.into_any_element() };
                    b.on_click(move |_, _, cx| cx.reveal_path(&p)).into_any_element()
                },
                ("ws_remove", Framed::Button(b)) => {
                    let Some(p) = path_at(ix) else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, w, cx| v.apply(vec![p.clone()], w, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{dir_size, show_size};

    #[test]
    fn sizes_read_shortly() {
        assert_eq!(show_size((512, false)), "512 B");
        assert_eq!(show_size((1536, false)), "1.5 KB");
        assert_eq!(show_size((3 * 1024 * 1024 * 1024, true)), "3.0 GB+");
    }

    #[test]
    fn sizes_count_files_and_stop_at_the_cap() {
        let dir = std::env::temp_dir().join(format!("tern-ws-size-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("x"), [0u8; 10]).unwrap();
        std::fs::write(dir.join("a/y"), [0u8; 5]).unwrap();
        assert_eq!(dir_size(&dir, 100), (15, false));
        assert!(dir_size(&dir, 1).1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
