//! The menu of the tabs' +, as Orca's: a search over the open tabs, what can
//! be made, the agents, the saved sessions, the files and web addresses; a
//! row of icons for what isn't an agent, which a gear orders and hides; then
//! the agents, each opening the new chat dialog on it (templates `new_tab`,
//! `new_tab.tools`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tern_agent::AgentId;
use tern_chat::search::fold;
use tern_chat::sessions::Saved;

use crate::model_catalog::{self, Catalog};
use crate::panes::PaneId;
use crate::platform::shortcut;
use crate::template::{self, Framed, on_event};
use crate::workspace::{self, Workspace};
use crate::{file_icons, main_window, model_picker, scratch, style, window_state};

/// The pointer rests this long on an agent before its menu shows: on its way
/// to the open one it may cross others.
/// The room between the menu and the one beside it.
const GAP: f32 = 4.;
/// At most this many files of the workspace are searched…
const MAX_FILES: usize = 200_000;
/// …and at most this many of each kind are listed.
const TABS: usize = 5;
const SESSIONS: usize = 5;
const FILES: usize = 8;
const SCRATCHES: usize = 3;

/// What the row of icons makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Terminal,
    Browser,
    Scratch,
    Markdown,
    GitLog,
    NewChat,
}

impl Tool {
    const ALL: [Tool; 6] = [Tool::Terminal, Tool::Browser, Tool::Scratch, Tool::Markdown, Tool::GitLog, Tool::NewChat];

    /// Its name in the saved order.
    fn id(self) -> &'static str {
        match self {
            Tool::Terminal => "terminal",
            Tool::Browser => "browser",
            Tool::Scratch => "scratch",
            Tool::Markdown => "markdown",
            Tool::GitLog => "git-log",
            Tool::NewChat => "new-chat",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tool::Terminal => "New Terminal",
            Tool::Browser => "New Browser Tab",
            Tool::Scratch => "New Scratch File",
            Tool::Markdown => "New Markdown Scratch",
            Tool::GitLog => "Git Log",
            Tool::NewChat => "New Chat…",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Tool::Terminal => "square-terminal",
            Tool::Browser => "globe",
            Tool::Scratch => "sticky-note",
            Tool::Markdown => "file-plus",
            Tool::GitLog => "git-commit-horizontal",
            Tool::NewChat => "square-pen",
        }
    }

    /// The action its key runs.
    fn action(self) -> Option<Box<dyn Action>> {
        match self {
            Tool::Terminal => Some(Box::new(workspace::NewShellTab)),
            Tool::Scratch => Some(Box::new(workspace::NewScratch)),
            Tool::NewChat => Some(Box::new(main_window::NewThread)),
            Tool::Browser | Tool::Markdown | Tool::GitLog => None,
        }
    }

    fn key(self) -> String {
        match self {
            Tool::Terminal => shortcut("⌘⇧T"),
            Tool::Scratch => shortcut("⌃⌘N"),
            Tool::NewChat => shortcut("⌘N"),
            Tool::Browser | Tool::Markdown | Tool::GitLog => String::new(),
        }
    }

    /// Always in the row: there is a way to open a tab in it.
    fn locked(self) -> bool {
        self == Tool::Terminal
    }
}

/// The tools in order, and whether each shows: those shown first.
type Tools = Vec<(Tool, bool)>;

/// What [`tools_text`] wrote; a tool it doesn't name is shown, at the end.
fn read_tools(text: &str) -> Tools {
    let mut all: Tools = vec![];
    for line in text.lines() {
        let (id, shown) = line.strip_prefix('-').map_or((line, true), |id| (id, false));
        if let Some(t) = Tool::ALL.into_iter().find(|t| t.id() == id)
            && !all.iter().any(|(o, _)| *o == t)
        {
            all.push((t, shown || t.locked()));
        }
    }
    let missing: Vec<Tool> = Tool::ALL.into_iter().filter(|t| !all.iter().any(|(o, _)| o == t)).collect();
    all.extend(missing.into_iter().map(|t| (t, true)));
    all.sort_by_key(|(_, shown)| !shown);
    all
}

fn tools_text(tools: &[(Tool, bool)]) -> String {
    tools.iter().map(|(t, shown)| format!("{}{}\n", if *shown { "" } else { "-" }, t.id())).collect()
}

/// `tool` dropped on `on`: it takes that one's place, shown as it is.
fn move_tool(tools: &mut Tools, tool: Tool, on: Tool) {
    let place = |t: Tool, tools: &Tools| tools.iter().position(|(o, _)| *o == t);
    let (Some(from), Some(to)) = (place(tool, tools), place(on, tools)) else { return };
    let shown = tools[to].1;
    if shown || !tool.locked() {
        tools.remove(from);
        tools.insert(to, (tool, shown));
    }
}

/// Show `tool` (after the others shown) or hide it (first of the hidden).
fn show_tool(tools: &mut Tools, tool: Tool, shown: bool) {
    if tool.locked() {
        return;
    }
    tools.retain(|(t, _)| *t != tool);
    let at = tools.iter().take_while(|(_, on)| *on).count();
    tools.insert(at, (tool, shown));
}

/// What the menu opens.
#[derive(Debug, Clone, PartialEq)]
pub enum Open {
    /// The tab there is.
    Tab(EntityId),
    Tool(Tool),
    Chat(AgentId),
    Terminal(AgentId),
    /// The new chat dialog, on this agent.
    Options(AgentId),
    /// Claude's saved conversation.
    Session(String),
    File(PathBuf),
    Scratch(PathBuf),
    Url(String),
}

/// A line of what the search found.
#[derive(Debug, Clone, PartialEq)]
struct Hit {
    open: Open,
    label: String,
    detail: String,
}

impl Hit {
    fn new(open: Open, label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { open, label: label.into(), detail: detail.into() }
    }
}

/// Every word of `query` is in `text`, in any case, accents aside.
fn has_words(text: &str, query: &str) -> bool {
    let text = fold(text);
    fold(query).split_whitespace().all(|w| text.contains(w))
}

/// What a typed text is to a browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Address {
    /// An address and nothing else: it has a scheme, a port, or is this computer.
    Sure,
    /// A host's name, or a file's (`readme.md`).
    Maybe,
    /// Words to search the web for.
    Search,
}

/// The address to open for `typed`, and how surely it is one.
fn typed_address(typed: &str) -> Option<(String, Address)> {
    let typed = typed.trim();
    let url = crate::browser::address(typed)?;
    if crate::browser::is_web(typed) {
        return Some((url, Address::Sure));
    }
    // A host is put behind its scheme as typed; words go in a search's query.
    let host = url.split_once("://").is_some_and(|(_, rest)| rest.trim_end_matches('/') == typed.trim_end_matches('/'));
    let name = typed.split(['/', '?', '#']).next().unwrap_or_default();
    let sure = name.contains(':') || name == "localhost" || name.starts_with("www.") || name.parse::<std::net::Ipv4Addr>().is_ok();
    let kind = match (host, sure) {
        (true, true) => Address::Sure,
        (true, false) => Address::Maybe,
        (false, _) => Address::Search,
    };
    Some((url, kind))
}

/// What there is to find, by kind.
struct Found {
    tabs: Vec<Hit>,
    tools: Vec<Hit>,
    agents: Vec<Hit>,
    sessions: Vec<Hit>,
    files: Vec<Hit>,
    scratches: Vec<Hit>,
}

/// The lines for `query`, the likeliest first: a sure address, what is open
/// or can be made, the sessions and files, then the web.
fn ranked(query: &str, found: Found) -> Vec<Hit> {
    let address = typed_address(query).map(|(url, kind)| {
        let (label, detail) = match kind {
            Address::Search => (format!("Search the web for “{}”", query.trim()), "Web"),
            _ => (url.clone(), "Open address"),
        };
        (kind, Hit::new(Open::Url(url), label, detail))
    });
    let (sure, rest) = match address {
        Some((Address::Sure, hit)) => (Some(hit), None),
        Some((_, hit)) => (None, Some(hit)),
        None => (None, None),
    };
    sure.into_iter()
        .chain(found.tabs.into_iter().take(TABS))
        .chain(found.tools)
        .chain(found.agents)
        .chain(found.sessions.into_iter().take(SESSIONS))
        .chain(found.files.into_iter().take(FILES))
        .chain(found.scratches.into_iter().take(SCRATCHES))
        .chain(rest)
        .collect()
}

/// Where the keys (and the pointer) are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// An icon of the row; the gear after the last.
    Tool(usize),
    Agent(usize),
    /// A line of the menu beside.
    Side(usize),
    /// A line the search found.
    Hit(usize),
}

/// The menu beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// The order of the icons.
    Tools,
}

/// Where things were drawn last, for the menu beside to go by them.
#[derive(Default)]
struct Spots {
    main: Bounds<Pixels>,
    gear: Bounds<Pixels>,
    side: Option<Bounds<Pixels>>,
}

/// An icon dragged in the gear's menu.
#[derive(Clone)]
struct DraggedTool(Tool);

impl Render for DraggedTool {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        style::drag_chip(self.0.label().into(), None, cx)
    }
}

/// What the menu tells its button.
enum MenuEvent {
    Open(Open),
    Close,
}

pub struct NewTabMenu {
    ws: WeakEntity<Workspace>,
    input: Entity<InputState>,
    query: String,
    tools: Tools,
    catalog: Entity<Catalog>,
    at: At,
    side: Option<Side>,
    hits: Vec<Hit>,
    /// The workspace's files (relative to it), read at the first search.
    files: Option<Arc<Vec<String>>>,
    /// Those the query matches, and the query they are for.
    file_hits: (String, Vec<String>),
    /// Claude's conversations saved here, read at the first search.
    saved: Vec<Saved>,
    scratches: Vec<PathBuf>,
    _read: Option<Task<()>>,
    _match: Option<Task<()>>,
    spots: Rc<RefCell<Spots>>,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<MenuEvent> for NewTabMenu {}

impl Focusable for NewTabMenu {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

const PLACEHOLDER: &str = "Search tabs, files, URLs, agents…";

impl NewTabMenu {
    fn new(ws: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(PLACEHOLDER));
        let catalog = model_catalog::store(cx);
        catalog.update(cx, |c, cx| c.look_installed(cx));
        let subs = vec![
            cx.observe(&catalog, |_, _, cx| cx.notify()),
            cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, _, cx| {
                let query = input.read(cx).value().to_string();
                if matches!(ev, InputEvent::Change) && query != this.query {
                    this.query = query;
                    this.searched(cx);
                }
            }),
        ];
        Self {
            ws,
            input,
            query: String::new(),
            tools: read_tools(&window_state::new_tab_tools()),
            catalog,
            at: At::Tool(0),
            side: None,
            hits: vec![],
            files: None,
            file_hits: Default::default(),
            saved: vec![],
            scratches: vec![],
            _read: None,
            _match: None,
            spots: Rc::default(),
            scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// The icons shown.
    fn shown_tools(&self) -> Vec<Tool> {
        self.tools.iter().filter(|(_, shown)| *shown).map(|(t, _)| *t).collect()
    }

    /// The agents to open: those on this computer, the ones with a chat first.
    fn agents(&self, cx: &App) -> Vec<AgentId> {
        let chats = model_picker::chat_agents();
        let mut all = self.catalog.read(cx).installed().map_or_else(|| chats.clone(), <[AgentId]>::to_vec);
        all.sort_by_key(|a| !chats.contains(a));
        all
    }

    /// What was typed changed.
    fn searched(&mut self, cx: &mut Context<Self>) {
        self.side = None;
        self.at = if self.searching() { At::Hit(0) } else { At::Tool(0) };
        self.scroll.scroll_to_item(0);
        if self.searching() {
            self.read_once(cx);
            self.match_files(cx);
        }
        self.find(cx);
    }

    /// Read what there is to search, once.
    fn read_once(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.upgrade().filter(|_| self._read.is_none()) else { return };
        let (root, files) = (ws.read(cx).root().to_owned(), !ws.read(cx).is_floating());
        let config = crate::chat_view::agent_config(tern_agent::CLAUDE, &crate::accounts::on(cx));
        self._read = Some(cx.spawn(async move |this, cx| {
            let at = root.clone();
            let (saved, scratches) = cx
                .background_spawn(async move {
                    let saved = config.map(|c| tern_chat::sessions::saved(tern_agent::CLAUDE, &c, &at)).unwrap_or_default();
                    (saved, scratch::list(&scratch::dir()))
                })
                .await;
            let told = this.update(cx, |this, cx| {
                (this.saved, this.scratches) = (saved, scratches);
                this.find(cx);
            });
            if told.is_err() {
                return;
            }
            let found = cx
                .background_spawn(async move {
                    // The floating workspace's are a whole home folder.
                    let all = if files { tern_fs::search::files(&root, MAX_FILES, &AtomicBool::new(false)) } else { vec![] };
                    all.into_iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.files = Some(Arc::new(found));
                this.match_files(cx);
            });
        }));
    }

    /// Match the files with what is typed, off the main thread.
    fn match_files(&mut self, cx: &mut Context<Self>) {
        let Some(files) = self.files.clone() else { return };
        let query = self.query.trim().to_owned();
        self._match = Some(cx.spawn(async move |this, cx| {
            let asked = query.clone();
            let hits = cx
                .background_spawn(async move {
                    let found = crate::palette::filter_files(&asked, &files);
                    found.into_iter().take(FILES).map(|(i, _)| files[i].clone()).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.file_hits = (query, hits);
                this.find(cx);
            });
        }));
    }

    /// The files are still being looked through for what is typed.
    fn looking(&self) -> bool {
        self.file_hits.0 != self.query.trim()
    }

    /// Fill the lines found for what is typed.
    fn find(&mut self, cx: &mut Context<Self>) {
        let query = self.query.trim().to_owned();
        if query.is_empty() {
            self.hits.clear();
            return cx.notify();
        }
        let none = || Found { tabs: vec![], tools: vec![], agents: vec![], sessions: vec![], files: vec![], scratches: vec![] };
        let found = match self.ws.upgrade() {
            None => none(),
            Some(ws) => {
                let ws = ws.read(cx);
                let is = |text: &str| has_words(text, &query);
                let tabs = ws.other_tabs(cx).into_iter().filter(|(_, label)| is(label));
                let tools = self.tools.iter().map(|(t, _)| *t).filter(|t| is(t.label()));
                let agents = self.agents(cx).into_iter().flat_map(|a| {
                    let name = crate::agents::agent_short_name(&a);
                    let chat = can_chat(&a).then(|| Hit::new(Open::Chat(a.clone()), format!("New {name} chat"), "Chat"));
                    chat.into_iter().chain([Hit::new(Open::Terminal(a), format!("New {name} terminal"), "Terminal")])
                });
                let now = SystemTime::now();
                let sessions = self.saved.iter().filter(|s| is(&s.title)).map(|s| {
                    let age = crate::agents::ago_label(now.duration_since(s.modified).unwrap_or_default());
                    Hit::new(Open::Session(s.id.clone()), s.title.clone(), format!("Session · {age}"))
                });
                let files = self.file_hits.1.iter().map(|f| {
                    let (dir, name) = f.rsplit_once('/').unwrap_or(("", f));
                    Hit::new(Open::File(ws.root().join(f)), name, dir)
                });
                let scratches = self.scratches.iter().filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    is(&name).then(|| Hit::new(Open::Scratch(p.clone()), name, "Scratch"))
                });
                Found {
                    tabs: tabs.map(|(id, label)| Hit::new(Open::Tab(id), label, "Open tab")).collect(),
                    tools: tools.map(|t| Hit::new(Open::Tool(t), t.label(), t.key())).collect(),
                    agents: agents.filter(|h| is(&h.label)).collect(),
                    sessions: sessions.collect(),
                    files: files.collect(),
                    scratches: scratches.collect(),
                }
            },
        };
        self.hits = ranked(&query, found);
        if let At::Hit(at) = &mut self.at {
            *at = (*at).min(self.hits.len().saturating_sub(1));
        }
        cx.notify();
    }

    /// What a click on agent `a` opens: the new chat dialog, on it.
    fn plain(a: &AgentId) -> Open {
        Open::Options(a.clone())
    }

    fn open(&mut self, open: Open, cx: &mut Context<Self>) {
        cx.emit(MenuEvent::Open(open));
    }

    /// Escape: out of the menu beside, then of the menu.
    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.side.is_some() {
            return self.leave_side(cx);
        }
        cx.emit(MenuEvent::Close);
    }

    /// Close the menu beside; the keys go back to what it is of.
    fn leave_side(&mut self, cx: &mut Context<Self>) {
        if self.side.take().is_some() {
            self.at = At::Tool(self.shown_tools().len());
        }
        cx.notify();
    }

    fn toggle_gear(&mut self, cx: &mut Context<Self>) {
        if self.side == Some(Side::Tools) {
            return self.leave_side(cx);
        }
        self.side = Some(Side::Tools);
        cx.notify();
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        let open = match self.at {
            At::Hit(i) => {
                let Some(hit) = self.hits.get(i) else { return };
                // A name may be a file's still to be found: don't go to the web for it.
                let sure = matches!(typed_address(&self.query), Some((_, Address::Sure)));
                if matches!(hit.open, Open::Url(_)) && !sure && self.looking() {
                    return;
                }
                Some(hit.open.clone())
            },
            At::Tool(i) => match self.shown_tools().get(i) {
                Some(t) => Some(Open::Tool(*t)),
                None => return self.toggle_gear(cx),
            },
            At::Agent(i) => self.agents(cx).get(i).map(Self::plain),
            At::Side(i) => match self.side {
                Some(Side::Tools) => {
                    if let Some((tool, shown)) = self.tools.get(i).copied() {
                        self.arrange(|all| show_tool(all, tool, !shown), cx);
                        let at = self.tools.iter().position(|(t, _)| *t == tool);
                        self.at = At::Side(at.unwrap_or(i));
                    }
                    return;
                },
                None => None,
            },
        };
        if let Some(open) = open {
            self.open(open, cx);
        }
    }

    /// Change the icons' order or which show, and keep it.
    fn arrange(&mut self, change: impl FnOnce(&mut Tools), cx: &mut Context<Self>) {
        change(&mut self.tools);
        window_state::set_new_tab_tools(&tools_text(&self.tools));
        cx.notify();
    }

    /// Up and Down.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let around = |at: usize, n: usize| (at as isize + by).rem_euclid(n.max(1) as isize) as usize;
        let agents = self.agents(cx).len();
        self.at = match self.at {
            At::Hit(i) => {
                let at = around(i, self.hits.len());
                self.scroll.scroll_to_item(at);
                At::Hit(at)
            },
            At::Side(i) => At::Side(around(i, self.tools.len())),
            // From the row of icons to the first agent, or around to the last.
            At::Tool(_) if agents > 0 => At::Agent(if by > 0 { 0 } else { agents - 1 }),
            At::Tool(i) => At::Tool(i),
            At::Agent(i) => match i as isize + by {
                to if to < 0 || to >= agents as isize => At::Tool(0),
                to => At::Agent(to as usize),
            },
        };
        if let At::Agent(i) = self.at {
            self.scroll.scroll_to_item(i);
            self.side = None;
        }
        cx.notify();
    }

    /// Left and Right: along the icons, into the menu beside and out of it.
    /// Whether the key was taken.
    fn across(&mut self, right: bool, cx: &mut Context<Self>) -> bool {
        // They move in what is typed.
        if self.searching() {
            return false;
        }
        let tools = self.shown_tools().len();
        match (self.at, right) {
            (At::Tool(i), true) if i < tools => self.at = At::Tool(i + 1),
            (At::Tool(i), false) => self.at = At::Tool(i.saturating_sub(1)),
            (At::Tool(_), true) => (self.side, self.at) = (Some(Side::Tools), At::Side(0)),
            (At::Side(_), false) => self.leave_side(cx),
            _ => {},
        }
        cx.notify();
        true
    }

    /// The pointer came to `at`.
    fn hover(&mut self, at: At, cx: &mut Context<Self>) {
        self.at = at;
        cx.notify();
    }

    /// The picture before a line the search found.
    fn mark(&self, hit: &Hit, cx: &App) -> AnyElement {
        let plain = |name: &str| {
            let icon = Icon::default().path(template::icon_path(name));
            icon.size(px(16.)).text_color(cx.theme().muted_foreground).into_any_element()
        };
        let file = |p: &PathBuf| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (icon, color) = file_icons::file_icon(&name, cx.theme());
            icon.size(px(16.)).text_color(color).into_any_element()
        };
        match &hit.open {
            Open::Tab(id) => self.ws.upgrade().and_then(|ws| ws.read(cx).tab_mark(*id, cx)).unwrap_or_else(|| plain("square-terminal")),
            Open::Tool(t) => plain(t.icon()),
            Open::Chat(a) | Open::Terminal(a) | Open::Options(a) => model_picker::agent_mark(&Some(a.clone()), 16., cx),
            Open::Session(_) => model_picker::agent_mark(&Some(AgentId::new(tern_agent::CLAUDE)), 16., cx),
            Open::File(p) | Open::Scratch(p) => file(p),
            Open::Url(_) => plain("globe"),
        }
    }

    /// The menu beside, by what it is of.
    fn side(&self, side: Side, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let me = cx.entity().downgrade();
        let (name, row, card) = match side {
            Side::Tools => ("new_tab.order", self.spots.borrow().gear, self.tools_card(&me, cx)),
        };
        let spots = self.spots.clone();
        let card = div().relative().occlude().child(card).child(spot(move |b| spots.borrow_mut().side = Some(b)));
        // On the right, or on the left when the window ends there.
        let main = self.spots.borrow().main;
        let width = style::el(name, cx).px("width");
        let right = main.right() + px(GAP) + width <= window.viewport_size().width;
        let (x, anchor) = if right { (main.right() + px(GAP), Anchor::TopLeft) } else { (main.left() - px(GAP), Anchor::TopRight) };
        // Its first line level with the one it is of.
        let top = row.top() - style::el(name, cx).px("padding") - style::el(name, cx).px("border_width");
        let at = anchored().position(point(x, top)).anchor(anchor).snap_to_window_with_margin(px(8.));
        Some(at.child(card).into_any_element())
    }

    /// The gear's menu: the icons in order, those hidden under a line.
    fn tools_card(&self, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let shown = self.tools.iter().filter(|(_, on)| *on).count();
        let row = |(i, (t, on)): (usize, &(Tool, bool))| {
            template::Scope::default()
                .var("icon", t.icon())
                .var("label", t.label())
                .var("key", t.key())
                .var("on", *on)
                .var("locked", t.locked())
                .var("cursor", self.at == At::Side(i))
        };
        let scope = template::Scope::new("new-tab-tools")
            .list("shown", self.tools[..shown].iter().enumerate().map(row).collect())
            .list("hidden", self.tools[shown..].iter().enumerate().map(|(i, t)| row((shown + i, t))).collect())
            .var("none_hidden", shown == self.tools.len());
        let over = style::el("new_tab.row", cx).color("hover_background");
        template::render(
            "new_tab.tools",
            scope,
            &mut |name, item, f| match (name, f) {
                ("tool" | "hidden_tool", Framed::Box(d)) => {
                    let at = item.unwrap_or_default() + if name == "tool" { 0 } else { shown };
                    let Some((tool, on)) = self.tools.get(at).copied() else { return d.into_any_element() };
                    d.id(("new-tab-tool", at))
                        .cursor_pointer()
                        .on_hover(on_event(me, move |this: &mut Self, on: &bool, _, cx| {
                            if *on {
                                this.hover(At::Side(at), cx);
                            }
                        }))
                        .on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                            this.arrange(|all| show_tool(all, tool, !on), cx);
                        }))
                        .on_drag(DraggedTool(tool), |d, _, _, cx| cx.new(|_| d.clone()))
                        .drag_over::<DraggedTool>(move |s, _, _, _| s.bg(over))
                        .on_drop(on_event(me, move |this: &mut Self, d: &DraggedTool, _, cx| {
                            let dragged = d.0;
                            this.arrange(|all| move_tool(all, dragged, tool), cx);
                        }))
                        .into_any_element()
                },
                ("hide", Framed::Box(d)) => d
                    .drag_over::<DraggedTool>(move |s, _, _, _| s.bg(over))
                    .on_drop(on_event(me, |this: &mut Self, d: &DraggedTool, _, cx| {
                        let dragged = d.0;
                        this.arrange(|all| show_tool(all, dragged, false), cx);
                    }))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

/// Agent `a` can be had as a chat.
fn can_chat(a: &AgentId) -> bool {
    model_picker::chat_agents().contains(a)
}

/// An unseen element over its parent that tells where that is drawn.
fn spot(tell: impl Fn(Bounds<Pixels>) + 'static) -> impl IntoElement {
    canvas(move |bounds, _, _| tell(bounds), |_, _, _, _| {}).absolute().inset_0()
}

impl Render for NewTabMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let searching = self.searching();
        let shown = self.shown_tools();
        let agents = self.agents(cx);
        let tools = shown
            .iter()
            .enumerate()
            .map(|(i, t)| template::Scope::default().var("icon", t.icon()).var("cursor", self.at == At::Tool(i)))
            .collect();
        let default = self.ws.upgrade().and_then(|_| workspace::default_agent(cx));
        let rows = agents
            .iter()
            .enumerate()
            .map(|(i, a)| {
                // New Tab's key, on the agent it opens, when it opens it so.
                let key = match &default {
                    Some((d, chat)) if d == a && *chat == can_chat(a) => shortcut("⌘T"),
                    _ => String::new(),
                };
                template::Scope::default()
                    .slot("icon", model_picker::agent_mark(&Some(a.clone()), 16., cx))
                    .var("name", crate::agents::agent_short_name(a))
                    .var("key", key)
                    .var("cursor", self.at == At::Agent(i))
            })
            .collect();
        let hits = self
            .hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                template::Scope::default()
                    .slot("icon", self.mark(h, cx))
                    .var("label", h.label.as_str())
                    .var("detail", h.detail.as_str())
                    .var("cursor", self.at == At::Hit(i))
            })
            .collect();
        let note = match (self.hits.is_empty(), self.query.trim().is_empty()) {
            (false, _) => "",
            (true, true) => "For example localhost:3000",
            (true, false) => "Nothing found",
        };
        self.spots.borrow_mut().side = None;
        let side = self.side.and_then(|s| self.side(s, window, cx));
        let scope = template::Scope::new("new-tab")
            .slot("input", Input::new(&self.input).appearance(false).small())
            .slot_opt("side", side)
            .var("searching", searching)
            .var("note", note)
            .var("gear_on", self.side == Some(Side::Tools) || self.at == At::Tool(shown.len()))
            .list("tools", tools)
            .list("agents", rows)
            .list("hits", hits);
        let (spots, scroll) = (self.spots.clone(), self.scroll.clone());
        template::render(
            "new_tab",
            scope,
            &mut |name, item, f| match (name, f) {
                ("menu", Framed::Box(d)) => d
                    .key_context("NewTabMenu")
                    // A press on a row leaves the keys with the search.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .capture_action(on_event(&me, |this: &mut Self, _: &Escape, _, cx| {
                        cx.stop_propagation();
                        this.escape(cx);
                    }))
                    // Before the popover, which Enter closes.
                    .capture_action(on_event(&me, |this: &mut Self, _: &Enter, _, cx| {
                        cx.stop_propagation();
                        this.enter(cx);
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveUp, _, cx| {
                        this.step(-1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveDown, _, cx| {
                        this.step(1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveLeft, _, cx| {
                        if this.across(false, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveRight, _, cx| {
                        if this.across(true, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .into_any_element(),
                ("main", Framed::Box(d)) => {
                    let at = spots.clone();
                    let spots = spots.clone();
                    d.occlude()
                        .on_mouse_down_out(on_event(&me, move |_: &mut Self, ev: &MouseDownEvent, _, cx| {
                            // The menu beside is this one's too.
                            if !spots.borrow().side.is_some_and(|s| s.contains(&ev.position)) {
                                cx.emit(MenuEvent::Close);
                            }
                        }))
                        .child(spot(move |b| at.borrow_mut().main = b))
                        .into_any_element()
                },
                ("tool", Framed::Box(d)) => {
                    let at = item.unwrap_or_default();
                    let Some(tool) = shown.get(at).copied() else { return d.into_any_element() };
                    d.id(("new-tab-icon", at))
                        .cursor_pointer()
                        .tooltip(move |window, cx| {
                            let tip = Tooltip::new(tool.label());
                            tip.when_some(tool.action(), |tip, a| tip.action(a.as_ref(), None)).build(window, cx)
                        })
                        .on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                            if *on {
                                this.hover(At::Tool(at), cx);
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.open(Open::Tool(tool), cx)))
                        .into_any_element()
                },
                ("gear", Framed::Box(d)) => {
                    let spots = spots.clone();
                    d.id("new-tab-gear")
                        .cursor_pointer()
                        .tooltip(|window, cx| Tooltip::new("Customize").build(window, cx))
                        .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.toggle_gear(cx)))
                        .child(spot(move |b| spots.borrow_mut().gear = b))
                        .into_any_element()
                },
                ("agents", Framed::Box(d)) => crate::chat_view::scroll_box(d, "new-tab-agents".into(), scroll.clone()),
                ("hits", Framed::Box(d)) => crate::chat_view::scroll_box(d, "new-tab-hits".into(), scroll.clone()),
                ("agent", Framed::Box(d)) => {
                    let at = item.unwrap_or_default();
                    let Some(agent) = agents.get(at).cloned() else { return d.into_any_element() };
                    d.id(("new-tab-agent", at))
                        .cursor_pointer()
                        .on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                            if *on {
                                this.hover(At::Agent(at), cx);
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.open(Self::plain(&agent), cx)))
                        .into_any_element()
                },
                ("hit", Framed::Box(d)) => {
                    let at = item.unwrap_or_default();
                    let Some(open) = self.hits.get(at).map(|h| h.open.clone()) else { return d.into_any_element() };
                    d.id(("new-tab-hit", at))
                        .cursor_pointer()
                        .on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                            if *on {
                                this.hover(At::Hit(at), cx);
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.open(open.clone(), cx)))
                        .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

/// The + button with its menu: what it opens goes in workspace `ws`, in
/// pane `pane` (None: the focused one).
#[derive(IntoElement)]
pub struct NewTabButton {
    id: SharedString,
    button: Button,
    ws: WeakEntity<Workspace>,
    pane: Option<PaneId>,
}

impl NewTabButton {
    pub fn new(button: Button, ws: WeakEntity<Workspace>, pane: Option<PaneId>) -> Self {
        let id = format!("new-tab-{:?}-{}", ws.entity_id(), pane.map_or_else(String::new, |p| p.to_string()));
        Self { id: id.into(), button, ws, pane }
    }
}

/// The menu while it is open.
#[derive(Default)]
struct Held(Option<(Entity<NewTabMenu>, Subscription)>);

impl RenderOnce for NewTabButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, button, ws, pane } = self;
        let held = window.use_keyed_state(SharedString::from(format!("{id}-held")), cx, |_, _| Held::default());
        let menu = held.read(cx).0.as_ref().map(|(m, _)| m.clone());
        let popover = Popover::new(id)
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .bg(cx.theme().transparent)
            // The menu closes itself: the one beside it is outside its bounds.
            .overlay_closable(false)
            .open(menu.is_some())
            .on_open_change(move |open, window, cx| {
                if !open {
                    return held.update(cx, |h, cx| {
                        h.0 = None;
                        cx.notify();
                    });
                }
                let menu = cx.new(|cx| NewTabMenu::new(ws.clone(), window, cx));
                let (weak, ws) = (held.downgrade(), ws.clone());
                let sub = window.subscribe(&menu, cx, move |_, ev: &MenuEvent, window, cx| {
                    let _ = weak.update(cx, |h, cx| {
                        h.0 = None;
                        cx.notify();
                    });
                    if let (MenuEvent::Open(open), Some(ws)) = (ev, ws.upgrade()) {
                        ws.update(cx, |ws, cx| ws.open_from_menu(open.clone(), pane, window, cx));
                        // The menu of a folder that isn't the shown one. Deferred:
                        // the window is still being updated.
                        let handle = window.window_handle();
                        cx.defer(move |cx| main_window::reveal(handle, &ws, cx));
                    }
                });
                menu.focus_handle(cx).focus(window, cx);
                held.update(cx, |h, cx| {
                    h.0 = Some((menu, sub));
                    cx.notify();
                });
            })
            // On a folder's row, whose own click shows that folder.
            .trigger(button.on_click(|_, _, cx| cx.stop_propagation()));
        match menu {
            Some(m) => popover.track_focus(&m.focus_handle(cx)).content(move |_, _, _| m.clone()),
            None => popover,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{Address, Found, Hit, Open, Tool, has_words, move_tool, ranked, read_tools, show_tool, tools_text, typed_address};

    fn shown(tools: &[(Tool, bool)]) -> Vec<Tool> {
        tools.iter().filter(|(_, on)| *on).map(|(t, _)| *t).collect()
    }

    #[test]
    fn the_icons_keep_their_order_and_new_ones_show() {
        assert_eq!(shown(&read_tools("")), Tool::ALL);
        let tools = read_tools("scratch\n-browser\nterminal\nno-such\nscratch\n");
        assert_eq!(shown(&tools), [Tool::Scratch, Tool::Terminal, Tool::Markdown, Tool::GitLog, Tool::NewChat]);
        assert_eq!(tools.last(), Some(&(Tool::Browser, false)));
        assert_eq!(read_tools(&tools_text(&tools)), tools);
        // The terminal can't be hidden, by hand neither.
        assert!(shown(&read_tools("-terminal\n")).contains(&Tool::Terminal));
    }

    #[test]
    fn an_icon_is_dropped_in_anothers_place() {
        let mut tools = read_tools("");
        move_tool(&mut tools, Tool::NewChat, Tool::Browser);
        assert_eq!(shown(&tools)[..3], [Tool::Terminal, Tool::NewChat, Tool::Browser]);
        move_tool(&mut tools, Tool::Terminal, Tool::Browser);
        assert_eq!(shown(&tools)[..3], [Tool::NewChat, Tool::Browser, Tool::Terminal]);
        show_tool(&mut tools, Tool::Browser, false);
        assert_eq!(tools.last(), Some(&(Tool::Browser, false)));
        // On a hidden one it hides; the terminal doesn't.
        move_tool(&mut tools, Tool::Scratch, Tool::Browser);
        assert!(!shown(&tools).contains(&Tool::Scratch));
        move_tool(&mut tools, Tool::Terminal, Tool::Browser);
        assert!(shown(&tools).contains(&Tool::Terminal));
        show_tool(&mut tools, Tool::Browser, true);
        assert_eq!(shown(&tools).last(), Some(&Tool::Browser));
        assert_eq!(tools.len(), Tool::ALL.len());
    }

    #[test]
    fn an_address_is_told_from_a_file_and_from_words() {
        let kind = |t: &str| typed_address(t).map(|(_, k)| k);
        for sure in ["https://a.b/c?d", "localhost", "localhost:3000", "localhost:3000/x", "127.0.0.1", "www.a.com", "a.com:80"] {
            assert_eq!(kind(sure), Some(Address::Sure), "{sure}");
        }
        for maybe in ["readme.md", "github.com", "github.com/a/b"] {
            assert_eq!(kind(maybe), Some(Address::Maybe), "{maybe}");
        }
        for words in ["foo", "two words", "src/main", "duckduckgo"] {
            assert_eq!(kind(words), Some(Address::Search), "{words}");
        }
        assert_eq!(kind("  "), None);
    }

    #[test]
    fn a_file_comes_before_a_host_of_its_name() {
        let found = || Found {
            tabs: vec![Hit::new(Open::Tool(Tool::Terminal), "tab", "")],
            tools: vec![],
            agents: vec![],
            sessions: vec![],
            files: (0..20).map(|i| Hit::new(Open::File(PathBuf::from(format!("{i}"))), "file", "")).collect(),
            scratches: vec![],
        };
        let labels = |q: &str| ranked(q, found()).into_iter().map(|h| h.label).collect::<Vec<_>>();
        let hits = labels("readme.md");
        assert_eq!((hits[0].as_str(), hits[1].as_str(), hits.len()), ("tab", "file", 10));
        assert_eq!(hits.last().unwrap(), "https://readme.md/");
        assert_eq!(labels("localhost:3000")[0], "http://localhost:3000/");
        assert_eq!(labels("what now").last().unwrap(), "Search the web for “what now”");
    }

    #[test]
    fn words_match_in_any_order_and_without_accents() {
        assert!(has_words("Sửa lỗi đăng nhập", "nhap sua"));
        assert!(!has_words("New Claude chat", "claude terminal"));
    }
}
