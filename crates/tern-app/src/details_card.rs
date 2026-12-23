//! The details card (⌘⇧B), as T3 Code's: where the shown tab works (its
//! worktree), each repository there with its branch, its changes and the next
//! git step, the services running there, the user's scripts
//! ([`crate::scripts`]), how full the shown agent's context window is and how
//! busy the machine is. Templates `details`, `details.row`, `details.meter`,
//! `details.menu`.
//!
//! It holds no more than it is told: the workspace gives it [`Facts`] as it
//! draws, and does what it asks ([`Act`]). A chat makes room for it
//! ([`room`]); over anything else it closes as a popover does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;
use tern_fs::git::RepoChanges;
use tern_fs::git_sync::{self, Step};

use crate::agents::ContextUse;
use crate::git_row::{self, GitRow};
use crate::resources_view::{self, ResourcesView};
use crate::scripts::{self, Script};
use crate::services_view::{ServiceRow, ServicesView};
use crate::system::{self, SystemStore};
use crate::template::{self, Framed, on_event};
use crate::usage_view::{ContextAsk, ContextCard, ContextShown};
use crate::{dirs, style};

/// This many repositories show before "Show N more".
const SHOWN: usize = 3;
/// A menu has a search box from this many lines on.
const SEARCHED: usize = 6;
/// What the chat's text keeps from the card, but for its lane's own padding
/// (T3 Code's 32px, of which the lane has 24).
const CLEARANCE: f32 = 8.;
/// A chat narrower than this beside the card is not pushed: the card lies over it.
const NARROW: f32 = 400.;

/// A repository under the card's folder, as the Changes panel last read it.
#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    pub root: PathBuf,
    /// The branch line of `git status -b`.
    pub head: String,
    pub files: usize,
    pub added: u64,
    pub removed: u64,
}

impl Repo {
    pub fn of(r: &RepoChanges) -> Self {
        Self {
            root: r.root.clone(),
            head: r.branch.clone().unwrap_or_default(),
            files: r.files.len() + r.left_out,
            added: r.added,
            removed: r.removed,
        }
    }

    /// Its branch; None when detached, or not read yet.
    fn branch(&self) -> Option<&str> {
        let head = self.head.strip_prefix("No commits yet on ").unwrap_or(&self.head);
        let name = head.split("...").next()?.split(' ').next()?;
        (!name.is_empty() && !head.starts_with("HEAD (")).then_some(name)
    }

    /// Its commits to push, as far as that line tells.
    fn ahead(&self) -> usize {
        let told = self.head.rsplit_once('[').map(|(_, t)| t.trim_end_matches(']')).unwrap_or_default();
        told.split(", ").find_map(|t| t.strip_prefix("ahead ")).and_then(|n| n.parse().ok()).unwrap_or(0)
    }
}

/// What the card tells of.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Facts {
    /// The worktree, or the project's folder.
    pub dir: PathBuf,
    pub repos: Vec<Repo>,
    /// The context window of the agent the pane shows: how full it is, the
    /// limit it keeps, its handoff.
    pub context: Option<ContextShown>,
}

/// A line of numbers with a bar, as T3 Code's: Context, CPU, Memory, Disk.
#[derive(Debug, Clone, PartialEq)]
struct Meter {
    label: &'static str,
    /// Percent of the bar filled; None: no bar.
    used: Option<f32>,
    value: String,
    /// From this percent its bar and value warn, and from `critical` alarm.
    warning: f32,
    critical: f32,
    tip: String,
    /// A mark on the bar, in percent: where the context hands off.
    mark: Option<f32>,
}

impl Meter {
    fn scope(&self, at: usize) -> template::Scope {
        let used = f64::from(self.used.unwrap_or(0.).clamp(0., 100.));
        let level = self.used.unwrap_or(0.);
        template::Scope::default()
            .at(at)
            .var("label", self.label)
            .var("value", self.value.clone())
            .var("bar", self.used.is_some())
            .var("used", used)
            .var("rest", 100. - used)
            .var("warning", self.used.is_some() && (self.warning..self.critical).contains(&level))
            .var("critical", self.used.is_some() && level >= self.critical)
            .var("mark", self.mark.is_some())
            .var("mark_before", f64::from(self.mark.unwrap_or(0.).clamp(0., 100.)))
            .var("mark_after", 100. - f64::from(self.mark.unwrap_or(0.).clamp(0., 100.)))
    }
}

/// Tokens in few figures: `950`, `4.2k`, `254k`, `1.2M`.
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        10_000..1_000_000 => format!("{}k", (n as f64 / 1e3).round()),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

/// The context window's line: tokens used of the window, and where it
/// hands off when it keeps a limit.
fn context_meter(c: ContextUse, handoff_at: Option<u8>) -> Meter {
    let used = (f64::from(c.percent.clamp(0., 100.)) / 100. * c.size as f64).round() as u64;
    let percent = c.percent.round();
    let mut tip = format!("Context: {percent}% used\n{} of {} tokens", group(used), group(c.size));
    if let Some(at) = handoff_at {
        tip.push_str(&format!("\nHands off at {at}%"));
    }
    Meter {
        label: "Context",
        used: Some(c.percent),
        value: format!("{} / {}", tokens(used), tokens(c.size)),
        warning: 80.,
        critical: 90.,
        tip,
        mark: handoff_at.map(f32::from),
    }
}

/// `254000` as `254,000`.
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `used / total` in bytes, the unit said once when both share it:
/// `19.5 / 24.0 GB`, `957 GB / 1.86 TB` (the card is narrower than T3 Code's).
fn of_bytes(used: u64, total: u64) -> String {
    let (used, total) = (system::bytes(used), system::bytes(total));
    match (used.rsplit_once(' '), total.rsplit_once(' ')) {
        (Some((n, a)), Some((_, b))) if a == b => format!("{n} / {total}"),
        _ => format!("{used} / {total}"),
    }
}

/// The machine's lines: CPU, memory, disk, once read.
fn load_meters(s: &SystemStore) -> Vec<Meter> {
    let mut out = Vec::new();
    if let Some(cpu) = s.cpu.back().copied() {
        let cores = std::thread::available_parallelism().map_or(0, usize::from);
        let tip = if cores > 0 { format!("{cores} CPUs") } else { String::new() };
        out.push(Meter { label: "CPU", used: Some(cpu), value: format!("{}%", cpu.round()), warning: 80., critical: 95., tip, mark: None });
    }
    if let Some(mem) = s.mem.filter(|_| s.mem_total > 0) {
        out.push(Meter {
            label: "Memory",
            used: Some(mem),
            value: of_bytes(s.mem_used, s.mem_total),
            warning: 90.,
            critical: 95.,
            tip: format!("{} available", system::bytes(s.mem_total.saturating_sub(s.mem_used))),
            mark: None,
        });
    }
    if let Some((used, total)) = s.disk {
        let percent = (used as f64 / total as f64 * 100.) as f32;
        out.push(Meter {
            label: "Disk",
            used: Some(percent),
            value: of_bytes(used, total),
            warning: 90.,
            critical: 95.,
            tip: format!("{} free of {}\n{}% used", system::bytes(total.saturating_sub(used)), system::bytes(total), percent.round()),
            mark: None,
        });
    }
    out
}

/// What the card asks of the workspace.
#[derive(Debug, Clone)]
pub enum Act {
    /// Show the changes, at this repository's.
    Changes(PathBuf),
    /// Show the changes to commit those of this repository.
    Commit(PathBuf),
    /// Git Log, on this repository.
    Log(PathBuf),
    /// Ask for a branch's name, then make it.
    NewBranch(Entity<GitRow>),
    /// Push to the default branch, once the user says so.
    ConfirmPush(Entity<GitRow>),
    /// Show a service: its page, or its terminal without a port.
    Open(ServiceRow),
    /// The Services panel.
    Services,
    Run(Script),
    /// What its context card asks, for the tab the pane shows.
    Context(ContextAsk),
    /// Close the card, when it lies over something.
    Close,
}

/// How wide the card is with the edge beside it, and what a chat keeps free of it.
pub fn room(cx: &App) -> Pixels {
    let look = style::el("details", cx);
    look.px("width") + look.px("right") + px(CLEARANCE)
}

/// Whether a chat `width` wide has room for the card beside its text.
pub fn fits(width: Pixels, room: Pixels) -> bool {
    width - room >= px(NARROW)
}

/// How far from the right a chat `width` wide draws a lane at most `lane`
/// wide, to keep `room` free: as little as does it.
pub fn inset(width: Pixels, lane: Pixels, room: Pixels) -> Pixels {
    if room <= Pixels::ZERO || !fits(width, room) {
        return Pixels::ZERO;
    }
    // The lane is centered in what is left of the inset.
    (lane - width + room * 2.).clamp(Pixels::ZERO, room)
}

/// A menu of the card, by the row it hangs from.
#[derive(Debug, Clone, PartialEq)]
enum Menu {
    /// The git steps one by one, of the only repository.
    Steps(PathBuf),
    /// Switch, new branch, log.
    Branch(PathBuf),
    /// Both, of one repository of several.
    Repo(PathBuf),
    /// The branches to switch to.
    Switch(PathBuf),
    Scripts,
}

/// What a line of the card, or of a menu, does.
#[derive(Debug, Clone)]
enum Do {
    Act(Act),
    Step(PathBuf, Step),
    /// Show all the repositories, or a few.
    All,
    Menu(Menu),
    /// Check out this branch.
    To(PathBuf, String),
    Stop(u64),
    AddScript,
}

/// A line of the card, below its first.
struct Row {
    scope: template::Scope,
    go: Option<Do>,
    menu: Option<Menu>,
    tip: String,
}

/// A line of a menu.
#[derive(Debug, Clone, Default)]
struct Item {
    icon: &'static str,
    label: String,
    note: String,
    /// A line is drawn over it.
    line: bool,
    /// None: it can't be picked now.
    go: Option<Do>,
    script: Option<Script>,
}

/// Where things were drawn last.
#[derive(Default)]
struct Spots {
    card: Bounds<Pixels>,
    menu: Option<Bounds<Pixels>>,
    rows: HashMap<usize, Bounds<Pixels>>,
    /// The context line, and the context card beside the card.
    context_row: Option<Bounds<Pixels>>,
    context_card: Option<Bounds<Pixels>>,
    /// The machine's lines, and the Resources card beside the card.
    load_rows: Option<Bounds<Pixels>>,
    resources: Option<Bounds<Pixels>>,
}

/// The open menu.
struct Open {
    menu: Menu,
    /// The row it hangs from.
    row: usize,
    /// The line the keys are on.
    at: usize,
    /// What had the focus, which takes it back.
    back: Option<FocusHandle>,
}

pub struct DetailsCard {
    facts: Facts,
    /// `facts.dir`'s project, and whether it is a worktree of that.
    project: PathBuf,
    worktree: bool,
    /// It opened: the next facts are read anew.
    opened: bool,
    git: HashMap<PathBuf, (Entity<GitRow>, Subscription)>,
    services: Entity<ServicesView>,
    system: Entity<SystemStore>,
    /// What a click on the context line opens: its limit and its handoff.
    context_card: Entity<ContextCard>,
    context_open: bool,
    /// What a click on the machine's lines opens beside the card: what each
    /// terminal uses.
    resources: Entity<ResourcesView>,
    resources_open: bool,
    all: bool,
    open: Option<Open>,
    input: Entity<InputState>,
    /// The repository whose branches these are, once read.
    branches: Option<(PathBuf, Vec<String>)>,
    _branches: Option<Task<()>>,
    /// The keys' place while a menu without a search box is open.
    focus: FocusHandle,
    /// It lies over something: a press outside closes it, and Escape.
    over: bool,
    /// The card's own place for the keys then, and what had them before.
    card_focus: FocusHandle,
    back: Option<FocusHandle>,
    /// The button that opens it: a press there is its own to handle.
    button: Rc<RefCell<Bounds<Pixels>>>,
    spots: Rc<RefCell<Spots>>,
    scroll: ScrollHandle,
    menu_scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Act> for DetailsCard {}

impl DetailsCard {
    pub fn new(services: Entity<ServicesView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let store = scripts::store(cx);
        let system = system::store(cx);
        let me = cx.entity().downgrade();
        let context_card = cx.new(|_| {
            ContextCard::new("chat.context.card", move |ask, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(Act::Context(ask)));
            })
        });
        let resources = cx.new(ResourcesView::new);
        let subs = vec![
            cx.subscribe(&resources, |this, _, _: &resources_view::Done, cx| {
                this.resources_open = false;
                cx.notify();
            }),
            cx.observe(&services, |_, _, cx| cx.notify()),
            cx.observe(&system, |_, _, cx| cx.notify()),
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
                if let (InputEvent::Change, Some(open)) = (ev, &mut this.open) {
                    open.at = 0;
                    cx.notify();
                }
            }),
        ];
        Self {
            facts: Facts::default(),
            project: PathBuf::new(),
            worktree: false,
            opened: false,
            git: HashMap::new(),
            services,
            system,
            context_card,
            context_open: false,
            resources,
            resources_open: false,
            all: false,
            open: None,
            input,
            branches: None,
            _branches: None,
            focus: cx.focus_handle(),
            over: false,
            card_focus: cx.focus_handle(),
            back: None,
            button: Rc::default(),
            spots: Rc::default(),
            scroll: ScrollHandle::new(),
            menu_scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    /// The card opens, lying `over` something or not: its git lines are read
    /// again with the next facts.
    pub fn opened(&mut self, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        (self.opened, self.all, self.open, self.context_open, self.resources_open) = (true, false, None, false, false);
        if over {
            self.back = window.focused(cx);
            self.card_focus.focus(window, cx);
        }
    }

    /// Ask the remote what is new, and for the pull request, again: of the
    /// one repository it shows (those of many are asked as a menu opens).
    pub fn recheck_remote(&mut self, cx: &mut Context<Self>) {
        if let [r] = self.facts.repos.as_slice() {
            let root = r.root.clone();
            self.git_of(&root, cx).update(cx, |g, cx| g.look(root, true, cx));
        }
    }

    /// The card closes: the keys go back to what had them.
    pub fn closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = None;
        self.context_open = false;
        self.resources_open = false;
        if let Some(back) = self.back.take() {
            back.focus(window, cx);
        }
    }

    /// Where the card ended in the window when last drawn.
    pub fn end(&self) -> Pixels {
        self.spots.borrow().card.bottom()
    }

    /// Where the button that opens it is drawn.
    pub fn button(&self) -> Rc<RefCell<Bounds<Pixels>>> {
        self.button.clone()
    }

    /// Tell of `facts`, lying `over` what is under it or beside it.
    pub fn show(&mut self, facts: Facts, over: bool, cx: &mut Context<Self>) {
        if self.over != over {
            self.over = over;
            cx.notify();
        }
        let opened = std::mem::take(&mut self.opened);
        if facts == self.facts && !opened {
            return;
        }
        let old = std::mem::replace(&mut self.facts, facts);
        let moved = old.dir != self.facts.dir;
        if moved {
            let (project, worktree) = crate::new_chat::project_of(self.facts.dir.clone());
            (self.project, self.worktree) = (project, worktree.is_some());
            (self.all, self.open) = (false, None);
        }
        let repos = self.facts.repos.clone();
        self.git.retain(|root, _| repos.iter().any(|r| r.root == *root));
        let single = repos.len() == 1;
        for r in repos {
            let same = old.repos.iter().any(|o| o.root == r.root && o.head == r.head && o.files == r.files);
            if opened || moved || !same {
                // The remote of one among many is asked when its menu opens.
                let ask = single && (opened || moved || old.repos.len() != 1);
                self.git_of(&r.root, cx).update(cx, |g, cx| g.look(r.root.clone(), ask, cx));
            }
        }
        cx.notify();
    }

    fn git_of(&mut self, root: &Path, cx: &mut Context<Self>) -> Entity<GitRow> {
        let (row, _) = self.git.entry(root.to_owned()).or_insert_with(|| {
            let row = cx.new(|_| GitRow::default());
            let sub = cx.observe(&row, |_, _, cx| cx.notify());
            (row, sub)
        });
        row.clone()
    }

    fn repo(&self, root: &Path) -> Option<&Repo> {
        self.facts.repos.iter().find(|r| r.root == root)
    }

    /// What a repository of several is called: its path in the folder.
    fn label(&self, root: &Path) -> String {
        match root.strip_prefix(&self.facts.dir) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
            _ => file_name(root),
        }
    }

    fn ahead(&self, r: &Repo, cx: &App) -> usize {
        self.git.get(&r.root).and_then(|(g, _)| g.read(cx).ahead()).unwrap_or_else(|| r.ahead())
    }

    /// The services running in the card's folder: not those of the
    /// worktrees in it.
    fn running(&self, cx: &App) -> Vec<ServiceRow> {
        let below = self.facts.dir.join(tern_fs::worktree::DIR);
        let here = |r: &&ServiceRow| r.spec.cwd.starts_with(&self.facts.dir) && !r.spec.cwd.starts_with(&below);
        self.services.read(cx).running().filter(here).cloned().collect()
    }

    /// The project's scripts, each with the service it runs as now.
    fn scripts(&self, cx: &mut App) -> Vec<(Script, Option<u64>)> {
        let running = self.running(cx);
        let all = scripts::store(cx).read(cx).of(&self.project);
        all.into_iter()
            .map(|s| {
                let runs = matches!(s.does, scripts::Does::Run(_));
                let id = running.iter().find(|r| runs && r.spec.name == s.name && r.spec.cwd == self.facts.dir).map(|r| r.id);
                (s, id)
            })
            .collect()
    }

    /// The git lines: of the only repository its branch and its next step,
    /// of several each that has something to do.
    fn git_rows(&self, cx: &App) -> Vec<Row> {
        let row = |label: String| template::Scope::default().var("label", label);
        let numbers = |scope: template::Scope, r: &Repo| {
            let ahead = self.ahead(r, cx);
            scope
                .var("ahead", if ahead > 0 { ahead.to_string() } else { String::new() })
                .var("added", r.added as f64)
                .var("removed", r.removed as f64)
                // New files have no lines counted: how many files, then.
                .var("files", if r.added + r.removed == 0 && r.files > 0 { files(r.files) } else { String::new() })
        };
        let busy = |r: &Repo| self.git.get(&r.root).is_some_and(|(g, _)| g.read(cx).busy());
        if let [r] = &self.facts.repos[..] {
            let Some((git, _)) = self.git.get(&r.root) else { return vec![] };
            let git = git.read(cx);
            let detached = if r.head.is_empty() { "Reading…" } else { "Detached HEAD" };
            let branch = git.branch().or(r.branch()).unwrap_or(detached).to_owned();
            let line = git.line(r.files > 0);
            let step = git.step(r.files > 0).filter(|s| !matches!(s, Step::Hint(_)));
            let quiet = step.is_none();
            let scope = row(line.label).var("icon", line.icon).var("note", line.note).var("quiet", quiet).var("busy", git.busy());
            return vec![
                Row {
                    tip: branch.clone(),
                    scope: numbers(row(branch).var("icon", "git-branch"), r),
                    go: Some(Do::Act(Act::Changes(r.root.clone()))),
                    menu: Some(Menu::Branch(r.root.clone())),
                },
                Row { scope, go: step.map(|s| Do::Step(r.root.clone(), s)), menu: Some(Menu::Steps(r.root.clone())), tip: String::new() },
            ];
        }
        if self.facts.repos.is_empty() {
            return vec![];
        }
        let own = shared_branch(&self.facts.repos);
        let work: Vec<&Repo> = self.facts.repos.iter().filter(|r| r.files > 0 || self.ahead(r, cx) > 0 || busy(r)).collect();
        let shown = if self.all { work.len() } else { SHOWN };
        let mut rows: Vec<Row> = work
            .iter()
            .take(shown)
            .map(|r| {
                let git = self.git.get(&r.root).map(|(g, _)| g.read(cx));
                let label = match &git {
                    Some(g) if g.busy() => g.line(false).label,
                    _ => self.label(&r.root),
                };
                let branch = r.branch().unwrap_or("detached");
                // All on one branch: the first line tells it.
                let detail = if branch == own { "" } else { branch };
                Row {
                    tip: format!("{} on {branch}", self.label(&r.root)),
                    scope: numbers(row(label).var("icon", "git-branch").var("detail", detail).var("busy", busy(r)), r),
                    go: Some(Do::Act(Act::Changes(r.root.clone()))),
                    menu: Some(Menu::Repo(r.root.clone())),
                }
            })
            .collect();
        if work.is_empty() {
            let label = format!("No changes in {} repositories", self.facts.repos.len());
            rows.push(Row { scope: row(label).var("icon", "circle-check").var("quiet", true), go: None, menu: None, tip: String::new() });
        } else if work.len() > SHOWN {
            let label = if self.all { "Show fewer".to_owned() } else { format!("Show {} more", work.len() - SHOWN) };
            rows.push(Row { scope: row(label).var("quiet", true), go: Some(Do::All), menu: None, tip: String::new() });
        }
        rows
    }

    /// The last line: the script run last, or the first, that isn't running.
    fn script_row(&self, cx: &mut App) -> Row {
        let all = self.scripts(cx);
        let recent = scripts::store(cx).read(cx).recent(&self.project);
        let idle = || all.iter().filter(|(_, id)| id.is_none()).map(|(s, _)| s);
        let next = idle().find(|s| Some(s.id) == recent).or_else(|| idle().next());
        let scope = template::Scope::default();
        match next {
            Some(s) => Row {
                tip: s.line(),
                scope: scope.var("label", s.name.clone()).var("icon", "play"),
                go: Some(Do::Act(Act::Run(s.clone()))),
                menu: Some(Menu::Scripts),
            },
            None => Row {
                tip: "A command you run often, like npm run dev".to_owned(),
                scope: scope.var("label", "Add script").var("icon", "plus").var("quiet", true),
                go: Some(Do::AddScript),
                menu: (!all.is_empty()).then_some(Menu::Scripts),
            },
        }
    }

    /// The lines of `menu`, those the search lets through.
    fn items(&self, menu: &Menu, cx: &mut App) -> Vec<Item> {
        let item = |icon, label: &str, go| Item { icon, label: label.to_owned(), go: Some(go), ..Item::default() };
        let branch = |root: &PathBuf| {
            let git = self.git.get(root).map(|(g, _)| g.clone());
            vec![
                item("git-branch", "Switch branch…", Do::Menu(Menu::Switch(root.clone()))),
                Item { go: git.map(|g| Do::Act(Act::NewBranch(g))), ..item("plus", "New branch…", Do::All) },
                item("clock", "Git Log", Do::Act(Act::Log(root.clone()))),
            ]
        };
        let steps = |root: &PathBuf, cx: &App| -> Vec<Item> {
            let changed = self.repo(root).is_some_and(|r| r.files > 0);
            let choices = self.git.get(root).map(|(g, _)| g.read(cx).choices(changed)).unwrap_or_default();
            choices
                .into_iter()
                .map(|c| Item { note: c.note, go: c.step.map(|s| Do::Step(root.clone(), s)), ..item(c.icon, c.label, Do::All) })
                .collect()
        };
        let query = self.input.read(cx).value().trim().to_lowercase();
        match menu {
            Menu::Steps(root) => steps(root, cx),
            Menu::Branch(root) => branch(root),
            Menu::Repo(root) => {
                let mut all = steps(root, cx);
                let mut more = branch(root);
                more[0].line = true;
                all.extend(more);
                all
            },
            Menu::Switch(root) => {
                let now = self.git.get(root).and_then(|(g, _)| g.read(cx).branch().map(str::to_owned));
                let all = self.branches.iter().filter(|(of, _)| of == root).flat_map(|(_, b)| b);
                all.filter(|b| b.to_lowercase().contains(&query))
                    .map(|b| {
                        let on = now.as_ref() == Some(b);
                        Item {
                            // Where it is already: nothing to do.
                            go: (!on).then(|| Do::To(root.clone(), b.clone())),
                            note: if on { "Current".to_owned() } else { String::new() },
                            ..item("git-branch", b, Do::All)
                        }
                    })
                    .collect()
            },
            Menu::Scripts => {
                let all = self.scripts(cx);
                let own = all.iter().filter(|(s, _)| s.project.is_some()).count();
                let found = all.into_iter().enumerate().filter(|(_, (s, _))| s.matches(&query));
                let mut items: Vec<Item> = found
                    .map(|(i, (s, runs))| Item {
                        icon: if runs.is_some() { "circle-stop" } else { "play" },
                        label: s.name.clone(),
                        note: if runs.is_some() { "Running".to_owned() } else { s.line() },
                        // The ones of every project, under this one's.
                        line: i == own && own > 0 && query.is_empty(),
                        go: Some(runs.map_or_else(|| Do::Act(Act::Run(s.clone())), Do::Stop)),
                        script: Some(s),
                    })
                    .collect();
                items.push(Item { line: !items.is_empty(), ..item("plus", "Add script…", Do::AddScript) });
                items.push(item("server", "All services", Do::Act(Act::Services)));
                items
            },
        }
    }

    /// Whether `menu` has a search box: one with branches, or many scripts.
    fn searches(&self, menu: &Menu, cx: &mut App) -> bool {
        match menu {
            Menu::Switch(_) => true,
            Menu::Scripts => self.scripts(cx).len() >= SEARCHED,
            _ => false,
        }
    }

    /// Open `menu` under row `row`, or close it when it is open.
    fn toggle(&mut self, menu: Menu, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|o| o.row == row) {
            return self.close_menu(true, window, cx);
        }
        let back = match self.open.take() {
            Some(open) => open.back,
            None => window.focused(cx),
        };
        self.open_menu(menu, row, back, window, cx);
    }

    fn open_menu(&mut self, menu: Menu, row: usize, back: Option<FocusHandle>, window: &mut Window, cx: &mut Context<Self>) {
        match &menu {
            // Its pull request, and what its remote has new.
            Menu::Repo(root) => {
                let root = root.clone();
                self.git_of(&root, cx).update(cx, |g, cx| g.look(root, true, cx));
            },
            Menu::Switch(root) => {
                let root = root.clone();
                self._branches = Some(cx.spawn(async move |this, cx| {
                    let at = root.clone();
                    let found = cx.background_spawn(async move { git_sync::switchable(&at) }).await;
                    let _ = this.update(cx, |this, cx| {
                        this.branches = Some((root, found));
                        cx.notify();
                    });
                }));
            },
            _ => {},
        }
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        if self.searches(&menu, cx) {
            self.input.focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        self.spots.borrow_mut().menu = None;
        self.menu_scroll.scroll_to_item(0);
        self.open = Some(Open { menu, row, at: 0, back });
        cx.notify();
    }

    /// Close the menu; `back`: the focus goes back to what had it.
    fn close_menu(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else { return };
        if let Some(focus) = open.back.filter(|_| back) {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Up and Down in the menu, past what can't be picked.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (menu, at) = (open.menu.clone(), open.at);
        let items = self.items(&menu, cx);
        let next = next_at(at, by, &items.iter().map(|i| i.go.is_some()).collect::<Vec<_>>());
        if let Some(open) = &mut self.open {
            open.at = next;
        }
        self.menu_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (menu, at) = (open.menu.clone(), open.at);
        if let Some(go) = self.items(&menu, cx).into_iter().nth(at).and_then(|i| i.go) {
            self.run(go, window, cx);
        }
    }

    fn run(&mut self, go: Do, window: &mut Window, cx: &mut Context<Self>) {
        // Another menu takes this one's place.
        if let Do::Menu(menu) = go {
            if let Some(open) = self.open.take() {
                self.open_menu(menu, open.row, open.back, window, cx);
            }
            return;
        }
        self.close_menu(true, window, cx);
        // These stay in the card, which shows how they go.
        let stays = matches!(&go, Do::All | Do::To(..) | Do::Stop(_) | Do::Step(_, Step::Push { confirm: false } | Step::Pull));
        if self.over && !stays {
            self.closed(window, cx);
        }
        match go {
            Do::Act(act) => cx.emit(act),
            Do::Step(root, step) => self.take_step(root, step, window, cx),
            Do::All => {
                self.all = !self.all;
                cx.notify();
            },
            Do::To(root, branch) => {
                self.git_of(&root, cx).update(cx, |g, cx| g.switch(&branch, window, cx));
            },
            Do::Stop(id) => self.services.update(cx, |s, cx| s.stop(id, cx)),
            Do::AddScript => {
                scripts::edit(None, Some(self.project.clone()), window, cx);
                cx.emit(Act::Close);
            },
            Do::Menu(_) => {},
        }
    }

    /// A git step picked: a push or a pull shows how it goes in the card.
    fn take_step(&mut self, root: PathBuf, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let git = self.git_of(&root, cx);
        match step {
            Step::Commit => cx.emit(Act::Commit(root)),
            Step::Push { confirm: true } => cx.emit(Act::ConfirmPush(git)),
            Step::Push { .. } => git.update(cx, |g, cx| g.run(git_row::Act::Push, window, cx)),
            Step::Pull => git.update(cx, |g, cx| g.run(git_row::Act::Pull, window, cx)),
            Step::CreatePr(url) | Step::ViewPr(url) => {
                cx.open_url(&url);
                cx.emit(Act::Close);
            },
            Step::Hint(_) => {},
        }
    }

    /// A press outside the card and its menu: it closes the menu, and the
    /// card when it lies over something.
    fn pressed_outside(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let on_button = self.button.borrow().contains(&at);
        let spots = self.spots.borrow();
        let in_context = [spots.context_row, spots.context_card].iter().flatten().any(|b| b.contains(&at));
        let in_resources = [spots.load_rows, spots.resources].iter().flatten().any(|b| b.contains(&at));
        let in_menu = spots.menu.is_some_and(|m| m.contains(&at));
        drop(spots);
        if in_resources {
            return;
        }
        if self.resources_open {
            self.resources_open = false;
            cx.notify();
        }
        if in_context {
            return;
        }
        if self.context_open {
            self.context_open = false;
            cx.notify();
        }
        if in_menu {
            return;
        }
        self.close_menu(true, window, cx);
        if self.over && !on_button {
            self.closed(window, cx);
            cx.emit(Act::Close);
        }
    }

    /// Show the Resources card beside the card (Show Resources).
    pub fn show_resources(&mut self, cx: &mut Context<Self>) {
        self.resources_open = true;
        self.context_open = false;
        cx.notify();
    }

    /// The Resources card, beside the card at the machine's lines, while it is open.
    fn resources_popup(&self) -> Option<AnyElement> {
        if !self.resources_open {
            return None;
        }
        let rows = self.spots.borrow().load_rows;
        let spots = self.spots.clone();
        let view = div().occlude().child(self.resources.clone()).child(spot(move |b| spots.borrow_mut().resources = Some(b)));
        Some(self.beside(rows, view))
    }

    /// `view` to the left of the card, its top at `line`'s (else the card's).
    fn beside(&self, line: Option<Bounds<Pixels>>, view: Div) -> AnyElement {
        let card = self.spots.borrow().card;
        let top = line.unwrap_or(card).top();
        let at = anchored().position(point(card.left() - px(8.), top)).anchor(Anchor::TopRight).snap_to_window_with_margin(px(8.));
        deferred(at.child(view)).with_priority(1).into_any_element()
    }

    /// The context card, beside the card at the context line, while it is open.
    fn context_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.facts.context.clone().filter(|_| self.context_open)?;
        let row = self.spots.borrow().context_row?;
        self.context_card.update(cx, |c, _| c.show(shown));
        let spots = self.spots.clone();
        let card = div().occlude().child(self.context_card.clone()).child(spot(move |b| spots.borrow_mut().context_card = Some(b)));
        Some(self.beside(Some(row), card))
    }

    /// The open menu, under its row.
    fn menu(&self, open: &Open, cx: &mut Context<Self>) -> Option<AnyElement> {
        let me = cx.entity().downgrade();
        let row = *self.spots.borrow().rows.get(&open.row)?;
        let items = Rc::new(self.items(&open.menu, cx));
        let searches = self.searches(&open.menu, cx);
        let wide = matches!(open.menu, Menu::Scripts | Menu::Switch(_));
        let loading = matches!(&open.menu, Menu::Switch(root) if self.branches.as_ref().is_none_or(|(of, _)| of != root));
        let lines = items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                template::Scope::default()
                    .var("icon", item.icon)
                    .var("label", item.label.clone())
                    .var("note", item.note.clone())
                    .var("line", item.line)
                    .var("off", item.go.is_none())
                    .var("cursor", i == open.at && item.go.is_some())
                    .var("script", item.script.is_some())
            })
            .collect();
        let scope = template::Scope::new("details-menu")
            .var("wide", wide)
            .var("searches", searches)
            .slot_opt("input", searches.then(|| Input::new(&self.input).appearance(false)))
            .var("empty", if loading { "Reading the branches…" } else { "Nothing matches" })
            .var("none", items.is_empty())
            .list("items", lines);
        let (spots, scroll) = (self.spots.clone(), self.menu_scroll.clone());
        let card = template::render(
            "details.menu",
            scope,
            &mut |name, ix, f| match (name, ix.and_then(|i| items.get(i).map(|item| (i, item))), f) {
                ("list", _, Framed::Box(d)) => crate::chat_view::scroll_box(d, "details-menu-list".into(), scroll.clone()),
                ("item", Some((i, item)), Framed::Box(d)) => {
                    let Some(go) = item.go.clone() else { return d.into_any_element() };
                    d.id(("details-item", i))
                        .cursor_pointer()
                        .on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                            if let (true, Some(open)) = (*on, &mut this.open) {
                                open.at = i;
                                cx.notify();
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.run(go.clone(), window, cx)))
                        .into_any_element()
                },
                (name @ ("copy" | "edit" | "remove"), Some((_, item)), Framed::Button(b)) => {
                    let Some(script) = item.script.clone() else { return b.into_any_element() };
                    let name = name.to_owned();
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                        // The line under it would take the click too.
                        cx.stop_propagation();
                        if name == "copy" {
                            return cx.write_to_clipboard(ClipboardItem::new_string(script.does.body().to_owned()));
                        }
                        this.close_menu(true, window, cx);
                        if name == "edit" {
                            scripts::edit(Some(script.clone()), None, window, cx);
                        } else {
                            scripts::confirm_remove(script.clone(), window, cx);
                        }
                    }))
                    .into_any_element()
                },
                (_, _, f) => f.into_any_element(),
            },
            cx,
        );
        let keyed = div()
            .occlude()
            .track_focus(&self.focus)
            .key_context("DetailsMenu")
            .capture_action(on_event(&me, |this: &mut Self, _: &Escape, window, cx| {
                cx.stop_propagation();
                this.close_menu(true, window, cx);
            }))
            .capture_action(on_event(&me, |this: &mut Self, _: &Enter, window, cx| {
                cx.stop_propagation();
                this.enter(window, cx);
            }))
            .capture_action(on_event(&me, |this: &mut Self, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(-1, cx);
            }))
            .capture_action(on_event(&me, |this: &mut Self, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(1, cx);
            }))
            // Without a search box no key is an action yet.
            .on_key_down(on_event(&me, |this: &mut Self, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => this.close_menu(true, window, cx),
                    "enter" => this.enter(window, cx),
                    "up" => this.step(-1, cx),
                    "down" => this.step(1, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(card)
            .child(spot(move |b| spots.borrow_mut().menu = Some(b)));
        let gap = px(2.);
        let (at, anchor) = if wide { (row.bottom_right(), Anchor::TopRight) } else { (row.bottom_left(), Anchor::TopLeft) };
        let at = anchored().position(point(at.x, at.y + gap)).anchor(anchor).snap_to_window_with_margin(px(8.));
        Some(deferred(at.child(keyed)).with_priority(1).into_any_element())
    }
}

/// How many files, in words.
fn files(n: usize) -> String {
    if n == 1 { "1 file".to_owned() } else { format!("{n} files") }
}

/// The branch all of `repos` are on (those not read yet aside); empty when
/// they differ, and each tells its own.
fn shared_branch(repos: &[Repo]) -> &str {
    let mut read = repos.iter().filter(|r| !r.head.is_empty()).map(Repo::branch);
    let Some(Some(first)) = read.next() else { return "" };
    if read.all(|b| b == Some(first)) { first } else { "" }
}

/// The first line's words for `dir` (a worktree of `project`, if given): the
/// project's name, and under it the branch `own` all of its `several`
/// repositories are on, told once, or else the worktree.
fn place(dir: &Path, project: Option<&PathBuf>, several: bool, own: &str) -> (String, String) {
    let detail = match project {
        _ if several && !own.is_empty() => own.to_owned(),
        Some(_) => format!("worktree {}", file_name(dir)),
        None => String::new(),
    };
    (file_name(project.map_or(dir, PathBuf::as_path)), detail)
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// The line `by` from `at` that can be picked (`can`), around the ends.
fn next_at(at: usize, by: isize, can: &[bool]) -> usize {
    let n = can.len() as isize;
    let mut to = at as isize;
    for _ in 0..n {
        to = (to + by).rem_euclid(n);
        if can[to as usize] {
            return to as usize;
        }
    }
    at
}

/// An unseen element over its parent that tells where that is drawn.
pub fn spot(tell: impl Fn(Bounds<Pixels>) + 'static) -> impl IntoElement {
    canvas(move |bounds, _, _| tell(bounds), |_, _, _, _| {}).absolute().inset_0()
}

/// The widest of `texts` as the card draws them in element `name`: the
/// column they line up in, as T3 Code's grid.
fn column(texts: impl Iterator<Item = SharedString>, name: &'static str, window: &Window, cx: &App) -> f64 {
    let e = style::el(name, cx);
    let size = e.px("font_size");
    let mut font = window.text_style().font();
    font.weight = FontWeight(e.num("font_weight"));
    let widest = texts
        .map(|t| {
            let run = TextRun {
                len: t.len(),
                font: font.clone(),
                color: Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window.text_system().shape_line(t, size, &[run], None).width
        })
        .fold(Pixels::ZERO, Pixels::max);
    // A pixel more, so rounding doesn't cut its last letter.
    f64::from(f32::from(widest).ceil() + 1.)
}

impl Render for DetailsCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        // Drawn: the machine's numbers are kept fresh.
        self.system.update(cx, |s, _| s.seen());
        let context: Vec<Meter> = self
            .facts
            .context
            .as_ref()
            .and_then(|c| Some(context_meter(c.usage?, (c.guards && c.guard.on).then_some(c.guard.limit))))
            .into_iter()
            .collect();
        let load = load_meters(self.system.read(cx));
        let meters: Vec<Meter> = context.iter().chain(&load).cloned().collect();
        let meter_scopes = |list: &[Meter], from: usize| -> Vec<template::Scope> {
            let label_width = column(list.iter().map(|m| m.label.into()), "details.meter.label", window, cx);
            let value_width = column(list.iter().map(|m| m.value.clone().into()), "details.meter.value", window, cx);
            list.iter()
                .enumerate()
                .map(|(i, m)| m.scope(from + i).var("label_width", label_width).var("value_width", value_width))
                .collect()
        };
        let has_context = !context.is_empty();
        let (context_scopes, load_scopes) = (meter_scopes(&context, 0), meter_scopes(&load, context.len()));
        let git = self.git_rows(cx);
        let running = self.running(cx);
        let script = self.script_row(cx);
        let own = shared_branch(&self.facts.repos);
        let (name, detail) = place(&self.facts.dir, self.worktree.then_some(&self.project), self.facts.repos.len() > 1, own);
        let path = dirs::tilde(&self.facts.dir);
        let tip = match (self.worktree, own.is_empty()) {
            (_, true) => path,
            (true, false) => format!("Worktree {path}, on {own}"),
            (false, false) => format!("{path}, on {own}"),
        };
        let open_row = self.open.as_ref().map(|o| o.row);
        let first = git.len();
        let mut rows: Vec<Row> = git.into_iter().chain([script]).collect();
        let mut scopes: Vec<template::Scope> = rows
            .iter_mut()
            .enumerate()
            .map(|(i, r)| {
                let scope = std::mem::take(&mut r.scope);
                scope.at(i).var("more", r.menu.is_some()).var("open", open_row == Some(i)).var("can", r.go.is_some())
            })
            .collect();
        let tail = scopes.split_off(first);
        let services = running
            .iter()
            .map(|s| {
                let port = s.ports.first().map(|p| format!(":{p}")).unwrap_or_default();
                template::Scope::default().var("name", s.spec.name.clone()).var("port", port)
            })
            .collect();
        let scope = template::Scope::new("details")
            .var("context_open", self.context_open)
            .var("resources_open", self.resources_open)
            .var("place_icon", if self.facts.repos.is_empty() { "folder" } else { "folder-git-2" })
            .var("name", name)
            .var("place_detail", detail)
            .var("reveal", crate::platform::REVEAL)
            .numbered("git", scopes)
            .list("services", services)
            .numbered("scripts", tail)
            .var("has_context", !context_scopes.is_empty())
            .var("has_load", !load_scopes.is_empty())
            .numbered("context", context_scopes)
            .numbered("load", load_scopes);
        let menu = self.open.take().and_then(|open| {
            let menu = self.menu(&open, cx);
            self.open = Some(open);
            menu
        });
        let mut menu = menu;
        if self.facts.context.as_ref().is_none_or(|c| c.usage.is_none()) {
            self.context_open = false;
        }
        let mut context_popup = self.context_popup(cx);
        let mut resources_popup = self.resources_popup();
        let (dir, spots, scroll) = (self.facts.dir.clone(), self.spots.clone(), self.scroll.clone());
        let rows = Rc::new(rows);
        template::render(
            "details",
            scope,
            &mut |frame, ix, f| match (frame, f) {
                ("card", Framed::Box(d)) => {
                    let at = spots.clone();
                    d.id("details-card")
                        .occlude()
                        .max_h_full()
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .track_focus(&self.card_focus)
                        .on_key_down(on_event(&me, |this: &mut Self, ev: &KeyDownEvent, window, cx| {
                            if this.over && ev.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.closed(window, cx);
                                cx.emit(Act::Close);
                            }
                        }))
                        .on_mouse_down_out(on_event(&me, |this: &mut Self, ev: &MouseDownEvent, window, cx| {
                            this.pressed_outside(ev.position, window, cx);
                        }))
                        .child({
                            let me = me.clone();
                            canvas(
                                move |b, _, cx| {
                                    let was = std::mem::replace(&mut at.borrow_mut().card, b);
                                    if was.bottom() != b.bottom() {
                                        // What is under it may have to move.
                                        cx.defer(move |cx| _ = me.update(cx, |_, cx| cx.notify()));
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                        })
                        .children(menu.take())
                        .children(context_popup.take())
                        .children(resources_popup.take())
                        .into_any_element()
                },
                ("place", Framed::Box(d)) => {
                    let tip = tip.clone();
                    d.id("details-place").tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)).into_any_element()
                },
                ("reveal", Framed::Button(b)) => {
                    let dir = dir.clone();
                    b.on_click(move |_, _, cx| cx.reveal_path(&dir)).into_any_element()
                },
                ("split", Framed::Box(d)) => {
                    let (at, i) = (spots.clone(), ix.unwrap_or_default());
                    d.relative().child(spot(move |b| _ = at.borrow_mut().rows.insert(i, b))).into_any_element()
                },
                ("go", Framed::Box(d)) => {
                    let i = ix.unwrap_or_default();
                    let Some(row) = rows.get(i) else { return d.into_any_element() };
                    let tip = row.tip.clone();
                    let d = d.id(("details-row", i));
                    let d = if tip.is_empty() { d } else { d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)) };
                    match row.go.clone() {
                        Some(go) => d
                            .cursor_pointer()
                            .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.run(go.clone(), window, cx)))
                            .into_any_element(),
                        None => d.into_any_element(),
                    }
                },
                ("more", Framed::Box(d)) => {
                    let i = ix.unwrap_or_default();
                    let Some(menu) = rows.get(i).and_then(|r| r.menu.clone()) else { return d.into_any_element() };
                    d.id(("details-more", i))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                            this.toggle(menu.clone(), i, window, cx)
                        }))
                        .into_any_element()
                },
                ("service", Framed::Box(d)) => {
                    let i = ix.unwrap_or_default();
                    let Some(row) = running.get(i).cloned() else { return d.into_any_element() };
                    let tip = match row.ports.first() {
                        Some(p) => format!("Open localhost:{p}"),
                        None => "Show its terminal".to_owned(),
                    };
                    d.id(("details-service", i))
                        .cursor_pointer()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(on_event(&me, move |_: &mut Self, _: &ClickEvent, _, cx| cx.emit(Act::Open(row.clone()))))
                        .into_any_element()
                },
                // The machine's lines, all as one, open what each terminal and
                // chat uses, beside the card.
                ("load", Framed::Box(d)) => {
                    let at = spots.clone();
                    d.id("details-load")
                        .relative()
                        .cursor_pointer()
                        .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                            this.resources_open = !this.resources_open;
                            this.context_open = false;
                            cx.notify();
                        }))
                        .child(spot(move |b| at.borrow_mut().load_rows = Some(b)))
                        .into_any_element()
                },
                ("meter", Framed::Box(d)) => {
                    let i = ix.unwrap_or_default();
                    let tip = meters.get(i).map(|m| m.tip.clone()).unwrap_or_default();
                    let d = d.id(("details-meter", i));
                    if i == 0 && has_context {
                        // The context line opens its card: its limit and its handoff.
                        let at = spots.clone();
                        return d
                            .relative()
                            .cursor_pointer()
                            .child(spot(move |b| at.borrow_mut().context_row = Some(b)))
                            .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.context_open = !this.context_open;
                                // Both sit beside the card: one at a time.
                                this.resources_open = false;
                                cx.notify();
                            }))
                            .into_any_element();
                    }
                    if tip.is_empty() {
                        d.into_any_element()
                    } else {
                        d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)).into_any_element()
                    }
                },
                (name @ ("restart" | "stop"), Framed::Button(b)) => {
                    let Some(row) = ix.and_then(|i| running.get(i)).cloned() else { return b.into_any_element() };
                    let stop = name == "stop";
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let row = row.clone();
                        this.services.update(cx, |s, cx| if stop { s.stop(row.id, cx) } else { s.restart(row, cx) });
                    }))
                    .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui_kit::{Pixels, px};

    use super::{Repo, context_meter, fits, group, inset, next_at, of_bytes, place, shared_branch, tokens};
    use crate::agents::ContextUse;

    #[test]
    fn context_reads_as_t3_codes() {
        assert_eq!([tokens(950), tokens(4_200), tokens(4_000), tokens(254_400), tokens(1_000_000)], ["950", "4.2k", "4k", "254k", "1M"]);
        assert_eq!(group(254_000), "254,000");
        assert_eq!(of_bytes(19 << 30, 24 << 30), "19.0 / 24.0 GB");
        assert_eq!(of_bytes(957 << 30, 2_045_000_000_000), "957 GB / 1.86 TB");
        let m = context_meter(ContextUse { percent: 66.8, size: 380_000 }, None);
        assert_eq!(m.value, "254k / 380k");
        assert!(m.tip.contains("253,840 of 380,000 tokens"), "{}", m.tip);
        let s = m.scope(0);
        assert_eq!(s.text_var("warning").as_deref(), Some("false"));
        assert_eq!(s.text_var("mark").as_deref(), Some("false"));
        let full = context_meter(ContextUse { percent: 92., size: 200_000 }, Some(45)).scope(0);
        assert_eq!(full.text_var("critical").as_deref(), Some("true"));
        assert_eq!((full.text_var("mark").as_deref(), full.text_var("mark_before").as_deref()), (Some("true"), Some("45")));
    }

    fn repo(head: &str) -> Repo {
        Repo { root: "/r".into(), head: head.into(), files: 0, added: 0, removed: 0 }
    }

    #[test]
    fn reads_the_branch_line() {
        let told = |h: &str| {
            let r = repo(h);
            (r.branch().map(str::to_owned), r.ahead())
        };
        assert_eq!(told("main...origin/main [ahead 2, behind 1]"), (Some("main".into()), 2));
        assert_eq!(told("feat/x...origin/feat/x [behind 3]"), (Some("feat/x".into()), 0));
        assert_eq!(told("feat/x"), (Some("feat/x".into()), 0));
        assert_eq!(told("No commits yet on main"), (Some("main".into()), 0));
        assert_eq!(told("HEAD (no branch)"), (None, 0));
        assert_eq!(told(""), (None, 0));
    }

    #[test]
    fn a_branch_is_told_once_only_when_all_are_on_it() {
        let shared = |heads: &[&str]| {
            let repos: Vec<Repo> = heads.iter().map(|h| repo(h)).collect();
            shared_branch(&repos).to_owned()
        };
        assert_eq!(shared(&["feat/x", "feat/x...origin/feat/x [ahead 1]"]), "feat/x");
        assert_eq!(shared(&["feat/x", "", "feat/x"]), "feat/x");
        // Two of three: still each its own.
        assert_eq!(shared(&["test/y", "feat/x", "feat/x"]), "");
        assert_eq!(shared(&["feat/x", "HEAD (no branch)"]), "");
        assert_eq!(shared(&["HEAD (no branch)", "feat/x"]), "");
        assert_eq!(shared(&[]), "");
    }

    #[test]
    fn names_the_project_and_its_worktree_or_branch() {
        let (project, worktree) = (PathBuf::from("/ws/tern"), PathBuf::from("/ws/tern/.worktrees/sync"));
        let told = |in_worktree: bool, several, own| {
            let dir = if in_worktree { &worktree } else { &project };
            let (name, detail) = place(dir, in_worktree.then_some(&project), several, own);
            assert_eq!(name, "tern");
            detail
        };
        assert_eq!(told(false, false, "main"), "");
        assert_eq!(told(true, false, "feat/sync"), "worktree sync");
        assert_eq!(told(false, true, "main"), "main");
        assert_eq!(told(true, true, "feat/sync"), "feat/sync");
        // Detached, or not read yet.
        assert_eq!(told(true, true, ""), "worktree sync");
    }

    #[test]
    fn a_chat_moves_no_more_than_it_must() {
        let (lane, room) = (px(784.), px(240.));
        // Wide: the text is clear of the card where it is.
        assert_eq!(inset(px(1300.), lane, room), Pixels::ZERO);
        // The lane ends where the room begins.
        let w = px(1100.);
        let p = inset(w, lane, room);
        assert_eq!(p, px(164.));
        assert_eq!((w - p + lane) / 2., w - room);
        // Full width, or little of it: the whole room.
        assert_eq!(inset(w, px(5000.), room), room);
        assert_eq!(inset(px(700.), lane, room), room);
        // Too narrow: the card lies over it.
        assert!(!fits(px(600.), room));
        assert_eq!(inset(px(600.), lane, room), Pixels::ZERO);
        assert_eq!(inset(w, lane, Pixels::ZERO), Pixels::ZERO);
    }

    #[test]
    fn the_keys_pass_what_cant_be_picked() {
        let can = [false, true, false, true];
        assert_eq!(next_at(0, 1, &can), 1);
        assert_eq!(next_at(1, 1, &can), 3);
        assert_eq!(next_at(3, 1, &can), 1);
        assert_eq!(next_at(1, -1, &can), 3);
        assert_eq!(next_at(0, 1, &[false]), 0);
        assert_eq!(next_at(0, 1, &[]), 0);
    }
}
