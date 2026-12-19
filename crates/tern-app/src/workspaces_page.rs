//! Settings ▸ Workspaces: the folders open in Tern and those opened before,
//! each with its worktrees, to see what each holds (uncommitted changes,
//! commits no remote has, a merged branch, its size) and to clean up:
//! remove a folder from the list (its files stay), delete worktrees. As
//! Orca's "Review workspaces": one tag per row for what matters most to a
//! clean-up, presets with their counts, select all, what would be lost said
//! before (grouped), a branch going only when merged, and a failed delete
//! kept on its row with "Delete Anyway".
//!
//! Drawn by the `settings.workspaces` and `settings.ws.row` templates.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::*;
use tern_fs::{root_worktree, worktree};

use crate::template::{self, Framed, on_event};
use crate::{main_window, window_state};

/// Past this many files and folders a size stops counting (and shows "+").
pub(crate) const SIZE_CAP: usize = 200_000;

/// Unused this long, a folder or worktree is idle (Orca's 30 days).
const IDLE: Duration = Duration::from_secs(30 * 24 * 3600);

/// At most this many items of a kind are named in the confirm prompt.
const PROMPT_ITEMS: usize = 8;

/// Which entries show, as Orca's preset chips (each with its count).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Preset {
    All,
    Worktrees,
    Open,
    Merged,
    Idle,
    Changed,
    Clean,
}

const PRESETS: [(Preset, &str); 7] = [
    (Preset::All, "All"),
    (Preset::Worktrees, "Worktrees"),
    (Preset::Open, "Open"),
    (Preset::Merged, "Merged"),
    (Preset::Idle, "Idle 30d+"),
    (Preset::Changed, "Has changes"),
    (Preset::Clean, "No changes"),
];

/// The order of the folders, and of the worktrees under each.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Newest,
    Oldest,
    Largest,
    Name,
}

const SORTS: [(Sort, &str); 4] =
    [(Sort::Newest, "Newest first"), (Sort::Oldest, "Oldest first"), (Sort::Largest, "Largest first"), (Sort::Name, "Name")];

/// What an entry is.
#[derive(Clone)]
pub(crate) enum Kind {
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
pub(crate) struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
    /// Listed under a folder (a worktree).
    pub sub: bool,
    pub name: String,
    pub branch: Option<String>,
    /// Open in Tern, with what runs in it.
    pub open: bool,
    pub jobs: Vec<String>,
    /// Uncommitted changes (and, for a root worktree, its own files).
    pub changes: usize,
    /// Commits no remote has (a worktree: none of its other branches has).
    pub unpushed: usize,
    /// Its branch was worked on and is merged into its repository's.
    pub merged: bool,
    pub last_used: Option<SystemTime>,
    /// Bytes, and whether counting stopped at [`SIZE_CAP`].
    pub size: Option<(u64, bool)>,
}

impl Entry {
    pub(crate) fn new(path: PathBuf, kind: Kind, sub: bool) -> Self {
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

    pub fn is_worktree(&self) -> bool {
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

    /// Safe to delete without asking about anything: merged (its commits
    /// are in its repository's, pushed or not), nothing uncommitted, nothing
    /// running.
    fn cleanable(&self) -> bool {
        self.is_worktree() && self.merged && self.changes == 0 && self.jobs.is_empty()
    }

    fn git(&self) -> bool {
        match self.kind {
            Kind::Folder { git, .. } => git,
            _ => true,
        }
    }

    fn idle(&self) -> bool {
        self.last_used.and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|d| d >= IDLE)
    }

    /// Holds what deleting would lose or leave: uncommitted changes, commits
    /// no remote has.
    fn changed(&self) -> bool {
        self.changes > 0 || (self.unpushed > 0 && !self.merged)
    }

    fn keeps(&self, preset: Preset) -> bool {
        match preset {
            Preset::All => true,
            Preset::Worktrees => self.is_worktree(),
            Preset::Open => self.open,
            Preset::Merged => self.merged,
            Preset::Idle => self.idle(),
            Preset::Changed => self.changed(),
            Preset::Clean => self.git() && !self.changed(),
        }
    }

    /// The one word that matters most for a clean-up, as Orca's tag: what
    /// would end or be lost first, then merged, idle, what the folder is.
    /// `warn`/`ok` color it.
    fn tag(&self) -> (String, bool, bool) {
        if !self.jobs.is_empty() {
            ("Running".into(), true, false)
        } else if self.changes > 0 {
            (format!("{} uncommitted", self.changes), true, false)
        } else if self.merged {
            ("Merged".into(), false, true)
        } else if self.unpushed > 0 {
            (format!("{} unpushed", self.unpushed), true, false)
        } else if self.idle() {
            ("Idle".into(), false, false)
        } else {
            match self.kind {
                Kind::Folder { root: true, .. } | Kind::RootWorktree(_) => ("Several repos".into(), false, false),
                Kind::Folder { git: false, .. } => ("Not git".into(), false, false),
                _ => (String::new(), false, false),
            }
        }
    }

    /// What sorting compares: newest/oldest by last use, largest by size.
    fn key(&self, sort: Sort) -> (u64, String) {
        let secs = |t: Option<SystemTime>| t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        match sort {
            Sort::Newest => (u64::MAX - secs(self.last_used), String::new()),
            Sort::Oldest => (if self.last_used.is_some() { secs(self.last_used) } else { u64::MAX }, String::new()),
            Sort::Largest => (u64::MAX - self.size.map_or(0, |s| s.0), String::new()),
            Sort::Name => (0, self.name.to_lowercase()),
        }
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
pub(crate) fn head_of(f: &Path) -> PathBuf {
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
pub(crate) fn scan(listed: &[PathBuf], open: &[(PathBuf, Vec<String>)]) -> Vec<Entry> {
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
            e.unpushed = worktree::unpushed(&head, false);
        }
        e.last_used = worktree::last_used(&head);
        out.push(e);
        if git {
            for w in worktree::list(&head).unwrap_or_default().into_iter().filter(|w| !w.main && !w.prunable) {
                let mut e = Entry::new(real(&w.path), Kind::Worktree { main: head.clone(), wt: w.clone() }, true);
                e.branch = w.branch.clone();
                e.changes = worktree::changes(&w.path).map_or(0, |c| c.len());
                e.unpushed = worktree::unpushed(&w.path, true);
                e.merged = w.branch.as_ref().is_some_and(|b| worktree::worked_on(&head, b) && worktree::merged(&head, b));
                e.last_used = worktree::last_used(&w.path);
                out.push(e);
            }
        } else if root {
            for rw in root_worktree::list(&head) {
                let mut e = Entry::new(real(&rw.path), Kind::RootWorktree(rw.clone()), true);
                e.branch = rw.branch().map(str::to_owned);
                e.changes = crate::worktrees::root_changes(&rw).map_or(0, |c| c.len());
                e.unpushed = rw.repos.iter().map(|(rel, _)| worktree::unpushed(&rw.path.join(rel), true)).sum();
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

/// The folders the page lists: those open in Tern (with what runs in each)
/// first, then those opened before.
pub(crate) fn listed(cx: &mut App) -> (Vec<PathBuf>, Vec<(PathBuf, Vec<String>)>) {
    let open = main_window::open_roots(cx);
    let mut listed: Vec<PathBuf> = open.iter().map(|(p, _)| p.clone()).collect();
    for f in window_state::recent_folders() {
        let f = real(&f);
        if !listed.contains(&f) {
            listed.push(f);
        }
    }
    (listed, open)
}

/// The bytes of the files below `dir` (links not followed), and whether
/// counting stopped at `cap` entries.
pub(crate) fn dir_size(dir: &Path, cap: usize) -> (u64, bool) {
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

pub(crate) fn show_size((bytes, capped): (u64, bool)) -> String {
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

/// How long ago `then` was, shortly, as Orca's ("Just now", "5m ago",
/// "30h ago" under two days, "3d ago").
pub(crate) fn ago(then: SystemTime) -> String {
    let s = SystemTime::now().duration_since(then).map_or(0, |d| d.as_secs());
    match s {
        0..60 => "Just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..172_800 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// When the page last looked, as Orca's freshness line.
fn scanned(at: Instant) -> String {
    match at.elapsed().as_secs() {
        0..10 => "Scanned just now".into(),
        s @ 10..60 => format!("Scanned {s}s ago"),
        s @ 60..3600 => format!("Scanned {}m ago", s / 60),
        s => format!("Scanned {}h ago", s / 3600),
    }
}

/// A list for the confirm prompt: its heading, then at most
/// [`PROMPT_ITEMS`] lines and how many more.
fn prompt_list(out: &mut Vec<String>, heading: &str, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push(String::new());
    }
    out.push(format!("{heading} ({})", lines.len()));
    let more = lines.len().saturating_sub(PROMPT_ITEMS);
    out.extend(lines.into_iter().take(PROMPT_ITEMS).map(|l| format!("• {l}")));
    if more > 0 {
        out.push(format!("  and {more} more"));
    }
}

/// An entry shown, and whether it is there for itself (the search and the
/// preset keep it) or only as the folder its kept worktrees are under.
#[derive(Clone, Copy)]
struct Shown {
    ix: usize,
    kept: bool,
}

/// Show this project's page (Settings ▸ Workspaces ▸ it).
pub struct OpenProject(pub PathBuf);

impl EventEmitter<OpenProject> for WorkspacesPage {}

pub struct WorkspacesPage {
    entries: Vec<Entry>,
    /// Looked once at least, and when last.
    scanned_at: Option<Instant>,
    scanning: bool,
    /// Which scan the sizes being counted are of.
    scan_id: u64,
    query: Entity<InputState>,
    preset: Preset,
    sort: Sort,
    selected: HashSet<PathBuf>,
    /// Deleting or removing; `going`: the entries it is at.
    busy: bool,
    going: HashSet<PathBuf>,
    /// Why a worktree could not be deleted, kept on its row until it is or
    /// the page is left.
    failed: HashMap<PathBuf, String>,
    /// What the last clean-up did, and whether something failed.
    report: Option<(String, bool)>,
    _query_sub: Subscription,
    _ticker: Task<()>,
}

impl WorkspacesPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search by name, branch or folder"));
        let sub = cx.subscribe(&query, |_, _, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                cx.notify();
            }
        });
        // "Scanned 2m ago" keeps true.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(20)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let mut page = WorkspacesPage {
            entries: vec![],
            scanned_at: None,
            scanning: false,
            scan_id: 0,
            query,
            preset: Preset::All,
            sort: Sort::Newest,
            selected: HashSet::new(),
            busy: false,
            going: HashSet::new(),
            failed: HashMap::new(),
            report: None,
            _query_sub: sub,
            _ticker: ticker,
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
        let (listed, open) = listed(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let entries = cx.background_spawn(async move { scan(&listed, &open) }).await;
            let paths: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
            let Ok(()) = this.update(cx, |v, cx| {
                // Sizes stay until counted again: the order by size holds.
                let old: HashMap<PathBuf, (u64, bool)> = v.entries.iter().filter_map(|e| Some((e.path.clone(), e.size?))).collect();
                v.entries = entries;
                for e in &mut v.entries {
                    e.size = old.get(&e.path).copied();
                }
                v.scanning = false;
                v.scanned_at = Some(Instant::now());
                v.selected.retain(|p| v.entries.iter().any(|e| &e.path == p && e.actionable()));
                v.failed.retain(|p, _| v.entries.iter().any(|e| &e.path == p));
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

    /// The groups the search keeps: each folder (its place in `entries`)
    /// with its worktrees.
    fn groups(&self) -> Vec<(usize, Vec<usize>)> {
        let mut out = vec![];
        let mut i = 0;
        while i < self.entries.len() {
            let end = (i + 1..self.entries.len()).find(|&j| !self.entries[j].sub).unwrap_or(self.entries.len());
            out.push((i, (i + 1..end).collect()));
            i = end;
        }
        out
    }

    fn query(&self, cx: &App) -> String {
        self.query.read(cx).value().trim().to_lowercase()
    }

    /// How many entries each preset keeps, with the search: what its chip
    /// says, so a chip's count is the rows it shows.
    fn counts(&self, cx: &App) -> Vec<usize> {
        let query = self.query(cx);
        PRESETS.iter().map(|(p, _)| self.entries.iter().filter(|e| e.matches(&query) && e.keeps(*p)).count()).collect()
    }

    /// The entries shown, in order: each folder the search and the preset
    /// keep, or that has worktrees they keep, then those worktrees; folders
    /// and worktrees each in `sort`'s order (a folder by its group's first).
    fn visible(&self, cx: &App) -> Vec<Shown> {
        let query = self.query(cx);
        let keep = |e: &Entry| e.matches(&query) && e.keeps(self.preset);
        let mut groups: Vec<(Shown, Vec<usize>)> = self
            .groups()
            .into_iter()
            .filter_map(|(head, kids)| {
                let mut kids: Vec<usize> = kids.into_iter().filter(|&j| keep(&self.entries[j])).collect();
                let kept = keep(&self.entries[head]);
                if !kept && kids.is_empty() {
                    return None;
                }
                kids.sort_by_key(|&j| self.entries[j].key(self.sort));
                Some((Shown { ix: head, kept }, kids))
            })
            .collect();
        let group_key = |(head, kids): &(Shown, Vec<usize>)| {
            let own = head.kept.then(|| self.entries[head.ix].key(self.sort));
            match self.sort {
                // A folder by its own name; the rest by its best member.
                Sort::Name => self.entries[head.ix].key(self.sort),
                _ => own.into_iter().chain(kids.first().map(|&j| self.entries[j].key(self.sort))).min().unwrap_or_default(),
            }
        };
        groups.sort_by_cached_key(group_key);
        groups
            .into_iter()
            .flat_map(|(head, kids)| std::iter::once(head).chain(kids.into_iter().map(|ix| Shown { ix, kept: true })))
            .collect()
    }

    /// What select all ticks: the rows shown for themselves that can be
    /// acted on, without what runs or a folder open now (ticked one by
    /// one, as Orca's bulk exclusions).
    fn bulk(&self, shown: &[Shown]) -> Vec<PathBuf> {
        shown
            .iter()
            .filter(|s| s.kept)
            .map(|s| &self.entries[s.ix])
            .filter(|e| e.actionable() && e.jobs.is_empty() && (e.is_worktree() || !e.open))
            .map(|e| e.path.clone())
            .collect()
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(e) = self.entries.get(ix).filter(|e| e.actionable()) else { return };
        if !self.selected.remove(&e.path) {
            self.selected.insert(e.path.clone());
        }
        cx.notify();
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let bulk = self.bulk(&self.visible(cx));
        if !bulk.is_empty() && bulk.iter().all(|p| self.selected.contains(p)) {
            for p in &bulk {
                self.selected.remove(p);
            }
        } else {
            self.selected.extend(bulk);
        }
        cx.notify();
    }

    /// Select the worktrees safe to delete, and ask to delete them.
    fn clean_merged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.entries.iter().filter(|e| e.cleanable()).map(|e| e.path.clone()).collect();
        if paths.is_empty() {
            self.report = Some(("No worktree is merged with nothing uncommitted, unpushed or running.".into(), false));
            cx.notify();
            return;
        }
        self.selected = paths.iter().cloned().collect();
        self.apply(paths, false, window, cx);
    }

    /// Ask, then delete the worktrees and take the folders off the list of
    /// `paths`: their workspaces close first (what runs there ends). A
    /// worktree with uncommitted changes is deleted by force, as every one
    /// with `force` (after a delete that failed).
    fn apply(&mut self, paths: Vec<PathBuf>, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let picked: Vec<Entry> = self.entries.iter().filter(|e| e.actionable() && paths.contains(&e.path)).cloned().collect();
        if picked.is_empty() {
            return;
        }
        let worktrees = picked.iter().filter(|e| e.is_worktree()).count();
        let folders = picked.len() - worktrees;
        let title = if force {
            format!("Delete {} anyway?", if worktrees == 1 { picked[0].name.clone() } else { plural(worktrees, "worktree", "worktrees") })
        } else {
            match (worktrees, folders) {
                (1, 0) => format!("Delete {}?", picked[0].name),
                (0, 1) => format!("Remove {} from the list?", picked[0].name),
                (0, n) => format!("Remove {} from the list?", plural(n, "folder", "folders")),
                (n, 0) => format!("Delete {}?", plural(n, "worktree", "worktrees")),
                (w, f) => {
                    format!("Delete {} and remove {} from the list?", plural(w, "worktree", "worktrees"), plural(f, "folder", "folders"))
                },
            }
        };
        // Grouped as Orca's confirm: what loses local files first.
        let mut detail = vec![];
        let lose: Vec<String> = picked
            .iter()
            .filter(|e| e.is_worktree() && (e.changes > 0 || force))
            .map(|e| match e.changes {
                0 => e.name.clone(),
                n => format!("{}: {}", e.name, plural(n, "uncommitted change", "uncommitted changes")),
            })
            .collect();
        prompt_list(&mut detail, "Local files will be lost", lose);
        let plain: Vec<String> = picked
            .iter()
            .filter(|e| e.is_worktree() && e.changes == 0 && !force)
            .map(|e| match e.unpushed {
                _ if e.merged => e.name.clone(),
                0 => e.name.clone(),
                n => format!("{}: {} kept on its branch", e.name, plural(n, "unpushed commit", "unpushed commits")),
            })
            .collect();
        prompt_list(&mut detail, "Nothing local", plain);
        let listed: Vec<String> = picked.iter().filter(|e| !e.is_worktree()).map(|e| e.name.clone()).collect();
        prompt_list(&mut detail, "Taken off the list, files stay", listed);
        let ends: Vec<String> =
            picked.iter().filter(|e| !e.jobs.is_empty()).map(|e| format!("{}: {}", e.name, e.jobs.join(", "))).collect();
        prompt_list(&mut detail, "Will stop", ends);
        if worktrees > 0 {
            detail.push(String::new());
            detail.push("Merged branches are deleted with their worktree. Unmerged branches are kept.".into());
        }
        let yes = if force || picked.iter().any(|e| e.is_worktree() && e.changes > 0) {
            "Delete Permanently"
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
                v.going = picked.iter().map(|e| e.path.clone()).collect();
                for e in &picked {
                    v.failed.remove(&e.path);
                }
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
            let results: Vec<(PathBuf, Result<(), String>)> = cx
                .background_spawn(async move {
                    gone.iter()
                        .filter_map(|e| {
                            let force = force || e.changes > 0;
                            let done = match &e.kind {
                                Kind::Folder { .. } => return None,
                                Kind::Worktree { main, wt } => crate::worktrees::remove(main, wt, force),
                                Kind::RootWorktree(rw) => crate::worktrees::remove_root(rw, force),
                            };
                            Some((e.path.clone(), done.map(|_| ()).map_err(|err| err.to_string())))
                        })
                        .collect()
                })
                .await;
            cx.update(main_window::refresh_worktrees);
            let deleted = results.iter().filter(|(_, r)| r.is_ok()).count();
            let failed: Vec<(PathBuf, String)> = results.into_iter().filter_map(|(p, r)| r.err().map(|e| (p, e))).collect();
            let mut report = vec![];
            if deleted > 0 {
                report.push(format!("Deleted {}.", plural(deleted, "worktree", "worktrees")));
            }
            if folders > 0 {
                report.push(format!("Removed {} from the list.", plural(folders, "folder", "folders")));
            }
            if !failed.is_empty() {
                report.push(format!("{} couldn't be deleted.", plural(failed.len(), "worktree", "worktrees")));
            }
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.going.clear();
                v.report = Some((report.join(" "), !failed.is_empty()));
                v.selected.clear();
                v.failed.extend(failed);
                v.rescan(cx);
            });
        })
        .detach();
    }

    fn row(&self, shown: Shown, first: bool) -> template::Scope {
        let e = &self.entries[shown.ix];
        let going = self.going.contains(&e.path);
        let (tag, warn, ok) = if going { ("Deleting…".into(), false, false) } else { e.tag() };
        // Under its name: branch, then where it is (a worktree from its
        // folder), then what runs there.
        let mut detail = vec![];
        detail.extend(e.branch.clone());
        let parent = self.entries[..shown.ix].iter().rev().find(|p| !p.sub).filter(|_| e.sub);
        let place = parent
            .and_then(|p| e.path.strip_prefix(&p.path).ok())
            .map_or_else(|| crate::dirs::tilde(&e.path), |rel| rel.display().to_string());
        detail.push(place);
        if !e.jobs.is_empty() {
            detail.push(format!("runs {}", e.jobs.join(", ")));
        }
        let project = !e.sub;
        let (remove_icon, remove_tip) = if e.is_worktree() { ("trash", "Delete Worktree…") } else { ("minus", "Remove from List…") };
        template::Scope::new(format!("ws-{}", e.path.display()))
            .var("name", e.name.clone())
            .var("icon", if e.is_worktree() { "git-branch" } else { "folder" })
            .var("sub", e.sub)
            .var("first", first)
            .var("selectable", e.actionable())
            .var("on", self.selected.contains(&e.path))
            .var("going", going)
            .var("open", e.open)
            .var("tag", tag)
            .var("warn", warn)
            .var("ok", ok)
            .var("detail", detail.join(" · "))
            .var("size", e.size.map_or_else(|| "…".into(), show_size))
            .var("time", e.last_used.map_or_else(|| "—".into(), ago))
            .var("error", self.failed.get(&e.path).cloned().unwrap_or_default())
            .var("reveal", if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Show in File Manager" })
            .var("removable", e.actionable() && !self.busy)
            .var("project", project)
            .var("remove_icon", remove_icon)
            .var("remove_tip", remove_tip)
            .at(shown.ix)
    }

    /// The line over the list: how many show, or what is selected (what
    /// deleting it frees, how many lose changes).
    fn head_text(&self, shown: &[Shown]) -> String {
        let picked: Vec<&Entry> = self.entries.iter().filter(|e| self.selected.contains(&e.path)).collect();
        if picked.is_empty() {
            return format!("{} shown", shown.iter().filter(|s| s.kept).count());
        }
        let mut parts = vec![format!("{} selected", picked.len())];
        let worktrees: Vec<&&Entry> = picked.iter().filter(|e| e.is_worktree()).collect();
        if !worktrees.is_empty() {
            let bytes: u64 = worktrees.iter().filter_map(|e| e.size).map(|s| s.0).sum();
            let more = worktrees.iter().any(|e| e.size.is_none_or(|s| s.1));
            parts.push(format!("frees {}", show_size((bytes, more))));
        }
        let dirty = worktrees.iter().filter(|e| e.changes > 0).count();
        if dirty > 0 {
            parts.push(format!("{dirty} with uncommitted changes"));
        }
        parts.join(" · ")
    }
}

impl Render for WorkspacesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.visible(cx);
        let rows: Vec<template::Scope> = shown.iter().enumerate().map(|(k, &s)| self.row(s, k == 0)).collect();
        let picked: Vec<&Entry> = self.entries.iter().filter(|e| self.selected.contains(&e.path)).collect();
        let worktrees = picked.iter().filter(|e| e.is_worktree()).count();
        let n = picked.len();
        let apply_label = match (worktrees, n - worktrees) {
            (0, _) => format!("Remove {n}…"),
            (_, 0) => format!("Delete {n}…"),
            _ => format!("Delete & Remove {n}…"),
        };
        let bulk = self.bulk(&shown);
        let ticked = bulk.iter().filter(|p| self.selected.contains(*p)).count();
        let all = !bulk.is_empty() && ticked == bulk.len();
        let some = !all && !picked.is_empty();
        let empty = if self.scanned_at.is_none() {
            "Looking at your folders…"
        } else if self.entries.is_empty() {
            "No folders yet. The folders you open in Tern show here."
        } else {
            "No folders or worktrees match these filters."
        };
        let counts = self.counts(cx);
        let presets = PRESETS
            .iter()
            .zip(&counts)
            .map(|((p, label), c)| template::Scope::default().var("label", format!("{label}  {c}")).var("on", *p == self.preset))
            .collect();
        let sort_label = SORTS.iter().find(|s| s.0 == self.sort).map_or("", |s| s.1);
        let (report, failed) = self.report.clone().unwrap_or_default();
        let scope = template::Scope::new("settings.workspaces")
            .slot("field", Input::new(&self.query).small().cleanable(true))
            .list("presets", presets)
            .var("sort_label", sort_label)
            .var("total", if self.entries.is_empty() { String::new() } else { self.entries.len().to_string() })
            .var("scanned_ago", self.scanned_at.map(scanned).unwrap_or_default())
            .var("scanning", self.scanning)
            .var("busy", self.busy)
            .var("can_clean", self.entries.iter().any(Entry::cleanable))
            .var("report", report)
            .var("failed", failed)
            .var("has_rows", !rows.is_empty())
            .var("empty", empty)
            .var("can_pick", !bulk.is_empty() || !picked.is_empty())
            .var("all", all)
            .var("some", some)
            .var("picked", !picked.is_empty())
            .var("head_text", self.head_text(&shown))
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
                ("ws_all", Framed::Box(d)) => {
                    d.id("ws-all").cursor_pointer().on_click(on_event(&me, |v, _: &ClickEvent, _, cx| v.toggle_all(cx))).into_any_element()
                },
                ("preset", Framed::Button(b)) => {
                    let Some(&(to, _)) = ix.and_then(|i| PRESETS.get(i)) else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| {
                        v.preset = to;
                        cx.notify();
                    }))
                    .into_any_element()
                },
                ("sort", Framed::Button(b)) => {
                    let (me, now) = (me.clone(), self.sort);
                    b.dropdown_menu(move |menu, window, cx| {
                        let entries = SORTS.iter().map(|(s, l)| template::Scope::default().var("label", *l).var("on", *s == now)).collect();
                        let me = me.clone();
                        let items: template::MenuItems = Rc::new(move |name, entry| {
                            let (k, me) = (entry.filter(|_| name == "pick")?, me.clone());
                            Some(Rc::new(move |_, _, cx| {
                                let _ = me.update(cx, |v, cx| {
                                    v.sort = SORTS[k].0;
                                    cx.notify();
                                });
                            }))
                        });
                        template::menu(
                            "menu.settings_choice",
                            template::Scope::new("ws-sort").list("choices", entries),
                            menu,
                            items,
                            window,
                            cx,
                        )
                    })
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
                        v.apply(paths, false, w, cx);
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
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, w, cx| v.apply(vec![p.clone()], false, w, cx))).into_any_element()
                },
                ("ws_project", Framed::Button(b)) => {
                    let Some(p) = path_at(ix) else { return b.into_any_element() };
                    b.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(OpenProject(p.clone())))).into_any_element()
                },
                ("ws_force", Framed::Button(b)) => {
                    let Some(p) = path_at(ix) else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, w, cx| v.apply(vec![p.clone()], true, w, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{dir_size, prompt_list, show_size};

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

    #[test]
    fn prompt_lists_name_eight_then_count_the_rest() {
        let mut out = vec![];
        prompt_list(&mut out, "Nothing local", vec![]);
        assert!(out.is_empty());
        prompt_list(&mut out, "Nothing local", (0..10).map(|i| format!("w{i}")).collect());
        assert_eq!(out[0], "Nothing local (10)");
        assert_eq!(out.len(), 1 + 8 + 1);
        assert_eq!(out.last().unwrap(), "  and 2 more");
        prompt_list(&mut out, "Will stop", vec!["a: claude".into()]);
        assert_eq!(&out[10..], ["", "Will stop (1)", "• a: claude"]);
    }
}
