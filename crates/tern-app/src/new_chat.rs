//! The new chat dialog (⌘N), as Orca's "Create workspace": the project, where
//! in it the chat runs (its folder, a worktree there is, a new one), and the
//! agent with its model, picked in the [`ModelPicker`], as a chat or in a
//! terminal (templates `dialog.new_session`, `new_session.*`).

use std::path::{Path, PathBuf};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::searchable_list::SearchableListItem;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectGroup, SelectState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::*;
use tern_agent::AgentId;

use crate::model_catalog::{self, Catalog};
use crate::model_picker::{self, Choice, ModelPicker, PickerEvent};
use crate::template::{self, Framed, on_event};

/// A place the new chat dialog can start one (see `session_rows`).
#[derive(Clone)]
pub struct SessionRow {
    /// None: the floating workspace.
    pub path: Option<PathBuf>,
    pub name: String,
    pub detail: String,
    /// Open in this window.
    pub open: bool,
    /// In a git repository (or a folder of them): it can have worktrees.
    pub git: bool,
    /// The branch it has checked out.
    pub branch: Option<String>,
}

impl SessionRow {
    /// A folder not open here.
    pub fn closed(p: PathBuf) -> Self {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
        let git = tern_fs::git::repo_for(&p).is_some() || tern_fs::root_worktree::is_root(&p);
        Self { detail: crate::dirs::tilde(&p), git, branch: tern_fs::worktree::branch_of(&p), path: Some(p), name, open: false }
    }
}

/// The new chat dialog's "Choose Folder…" entry, in place of a row's place.
const CHOOSE_FOLDER: usize = usize::MAX;

/// An entry of the new chat dialog's folder combobox (template
/// `new_session.option`): a row's place in `session_rows`.
#[derive(Clone)]
struct FolderItem {
    ix: usize,
    name: SharedString,
    detail: SharedString,
    branch: SharedString,
    home: bool,
}

impl SearchableListItem for FolderItem {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = crate::workspace::project_color(&self.name, cx.theme().is_dark());
        let scope = template::Scope::new(format!("session-folder-{}", self.ix))
            .var("name", self.name.clone())
            .var("detail", self.detail.clone())
            .var("branch", self.branch.clone())
            .var("home", self.home)
            .var("choose", self.ix == CHOOSE_FOLDER)
            .var("mark", crate::workspace::monogram(&self.name))
            .var("project_bg", color.opacity(0.14))
            .var("project_text", color);
        template::render("new_session.option", scope, &mut |_, _, f| f.into_any_element(), cx)
    }

    fn value(&self) -> &usize {
        &self.ix
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.to_lowercase();
        self.ix == CHOOSE_FOLDER || self.name.to_lowercase().contains(&q) || self.detail.to_lowercase().contains(&q)
    }
}

type FolderItems = SearchableVec<SelectGroup<FolderItem>>;

/// The folder combobox's entries: "Choose Folder…", the open folders, and
/// the recent ones.
fn folder_items(rows: &[SessionRow]) -> FolderItems {
    let item = |(ix, r): (usize, &SessionRow)| FolderItem {
        ix,
        name: r.name.clone().into(),
        detail: r.detail.clone().into(),
        branch: r.branch.clone().unwrap_or_default().into(),
        home: r.path.is_none(),
    };
    let open: Vec<FolderItem> = rows.iter().enumerate().filter(|(_, r)| r.open).map(item).collect();
    let recent: Vec<FolderItem> = rows.iter().enumerate().filter(|(_, r)| !r.open).map(item).collect();
    let choose = FolderItem { ix: CHOOSE_FOLDER, name: "Choose Folder…".into(), detail: "".into(), branch: "".into(), home: false };
    let mut groups = SearchableVec::new(vec![SelectGroup::new("").item(choose), SelectGroup::new("Open").items(open)]);
    if !recent.is_empty() {
        groups.push(SelectGroup::new("Recent").items(recent));
    }
    groups
}

/// The new chat dialog's worktree entries that are no worktree: the
/// folder itself, and a new one (then named in a field).
const WT_FOLDER: usize = 0;
const WT_NEW: usize = usize::MAX;

/// An entry of the new chat dialog's worktree combobox (template
/// `new_session.worktree_option`): the folder itself, a worktree of it
/// there is (its place in `SessionPick.wts`, from 1), or a new one.
#[derive(Clone)]
struct WtItem {
    ix: usize,
    name: SharedString,
    branch: SharedString,
}

impl SearchableListItem for WtItem {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let scope = template::Scope::new(format!("session-wt-{}", self.ix))
            .var("name", self.name.clone())
            .var("branch", self.branch.clone())
            .var("folder", self.ix == WT_FOLDER)
            .var("new", self.ix == WT_NEW);
        template::render("new_session.worktree_option", scope, &mut |_, _, f| f.into_any_element(), cx)
    }

    fn value(&self) -> &usize {
        &self.ix
    }

    fn matches(&self, query: &str) -> bool {
        self.name.to_lowercase().contains(&query.to_lowercase())
    }
}

/// A worktree of a picked folder there is: its name, folder and branch.
#[derive(Clone)]
struct ExistingWt {
    name: String,
    path: PathBuf,
    branch: Option<String>,
}

/// The worktrees of the folder `row` shows there are (not the folder itself).
fn existing_worktrees(row: &SessionRow) -> Vec<ExistingWt> {
    let Some(root) = row.path.as_deref().filter(|_| row.git) else { return vec![] };
    let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let found: Vec<ExistingWt> = match tern_fs::worktree::main_root(root) {
        Ok(main) => tern_fs::worktree::list(&main)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| !w.main && !w.prunable)
            .map(|w| ExistingWt { name: name_of(&w.path), path: w.path, branch: w.branch })
            .collect(),
        Err(_) => {
            tern_fs::root_worktree::list(root).into_iter().map(|w| ExistingWt { name: w.name(), path: w.path, branch: None }).collect()
        },
    };
    found.into_iter().filter(|w| w.path != root).collect()
}

/// The project folder `folder` is of, and `folder` itself when it is a
/// worktree of that.
pub fn project_of(folder: PathBuf) -> (PathBuf, Option<PathBuf>) {
    match tern_fs::root_worktree::owner(&folder) {
        Some((project, _)) => (dunce::canonicalize(&project).unwrap_or(project), Some(folder)),
        None => (folder, None),
    }
}

/// The worktree combobox's entry for worktree `path`: the folder itself
/// when it isn't among `wts`.
fn worktree_entry(wts: &[ExistingWt], path: &Path) -> usize {
    let real = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    let path = real(path);
    wts.iter().position(|w| real(&w.path) == path).map_or(WT_FOLDER, |i| i + 1)
}

/// The worktree combobox's entries for `wts`: the folder itself, each
/// worktree there is, then a new one.
fn worktree_items(wts: &[ExistingWt]) -> SearchableVec<WtItem> {
    let mut items = vec![WtItem { ix: WT_FOLDER, name: "None: in the project's folder".into(), branch: "".into() }];
    items.extend(wts.iter().enumerate().map(|(i, w)| WtItem {
        ix: i + 1,
        name: w.name.clone().into(),
        branch: w.branch.clone().unwrap_or_default().into(),
    }));
    items.push(WtItem { ix: WT_NEW, name: "New worktree…".into(), branch: "".into() });
    SearchableVec::new(items)
}

/// A Claude account the new chat dialog offers: its id, name and usage.
#[derive(Clone)]
struct SessionAccount {
    id: String,
    name: String,
    usage: String,
}

/// The Claude accounts there are, and the one picked at first: the one the
/// last new chat ran as, else the first on.
fn session_accounts(cx: &mut App) -> (Vec<SessionAccount>, usize) {
    let last = model_catalog::store(cx).read(cx).last_account().map(str::to_owned);
    let store = crate::accounts::store(cx).read(cx);
    let all: Vec<(String, String)> = store.list.iter().map(|a| (a.id.clone(), store.name(&a.id))).collect();
    let on = last.and_then(|l| store.list.iter().position(|a| a.id == l)).or_else(|| store.list.iter().position(|a| a.active)).unwrap_or(0);
    let usage = crate::usage::store(cx);
    let all = all
        .into_iter()
        .map(|(id, name)| {
            let usage = usage.update(cx, |s, _| crate::usage_view::summary(s.get(&id)));
            SessionAccount { id, name, usage }
        })
        .collect();
    (all, on)
}

/// Where in its folder a chat begins.
#[derive(Debug, Clone)]
pub enum Place {
    /// The folder itself.
    Folder,
    /// A worktree of it there is.
    Existing(PathBuf),
    /// A new worktree of it: its name, empty for a made-up one; of a folder
    /// of several repositories, those it has.
    New { name: String, repos: Option<Vec<String>> },
}

/// What to run.
#[derive(Debug, Clone)]
pub struct Launch {
    pub choice: Choice,
    /// The Claude account it runs as; None: the one on.
    pub account: Option<String>,
    /// As a chat, else in a terminal.
    pub chat: bool,
}

/// What the dialog was asked to begin: in folder `root` (None: the floating workspace).
#[derive(Debug, Clone)]
pub struct Begin {
    pub root: Option<PathBuf>,
    pub place: Place,
    pub launch: Launch,
}

pub struct NewChat {
    rows: Vec<SessionRow>,
    picked: usize,
    /// The picked folder's worktrees there are, and which entry is picked
    /// (`WT_FOLDER`, `WT_NEW`, or one of them from 1).
    wts: Vec<ExistingWt>,
    wt: usize,
    /// The repositories of a picked folder of several, and whether each goes
    /// in the new worktree.
    repos: Vec<(PathBuf, bool)>,
    repos_open: bool,
    accounts: Vec<SessionAccount>,
    account: usize,
    choice: Choice,
    chat: bool,
    folders: Entity<SelectState<FolderItems>>,
    worktrees: Entity<SelectState<SearchableVec<WtItem>>>,
    name: Entity<InputState>,
    catalog: Entity<Catalog>,
    picker: Option<(Entity<ModelPicker>, Subscription)>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Begin> for NewChat {}

impl Focusable for NewChat {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.folders.read(cx).focus_handle(cx)
    }
}

/// The repositories of the folder `row` shows when it holds several, all
/// taken unless there are too many.
fn repos_of(row: &SessionRow) -> Vec<(PathBuf, bool)> {
    let several = |p: &&PathBuf| tern_fs::git::repo_for(p).is_none() && tern_fs::root_worktree::is_root(p);
    let Some(root) = row.path.as_ref().filter(several) else { return vec![] };
    let repos = tern_fs::root_worktree::repos_of(root);
    let all = repos.len() <= tern_fs::root_worktree::MAX_DEFAULT_REPOS;
    repos.into_iter().map(|p| (p, all)).collect()
}

/// Agent `agent` can be had as a chat.
fn can_chat(agent: &Option<AgentId>) -> bool {
    agent.as_ref().is_some_and(|a| model_picker::chat_agents().contains(a))
}

/// Agent `agent` begins as a chat: it has one and `agents.open_as_chat` is on.
fn opens_as_chat(agent: &Option<AgentId>, cx: &App) -> bool {
    can_chat(agent) && cx.try_global::<crate::settings::AgentsConfig>().is_some_and(|c| c.open_as_chat)
}

impl NewChat {
    /// `rows` to pick from, the one at `picked` at first, in its worktree
    /// `worktree` if given.
    pub fn new(rows: Vec<SessionRow>, picked: usize, worktree: Option<&Path>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folders = cx.new(|cx| SelectState::new(folder_items(&rows), None, window, cx).searchable(true));
        folders.update(cx, |s, cx| s.set_selected_value(&picked, window, cx));
        let worktrees = cx.new(|cx| SelectState::new(worktree_items(&[]), None, window, cx));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Made up when empty"));
        let catalog = model_catalog::store(cx);
        catalog.update(cx, |c, cx| c.look_installed(cx));
        // The last pick's agent and model, but chat or terminal as the settings say.
        let (choice, _) = catalog.read(cx).last().unwrap_or_else(|| {
            let default = cx.try_global::<crate::settings::AgentsConfig>().and_then(|c| c.default.clone());
            let agent = match default.as_deref() {
                Some(crate::agents::DEFAULT_SHELL) => None,
                Some(id) => Some(AgentId::new(id)),
                None => Some(AgentId::new(tern_agent::CLAUDE)),
            };
            (Choice { agent, ..Default::default() }, true)
        });
        let subs = vec![
            cx.observe(&catalog, |this, _, cx| {
                this.sync_picker(cx);
                cx.notify();
            }),
            cx.subscribe_in(&worktrees, window, |this, _, ev: &SelectEvent<SearchableVec<WtItem>>, window, cx| {
                let SelectEvent::Confirm(Some(ix)) = ev else { return };
                this.set_worktree(*ix, window, cx);
            }),
            cx.subscribe_in(&folders, window, |this, select, ev: &SelectEvent<FolderItems>, window, cx| {
                let SelectEvent::Confirm(Some(ix)) = ev else { return };
                if *ix != CHOOSE_FOLDER {
                    return this.set_folder(*ix, None, window, cx);
                }
                // Back to what was picked until a folder is chosen.
                let picked = this.picked;
                select.update(cx, |s, cx| s.set_selected_value(&picked, window, cx));
                this.choose_folder(window, cx);
            }),
            cx.subscribe_in(&name, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::PressEnter { .. } => this.create(cx),
                // The note names the worktree.
                InputEvent::Change => cx.notify(),
                _ => {},
            }),
        ];
        let chat = opens_as_chat(&choice.agent, cx);
        let (accounts, account) = session_accounts(cx);
        let mut this = Self {
            rows,
            picked,
            wts: vec![],
            wt: WT_FOLDER,
            repos: vec![],
            repos_open: false,
            accounts,
            account,
            choice,
            chat,
            folders,
            worktrees,
            name,
            catalog,
            picker: None,
            _subs: subs,
        };
        this.set_folder(picked, worktree, window, cx);
        this.ask_models(cx);
        this
    }

    /// Folder `at` is picked, in its worktree `worktree` if given.
    fn set_folder(&mut self, at: usize, worktree: Option<&Path>, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = at;
        self.wts = self.rows.get(at).map(existing_worktrees).unwrap_or_default();
        self.repos = self.rows.get(at).map(repos_of).unwrap_or_default();
        self.wt = worktree.map_or(WT_FOLDER, |w| worktree_entry(&self.wts, w));
        let (items, wt) = (worktree_items(&self.wts), self.wt);
        self.worktrees.update(cx, |w, cx| {
            w.set_items(items, window, cx);
            w.set_selected_value(&wt, window, cx);
        });
        cx.notify();
    }

    /// Worktree entry `at` is picked; a new one is then named.
    fn set_worktree(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.wt = at;
        if at == WT_NEW {
            self.name.update(cx, |n, cx| n.focus(window, cx));
        }
        cx.notify();
    }

    /// Ask for a folder that isn't listed, and pick it.
    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else { return };
            let Some(p) = paths.pop() else { return };
            let chosen = dunce::canonicalize(&p).unwrap_or(p);
            let (p, worktree) = project_of(chosen);
            let _ = this.update_in(cx, |this, window, cx| {
                let at = this.rows.iter().position(|r| r.path.as_deref() == Some(p.as_path())).unwrap_or_else(|| {
                    // First among the folders not open.
                    let at = this.rows.iter().position(|r| !r.open).unwrap_or(this.rows.len());
                    this.rows.insert(at, SessionRow::closed(p));
                    at
                });
                let items = folder_items(&this.rows);
                this.folders.update(cx, |s, cx| {
                    s.set_items(items, window, cx);
                    s.set_selected_value(&at, window, cx);
                });
                this.set_folder(at, worktree.as_deref(), window, cx);
            });
        })
        .detach();
    }

    /// The agents to pick from: those installed, and a shell.
    fn agents(&self, cx: &App) -> Vec<Option<AgentId>> {
        let mut all = self.catalog.read(cx).installed().map_or_else(model_picker::chat_agents, <[AgentId]>::to_vec);
        all.extend(self.choice.agent.clone().filter(|a| !all.contains(a)));
        // Those with a chat first.
        let chats = model_picker::chat_agents();
        all.sort_by_key(|a| !chats.contains(a));
        all.into_iter().map(Some).chain([None]).collect()
    }

    fn account(&self) -> Option<String> {
        self.accounts.get(self.account).map(|a| a.id.clone())
    }

    /// The account its models are offered to: the one picked, else the
    /// one a new chat runs as.
    fn models_account(&self, cx: &App) -> String {
        self.account().unwrap_or_else(|| crate::accounts::on_read(cx))
    }

    /// Ask the agents what models they have, unless they said lately.
    fn ask_models(&mut self, cx: &mut Context<Self>) {
        let account = self.account().unwrap_or_else(|| crate::accounts::on(cx));
        let agents: Vec<AgentId> = self.agents(cx).into_iter().flatten().collect();
        self.catalog.update(cx, |c, cx| agents.iter().for_each(|a| c.ask(a, &account, cx)));
    }

    fn shown(&self, cx: &App) -> model_picker::Shown {
        let account = self.models_account(cx);
        let offer = self.choice.agent.as_ref().map(|a| self.catalog.read(cx).offer(a, &account)).unwrap_or_default();
        model_picker::Shown {
            choice: self.choice.clone(),
            agents: self.agents(cx),
            running_effort: offer.effort,
            open_in: Some((self.chat, can_chat(&self.choice.agent))),
            account,
            ..Default::default()
        }
    }

    fn sync_picker(&self, cx: &mut Context<Self>) {
        if let Some((picker, _)) = &self.picker {
            let shown = self.shown(cx);
            picker.update(cx, |p, cx| p.show(shown, cx));
        }
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_models(cx);
        let shown = self.shown(cx);
        let picker = cx.new(|cx| ModelPicker::new(shown, window, cx));
        let sub = cx.subscribe_in(&picker, window, |this, _, ev: &PickerEvent, window, cx| this.on_picker(ev, window, cx));
        picker.focus_handle(cx).focus(window, cx);
        self.picker = Some((picker, sub));
        cx.notify();
    }

    /// Agent `agent` is picked (None: a shell).
    pub fn take_agent(&mut self, agent: Option<AgentId>, cx: &mut Context<Self>) {
        if agent != self.choice.agent {
            // What was picked of another's goes.
            self.chat = opens_as_chat(&agent, cx);
            self.choice = Choice { agent, ..Default::default() };
            cx.notify();
        }
    }

    fn on_picker(&mut self, ev: &PickerEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            PickerEvent::Model { agent, model } => {
                self.take_agent(agent.clone(), cx);
                self.choice.model = model.clone();
            },
            PickerEvent::Effort(level) => self.choice.effort = level.clone(),
            PickerEvent::Fast(on) => self.choice.fast = *on,
            PickerEvent::Ultracode(on) => self.choice.ultracode = *on,
            PickerEvent::OpenIn { chat } => self.chat = *chat && can_chat(&self.choice.agent),
            PickerEvent::Close => {
                self.picker = None;
                let focus = self.focus_handle(cx);
                focus.focus(window, cx);
            },
            PickerEvent::Mode(_) => {},
        }
        self.sync_picker(cx);
        cx.notify();
    }

    /// Begin it.
    fn create(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.picked) else { return };
        let place = match self.wt {
            WT_NEW if row.git => {
                let chosen = self.repos.iter().filter(|(_, on)| *on).map(|(p, _)| p.to_string_lossy().into_owned());
                let repos = (!self.repos.is_empty()).then(|| chosen.collect::<Vec<_>>());
                if repos.as_ref().is_some_and(Vec::is_empty) {
                    // The note says to take one.
                    self.repos_open = true;
                    return cx.notify();
                }
                Place::New { name: self.name.read(cx).value().trim().to_owned(), repos }
            },
            WT_FOLDER | WT_NEW => Place::Folder,
            i => self.wts.get(i - 1).map_or(Place::Folder, |w| Place::Existing(w.path.clone())),
        };
        let account = self.account().filter(|_| self.choice.agent.as_ref().is_some_and(|a| a.is(tern_agent::CLAUDE)));
        let launch = Launch { choice: self.choice.clone(), account, chat: self.chat };
        self.catalog.update(cx, |c, _| c.set_last(&launch.choice, launch.chat, launch.account.as_deref()));
        cx.emit(Begin { root: row.path.clone(), place, launch });
    }

    pub fn footer(this: &Entity<Self>, cx: &App) -> AnyElement {
        template::render(
            "dialog.new_session.footer",
            template::Scope::new("new-session"),
            &mut |n, _, f| match (n, f) {
                ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                ("ok", Framed::Button(b)) => {
                    let this = this.clone();
                    b.on_click(move |_, _, cx| this.update(cx, |this, cx| this.create(cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }

    /// What is under the fields to know: the worktree to be made, a folder to open.
    fn note(&self, cx: &App) -> String {
        let Some(row) = self.rows.get(self.picked) else { return String::new() };
        if row.git && self.wt == WT_NEW {
            if !self.repos.is_empty() && self.repos.iter().all(|(_, on)| !on) {
                return "Check at least one repository.".to_owned();
            }
            let name = self.name.read(cx).value().trim().to_owned();
            // As it is made.
            let name = tern_fs::worktree::slug(&name);
            let name = if name.is_empty() { "NAME".to_owned() } else { name };
            let from = row.branch.as_ref().map(|b| format!(" from {b}")).unwrap_or_default();
            return format!("A new branch tern/{name}{from}, in {}/{}/{name}.", row.name, tern_fs::worktree::DIR);
        }
        if row.git && self.wt != WT_FOLDER {
            return String::new();
        }
        if row.open { String::new() } else { format!("{} opens as a new workspace in this window.", row.detail) }
    }
}

impl Render for NewChat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let git = self.rows.get(self.picked).is_some_and(|r| r.git);
        let wt_new = git && self.wt == WT_NEW;
        let agent = self.choice.agent.clone();
        let account = self.models_account(cx);
        let offer = agent.as_ref().map(|a| self.catalog.read(cx).offer(a, &account)).unwrap_or_default();
        let model = model_picker::in_use(&offer.models, self.choice.model.as_deref(), None).cloned();
        let effort = model.as_ref().and_then(|m| {
            let own = m.default_effort.clone().or(offer.effort.clone());
            self.choice.effort.clone().or(own).filter(|e| m.efforts.contains(e))
        });
        let detail: Vec<String> = model.iter().map(|m| m.name.clone()).chain(effort.as_deref().map(model_picker::effort_label)).collect();
        let claude = agent.as_ref().is_some_and(|a| a.is(tern_agent::CLAUDE));
        let field = template::Scope::new("session-agent")
            .slot("icon", model_picker::agent_mark(&agent, 16., cx))
            .var("name", agent.as_ref().map_or_else(|| "Terminal".to_owned(), crate::agents::agent_short_name))
            .var("detail", detail.join(" · "))
            .var("fast", self.chat && self.choice.fast)
            .var("ultracode", self.chat && self.choice.ultracode)
            .var("chat", self.chat);
        let field = template::render("new_session.agent_field", field, &mut |_, _, f| f.into_any_element(), cx);
        let accounts = self
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| template::Scope::default().var("name", a.name.clone()).var("usage", a.usage.clone()).var("on", i == self.account))
            .collect();
        let repos =
            self.repos.iter().map(|(p, on)| template::Scope::default().var("name", p.display().to_string()).var("checked", *on)).collect();
        let taken = self.repos.iter().filter(|(_, on)| *on).count();
        let scope = template::Scope::new("new-session")
            .slot("field", Select::new(&self.folders).id("session-folder").menu_max_h(px(240.)).search_placeholder("Search projects"))
            .slot("worktree", Select::new(&self.worktrees).id("session-worktree").menu_max_h(px(240.)))
            .slot("input", Input::new(&self.name))
            .var("git", git)
            .var("wt_new", wt_new)
            .var("several", wt_new && !self.repos.is_empty())
            .var("repos_open", self.repos_open)
            .var("repos_taken", format!("{taken} of {}", self.repos.len()))
            .list("repos", repos)
            .var("note", self.note(cx))
            .var("accounts_shown", claude && !self.accounts.is_empty())
            .list("accounts", accounts);
        let mut field = Some(field);
        let picker = self.picker.as_ref().map(|(p, _)| p.clone());
        let surface = cx.theme().transparent;
        template::render(
            "dialog.new_session",
            scope,
            &mut |n, ix, f| match (n, f) {
                ("choose", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.choose_folder(window, cx)))
                    .into_any_element(),
                ("new_worktree", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        this.worktrees.update(cx, |w, cx| w.set_selected_value(&WT_NEW, window, cx));
                        this.set_worktree(WT_NEW, window, cx);
                    }))
                    .into_any_element(),
                ("repos_fold", Framed::Box(d)) => d
                    .id("session-repos")
                    .cursor_pointer()
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.repos_open = !this.repos_open;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("repo", Framed::Box(d)) => {
                    let at = ix.unwrap_or_default();
                    d.id(("session-repo", at))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                            if let Some((_, on)) = this.repos.get_mut(at) {
                                *on = !*on;
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                },
                ("agent", Framed::Button(b)) => {
                    let me = me.clone();
                    let shown = picker.clone();
                    let popover = Popover::new("session-agent-picker")
                        .anchor(Anchor::TopLeft)
                        .appearance(false)
                        .bg(surface)
                        .trigger_style(StyleRefinement::default().w_full())
                        .open(shown.is_some())
                        .on_open_change(move |open, window, cx| {
                            let _ = me.update(cx, |this, cx| {
                                if *open {
                                    this.open_picker(window, cx);
                                } else {
                                    this.picker = None;
                                    cx.notify();
                                }
                            });
                        })
                        .trigger(b.w_full().children(field.take()));
                    match shown {
                        Some(p) => popover.track_focus(&p.focus_handle(cx)).content(move |_, _, _| p.clone()).into_any_element(),
                        None => popover.into_any_element(),
                    }
                },
                ("account", Framed::Box(d)) => {
                    let at = ix.unwrap_or_default();
                    d.id(("session-account", at))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                            this.account = at;
                            this.ask_models(cx);
                            cx.notify();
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
    use super::{SessionRow, WT_FOLDER, existing_worktrees, project_of, worktree_entry};

    #[test]
    fn a_worktree_is_picked_under_its_project() {
        let dir = std::env::temp_dir().join(format!("tern-new-chat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("demo")).unwrap();
        let dir = dunce::canonicalize(dir).unwrap();
        let repo = dir.join("demo");
        let git = |args: &[&str]| {
            let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
            assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(id).args(args).output().unwrap().status.success());
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&["worktree", "add", "-q", "-b", "tern/fix", ".worktrees/fix"]);
        let fix = repo.join(".worktrees/fix");
        assert_eq!(project_of(fix.clone()), (repo.clone(), Some(fix.clone())));
        assert_eq!(project_of(repo.clone()), (repo.clone(), None));
        let wts = existing_worktrees(&SessionRow::closed(repo.clone()));
        assert_eq!(worktree_entry(&wts, &fix), 1);
        assert_eq!(worktree_entry(&wts, &repo), WT_FOLDER);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
