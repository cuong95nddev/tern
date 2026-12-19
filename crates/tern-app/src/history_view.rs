//! Session History panel (Orca's "Agent Session History"): the conversations
//! Claude and Codex saved. It opens on those of the folder (or worktree) the
//! active tab works in; Back shows every folder that has some, each opening
//! its own. A search there looks in all of them. A session goes on in a chat
//! or a terminal tab of its own folder's workspace.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tern_agent::AgentId;
use tern_chat::history::{self, Scan, Session, Source, Who};

use crate::template::{self, Framed, on_event};
use crate::{accounts, agents, style};

/// A list is read again when it is drawn this long after it was read.
const STALE: Duration = Duration::from_secs(30);

/// What a view menu item does to the panel.
type ViewChange = dyn Fn(&mut HistoryView, &mut Context<HistoryView>);

/// What a session menu item does.
type RowAction = dyn Fn(&mut Window, &mut App);

/// The agents whose sessions the panel lists.
pub const AGENTS: [&str; 2] = [tern_agent::CLAUDE, tern_agent::CODEX];

#[derive(Debug, Clone)]
pub enum HistoryEvent {
    /// Go on with a session: in a chat tab, else in a terminal tab.
    Resume { session: Box<Session>, chat: bool },
    /// Show a session's file.
    OpenLog(PathBuf),
    /// The header's close button: hide the panel.
    Hide,
}

/// How rows are grouped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// By the project a session's folder is in (a worktree's is its repository's).
    Project,
    Agent,
    None,
}

/// What rows are in order of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Updated,
    Created,
}

/// A row of the list.
#[derive(Debug, Clone, PartialEq)]
enum Row {
    /// A folder with sessions (the outer list): a click opens it.
    Folder {
        key: PathBuf,
        label: String,
        count: usize,
        newest: SystemTime,
        /// A worktree, listed under its repository.
        worktree: bool,
        /// The folder the active tab works in.
        current: bool,
    },
    Group {
        key: String,
        label: String,
        tip: String,
        count: usize,
        open: bool,
    },
    /// The session at this index of the scan.
    Session(usize),
    /// "Show more sessions".
    More,
}

pub struct HistoryView {
    /// The folder (or worktree) the workspace's active tab works in; none in
    /// the floating workspace.
    current: Option<PathBuf>,
    /// The folder listed; none: the outer list of every folder.
    folder: Option<PathBuf>,
    /// Each session's folder ([`folder_key`]), by its index in `scan`.
    keys: Vec<PathBuf>,
    hidden_agents: BTreeSet<String>,
    group: Group,
    sort: Sort,
    depth: usize,
    scan: Scan,
    /// When it was last read; none before the first read.
    read_at: Option<Instant>,
    reading: bool,
    query: Entity<InputState>,
    /// The groups folded shut, by key.
    folded: HashSet<String>,
    /// The session shown open, by its file.
    selected: Option<PathBuf>,
    /// The session last right-clicked, for the context menu.
    menu_ix: Option<usize>,
    rows: Vec<Row>,
    list: ListState,
    focus: FocusHandle,
    _read: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<HistoryEvent> for HistoryView {}

impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Where the agents keep their sessions: every Claude account shares the
/// default one's `projects` (see `accounts::prepare`), Codex has one home.
fn sources() -> Vec<Source> {
    let mut out = Vec::new();
    if let Some(dir) = accounts::default_dir() {
        out.push(Source { agent: tern_agent::CLAUDE.into(), config: dir });
    }
    out.push(Source { agent: tern_agent::CODEX.into(), config: tern_chat::codex::rollout::codex_home() });
    out
}

/// The folder a session started in `cwd` is listed under: the Tern worktree
/// it is in (`REPO/.worktrees/NAME`), else the repository (a folder with
/// `.git`, below the home folder), else `cwd` itself.
pub fn folder_key(cwd: &Path) -> PathBuf {
    let parts: Vec<_> = cwd.components().collect();
    if let Some(ix) = parts.iter().position(|c| c.as_os_str() == ".worktrees")
        && ix + 1 < parts.len()
    {
        return parts[..ix + 2].iter().collect();
    }
    let home = std::env::home_dir();
    cwd.ancestors()
        .take_while(|a| home.as_deref() != Some(*a) && a.parent().is_some())
        .find(|a| a.join(".git").exists())
        .unwrap_or(cwd)
        .to_owned()
}

/// Whether a session started in `cwd` belongs to folder `f`: in it or below
/// it, but not in one of its worktrees (those are listed apart).
fn in_folder(cwd: &Path, f: &Path) -> bool {
    let in_worktree = f.components().any(|c| c.as_os_str() == ".worktrees");
    cwd.starts_with(f) && (in_worktree || !cwd.starts_with(f.join(".worktrees")))
}

/// The folder a session's project is: a Tern worktree's
/// (`REPO/.worktrees/NAME/...`) is its repository's.
pub fn project_of(cwd: &Path) -> PathBuf {
    let parts: Vec<_> = cwd.components().collect();
    match parts.iter().position(|c| c.as_os_str() == ".worktrees") {
        Some(ix) if ix > 0 => parts[..ix].iter().collect(),
        _ => cwd.to_owned(),
    }
}

/// A folder as a row says it: its last two names.
pub fn short_folder(p: &Path) -> String {
    let names: Vec<_> = p.components().rev().take(2).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    names.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// Whether `s` holds every word of `query` (lowercased), in its title, prompt,
/// preview, folder, branch, model, agent or id.
fn matches(s: &Session, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let cwd = s.cwd.as_deref().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
    let text = [
        s.title.as_str(),
        s.first_prompt.as_deref().unwrap_or_default(),
        s.last.as_ref().map(|l| l.1.as_str()).unwrap_or_default(),
        &cwd,
        s.branch.as_deref().unwrap_or_default(),
        s.model.as_deref().unwrap_or_default(),
        &s.agent,
        &s.id,
    ]
    .join("\n")
    .to_lowercase();
    words.iter().all(|w| text.contains(w.as_str()))
}

/// What the list shows.
struct View<'a> {
    /// The folder listed; none: every folder.
    folder: Option<&'a Path>,
    current: Option<&'a Path>,
    hidden: &'a BTreeSet<String>,
    query: &'a str,
    group: Group,
    sort: Sort,
    folded: &'a HashSet<String>,
}

/// The rows `sessions` (with their folders `keys`) show as. In a folder,
/// and in every folder when searching: the sessions of the shown agents
/// matching the search, in `sort` order, under group headers (folded groups
/// show none). Else the folders, newest first, each worktree under its
/// repository.
fn rows_of(sessions: &[Session], keys: &[PathBuf], view: &View, more: bool) -> Vec<Row> {
    let View { folder, current, hidden, query, sort, folded, .. } = *view;
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let shown_agent = |i: usize| !hidden.contains(&sessions[i].agent);
    if folder.is_none() && words.is_empty() {
        let mut rows = folder_rows(sessions, keys, current, &shown_agent);
        if more {
            rows.push(Row::More);
        }
        return rows;
    }
    let here = |i: usize| folder.is_none_or(|f| sessions[i].cwd.as_deref().is_some_and(|c| in_folder(c, f)));
    // In a folder, grouping by project makes one group.
    let group = if folder.is_some() && view.group == Group::Project { Group::None } else { view.group };
    let mut shown: Vec<usize> = (0..sessions.len()).filter(|&i| shown_agent(i) && here(i) && matches(&sessions[i], &words)).collect();
    let created = |s: &Session| s.created.unwrap_or(0);
    match sort {
        Sort::Updated => shown.sort_by(|&a, &b| sessions[b].updated.cmp(&sessions[a].updated)),
        Sort::Created => shown.sort_by_key(|&i| std::cmp::Reverse(created(&sessions[i]))),
    }
    let mut rows = Vec::new();
    if group == Group::None {
        rows.extend(shown.into_iter().map(Row::Session));
    } else {
        // Groups in the order of their first (newest) session.
        let key_of = |s: &Session| match group {
            Group::Agent => (s.agent.clone(), agents::agent_short_name(&AgentId::new(&s.agent)), s.agent.clone()),
            _ => match s.cwd.as_deref().map(project_of) {
                Some(p) => (p.to_string_lossy().into_owned(), short_folder(&p), p.display().to_string()),
                None => (String::new(), "No folder".into(), String::new()),
            },
        };
        let mut groups: Vec<((String, String, String), Vec<usize>)> = Vec::new();
        for i in shown {
            let key = key_of(&sessions[i]);
            match groups.iter_mut().find(|g| g.0.0 == key.0) {
                Some(g) => g.1.push(i),
                None => groups.push((key, vec![i])),
            }
        }
        for ((key, label, tip), members) in groups {
            let open = !folded.contains(&key);
            rows.push(Row::Group { key, label, tip, count: members.len(), open });
            if open {
                rows.extend(members.into_iter().map(Row::Session));
            }
        }
    }
    if more {
        rows.push(Row::More);
    }
    rows
}

/// The outer list: a row per folder with sessions of the shown agents,
/// newest first, each worktree right under its repository's row.
fn folder_rows(sessions: &[Session], keys: &[PathBuf], current: Option<&Path>, shown: &dyn Fn(usize) -> bool) -> Vec<Row> {
    let mut folders: Vec<(PathBuf, usize, SystemTime)> = Vec::new();
    for (i, key) in keys.iter().enumerate().filter(|(i, _)| shown(*i)) {
        let updated = sessions[i].updated;
        match folders.iter_mut().find(|f| f.0 == *key) {
            Some(f) => {
                f.1 += 1;
                f.2 = f.2.max(updated);
            },
            None => folders.push((key.clone(), 1, updated)),
        }
    }
    folders.sort_by_key(|f| std::cmp::Reverse(f.2));
    // A worktree's repository, when it has a row of its own.
    let parent_of = |k: &Path| {
        let p = project_of(k);
        (p != k && folders.iter().any(|f| f.0 == p)).then_some(p)
    };
    let row = |(key, count, newest): &(PathBuf, usize, SystemTime), worktree: bool| {
        let label = match worktree {
            true => key.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            false if key.as_os_str().is_empty() => "No folder".to_owned(),
            false => short_folder(key),
        };
        let current = current == Some(key.as_path());
        Row::Folder { key: key.clone(), label, count: *count, newest: *newest, worktree, current }
    };
    let mut rows = Vec::new();
    for f in folders.iter().filter(|f| parent_of(&f.0).is_none()) {
        rows.push(row(f, false));
        rows.extend(folders.iter().filter(|w| parent_of(&w.0).as_deref() == Some(f.0.as_path())).map(|w| row(w, true)));
    }
    rows
}

/// A worktree as the crumb says it: its repository's name, then its own.
fn worktree_label(w: &Path) -> String {
    let name = w.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let repo = project_of(w);
    let repo = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{repo} › {name}")
}

/// "now", "5m ago", "3h ago", "2d ago".
fn ago(t: SystemTime, now: SystemTime) -> String {
    let label = agents::ago_label(now.duration_since(t).unwrap_or_default());
    if label == "now" { label } else { format!("{label} ago") }
}

impl HistoryView {
    /// `current`: the folder its workspace's active tab works in (see
    /// [`Self::set_current`]).
    pub fn new(current: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions"));
        let sub = cx.subscribe_in(&query, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                this.rebuild(cx);
            }
        });
        // "3m ago" goes stale, and so does the list: drawing it again reads
        // it again when it is old (only a shown panel is drawn).
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(60)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            folder: current.clone(),
            current,
            keys: Vec::new(),
            hidden_agents: BTreeSet::new(),
            group: Group::Project,
            sort: Sort::Updated,
            depth: history::DEPTH,
            scan: Scan::default(),
            read_at: None,
            reading: false,
            query,
            folded: HashSet::new(),
            selected: None,
            menu_ix: None,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            focus: cx.focus_handle(),
            _read: None,
            _tasks: vec![tick],
            _subs: vec![sub],
        }
    }

    /// Read the sessions again, in the background.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let (depth, scope) = (self.depth, self.folder.clone());
        self.reading = true;
        cx.notify();
        self._read = Some(cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move {
                let scan = history::scan(&sources(), depth, scope.as_deref());
                let keys = scan.sessions.iter().map(|s| s.cwd.as_deref().map(folder_key).unwrap_or_default()).collect();
                (scan, keys)
            });
            let (scan, keys) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.scan = scan;
                this.keys = keys;
                this.reading = false;
                this.read_at = Some(Instant::now());
                this.rebuild(cx);
            });
        }));
    }

    /// The workspace's active tab works in `current` now (a worktree, the
    /// folder; none in the floating workspace): the list shows its sessions.
    pub fn set_current(&mut self, current: Option<PathBuf>, cx: &mut Context<Self>) {
        if current != self.current {
            self.current = current.clone();
            self.open(current, cx);
        }
    }

    /// List folder `folder`'s sessions (none: every folder).
    fn open(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        if folder == self.folder {
            return;
        }
        self.folder = folder;
        self.depth = history::DEPTH;
        self.selected = None;
        // Its rows are another list's: none until it is read.
        self.scan = Scan::default();
        self.keys.clear();
        self.read_at = None;
        self.rebuild(cx);
        self.refresh(cx);
    }

    /// Work the rows out again (the sessions, the search or the view changed).
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().to_string();
        let view = View {
            folder: self.folder.as_deref(),
            current: self.current.as_deref(),
            hidden: &self.hidden_agents,
            query: &query,
            group: self.group,
            sort: self.sort,
            folded: &self.folded,
        };
        let rows = rows_of(&self.scan.sessions, &self.keys, &view, self.scan.more);
        if rows != self.rows {
            self.rows = rows;
            self.list.reset(self.rows.len());
        }
        cx.notify();
    }

    fn session(&self, ix: usize) -> Option<&Session> {
        self.scan.sessions.get(ix)
    }

    fn click_row(&mut self, row: usize, count: usize, cx: &mut Context<Self>) {
        match self.rows.get(row).cloned() {
            Some(Row::Folder { key, .. }) => self.open(Some(key), cx),
            Some(Row::Group { key, .. }) => {
                if !self.folded.remove(&key) {
                    self.folded.insert(key);
                }
                self.rebuild(cx);
            },
            Some(Row::Session(ix)) => {
                let Some(s) = self.session(ix).cloned() else { return };
                if count >= 2 {
                    return cx.emit(HistoryEvent::Resume { session: Box::new(s), chat: true });
                }
                self.selected = if self.selected.as_deref() == Some(s.path.as_path()) { None } else { Some(s.path) };
                // Its height changes.
                self.list.splice(row..row + 1, 1);
                cx.notify();
            },
            Some(Row::More) => {
                self.depth += history::DEPTH;
                self.refresh(cx);
            },
            None => {},
        }
    }

    fn resume(&mut self, ix: usize, chat: bool, cx: &mut Context<Self>) {
        if let Some(s) = self.session(ix).cloned() {
            cx.emit(HistoryEvent::Resume { session: Box::new(s), chat });
        }
    }

    /// Ask, then move session `ix`'s file to the Trash.
    fn confirm_delete(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session(ix).cloned() else { return };
        let name = agents::agent_short_name(&AgentId::new(&s.agent));
        let detail = format!("“{}” moves to the Trash, and {name} can no longer resume it.", s.title);
        let answer = window.prompt(PromptLevel::Warning, "Delete this session?", Some(&detail), &["Delete", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |this, cx| this.delete(&s, cx));
        })
        .detach();
    }

    /// Move session `s`'s files to the Trash, and read the list again.
    fn delete(&mut self, s: &Session, cx: &mut Context<Self>) {
        for f in s.files() {
            if let Err(e) = tern_fs::ops::trash(&f) {
                log::warn!("deleting session {}: {e}", f.display());
            }
        }
        self.refresh(cx);
    }

    /// The control socket's `history-*` commands (debug builds): `state`
    /// lists the sessions read (reading them first if never read), `resume IX chat|term` and `delete IX` (no
    /// question asked) do what the row's menu does.
    pub fn control(&mut self, cmd: &str, cx: &mut Context<Self>) -> String {
        let mut words = cmd.split_whitespace();
        let (verb, ix) = (words.next().unwrap_or(""), words.next().and_then(|w| w.parse::<usize>().ok()));
        match (verb, ix) {
            ("state", _) => {
                // A hidden panel isn't drawn, so it hasn't read them.
                if !self.reading && self.read_at.is_none() {
                    self.refresh(cx);
                }
                let rows: Vec<String> =
                    self.scan.sessions.iter().enumerate().map(|(i, s)| format!("{i}:{}:{}:{}", s.agent, s.id, s.title)).collect();
                format!("folder={:?} reading={} sessions={rows:?}", self.folder, self.reading)
            },
            ("resume", Some(ix)) if self.session(ix).is_some() => {
                self.resume(ix, words.next() != Some("term"), cx);
                "ok".into()
            },
            ("delete", Some(ix)) => match self.session(ix).cloned() {
                Some(s) => {
                    self.delete(&s, cx);
                    "ok".into()
                },
                None => "error: no such session".into(),
            },
            _ => "error: history-state, history-resume IX chat|term, or history-delete IX".into(),
        }
    }

    /// What a row of session `s` shows.
    fn session_scope(&self, s: &Session, now: SystemTime, cx: &App) -> template::Scope {
        let id = AgentId::new(&s.agent);
        let name = agents::agent_short_name(&id);
        let (who, preview) = match &s.last {
            Some((Who::User, t)) => ("You".to_owned(), t.clone()),
            Some((Who::Agent, t)) => (name.clone(), t.clone()),
            None => (String::new(), String::new()),
        };
        // The folder says itself where rows aren't grouped by it, in place
        // of the model (the line has room for few things); the agent where
        // they aren't grouped by agent.
        let folder = match self.group {
            _ if self.folder.is_some() => String::new(),
            Group::Project => String::new(),
            _ => s.cwd.as_deref().map(short_folder).unwrap_or_default(),
        };
        let model = match folder.is_empty() {
            true => s.model.as_deref().map(|m| m.strip_prefix("claude-").unwrap_or(m)).unwrap_or_default(),
            false => "",
        };
        let selected = self.selected.as_deref() == Some(s.path.as_path());
        let msgs = s.messages.map(|n| format!("{n} msg{}", if n == 1 { "" } else { "s" })).unwrap_or_default();
        let agent = if self.group == Group::Agent { String::new() } else { name.clone() };
        let branch = s.branch.clone().unwrap_or_default();
        let meta = [agent.as_str(), &msgs, model, &folder, &branch].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
        template::Scope::new("history.row")
            .var("meta", meta)
            .var("title", s.title.as_str())
            .var("age", ago(s.updated, now))
            .var("who", who)
            .var("preview", preview)
            .var("agent", name)
            .var("msgs", msgs)
            // "opus-5-5": the agent says itself already.
            .var("model", model)
            .var("branch", s.branch.clone().unwrap_or_default())
            .var("folder", folder)
            .var("path", s.cwd.as_deref().map(|c| c.display().to_string()).unwrap_or_default())
            .var("first_prompt", s.first_prompt.clone().unwrap_or_default())
            .var("selected", selected)
            .slot("icon", agents::agent_icon_sized(&id, 12., cx.theme()))
    }

    fn render_row(&self, row: usize, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let Some(r) = self.rows.get(row) else { return div().into_any_element() };
        let scope = match r {
            Row::Folder { label, count, newest, worktree, current, .. } => template::Scope::new("history.folder")
                .var("label", label.as_str())
                .var("count", *count)
                .var("age", ago(*newest, SystemTime::now()))
                .var("worktree", *worktree)
                .var("current", *current)
                .var("indent", style::row_indent("history.folder", usize::from(*worktree), cx)),
            Row::Group { label, tip, count, open, .. } => template::Scope::new("history.group")
                .var("label", label.as_str())
                .var("tip", tip.as_str())
                .var("count", *count)
                .var("open", *open),
            Row::Session(ix) => match self.session(*ix) {
                Some(s) => self.session_scope(s, SystemTime::now(), cx),
                None => return div().into_any_element(),
            },
            Row::More => template::Scope::new("history.more").var("label", "Show more sessions"),
        };
        let name = match r {
            Row::Folder { .. } => "history.folder",
            Row::Group { .. } => "history.group",
            Row::Session(_) => "history.row",
            Row::More => "history.more",
        };
        let ix = match r {
            Row::Session(ix) => Some(*ix),
            _ => None,
        };
        template::render(
            name,
            scope,
            &mut |frame, _, f| match (frame, f) {
                ("row", Framed::Box(d)) => {
                    let d = d
                        .id(("history-row", row))
                        .on_click(on_event(me, move |this, ev: &ClickEvent, _, cx| this.click_row(row, ev.click_count(), cx)));
                    match ix {
                        Some(ix) => {
                            d.on_mouse_down(MouseButton::Right, on_event(me, move |this, _: &MouseDownEvent, _, _| this.menu_ix = Some(ix)))
                        },
                        None => d,
                    }
                    .into_any_element()
                },
                ("resume_chat", Framed::Button(b)) => match ix {
                    Some(ix) => b.on_click(on_event(me, move |this, _: &ClickEvent, _, cx| this.resume(ix, true, cx))).into_any_element(),
                    None => b.into_any_element(),
                },
                ("resume_term", Framed::Button(b)) => match ix {
                    Some(ix) => b.on_click(on_event(me, move |this, _: &ClickEvent, _, cx| this.resume(ix, false, cx))).into_any_element(),
                    None => b.into_any_element(),
                },
                ("open_log", Framed::Button(b)) => match ix {
                    Some(ix) => b
                        .on_click(on_event(me, move |this, _: &ClickEvent, _, cx| {
                            if let Some(p) = this.session(ix).map(|s| s.path.clone()) {
                                cx.emit(HistoryEvent::OpenLog(p));
                            }
                        }))
                        .into_any_element(),
                    None => b.into_any_element(),
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }

    /// The view menu: the agents shown, the grouping, the order.
    fn view_menu(me: WeakEntity<Self>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let Some(this) = me.upgrade() else { return menu };
        let (hidden, group, sort) = {
            let t = this.read(cx);
            (t.hidden_agents.clone(), t.group, t.sort)
        };
        let agent_rows = AGENTS
            .iter()
            .map(|a| template::Scope::default().var("label", agents::agent_short_name(&AgentId::new(a))).var("on", !hidden.contains(*a)))
            .collect();
        let scope = template::Scope::new("history-view")
            .list("agents", agent_rows)
            .var("by_project", group == Group::Project)
            .var("by_agent", group == Group::Agent)
            .var("by_none", group == Group::None)
            .var("by_updated", sort == Sort::Updated)
            .var("by_created", sort == Sort::Created);
        let items: template::MenuItems = Rc::new(move |name, entry| {
            let me = me.clone();
            let f: Box<ViewChange> = match name {
                "agent" => {
                    let agent = *AGENTS.get(entry?)?;
                    Box::new(move |this, cx| {
                        if !this.hidden_agents.remove(agent) {
                            this.hidden_agents.insert(agent.to_owned());
                        }
                        this.rebuild(cx);
                    })
                },
                "by_project" | "by_agent" | "by_none" => {
                    let g = match name {
                        "by_project" => Group::Project,
                        "by_agent" => Group::Agent,
                        _ => Group::None,
                    };
                    Box::new(move |this, cx| {
                        this.group = g;
                        this.rebuild(cx);
                    })
                },
                "by_updated" | "by_created" => {
                    let s = if name == "by_updated" { Sort::Updated } else { Sort::Created };
                    Box::new(move |this, cx| {
                        this.sort = s;
                        this.rebuild(cx);
                    })
                },
                _ => return None,
            };
            let f = Rc::new(f);
            Some(Rc::new(move |_, _, cx: &mut App| {
                let f = f.clone();
                let _ = me.update(cx, |this, cx| f(this, cx));
            }))
        });
        template::menu("menu.history_view", scope, menu, items, window, cx)
    }

    /// The menu of session `ix`'s row.
    fn session_menu(me: WeakEntity<Self>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let Some(this) = me.upgrade() else { return menu };
        let Some(ix) = this.read(cx).menu_ix else { return menu };
        let Some(s) = this.read(cx).session(ix).cloned() else { return menu };
        let resume_line = agents::resume_line(&s.agent, &AgentId::new(&s.agent), &s.id).unwrap_or_default();
        let scope =
            template::Scope::new("history-session").var("reveal", crate::platform::REVEAL).var("can_copy_command", !resume_line.is_empty());
        let items: template::MenuItems = Rc::new(move |name, _| {
            let (me, s, line) = (me.clone(), s.clone(), resume_line.clone());
            let f: Rc<RowAction> = match name {
                "resume_chat" | "resume_term" => {
                    let chat = name == "resume_chat";
                    Rc::new(move |_, cx| {
                        let _ = me.update(cx, |this, cx| this.resume(ix, chat, cx));
                    })
                },
                "open_log" => Rc::new(move |_, cx| {
                    let _ = me.update(cx, |_, cx| cx.emit(HistoryEvent::OpenLog(s.path.clone())));
                }),
                "reveal" => Rc::new(move |_, cx| cx.reveal_path(&s.path)),
                "open_folder" => Rc::new(move |_, cx| {
                    if let Some(c) = &s.cwd {
                        cx.open_with_system(c);
                    }
                }),
                "copy_id" => Rc::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(s.id.clone()))),
                "copy_path" => Rc::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(s.path.display().to_string()))),
                "copy_command" => Rc::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(line.clone()))),
                "delete" => Rc::new(move |window, cx| {
                    let _ = me.update(cx, |this, cx| this.confirm_delete(ix, window, cx));
                }),
                _ => return None,
            };
            Some(Rc::new(move |_, window: &mut Window, cx: &mut App| f(window, cx)))
        });
        template::menu("menu.history_session", scope, menu, items, window, cx)
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.reading && self.read_at.is_none_or(|t| t.elapsed() >= STALE) {
            self.refresh(cx);
        }
        let me = cx.entity().downgrade();
        // In a tab, whose name the title bar need not say, the search box
        // takes the title's place (as the explorer's does).
        let tabbed = crate::dock::is_tabbed("history", cx);
        let search_box = template::render_plain(
            "history.search",
            template::Scope::new("history.search").slot("search", Input::new(&self.query).appearance(false).small().cleanable(true)),
            cx,
        );
        let (header_search, row_search) = if tabbed { (Some(search_box), None) } else { (None, Some(search_box)) };
        let buttons = template::Scope::new("history.header.buttons")
            .slot_opt("search", header_search)
            .var("filtered", !self.hidden_agents.is_empty())
            .var("reading", self.reading);
        let header = crate::dock::panel_header(
            "history",
            "history.header",
            "Session History",
            Some(
                self.rows
                    .iter()
                    .map(|r| match r {
                        Row::Session(_) => 1,
                        Row::Folder { count, .. } => *count,
                        _ => 0,
                    })
                    .sum(),
            ),
            buttons,
            &mut |name, _, f| match (name, f) {
                ("view", Framed::Button(b)) => {
                    let me = me.clone();
                    b.dropdown_menu(move |menu, window, cx| Self::view_menu(me.clone(), menu, window, cx)).into_any_element()
                },
                ("refresh", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, _, cx| this.refresh(cx))).into_any_element()
                },
                ("hide", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |_, _: &ClickEvent, _, cx| cx.emit(HistoryEvent::Hide))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        let searching = !self.query.read(cx).value().trim().is_empty();
        let empty = self.rows.is_empty();
        let empty_text = if self.read_at.is_none() {
            "Reading sessions…"
        } else if self.folder.is_some() && !searching && self.hidden_agents.is_empty() {
            "No sessions in this folder yet"
        } else if searching || self.hidden_agents.len() < AGENTS.len() && !self.scan.sessions.is_empty() {
            "No sessions match"
        } else if self.hidden_agents.len() == AGENTS.len() {
            "No agents selected"
        } else {
            "No agent sessions found"
        };
        let list = (!empty).then(|| {
            let view = cx.entity();
            let me = me.clone();
            div()
                .id("history-list")
                .flex_1()
                .min_h_0()
                .child(list(self.list.clone(), move |ix, _, cx| view.read(cx).render_row(ix, &me, cx)).size_full())
                .map(|d| style::el("history.list", cx).apply(d))
                .context_menu({
                    let me = cx.entity().downgrade();
                    move |menu, window, cx| Self::session_menu(me.clone(), menu, window, cx)
                })
        });
        // Where the list is: a folder (Back goes out to all of them), or all.
        let crumb_scope = match &self.folder {
            Some(f) => template::Scope::new("history.crumb")
                .var("inside", true)
                .var("label", if f.components().any(|c| c.as_os_str() == ".worktrees") { worktree_label(f) } else { short_folder(f) })
                .var("worktree", f.components().any(|c| c.as_os_str() == ".worktrees"))
                .var("path", f.display().to_string()),
            None => template::Scope::new("history.crumb").var("inside", false).var("label", "All folders"),
        };
        let crumb = template::render(
            "history.crumb",
            crumb_scope,
            &mut |name, _, f| match (name, f) {
                ("back", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, _, cx| this.open(None, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        let scope = template::Scope::new("history")
            .var("tabbed", tabbed)
            .var("empty", empty)
            .var("empty_text", empty_text)
            .slot("header", header)
            .slot("crumb", crumb)
            .slot_opt("search", row_search)
            .slot_opt("list", list);
        let focus = &self.focus;
        template::render(
            "history",
            scope,
            &mut |name, _, f| match (name, f) {
                ("panel", Framed::Box(d)) => d.track_focus(focus).into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's `test` macro would hide the built-in one.
    use std::collections::{BTreeSet, HashSet};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use super::{Group, Row, Session, Sort, View, folder_key, in_folder, project_of, rows_of, short_folder};

    fn session(agent: &str, id: &str, cwd: &str, updated: u64, title: &str) -> Session {
        Session {
            agent: agent.into(),
            config: PathBuf::new(),
            id: id.into(),
            title: title.into(),
            named: false,
            cwd: Some(cwd.into()),
            branch: None,
            model: None,
            created: Some(updated),
            updated: SystemTime::UNIX_EPOCH + Duration::from_secs(updated),
            messages: Some(1),
            first_prompt: Some(title.into()),
            last: None,
            path: format!("/s/{id}").into(),
        }
    }

    fn sessions() -> Vec<Session> {
        vec![
            session("claude", "a", "/r/one", 1, "Old one"),
            session("codex", "b", "/r/two", 3, "Logo"),
            session("claude", "c", "/r/one/.worktrees/x", 2, "Fix the build"),
            session("claude", "d", "/r/one/.worktrees/x/src", 4, "Deeper"),
        ]
    }

    fn keys(s: &[Session]) -> Vec<PathBuf> {
        s.iter().map(|s| folder_key(s.cwd.as_deref().unwrap())).collect()
    }

    fn shape(s: &[Session], rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Folder { label, count, worktree, current, .. } => {
                    format!("{}{label}:{count}{}", if *worktree { "  " } else { "" }, if *current { "*" } else { "" })
                },
                Row::Group { label, count, .. } => format!("[{label}:{count}]"),
                Row::Session(i) => s[*i].id.clone(),
                Row::More => "more".into(),
            })
            .collect()
    }

    #[test]
    fn folders_and_worktrees() {
        assert_eq!(project_of(Path::new("/r/app/.worktrees/fix/src")), Path::new("/r/app"));
        assert_eq!(folder_key(Path::new("/r/app/.worktrees/fix/src")), Path::new("/r/app/.worktrees/fix"));
        assert_eq!(folder_key(Path::new("/nowhere/app")), Path::new("/nowhere/app"));
        assert_eq!(short_folder(Path::new("/Users/me/ws/tern")), "ws/tern");
        assert!(in_folder(Path::new("/r/one/src"), Path::new("/r/one")));
        // A worktree's sessions are its own, not its repository's.
        assert!(!in_folder(Path::new("/r/one/.worktrees/x"), Path::new("/r/one")));
        assert!(in_folder(Path::new("/r/one/.worktrees/x/src"), Path::new("/r/one/.worktrees/x")));
    }

    #[test]
    fn the_outer_list_is_folders_with_worktrees_under_them() {
        let s = sessions();
        let (none, folded) = (BTreeSet::new(), HashSet::new());
        let current = Path::new("/r/one/.worktrees/x");
        let view = View {
            folder: None,
            current: Some(current),
            hidden: &none,
            query: "",
            group: Group::Project,
            sort: Sort::Updated,
            folded: &folded,
        };
        let rows = rows_of(&s, &keys(&s), &view, true);
        assert_eq!(shape(&s, &rows), ["r/two:1", "r/one:1", "  x:2*", "more"]);
        // A search looks in every folder.
        let found = rows_of(&s, &keys(&s), &View { query: "fix BUILD", group: Group::None, ..view }, false);
        assert_eq!(shape(&s, &found), ["c"]);
    }

    #[test]
    fn a_folder_lists_its_own_sessions() {
        let s = sessions();
        let (none, folded) = (BTreeSet::new(), HashSet::new());
        let one = Path::new("/r/one");
        let view = View {
            folder: Some(one),
            current: None,
            hidden: &none,
            query: "",
            group: Group::Project,
            sort: Sort::Updated,
            folded: &folded,
        };
        assert_eq!(shape(&s, &rows_of(&s, &keys(&s), &view, false)), ["a"]);
        let wt = Path::new("/r/one/.worktrees/x");
        assert_eq!(shape(&s, &rows_of(&s, &keys(&s), &View { folder: Some(wt), ..view }, false)), ["d", "c"]);
        let by_agent = View { folder: Some(wt), group: Group::Agent, ..view };
        assert_eq!(shape(&s, &rows_of(&s, &keys(&s), &by_agent, false)), ["[Claude:2]", "d", "c"]);
        // A hidden agent's are left out.
        let codex_off = BTreeSet::from(["claude".to_owned()]);
        assert!(rows_of(&s, &keys(&s), &View { folder: Some(wt), hidden: &codex_off, ..view }, false).is_empty());
    }
}
